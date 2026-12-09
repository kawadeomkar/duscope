//! The functions of `SQLite`'s whose time grows with the product of their
//! arguments' lengths, up to minutes for one call: `instr`, `replace`,
//! `trim`, `ltrim` and `rtrim` with a set, `like` and `glob` (the operators
//! too), and `json_patch` and `jsonb_patch`. Each is registered over
//! `SQLite`'s and gives its results, its errors and its odd ends included.
//!
//! The text functions are `SQLite`'s own algorithms, with a look at the
//! clock in their loops: they stop at the statement's deadline. The JSON
//! ones are `SQLite`'s own code on a connection beside the statement's,
//! with a look at the clock before each call: none starts past the
//! deadline, and one that has started runs to its end.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use rusqlite::functions::{Context, FunctionFlags, SubType};
use rusqlite::types::{ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, Error, Result, ffi};

use super::deadline::{Clock, Late};
use super::{PATTERN_BYTES, VALUE_BYTES};

/// The subtype by which `SQLite`'s JSON functions know JSON from text.
const JSON: u32 = b'J' as u32;

/// Registers the functions on `db`, for a statement under `deadline`.
pub fn register(db: &Connection, deadline: Instant) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    let sqlite = Arc::new(Sqlite::default());

    let own = Arc::clone(&sqlite);
    db.create_scalar_function("instr", 2, flags, move |ctx| {
        // Two BLOBs are searched by bytes, anything else by characters.
        let blobs = [0, 1].map(|at| matches!(ctx.get_raw(at), ValueRef::Blob(_)));
        let (Some(text), Some(part)) = (own.text(ctx, 0)?, own.text(ctx, 1)?) else {
            return Ok(None);
        };
        let clock = &mut Clock::new(deadline);
        Ok(Some(instr(&text, &part, blobs == [true; 2], clock)?))
    })?;

    let own = Arc::clone(&sqlite);
    db.create_scalar_function("replace", 3, flags, move |ctx| {
        let (Some(text), Some(old)) = (own.text(ctx, 0)?, own.text(ctx, 1)?) else {
            return Ok(None);
        };
        if old.first().is_none_or(|&b| b == 0) {
            return Ok(Some(Text(text.into_owned())));
        }
        let Some(new) = own.text(ctx, 2)? else {
            return Ok(None);
        };
        replace(&text, &old, &new, &mut Clock::new(deadline)).map(|text| Some(Text(text)))
    })?;

    for (name, left, right) in [
        ("trim", true, true),
        ("ltrim", true, false),
        ("rtrim", false, true),
    ] {
        let own = Arc::clone(&sqlite);
        db.create_scalar_function(name, 2, flags, move |ctx| {
            let (Some(text), Some(set)) = (own.text(ctx, 0)?, own.text(ctx, 1)?) else {
                return Ok(None);
            };
            let clock = &mut Clock::new(deadline);
            trim(&text, &set, (left, right), clock).map(|text| Some(Text(text.to_vec())))
        })?;
    }

    for (name, arguments, wildcards) in [("like", 2, LIKE), ("like", 3, LIKE), ("glob", 2, GLOB)] {
        let own = Arc::clone(&sqlite);
        db.create_scalar_function(name, arguments, flags, move |ctx| {
            own.like(ctx, wildcards, &mut Clock::new(deadline))
        })?;
    }

    let own = Arc::clone(&sqlite);
    let makes_json = flags | FunctionFlags::SQLITE_RESULT_SUBTYPE;
    db.create_scalar_function("json_patch", 2, makes_json, move |ctx| {
        Clock::new(deadline).look()?;
        let json = own.call(
            "SELECT json_patch(?1, ?2)",
            &[ctx.get_raw(0), ctx.get_raw(1)],
        )?;
        let subtype: SubType = json.is_some().then_some(JSON);
        Ok((json.map(Text), subtype))
    })?;
    db.create_scalar_function("jsonb_patch", 2, flags, move |ctx| {
        Clock::new(deadline).look()?;
        sqlite.call(
            "SELECT jsonb_patch(?1, ?2)",
            &[ctx.get_raw(0), ctx.get_raw(1)],
        )
    })
}

