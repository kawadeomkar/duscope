//! Scan ids: the first 12 lowercase hex digits of SHA-256(root ‖
//! `started_at` ‖ 8 random bytes), which name the index file and which
//! `--scan` takes a prefix of.
//!
//! The test clock (`DUSCOPE_TEST_NOW`, in a debug build) stands still, so
//! there a scan is told from the others saved at its instant by its turn
//! among them ([`test_turn`]), and no byte of its id is random ([`salt`]).

use std::fmt::{self, Write as _};
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::Index;
use crate::query::resolve::index_files;

/// The hex digits an id keeps.
const LEN: usize = 12;

/// A scan's id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScanId(String);

impl ScanId {
    /// The id of a scan of `root` (its bytes, symbolic links resolved) that
    /// started at `started_ns` (Unix nanoseconds), salted with `salt`
    /// ([`salt`]), so two scans of one root in the same nanosecond still
    /// differ.
    ///
    /// The root's path is part of an id even where the salt is no random
    /// byte, under the test clock: there an id is the same on every run in
    /// one checkout, and differs between checkouts and temporary
    /// directories. A test may expect neither an id nor an order of ids.
    pub fn new(root: &[u8], started_ns: i64, salt: [u8; 8]) -> ScanId {
        let mut hash = Sha256::new();
        hash.update(root);
        hash.update(started_ns.to_be_bytes());
        hash.update(salt);
        let digest = hash.finalize();
        let mut id = String::with_capacity(LEN);
        for byte in digest.iter().take(LEN / 2) {
            let _ = write!(id, "{byte:02x}");
        }
        ScanId(id)
    }

    /// The id `text` spells: 12 lowercase hex digits; `None` for anything
    /// else.
    pub fn parse(text: &str) -> Option<ScanId> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        (text.len() == LEN && text.bytes().all(hex)).then(|| ScanId(text.to_owned()))
    }

    /// The id's hex digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ScanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Eight bytes from the system's random source, `/dev/urandom` on Linux and
/// macOS alike.
pub fn random_bytes() -> io::Result<[u8; 8]> {
    let mut bytes = [0; 8];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The salt of the id of a scan of `root`, started at `started_ns`, about to
/// be saved under the index directory `dir`: [`random_bytes`], or under the
/// test clock the scan's turn there, which makes the same id on every run
/// that saves the same scans of the same root in the same order.
pub fn salt(dir: &Path, root: &[u8], started_ns: i64) -> io::Result<[u8; 8]> {
    if on_test_clock() {
        Ok(free_turn(dir, root, started_ns).to_be_bytes())
    } else {
        random_bytes()
    }
}

/// How many nanoseconds after the clock's `started_ns` a scan about to be
/// saved under `dir` is recorded as started: none, but under the test clock
/// its turn there, so that it is newer than every scan saved at that
/// instant before it. Two saves at once may take the same turn.
pub fn test_turn(dir: &Path, started_ns: i64) -> i64 {
    if on_test_clock() {
        turn(dir, started_ns)
    } else {
        0
    }
}

/// Whether the test clock is set, which `clock::now` then reads.
fn on_test_clock() -> bool {
    cfg!(debug_assertions) && std::env::var_os("DUSCOPE_TEST_NOW").is_some()
}

/// The turn of a scan started at `started_ns` among those saved under `dir`
/// at that instant: one past the last turn a scan there took, which is how
/// many they are while none is removed, and 0 for the first. A scan took a
/// turn of this instant when it started less than a second after it, which
/// no count of saved scans reaches; one that cannot be read took none.
fn turn(dir: &Path, started_ns: i64) -> i64 {
    index_files(dir)
        .unwrap_or_default()
        .iter()
        .filter_map(|(_, file)| Index::open(file).ok())
        .map(|index| index.meta().started_at.saturating_sub(started_ns))
        .filter(|turn| (0..1_000_000_000).contains(turn))
        .max()
        .map_or(0, |last| last + 1)
}

/// [`turn`], or the first number past it that makes an id no saved scan
/// under `dir` has.
fn free_turn(dir: &Path, root: &[u8], started_ns: i64) -> i64 {
    let saved = index_files(dir).unwrap_or_default();
    let mut turn = turn(dir, started_ns);
    loop {
        let id = ScanId::new(root, started_ns, turn.to_be_bytes());
        if !saved.iter().any(|(saved, _)| *saved == id) {
            return turn;
        }
        turn += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{ScanId, free_turn, salt};
    use crate::index::index_path;

    /// Where the id a scan's turn makes is a saved scan's already, its salt
    /// is the next number that makes a free one.
    #[test]
    fn p5_repo_02c_a_turn_whose_id_is_taken_gives_way_to_the_next() {
        let env = duscope_testkit::TestEnv::new();
        let dir = env.index_dir().join("turns");
        assert_eq!(free_turn(&dir, b"/t", 1_000), 0, "no directory yet");
        fs::create_dir_all(dir.join("scans")).unwrap();
        // Files no turn can be read from, under the ids of turns 0, 1 and 3.
        for taken in [0_i64, 1, 3] {
            let id = ScanId::new(b"/t", 1_000, taken.to_be_bytes());
            fs::write(index_path(&dir, &id), "").unwrap();
        }
        assert_eq!(free_turn(&dir, b"/t", 1_000), 2);
        assert_eq!(free_turn(&dir, b"/other", 1_000), 0);
        assert_eq!(free_turn(&dir, b"/t", 1_001), 0);
    }

    /// Off the test clock, which the test process does not set, a salt is
    /// random: two scans of one root at one instant have two ids.
    #[test]
    fn p5_repo_02c_off_the_test_clock_a_salt_is_random() {
        let env = duscope_testkit::TestEnv::new();
        let draw = || salt(&env.index_dir(), b"/t", 1_000).unwrap();
        assert_ne!(draw(), draw());
    }
}
