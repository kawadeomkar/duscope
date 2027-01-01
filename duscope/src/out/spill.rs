//! `--max-chars`: a JSON envelope longer than the limit (24,000 characters
//! by default, what an agent's tool reads inline) goes to a file under the
//! index directory's `out/`, 0600, as it is written, and stdout gets a stub
//! naming the file with the envelope's first rows, as many of five as fit
//! in the limit. An `out` that is a symbolic link is refused, and `out` is
//! given 0700 only when it is this user's own directory. Each file is made
//! through `out` opened once, from `/` without following a link, so an
//! `out` swapped for a link meanwhile never gets one. A file from the
//! command line stays until `scans --prune`, which removes those over a
//! week old, as `--max-chars`' help says.
//!
//! A verb an MCP tool runs spills sooner, and names its file `mcp-` before
//! the verb: its envelope, and its stub whole, must leave the tool's result
//! [`RESERVED_CHARS`] of `--max-chars` for its text block and its own
//! fields, counted as UTF-16 code units, as a client counts them
//! (`duscope_mcp::tools`). The server keeps a bounded number of the files
//! so named (`verbs::scans::trim_served`).

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use duscope_core::envelope::fit::{self, Count};
use duscope_core::envelope::{SCHEMA_VERSION, Spill, SpilledEnvelope, Tool, Warning};
use duscope_core::index::ScanId;
#[cfg(not(test))]
use duscope_core::query::clock;
use duscope_mcp::tools::RESERVED_CHARS;
use duscope_walk::{CheckedDir, RemoveError};
use serde::Serialize;
use serde_json::Value;

use crate::verbs::{Exit, Failure};
#[cfg(test)]
use tests::clock;

/// `--max-chars` when the flag does not set it.
pub const DEFAULT_MAX_CHARS: usize = 24_000;

/// Rows a stub previews at most.
const PREVIEW: usize = 5;

/// What the name of a spill an MCP tool's verb made starts its verb with.
pub const SERVED: &str = "mcp-";

/// How long an envelope may be before it spills, and how it is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// The characters an envelope may have and still be written whole.
    pub chars: usize,
    /// `--max-chars`.
    pub max_chars: usize,
    /// Whether the verb runs for an MCP tool.
    pub served: bool,
}

impl Budget {
    /// The budget of `--max-chars` `max_chars`, for a verb run from a shell
    /// or, `served`, for one an MCP tool runs, whose result keeps
    /// [`RESERVED_CHARS`] of it.
    pub fn new(max_chars: usize, served: bool) -> Budget {
        let chars = if served {
            max_chars.saturating_sub(RESERVED_CHARS)
        } else {
            max_chars
        };
        Budget {
            chars,
            max_chars,
            served,
        }
    }

    /// How its characters are counted.
    fn count(self) -> Count {
        if self.served {
            Count::Utf16
        } else {
            Count::Chars
        }
    }
}

/// What [`stream`] did with an envelope.
#[derive(Debug)]
pub enum Streamed {
    /// It fits: the whole envelope, with its newline.
    Whole(Vec<u8>),
    /// It went to the file `path`: `chars` characters, `bytes` bytes with
    /// the newline.
    Spilled {
        path: PathBuf,
        chars: usize,
        bytes: u64,
    },
}

/// Writes the envelope `write` writes, without its newline: held while it
/// fits `budget`, and from the write that passes it on, the part held
/// first, to a new file in `dir` named after the scan (`scan`, or `fresh`
/// for one not saved), the verb (`mcp-` before it for a verb an MCP tool
/// runs) and now. Nothing more than the budget is ever held, whatever the
/// envelope's length. A file whose write fails is removed.
pub fn stream(
    dir: &Path,
    scan: Option<&str>,
    verb: &str,
    budget: Budget,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> Result<Streamed, Failure> {
    let mut overflow = Overflow {
        dir,
        scan,
        verb,
        budget,
        held: Vec::new(),
        chars: 0,
        bytes: 0,
        spill: None,
        failure: None,
    };
    let written = write(&mut overflow);
    overflow.finish(written)
}

/// An envelope being written ([`stream`]).
struct Overflow<'a> {
    dir: &'a Path,
    scan: Option<&'a str>,
    verb: &'a str,
    budget: Budget,
    /// What was written while it fit.
    held: Vec<u8>,
    /// The characters and bytes written so far.
    chars: usize,
    bytes: u64,
    /// The file, once the envelope passed the budget.
    spill: Option<Spilling>,
    /// Why the file could not be made or written.
    failure: Option<Failure>,
}