/// Text that need not be UTF-8: the names in an index are bytes.
struct Text(Vec<u8>);

impl ToSql for Text {
    fn to_sql(&self) -> Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(&self.0)))
    }
}

/// `SQLite`'s own functions, on a connection opened once one is needed.
#[derive(Default)]
struct Sqlite(Mutex<Option<Connection>>);

impl Sqlite {
    /// The bytes of the text or BLOB `sql` selects, given `arguments`;
    /// `None` for NULL.
    fn call(&self, sql: &str, arguments: &[ValueRef<'_>]) -> Result<Option<Vec<u8>>> {
        let mut db = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let db = match &mut *db {
            Some(db) => db,
            closed => closed.insert(Connection::open_in_memory()?),
        };
        let mut stmt = db.prepare(sql)?;
        for (at, &argument) in (1..).zip(arguments) {
            stmt.raw_bind_parameter(at, ToSqlOutput::Borrowed(argument))?;
        }
        let mut rows = stmt.raw_query();
        Ok(match rows.next()?.map(|row| row.get_ref(0)).transpose()? {
            Some(ValueRef::Text(bytes) | ValueRef::Blob(bytes)) => Some(bytes.to_vec()),
            _ => None,
        })
    }

    /// The argument `at` as `SQLite` makes text of it; `None` for NULL.
    fn text<'a>(&self, ctx: &'a Context<'_>, at: usize) -> Result<Option<Cow<'a, [u8]>>> {
        Ok(match ctx.get_raw(at) {
            ValueRef::Null => None,
            ValueRef::Integer(n) => Some(n.to_string().into_bytes().into()),
            real @ ValueRef::Real(_) => self
                .call("SELECT CAST(?1 AS TEXT)", &[real])?
                .map(Cow::Owned),
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(bytes.into()),
        })
    }

    /// `like(pattern, text)`, `like(pattern, text, escape)` and
    /// `glob(pattern, text)`.
    fn like(
        &self,
        ctx: &Context<'_>,
        mut wildcards: Wildcards,
        clock: &mut Clock,
    ) -> Result<Option<bool>> {
        let pattern = self.text(ctx, 0)?;
        if pattern.as_ref().is_some_and(|p| p.len() > PATTERN_BYTES) {
            return Err(refused("LIKE or GLOB pattern too complex"));
        }
        if ctx.len() == 3 {
            let Some(escape) = self.text(ctx, 2)? else {
                return Ok(None);
            };
            let mut rest = before_nul(&escape);
            let escape = read(&mut rest);
            if escape == 0 || !rest.is_empty() {
                return Err(refused("ESCAPE expression must be a single character"));
            }
            wildcards.other = escape;
            // A wildcard that escapes is no wildcard.
            for wildcard in [&mut wildcards.any, &mut wildcards.one] {
                if *wildcard == escape {
                    *wildcard = 0;
                }
            }
        }
        let (Some(pattern), Some(text)) = (pattern, self.text(ctx, 1)?) else {
            return Ok(None);
        };
        let matched = matches(before_nul(&pattern), before_nul(&text), wildcards, clock)?;
        Ok(Some(matched == Match::Yes))
    }
}

/// The error a function gives for its arguments.
fn refused(message: &str) -> Error {
    Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_ERROR), Some(message.to_owned()))
}

/// `SQLite`'s answer to what passes [`VALUE_BYTES`].
fn too_big() -> Error {
    Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_TOOBIG), None)
}

/// Whether `byte` continues a character.
fn continues(byte: u8) -> bool {
    byte & 0xc0 == 0x80
}

/// `text` before its first NUL: where the C functions end it.
fn before_nul(text: &[u8]) -> &[u8] {
    let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
    &text[..end]
}

/// The length of the character `text` starts with: a lead byte's
/// continuation bytes are its own, however many, and any other byte is one.
fn character(text: &[u8]) -> usize {
    match text.first() {
        Some(0xc0..) => {
            let rest = &text[1..];
            1 + rest
                .iter()
                .position(|&b| !continues(b))
                .unwrap_or(rest.len())
        }
        _ => 1,
    }
}

