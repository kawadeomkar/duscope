//! The agent skills under `.claude/skills/` name the code they describe.
//!
//! A skill's SKILL.md and its TLA+ modules map a model or a drive onto the
//! code. A line number there moves with every change to the file it points
//! into, and nothing reads the skill when the file changes, so the map drifts
//! until a reader follows it to the wrong statement. A function, method, type
//! or constant's name, with the statement said in words, stays true until the
//! code it names changes.
//!
//! These tests read repository files only; none runs the binary.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned()
}

/// The files in which each skill describes the code: its `SKILL.md` and
/// its TLA+ modules, in the skill's own directory.
fn skill_texts(root: &Path) -> Vec<PathBuf> {
    let mut skills: Vec<PathBuf> = fs::read_dir(root.join(".claude/skills"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    skills.sort();
    let mut texts = Vec::new();
    for skill in skills {
        let mut files: Vec<PathBuf> = fs::read_dir(&skill)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name().is_some_and(|name| name == "SKILL.md")
                    || path.extension().is_some_and(|ext| ext == "tla")
            })
            .collect();
        files.sort();
        texts.extend(files);
    }
    texts
}

/// Whether `text` ends with a Rust source file's name.
fn ends_with_rust_file(text: &str) -> bool {
    Path::new(text).extension().is_some_and(|ext| ext == "rs")
}

/// Whether `line` names a Rust source file: `scheduler.rs`,
/// `linux/mounts.rs:500`.
fn names_rust_file(line: &str) -> bool {
    line.split(|c: char| !(c.is_ascii_alphanumeric() || "_./".contains(c)))
        .any(|word| ends_with_rust_file(word.trim_end_matches('.')))
}

/// Whether `line` holds a cite that needs no file's name beside it: a colon
/// and two or more digits, at the line's start or after a space, an opening
/// parenthesis, a comma or a semicolon (`(:1730)`, `hold, :821`). A comment
/// names its file once and goes on this way in the lines below.
fn holds_bare_cite(line: &str) -> bool {
    line.match_indices(':').any(|(colon, _)| {
        let opens = line[..colon]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || "(,;".contains(c));
        let rest = line[colon + 1..].trim_start_matches(|c: char| c.is_ascii_digit());
        let digits = line.len() - colon - 1 - rest.len();
        opens && digits >= 2 && !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
    })
}