/// A spill file being written: the folder it is in, its name, its device
/// and inode, and the file.
struct Spilling {
    out: CheckedDir,
    name: String,
    ident: (u64, u64),
    file: BufWriter<File>,
}

impl Spilling {
    /// Removes the file, written in part, unwritten.
    fn remove(self) {
        let Spilling {
            out,
            name,
            ident,
            file,
        } = self;
        // Closed without writing what it still holds.
        drop(file.into_parts());
        if let Err(e) = duscope_walk::unlink_checked(&out, OsStr::new(&name), ident, &mut 0) {
            log::warn!("cannot remove the spill {name} a failed write left: {e}");
        }
    }
}

impl Overflow<'_> {
    /// The new spill file.
    fn open(&self) -> Result<Spilling, Failure> {
        let out = open_out(self.dir)?;
        let verb = if self.budget.served {
            format!("{SERVED}{}", self.verb)
        } else {
            self.verb.to_owned()
        };
        let (file, name) = create_in(&out, self.dir, self.scan, &verb)?;
        let found = file.metadata().map_err(failed(self.dir))?;
        Ok(Spilling {
            out,
            name,
            ident: (found.dev(), found.ino()),
            file: BufWriter::new(file),
        })
    }

    /// Writes `buf` to the file, keeping why it failed.
    fn spill(&mut self, buf: &[u8]) -> io::Result<()> {
        let Some(spilling) = &mut self.spill else {
            return Ok(());
        };
        spilling.file.write_all(buf).inspect_err(|e| {
            self.failure = Some(failed(self.dir)(io::Error::new(e.kind(), e.to_string())));
        })
    }

    /// The envelope, once `written` says how its writing ended.
    fn finish(mut self, written: io::Result<()>) -> Result<Streamed, Failure> {
        let ended = written.and_then(|()| {
            self.spill(b"\n")?;
            match &mut self.spill {
                Some(spilling) => spilling.file.flush().inspect_err(|e| {
                    self.failure = Some(failed(self.dir)(io::Error::new(e.kind(), e.to_string())));
                }),
                None => Ok(()),
            }
        });
        match (ended, self.spill) {
            (Ok(()), None) => {
                let mut held = self.held;
                held.push(b'\n');
                Ok(Streamed::Whole(held))
            }
            (Ok(()), Some(spilling)) => Ok(Streamed::Spilled {
                path: self.dir.join(&spilling.name),
                chars: self.chars,
                bytes: self.bytes + 1,
            }),
            (Err(e), spill) => {
                if let Some(spilling) = spill {
                    spilling.remove();
                }
                Err(self.failure.unwrap_or_else(|| {
                    Failure::new(
                        Exit::Runtime,
                        "io_error",
                        format!("cannot write the output: {e}"),
                    )
                    .hint(crate::verbs::write_hint(crate::verbs::WriteTo::Writable))
                }))
            }
        }
    }
}

impl Write for Overflow<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.chars += self.budget.count().bytes(buf);
        self.bytes += buf.len() as u64;
        if self.spill.is_none() {
            if self.chars <= self.budget.chars {
                self.held.extend_from_slice(buf);
                return Ok(buf.len());
            }
            match self.open() {
                Ok(spilling) => self.spill = Some(spilling),
                Err(failure) => {
                    self.failure = Some(failure);
                    return Err(io::Error::other("the envelope cannot be spilled"));
                }
            }
            let held = std::mem::take(&mut self.held);
            self.spill(&held)?;
        }
        self.spill(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes `json`, the whole envelope, to a new file in `dir`, as [`stream`]
/// names one, and returns it.
#[cfg(test)]
pub fn write(dir: &Path, scan: Option<&str>, verb: &str, json: &[u8]) -> Result<PathBuf, Failure> {
    let out = open_out(dir)?;
    write_in(&out, dir, scan, verb, json)
}

/// The failure to write a spill into `dir`, for `e`.
fn failed(dir: &Path) -> impl Fn(std::io::Error) -> Failure + '_ {
    move |e| {
        Failure::new(
            Exit::Runtime,
            "io_error",
            format!("cannot write the envelope to {}: {e}", dir.display()),
        )
        .hint("Rerun the command with -o FILE, or a larger --max-chars")
    }
}