/// `instr`: the 1-based position of `part` in `text`, or 0; in bytes, or in
/// characters.
fn instr(text: &[u8], part: &[u8], bytes: bool, clock: &mut Clock) -> Result<i64, Late> {
    let mut position = 1;
    let mut at = 0;
    while text.len() - at >= part.len() {
        clock.spend(1)?;
        if part.first().is_none_or(|&first| text[at] == first) {
            clock.spend(part.len())?;
            if text[at..].starts_with(part) {
                return Ok(position);
            }
        }
        position += 1;
        at += 1;
        while !bytes && text.get(at).is_some_and(|&b| continues(b)) {
            at += 1;
        }
    }
    Ok(0)
}

/// `replace`: `text` with `new` for each `old`, which is not empty.
fn replace(text: &[u8], old: &[u8], new: &[u8], clock: &mut Clock) -> Result<Vec<u8>> {
    // SQLite allocates the text and its terminator.
    if text.len() >= VALUE_BYTES {
        return Err(too_big());
    }
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    while text.len() - at >= old.len() {
        clock.spend(1)?;
        if text[at] == old[0] {
            clock.spend(old.len() + new.len())?;
            if text[at..].starts_with(old) {
                out.extend_from_slice(new);
                at += old.len();
                if out.len() + text.len() - at > VALUE_BYTES {
                    return Err(too_big());
                }
                continue;
            }
        }
        out.push(text[at]);
        at += 1;
    }
    out.extend_from_slice(&text[at..]);
    Ok(out)
}

/// `trim`, `ltrim` and `rtrim`: `text` without the characters of `set` at
/// its ends, the `left` one, the `right` one or both.
fn trim<'a>(
    mut text: &'a [u8],
    set: &[u8],
    (mut left, mut right): (bool, bool),
    clock: &mut Clock,
) -> Result<&'a [u8]> {
    let mut rest = before_nul(set);
    let mut set = Vec::new();
    while !rest.is_empty() {
        let (one, others) = rest.split_at(character(rest));
        set.push(one);
        rest = others;
    }
    // SQLite allocates a pointer and a length for each.
    if set.len() * 12 > VALUE_BYTES {
        return Err(too_big());
    }
    while left {
        clock.spend(set.len())?;
        match set.iter().find_map(|one| text.strip_prefix(*one)) {
            Some(less) => text = less,
            None => left = false,
        }
    }
    while right {
        clock.spend(set.len())?;
        match set.iter().find_map(|one| text.strip_suffix(*one)) {
            Some(less) => text = less,
            None => right = false,
        }
    }
    Ok(text)
}

/// What a pattern's characters mean; 0 is none.
#[derive(Debug, Clone, Copy)]
struct Wildcards {
    /// Any characters.
    any: u32,
    /// Any one character.
    one: u32,
    /// `LIKE`'s escape, or the `[` of `GLOB`'s sets.
    other: u32,
    /// `GLOB`, which tells ASCII's cases apart.
    glob: bool,
}

const LIKE: Wildcards = Wildcards {
    any: b'%' as u32,
    one: b'_' as u32,
    other: 0,
    glob: false,
};

const GLOB: Wildcards = Wildcards {
    any: b'*' as u32,
    one: b'?' as u32,
    other: b'[' as u32,
    glob: true,
};

/// Whether a text matches a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Match {
    Yes,
    No,
    /// No, and none of its ends does, so no earlier wildcard need take more.
    Never,
}

/// The next character of `text`, as `SQLite` decodes it; 0 at its end.
fn read(text: &mut &[u8]) -> u32 {
    let Some(&first) = text.first() else {
        return 0;
    };
    let (one, rest) = text.split_at(character(text));
    *text = rest;
    if first < 0xc0 {
        return first.into();
    }
    // The bits of the lead byte behind its length's.
    let lead = u32::from(first) & (0x7f >> first.leading_ones());
    let c = one[1..]
        .iter()
        .fold(lead, |c, &b| (c << 6).wrapping_add(u32::from(b & 0x3f)));
    if c < 0x80 || c & 0xffff_f800 == 0xd800 {
        0xfffd
    } else {
        c
    }
}