/// Whether `line`, a line about a Rust file, holds a number of two or more
/// digits where a source line stands: after a colon, with a space or without
/// (`lib.rs:2352`, `:203`, `lib.rs: 2352`); opening a parenthesis that closes
/// after it or goes on with a range or a list (`(270)`, `(711-751: …`,
/// `(134, 656)`); as a range (`668-675`); after a Rust file's name
/// (`mod.rs 850`); after the word line or lines (`line 270`, `lines 270 to
/// 275`) or an L of its own (`lib.rs#L270`, `L270`); or after a name in
/// backticks, ending a clause (`` `read_entry` 712, ``). A number that is part
/// of a word (`u64`), a version or a decimal (`1.89`, `66.7`), a date's part
/// (`2026-12-30`) or a value in prose (a limit of 25, 13 ns, 4,096, before
/// 1970) is none of these.
fn holds_line_number(line: &str) -> bool {
    let bytes = line.as_bytes();
    let at = |i: usize| bytes.get(i).copied();
    let is_word = |b: Option<u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
    let is_digit = |b: Option<u8>| b.is_some_and(|b| b.is_ascii_digit());
    // The length of the run of digits starting at `i`.
    let digits = |i: usize| bytes[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    // The length of the dash starting at `i`: `-` or an en dash.
    let dash = |i: usize| {
        if at(i) == Some(b'-') {
            1
        } else if line[i..].starts_with('–') {
            '–'.len_utf8()
        } else {
            0
        }
    };
    // Whether a decimal point and a digit start at `i`: `.7` of `66.7`.
    let decimal = |i: usize| at(i) == Some(b'.') && is_digit(at(i + 1));
    // Whether the word line or lines, and a space, end at `i`.
    let after_line = |i: usize| {
        let said = line[..i].to_ascii_lowercase();
        ["line ", "lines "].iter().any(|word| {
            said.strip_suffix(word)
                .is_some_and(|rest| !is_word(rest.bytes().next_back()))
        })
    };
    let mut i = 0;
    while i < bytes.len() {
        if !is_digit(at(i)) {
            i += 1;
            continue;
        }
        let start = i;
        i += digits(i);
        let (before, after) = (start.checked_sub(1).and_then(at), at(i));
        // The `L` of `lib.rs#L270`, a letter of no other word.
        let anchor = before == Some(b'L') && !is_word(start.checked_sub(2).and_then(at));
        let glued =
            (is_word(before) && !anchor) || before == Some(b'.') || is_word(after) || decimal(i);
        if i - start < 2 || glued {
            continue;
        }
        let closes = matches!(after, Some(b')' | b',' | b';' | b':')) || dash(i) > 0;
        let range = before != Some(b'-') && dash(i) > 0 && {
            let second = i + dash(i);
            let len = digits(second);
            let end = second + len;
            len >= 2 && !is_word(at(end)) && at(end) != Some(b'-') && !decimal(end)
        };
        let ends_clause = matches!(after, None | Some(b',' | b';' | b')'))
            || dash(i) > 0
            || (after == Some(b'.') && matches!(at(i + 1), None | Some(b' ')));
        if (before == Some(b':') && !is_digit(start.checked_sub(2).and_then(at)))
            || (before == Some(b'(') && closes)
            || range
            || anchor
            || after_line(start)
            || line[..start].ends_with(": ")
            || line[..start].ends_with(".rs ")
            || (line[..start].ends_with("` ") && ends_clause)
        {
            return true;
        }
    }
    false
}

/// The lines of `text` that cite a source line, as `number: line`. A cite
/// may be wrapped after its file's name (`(unlink.rs:`, then `1047-1061)`
/// on the line below), so that name counts for the line below too.
fn line_cites(text: &str) -> Vec<String> {
    let mut cites = Vec::new();
    let mut wrapped = false;
    for (n, line) in text.lines().enumerate() {
        let about_a_file = wrapped || names_rust_file(line);
        if holds_bare_cite(line) || (about_a_file && holds_line_number(line)) {
            cites.push(format!("{}: {}", n + 1, line.trim()));
        }
        wrapped = ends_with_rust_file(line.trim_end().trim_end_matches(':'));
    }
    cites
}

#[test]
fn p5_repo_02_skills_cite_functions_not_line_numbers() {
    let root = repo_root();
    let texts = skill_texts(&root);
    assert!(
        texts
            .iter()
            .any(|path| path.ends_with("verify-walk-order/SKILL.md")),
        "no skill found under .claude/skills: {texts:?}"
    );
    let mut cites = Vec::new();
    for path in &texts {
        let shown = path.strip_prefix(&root).unwrap().display().to_string();
        let text = fs::read_to_string(path).unwrap();
        cites.extend(
            line_cites(&text)
                .into_iter()
                .map(|cite| format!("{shown}:{cite}")),
        );
    }
    assert!(
        cites.is_empty(),
        "a skill points at source lines, which move with every change to their file while \
         nothing reads the skill: name the function, method, type or constant, and say which \
         statement in words (scheduler.rs `find_job`, its steal loop), not where it stands \
         (`find_job` (270), scheduler.rs:101). Where the number is a value, not a place, name \
         the file on another line. {} lines:\n{}",
        cites.len(),
        cites.join("\n")
    );
}

#[test]
fn p5_repo_02_line_cites_are_told_from_names_and_values() {
    let cites = [
        "| `W_pop` | scheduler.rs `find_job` (270): the injector |",
        "either `fence(SeqCst)` of the idle handshake (scheduler.rs:101 and :203) leaves",
        "    \\* fd_path (linux/mounts.rs:500; macos/volume.rs:74): the path the system",
        "| `D_unlink` | unlink.rs `unlink_checked`'s `remove_at(parent, name, 0)` (594-597) |",
        "| `P_read` | clean.rs `read_item` (711–751: a range with an en dash) |",
        "| `L_check` | linux/trash.rs `trash_to`: `unlink::check_entry` (unlink.rs 668-675) |",
        "`lstat_at` (posix/mod.rs 850), then `renameat`",
        "clean.rs `read_item`: `read_entry` 712, through live.rs `stat_in_dir` 594",
        "| `M_check` | macos/trash.rs `move_held`'s `shown` (ffi.rs `path_by_id` 364) |",
        "| `N_open` | clean.rs `trash`, `no_mount_in` (2211): `CheckedDir::open` (134, 656) |",
        "the `||` made `&&` (unlink.rs:632)",
        // A comment that names its file once and goes on below without it.
        "    \\* folder without following a link (stat_in_dir); refusal (:1730): a",
        "    \\* :491-525) also wants the answered plan's (dev, ino)",
        ":491-525) also wants the answered plan's (dev, ino)",
        "    \\* held open as the plan's entry (hold,:821), that stays",
        "    \\* checked() (see above;:1158-1172) is the plan's (dev, ino); the kind",
        "    \\* emptied: closed, then remove_at(up, name, AT_REMOVEDIR) (unlink.rs:\n    \
         \\* 1047-1061), ENOENT gone either way; the item's own is D_rmdir's.",
        // The same said in plain English.
        "the injector is read first (scheduler.rs line 270)",
        "Line 270 of scheduler.rs reads the injector",
        "`find_job` in scheduler.rs reads the injector first (line 270)",
        "scheduler.rs, lines 270 to 275: the injector",
        "see scheduler.rs#L270",
        "see scheduler.rs#L270-L275 for the injector",
        "see scheduler.rs L270 for the injector",
        "scheduler.rs: 270 reads the injector",
    ];
    let missed: Vec<&str> = cites
        .into_iter()
        .filter(|cite| line_cites(cite).len() != 1)
        .collect();
    let names = [
        "| `W_pop` | scheduler.rs `find_job`: the injector, then each stealer's oldest job |",
        "`index` (0700), `tmp`, `work`, and the tree `work/tree` (8 files, 7 directories)",
        "`pct_of_parent` 66.7) and `clip.mp4` (33.3), then `src`",
        "lib.rs keeps a u64 counter; Rust 1.89",
        "see scheduler.rs and lib.rs",
        "`query::top` at the default limit of 25; `max_size` 4,096; `before` 13 ns; \
         `before` 0 (before 1970); to the last page (24 at most), in query/plan.rs",
        "the plans' `rest` (query/plan.rs) writes `f.{time} > after`, on each of 2 runs",
        "Last confirmed against main at 2026-12-30, scheduler.rs and lib.rs",
        "a walk of 10:48 in lib.rs",
        "a deadline 30 s away, a pipeline 12 deep and an XL270 label, in lib.rs",
        "- **Every config passes:** `fast` 4,545,662 states: 104 s, at 10:48 (load 30-45)",
        "line 270 of the drive's output, and L270 of its log",
        "the folder at depth :3, in lib.rs",
    ];
    let wrong: Vec<&str> = names
        .into_iter()
        .filter(|name| !line_cites(name).is_empty())
        .collect();
    assert!(
        missed.is_empty() && wrong.is_empty(),
        "{} not told a cite:\n{}\n{} told a cite:\n{}",
        missed.len(),
        missed.join("\n"),
        wrong.len(),
        wrong.join("\n")
    );
}