/// The index directory's `out` at `dir`, made where it is missing and
/// opened once, from `/` a component at a time without following a link
/// (`duscope_walk::CheckedDir`), once the index directory above it is
/// resolved: every spill is made through that descriptor, so an `out`
/// swapped for a link after this check is never reached.
fn open_out(dir: &Path) -> Result<CheckedDir, Failure> {
    open_own(
        dir,
        "spills",
        "Remove the link, or rerun the command with -o FILE or a larger --max-chars",
        failed(dir),
    )
}

/// The index directory's folder of `what` at `dir`, made and opened as
/// [`open_out`] makes and opens `out`; a link in its place is refused with
/// `hint`, and every other failure is `failed`'s.
pub fn open_own(
    dir: &Path,
    what: &str,
    hint: &str,
    failed: impl Fn(io::Error) -> Failure,
) -> Result<CheckedDir, Failure> {
    // The directory holds what scans print: the owner's only, and so is each
    // directory made on the way to it (the index directory itself, when a
    // spill is the first thing written there).
    let made = DirBuilder::new().recursive(true).mode(0o700).create(dir);
    // A link in its place, even one to nothing, leads elsewhere: refused,
    // as `scans --prune` refuses it, before anything is written or changed.
    let found = match fs::symlink_metadata(dir) {
        Ok(found) => found,
        Err(e) => return Err(failed(made.err().unwrap_or(e))),
    };
    if found.file_type().is_symlink() {
        return Err(Failure::new(
            Exit::Runtime,
            "io_error",
            format!(
                "{} is a symbolic link, not the index directory's own folder of {what}",
                dir.display()
            ),
        )
        .hint(hint));
    }
    made.map_err(&failed)?;
    owners_alone(dir, &found).map_err(&failed)?;
    let (above, name) = match (dir.parent(), dir.file_name()) {
        (Some(above), Some(name)) if !above.as_os_str().is_empty() => (above, name),
        (_, Some(name)) => (Path::new("."), name),
        (_, None) => {
            return Err(failed(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "it names no folder",
            )));
        }
    };
    let above = fs::canonicalize(above).map_err(&failed)?;
    CheckedDir::open(&above.join(name)).map_err(|e| {
        failed(match e {
            RemoveError::Changed { .. } => {
                std::io::Error::other("it was replaced while it was opened")
            }
            RemoveError::Io { source, .. } => source,
            other => std::io::Error::other(other.to_string()),
        })
    })
}

/// Writes `json` to a new file in `out`, the folder [`open_out`] opened at
/// `dir`, through its descriptor and only where nothing is at the name;
/// returns the file's path under `dir`.
#[cfg(test)]
fn write_in(
    out: &CheckedDir,
    dir: &Path,
    scan: Option<&str>,
    verb: &str,
    json: &[u8],
) -> Result<PathBuf, Failure> {
    let failed = failed(dir);
    let (mut file, name) = create_in(out, dir, scan, verb)?;
    file.write_all(json).map_err(&failed)?;
    file.write_all(b"\n").map_err(&failed)?;
    Ok(dir.join(name))
}

/// A new file in `out`, the folder [`open_out`] opened at `dir`, made
/// through its descriptor and only where nothing is at the name, and its
/// name: `<scan>-<verb>-<stamp>.json`, or with `-2` to `-100` before
/// `.json` where that name is taken.
fn create_in(
    out: &CheckedDir,
    dir: &Path,
    scan: Option<&str>,
    verb: &str,
) -> Result<(File, String), Failure> {
    let failed = failed(dir);
    let stamp = compact(&duscope_core::query::timegrammar::iso8601(clock::now()));
    let verb = verb.replace(' ', "-");
    let scan = scan.unwrap_or("fresh");
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{scan}-{verb}-{stamp}.json")
        } else {
            format!("{scan}-{verb}-{stamp}-{n}.json")
        };
        match duscope_walk::create_checked(out, OsStr::new(&name)) {
            Ok(file) => return Ok((file, name)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(failed(e)),
        }
    }
}