/// `c` in lower case, if it is an ASCII letter.
fn lower(c: u32) -> u32 {
    u8::try_from(c).map_or(c, |b| b.to_ascii_lowercase().into())
}

/// Whether `text` matches `pattern`; neither holds a NUL.
fn matches(
    mut pattern: &[u8],
    mut text: &[u8],
    w: Wildcards,
    clock: &mut Clock,
) -> Result<Match, Late> {
    loop {
        clock.spend(1)?;
        let mut c = read(&mut pattern);
        if c == 0 {
            return Ok(if text.is_empty() {
                Match::Yes
            } else {
                Match::No
            });
        }
        if c == w.any {
            return behind_any(pattern, text, w, clock);
        }
        let escaped = c == w.other;
        if escaped {
            if w.glob {
                if in_set(read(&mut text), &mut pattern) {
                    continue;
                }
                return Ok(Match::No);
            }
            c = read(&mut pattern);
            if c == 0 {
                return Ok(Match::No);
            }
        }
        let found = read(&mut text);
        let same = c == found || (!w.glob && lower(c) == lower(found));
        let any_one = c == w.one && !escaped && found != 0;
        if !(same || any_one) {
            return Ok(Match::No);
        }
    }
}

/// Whether `text` matches the `pattern` behind an [`Wildcards::any`].
fn behind_any(
    mut pattern: &[u8],
    mut text: &[u8],
    w: Wildcards,
    clock: &mut Clock,
) -> Result<Match, Late> {
    let (mut from, mut c);
    loop {
        from = pattern;
        c = read(&mut pattern);
        match c {
            0 => return Ok(Match::Yes),
            _ if c == w.any => {}
            _ if c == w.one => {
                if read(&mut text) == 0 {
                    return Ok(Match::Never);
                }
            }
            _ => break,
        }
    }
    if c == w.other {
        if w.glob {
            while !text.is_empty() {
                let matched = matches(from, text, w, clock)?;
                if matched != Match::No {
                    return Ok(matched);
                }
                text = &text[character(text)..];
            }
            return Ok(Match::Never);
        }
        c = read(&mut pattern);
        if c == 0 {
            return Ok(Match::Never);
        }
    }
    // The wildcard ends before each `c` in turn.
    loop {
        let found = if let Ok(ascii @ 0..0x80) = u8::try_from(c) {
            text.iter()
                .position(|&b| b == ascii || (!w.glob && b.eq_ignore_ascii_case(&ascii)))
        } else {
            let mut rest = text;
            loop {
                let at = text.len() - rest.len();
                match read(&mut rest) {
                    0 => break None,
                    found if found == c => break Some(at),
                    _ => {}
                }
            }
        };
        clock.spend(found.unwrap_or(text.len()))?;
        let Some(at) = found else {
            return Ok(Match::Never);
        };
        text = &text[at + character(&text[at..])..];
        let matched = matches(pattern, text, w, clock)?;
        if matched != Match::No {
            return Ok(matched);
        }
    }
}

/// Whether `c` is in the `[…]` whose `[` is before `pattern`, which is left
/// behind it.
fn in_set(c: u32, pattern: &mut &[u8]) -> bool {
    const END: u32 = b']' as u32;
    if c == 0 {
        return false;
    }
    let mut one = read(pattern);
    let inverted = one == u32::from(b'^');
    if inverted {
        one = read(pattern);
    }
    let mut seen = false;
    if one == END {
        seen = c == END;
        one = read(pattern);
    }
    let mut prior = 0;
    while one != 0 && one != END {
        let range = one == u32::from(b'-') && prior > 0;
        if range && pattern.first().is_some_and(|&b| b != b']') {
            let last = read(pattern);
            seen |= (prior..=last).contains(&c);
            prior = 0;
        } else {
            seen |= c == one;
            prior = one;
        }
        one = read(pattern);
    }
    one == END && seen != inverted
}

#[cfg(test)]
mod tests;