/// Gives `dir`, read as `found` without following a link, mode 0700
/// whatever the umask when it is a directory of this user's; one of
/// another user's is left as it is. The mode is set through a descriptor of
/// the directory opened, as a directory alone, whose device and inode must be
/// `found`'s, so a link put in its place since is never followed to change
/// what it leads to, nor a FIFO waited on.
fn owners_alone(dir: &Path, found: &fs::Metadata) -> std::io::Result<()> {
    if !found.is_dir() || found.uid() != duscope_walk::effective_uid() {
        return Ok(());
    }
    let opened = duscope_walk::open_directory(dir)?;
    let now = opened.metadata()?;
    if (now.dev(), now.ino()) != (found.dev(), found.ino()) {
        return Err(std::io::Error::other(
            "it was replaced while its mode was being set",
        ));
    }
    opened.set_permissions(fs::Permissions::from_mode(0o700))
}

/// Whether `name` is one [`stream`] gives a file, so that `scans --prune`
/// removes nothing else: `<scan>-<verb>-<stamp>.json`, or
/// `<scan>-<verb>-<stamp>-<n>.json` (`<n>` from 2 to 100) where that name
/// was taken; `<scan>` a scan id or `fresh`, `<verb>` lowercase letters,
/// digits and dashes, `<stamp>` the time as [`compact`] writes it,
/// `20261031T235959Z`.
pub fn is_spill_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let stem = match stem.rsplit_once('-') {
        Some((before, n))
            if !n.starts_with('0') && n.parse::<u8>().is_ok_and(|n| (2..=100).contains(&n)) =>
        {
            before
        }
        _ => stem,
    };
    let Some((rest, stamp)) = stem.rsplit_once('-') else {
        return false;
    };
    let Some((scan, verb)) = rest.split_once('-') else {
        return false;
    };
    let stamped = match stamp.as_bytes() {
        [date @ .., b'T', h0, h1, m0, m1, s0, s1, b'Z'] if date.len() == 8 => date
            .iter()
            .chain([h0, h1, m0, m1, s0, s1])
            .all(u8::is_ascii_digit),
        _ => false,
    };
    stamped
        && (scan == "fresh" || ScanId::parse(scan).is_some())
        && !verb.is_empty()
        && verb
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// An ISO-8601 time as a file name takes it: `20261031T235959Z`.
fn compact(iso: &str) -> String {
    iso.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// Whether `name` is the name of a spill an MCP tool's verb made: a
/// spill's name ([`is_spill_name`]) whose verb starts `mcp-`.
pub fn is_served_spill_name(name: &str) -> bool {
    is_spill_name(name)
        && name
            .split_once('-')
            .is_some_and(|(_, rest)| rest.starts_with(SERVED))
}

/// The stub for an envelope of `rows` that [`stream`] put in the file
/// `path`, `bytes` long and `chars` characters: the envelope's first rows,
/// its `warnings` and `spilled`.
///
/// The preview holds up to five rows from the first, as many as fit: in
/// `--max-chars` characters of its own from a shell, the stub's other
/// fields coming on top; for a verb an MCP tool runs, with the whole stub
/// within the budget. A first row that alone does not fit has its longest
/// strings cut from their ends until it does ([`fit::cut`]), or is left
/// out when even that is not enough; `preview_truncated` says either.
pub fn stub<T: Serialize>(
    rows: &[T],
    warnings: &[Warning],
    path: &Path,
    bytes: u64,
    chars: usize,
    budget: Budget,
) -> SpilledEnvelope<Value> {
    let mut warnings = warnings.to_vec();
    let message = if budget.served {
        format!(
            "the envelope is {chars} characters, more than the {} a tool's result may hold of \
             the server's --max-chars {}; it is in {}",
            budget.chars,
            budget.max_chars,
            path.display()
        )
    } else {
        format!(
            "the envelope is {chars} characters, more than --max-chars {}; it is in {}",
            budget.max_chars,
            path.display()
        )
    };
    let count = rows.len() as u64;
    warnings.push(Warning {
        code: "spilled",
        message,
        count: Some(count),
        hint: Some(
            "Read the file, or rerun with --fields, a smaller --limit or -o FILE".to_owned(),
        ),
    });
    let mut stub = SpilledEnvelope {
        ok: true,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        spilled: Spill {
            path: path.display().to_string(),
            rows: count,
            bytes,
        },
        preview: Vec::new(),
        preview_truncated: false,
        warnings,
    };
    let counting = budget.count();
    // The characters the rows may take between the preview's brackets.
    let room = if budget.served {
        budget.chars.saturating_sub(counting.json(&stub))
    } else {
        budget.max_chars.saturating_sub(2)
    };
    let mut used = 0;
    for (n, row) in rows.iter().take(PREVIEW).enumerate() {
        let Ok(mut row) = serde_json::to_value(row) else {
            break;
        };
        let length = counting.json(&row) + usize::from(n > 0);
        if used + length <= room {
            used += length;
            stub.preview.push(row);
            continue;
        }
        if n == 0 {
            stub.preview_truncated = true;
            if fit::cut(&mut row, length - room, counting) {
                stub.preview.push(row);
            }
        }
        break;
    }
    stub
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, symlink};

    use duscope_testkit::TestEnv;

    use super::{
        Budget, Streamed, is_served_spill_name, is_spill_name, open_out, owners_alone, stream,
        stub, write, write_in,
    };

    /// The clock spills are named by in this crate's tests: the system's, or
    /// on the thread of a test that pins one, that instant.
    pub(super) mod clock {
        use std::cell::Cell;

        thread_local! {
            static PINNED: Cell<Option<i64>> = const { Cell::new(None) };
        }

        /// Now, Unix nanoseconds: the instant pinned on this thread, else
        /// the system's clock.
        pub(in super::super) fn now() -> i64 {
            PINNED.get().unwrap_or_else(duscope_core::query::clock::now)
        }

        /// Pins this thread's clock at `ns`, Unix nanoseconds.
        pub(in super::super) fn pin(ns: i64) {
            PINNED.set(Some(ns));
        }
    }

    #[test]
    fn p5_sec_01_a_spill_is_made_in_the_out_it_opened_never_a_link_swapped_in() {
        let env = TestEnv::new();
        let dir = env.index_dir().join("out");
        let opened = open_out(&dir).unwrap();
        // `out` moved aside once opened, and in its place a link to a
        // folder elsewhere.
        let elsewhere = env.tmp_dir().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let aside = env.index_dir().join("out.aside");
        fs::rename(&dir, &aside).unwrap();
        symlink(&elsewhere, &dir).unwrap();
        let path = write_in(&opened, &dir, Some("0123456789ab"), "top", b"{}").unwrap();
        // The file is in the folder opened, where it now is, 0600; nothing
        // is where the link leads.
        let name = path.file_name().unwrap();
        assert_eq!(path, dir.join(name));
        assert_eq!(fs::read(aside.join(name)).unwrap(), b"{}\n");
        assert_eq!(
            fs::metadata(aside.join(name)).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        // With the link in place already, the spill is refused.
        let failure = write(&dir, None, "top", b"{}").err().unwrap();
        assert_eq!(failure.code, "io_error");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    /// P5-SEC-11: a FIFO put at `out` once it was looked at never
    /// holds a spill, which fails. The open runs on a thread of its own, so
    /// a wait fails the test.
    #[test]
    fn p5_sec_11_a_fifo_put_at_out_is_refused_not_waited_on() {
        let env = TestEnv::new();
        let dir = env.tmp_dir().join("out");
        fs::create_dir(&dir).unwrap();
        let found = fs::symlink_metadata(&dir).unwrap();
        owners_alone(&dir, &found).unwrap();
        fs::remove_dir(&dir).unwrap();
        let made = env.command("mkfifo").arg(&dir).status().unwrap();
        assert!(made.success(), "mkfifo {}", dir.display());
        let (done, set) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(owners_alone(&dir, &found)).unwrap());
        let set = set.recv_timeout(std::time::Duration::from_secs(30));
        set.expect("the open never ended").unwrap_err();
    }

    #[test]
    fn p5_sec_01_a_spill_name_is_one_write_gives() {
        let env = TestEnv::new();
        let dir = env.tmp_dir().join("out");
        // The test clock's instant (`DUSCOPE_TEST_NOW`), so that the writes
        // below are in one second however long they take.
        let now = duscope_core::query::timegrammar::parse_date(env.test_now())
            .unwrap()
            .ns;
        clock::pin(now);
        // Three in the same second: the second and third take a number.
        let mut written = Vec::new();
        for (scan, verb) in [
            (Some("0123456789ab"), "top"),
            (Some("0123456789ab"), "top"),
            (None, "scans --prune"),
            (Some("0123456789ab"), "by-type"),
            (Some("0123456789ab"), "by-type"),
            (Some("0123456789ab"), "by-type"),
        ] {
            written.push(write(&dir, scan, verb, b"{}").unwrap());
        }
        for path in &written {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(is_spill_name(name), "{name}");
        }
        assert!(written[5].to_str().unwrap().ends_with("-3.json"));
        assert!(
            written[0].ends_with("0123456789ab-top-20370101T000000Z.json"),
            "{}",
            written[0].display()
        );
        for name in [
            "0123456789ab-top-20261031T235959Z.json",
            "fresh-scans---prune-20261031T235959Z-2.json",
            "0123456789ab-by-type-20261031T235959Z-100.json",
        ] {
            assert!(is_spill_name(name), "{name}");
        }
        for name in [
            "report-final.xlsx",
            "old.json",
            "notes-top-20261031T235959Z.json",
            "0123456789AB-top-20261031T235959Z.json",
            "0123456789a-top-20261031T235959Z.json",
            "0123456789ab-Top-20261031T235959Z.json",
            "0123456789ab--20261031T235959Z.json",
            "0123456789ab-top-2026-10-31.json",
            "0123456789ab-top-20261031T2359Z.json",
            "0123456789ab-top-20261031T235959Z.json.bak",
            "0123456789ab-top-20261031T235959Z-1.json",
            "0123456789ab-top-20261031T235959Z-02.json",
            "0123456789ab-top-20261031T235959Z-101.json",
            "0123456789ab-top-20261031T235959Z.JSON",
            "fresh-top-20261031T235959Z",
            "fresh-top-1234567\u{e9}T00000Z.json",
        ] {
            assert!(!is_spill_name(name), "{name}");
        }
    }

    /// P5-MCP-02: an envelope that fits is held and given back whole; one
    /// past the budget goes to a new file from the write that passes it,
    /// what was held first, byte for byte; a verb an MCP tool runs counts
    /// UTF-16 code units, keeps the result's share, and names its file
    /// `mcp-` before the verb; a write that fails leaves no file.
    #[test]
    fn p5_mcp_02_an_envelope_streams_to_its_spill_past_the_budget() {
        let env = TestEnv::new();
        let dir = env.index_dir().join("out");
        let scan = Some("0123456789ab");
        let small = stream(&dir, scan, "top", Budget::new(100, false), |out| {
            out.write_all(b"{\"ok\":true}")
        })
        .unwrap();
        assert!(matches!(small, Streamed::Whole(ref text) if text == b"{\"ok\":true}\n"));
        assert!(!dir.exists(), "nothing spilled, nothing made");
        // A megabyte in pieces, past a budget of a thousand.
        let piece = "\u{e9}".repeat(100_000);
        let spilled = stream(&dir, scan, "top", Budget::new(1_000, false), |out| {
            for _ in 0..5 {
                out.write_all(piece.as_bytes())?;
            }
            Ok(())
        })
        .unwrap();
        let Streamed::Spilled { path, chars, bytes } = spilled else {
            panic!("not spilled")
        };
        assert_eq!(chars, 500_000);
        assert_eq!(bytes, 1_000_001);
        let mut whole = piece.repeat(5).into_bytes();
        whole.push(b'\n');
        assert_eq!(fs::read(&path).unwrap(), whole);
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(is_spill_name(name) && !is_served_spill_name(name), "{name}");
        // Served: 600 characters past U+FFFF are 1,200 UTF-16 code units,
        // past 2,000 less the result's 1,000.
        let astral = "\u{1f600}".repeat(600);
        let served = Budget::new(2_000, true);
        assert_eq!(served.chars, 1_000);
        let spilled = stream(&dir, None, "query", served, |out| {
            out.write_all(astral.as_bytes())
        })
        .unwrap();
        let Streamed::Spilled { path, chars, .. } = spilled else {
            panic!("not spilled")
        };
        assert_eq!(chars, 1_200);
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("fresh-mcp-query-"), "{name}");
        assert!(is_spill_name(name) && is_served_spill_name(name), "{name}");
        // From a shell they are 600, and fit.
        let held = stream(&dir, None, "query", Budget::new(1_000, false), |out| {
            out.write_all(astral.as_bytes())
        })
        .unwrap();
        assert!(matches!(held, Streamed::Whole(_)));
        // A write that fails once spilling leaves no file behind.
        let before = fs::read_dir(&dir).unwrap().count();
        let failure = stream(&dir, scan, "top", Budget::new(10, false), |out| {
            out.write_all(&[b'x'; 100])?;
            Err(std::io::Error::other("the serializer stopped"))
        })
        .unwrap_err();
        assert_eq!(failure.code, "io_error");
        assert!(
            failure.message.contains("the serializer stopped"),
            "{}",
            failure.message
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), before);
    }

    /// The preview's rows, as JSON, counted as `budget` counts.
    fn preview_chars(rows: &[serde_json::Value], served: bool) -> usize {
        let text = serde_json::to_string(rows).unwrap();
        if served {
            text.encode_utf16().count()
        } else {
            text.chars().count()
        }
    }

    /// P5-MCP-02: from a shell the preview holds the first rows, five at
    /// most, within `--max-chars`, a first row that alone does not fit cut
    /// short; for an MCP tool the whole stub fits the budget; base64 keeps
    /// whole groups; a first row that cannot fit is left out.
    #[test]
    fn p5_mcp_02_a_stub_fits_its_budget() {
        use serde_json::json;
        let path = std::path::Path::new("/index/out/fresh-top-20261031T235959Z.json");
        let short: Vec<serde_json::Value> =
            (0..8).map(|n| json!({"path": format!("/a/{n}")})).collect();
        let five = stub(&short, &[], path, 9, 9, Budget::new(1_000, false));
        assert_eq!(five.preview.len(), 5);
        assert!(!five.preview_truncated);
        assert_eq!(five.spilled.rows, 8);
        let warning = five.warnings.last().unwrap();
        assert_eq!(warning.code, "spilled");
        assert_eq!(warning.count, Some(8));
        // Rows that fit in part: as many as fit, none cut.
        let some = stub(&short, &[], path, 9, 9, Budget::new(40, false));
        assert_eq!(some.preview.len(), 2);
        assert!(!some.preview_truncated);
        // A first row past the limit: cut to it.
        let long = vec![json!(["x".repeat(10_000), 7]), json!(["y"])];
        for max in [500, 2_000] {
            let cut = stub(&long, &[], path, 9, 9, Budget::new(max, false));
            assert!(cut.preview_truncated);
            assert_eq!(cut.preview.len(), 1);
            assert_eq!(cut.preview[0][1], 7);
            let chars = preview_chars(&cut.preview, false);
            assert!(chars <= max && chars > max - 3, "{chars} {max}");
        }
        // For an MCP tool, the whole stub fits the budget.
        let served = Budget::new(3_000, true);
        let blobs = vec![json!([{"$bytes": "QUJD".repeat(5_000)}])];
        let cut = stub(&blobs, &[], path, 9, 9, served);
        assert!(cut.preview_truncated);
        let whole = serde_json::to_string(&cut).unwrap().encode_utf16().count();
        assert!(whole <= served.chars, "{whole}");
        let kept = cut.preview[0][0]["$bytes"].as_str().unwrap();
        assert!(!kept.is_empty() && kept.len() % 4 == 0, "{}", kept.len());
        // No room at all: no row, and it says so.
        let none = stub(&long, &[], path, 9, 9, Budget::new(1, false));
        assert!(none.preview.is_empty() && none.preview_truncated);
        let none = stub(&long, &[], path, 9, 9, Budget::new(500, true));
        assert!(none.preview.is_empty() && none.preview_truncated);
        assert_eq!(preview_chars(&none.preview, true), 2);
    }
}
