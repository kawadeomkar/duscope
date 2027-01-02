//! Handles: what `explain --json` gives an agent, so that a later
//! `clean --from` acts only on the entry `explain` examined, as it was.
//!
//! A handle is base64url(payload ‖ HMAC-SHA256(key, payload)), without
//! padding. The payload names the path, the device and inode `explain`
//! found at it, its bytes on disk, the scan it answered from and an expiry
//! fifteen minutes on ([`LIFETIME_NS`]); laid out, version 1:
//!
//! ```text
//! 1 ‖ expires_at (i64, ns) ‖ dev ‖ ino ‖ allocated (u64) ‖
//!     scan_id's length (u8) ‖ scan_id ‖ path (the rest)
//! ```
//!
//! big-endian. The key is 32 random bytes in `handle.key` in the index
//! directory, the one `--index-dir`, `DUSCOPE_INDEX_DIR` or the
//! configuration names, else the default ([`crate::index::default_dir`]),
//! created on first use with mode 0600. A handle holds only where its
//! directory's key reads it: a `clean` that uses another index directory
//! refuses it. Deleting the key invalidates every outstanding handle, and
//! one that others can read is refused, since whoever reads it can forge
//! handles.
//! [`Handle::verify`] checks the MAC, in constant time, before it reads
//! the payload, then the expiry, which may be neither past nor further
//! ahead than a handle holds: [`CoreError::HandleInvalid`],
//! [`CoreError::HandleExpired`].

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::CoreError;
use crate::query::cursor::{base64url, from_base64url};

/// How long a handle holds: fifteen minutes, in nanoseconds.
pub const LIFETIME_NS: i64 = 15 * 60 * 1_000_000_000;

/// How far beyond its lifetime a handle's expiry may lie when it is checked:
/// 60 seconds, for a clock set back a little since the handle was made.
const CLOCK_MARGIN_NS: i64 = 60 * 1_000_000_000;

/// The key file's name, in the index directory.
pub const KEY_FILE: &str = "handle.key";

/// The payload's layout version.
const VERSION: u8 = 1;

/// The MAC's length.
const MAC_LEN: usize = 32;

/// The key handles are signed with.
#[derive(Clone)]
pub struct Key([u8; 32]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

impl Key {
    /// The key in `dir`'s [`KEY_FILE`], made on first use: 32 random bytes,
    /// mode 0600, the directory made 0700 where it is missing. Two first
    /// uses at once settle on one key, as the file is linked into place
    /// only where none is.
    ///
    /// # Errors
    ///
    /// [`CoreError::HandleKey`] when the key cannot be read or made, is not
    /// a regular file of 32 bytes that this user owns, or others may read
    /// it: whoever can read or plant the key can forge handles.
    pub fn open(dir: &Path) -> Result<Key, CoreError> {
        let file = dir.join(KEY_FILE);
        let fail = |message: String| CoreError::HandleKey {
            file: file.display().to_string(),
            message,
            malformed: false,
        };
        let found = match fs::symlink_metadata(&file) {
            Ok(found) => found,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                Key::create(dir, &file).map_err(|e| fail(e.to_string()))?;
                fs::symlink_metadata(&file).map_err(|e| fail(e.to_string()))?
            }
            Err(e) => return Err(fail(e.to_string())),
        };
        Key::read(&file, &found)
    }

    /// The key in `file`, which an `lstat` found as `found`: opened as a
    /// regular file alone, so that a FIFO put there since never holds the open.
    fn read(file: &Path, found: &fs::Metadata) -> Result<Key, CoreError> {
        let error = |message: String, malformed| CoreError::HandleKey {
            file: file.display().to_string(),
            message,
            malformed,
        };
        // What the file is, which a second read finds again.
        let fail = |message: String| error(message, true);
        // What reading it met, which a second read may not.
        let unread = |e: std::io::Error| error(e.to_string(), false);
        // The key itself, not what a link leads to, and this user's alone.
        if !found.file_type().is_file() {
            return Err(fail("not a regular file".to_owned()));
        }
        if found.uid() != duscope_walk::effective_uid() {
            return Err(fail(format!(
                "another user owns it (uid {}), and whoever planted it can forge handles",
                found.uid()
            )));
        }
        let mode = found.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(fail(format!(
                "others may read it (mode {:04o}), and whoever reads it can forge handles",
                mode & 0o7777
            )));
        }
        let opened = duscope_walk::open_regular(file).map_err(unread)?;
        // The file opened is the one checked, not one swapped in since.
        let opened_meta = opened.metadata().map_err(unread)?;
        if (opened_meta.dev(), opened_meta.ino()) != (found.dev(), found.ino()) {
            return Err(error("it changed while it was read".to_owned(), false));
        }
        Key::bytes(&opened).map(Key).map_err(fail)
    }

    /// The 32 bytes `source` starts with, where it holds no more: one byte
    /// past them is read to tell, never the rest, so a long file put at the
    /// key's name costs no more to refuse than a short one.
    fn bytes(mut source: impl Read) -> Result<[u8; 32], String> {
        let mut key = [0; 32];
        let mut rest = Vec::new();
        source
            .read_exact(&mut key)
            .and_then(|()| source.take(1).read_to_end(&mut rest))
            .map_err(|e| format!("not a key of 32 bytes: {e}"))?;
        if rest.is_empty() {
            Ok(key)
        } else {
            Err("not a key of 32 bytes".to_owned())
        }
    }

    /// Writes a new key beside `file` and links it into place, unless a
    /// key got there first; where the filesystem has no hard links, creates
    /// `file` itself, unless it exists.
    fn create(dir: &Path, file: &Path) -> std::io::Result<()> {
        crate::index::writer::make_private_dir(dir)?;
        let mut key = [0; 32];
        let mut salt = [0; 8];
        let mut random = File::open("/dev/urandom")?;
        random.read_exact(&mut key)?;
        random.read_exact(&mut salt)?;
        let new_file = |path: &Path| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .and_then(|mut out| out.write_all(&key).and_then(|()| out.sync_all()))
        };
        let salt = salt.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        let staged: PathBuf = dir.join(format!(".{KEY_FILE}.{salt}"));
        new_file(&staged)?;
        let linked = fs::hard_link(&staged, file);
        // Only this call's own staged file goes.
        let removed = fs::remove_file(&staged);
        match linked {
            Ok(()) => removed,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => removed,
            Err(_) => match new_file(file) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => removed,
                other => other.and(removed),
            },
        }
    }

    /// A key of these bytes, for tests.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Key {
        Key(bytes)
    }

    fn mac(&self) -> Hmac<Sha256> {
        // HMAC takes a key of any length.
        <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0)
            .unwrap_or_else(|_| unreachable!("HMAC keys have no length limit"))
    }
}

/// What a handle names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlePayload {
    /// The path, absolute, as bytes.
    pub path: Vec<u8>,
    /// The device `explain` found at it.
    pub dev: u64,
    /// The inode.
    pub ino: u64,
    /// Its bytes on disk then: a directory's subtree.
    pub allocated: u64,
    /// The scan `explain` answered from; empty where it answered from a
    /// fresh `stat`.
    pub scan_id: String,
    /// When the handle stops holding, Unix nanoseconds.
    pub expires_at: i64,
}

/// Issuing and checking handles.
#[derive(Debug, Clone, Copy)]
pub struct Handle;

impl Handle {
    /// A handle for `payload`.
    #[must_use]
    pub fn issue(key: &Key, payload: &HandlePayload) -> String {
        let mut bytes = Vec::with_capacity(34 + payload.scan_id.len() + payload.path.len());
        bytes.push(VERSION);
        bytes.extend_from_slice(&payload.expires_at.to_be_bytes());
        bytes.extend_from_slice(&payload.dev.to_be_bytes());
        bytes.extend_from_slice(&payload.ino.to_be_bytes());
        bytes.extend_from_slice(&payload.allocated.to_be_bytes());
        // A scan id is 12 hex digits; anything longer is cut, on a
        // character, to the 255 bytes its length byte counts.
        let id = &payload.scan_id;
        let cut = (0..=id.len().min(usize::from(u8::MAX)))
            .rev()
            .find(|&i| id.is_char_boundary(i))
            .unwrap_or(0);
        let scan = &id.as_bytes()[..cut];
        bytes.push(u8::try_from(scan.len()).unwrap_or(0));
        bytes.extend_from_slice(scan);
        bytes.extend_from_slice(&payload.path);
        let mut mac = key.mac();
        mac.update(&bytes);
        bytes.extend_from_slice(&mac.finalize().into_bytes());
        base64url(&bytes)
    }

    /// What `token` names, if `key` signed it and it holds at `now`.
    ///
    /// # Errors
    ///
    /// [`CoreError::HandleInvalid`] for a token `key` did not sign, or that
    /// is not a handle, and for one whose expiry lies more than
    /// [`LIFETIME_NS`] and 60 seconds past `now`, the 60 seconds a margin
    /// for a clock set back a little since: no handle is made to hold that
    /// long, so the clock was ahead when it was made, or has gone back
    /// since, and the handle's age is not known;
    /// [`CoreError::HandleExpired`] for one past its expiry.
    pub fn verify(key: &Key, token: &str, now: i64) -> Result<HandlePayload, CoreError> {
        let invalid =
            || CoreError::HandleInvalid("the handle is not one this duscope issued".to_owned());
        let bytes = from_base64url(token).ok_or_else(invalid)?;
        let split = bytes.len().checked_sub(MAC_LEN).ok_or_else(invalid)?;
        let (payload, tag) = bytes.split_at(split);
        let mut mac = key.mac();
        mac.update(payload);
        mac.verify_slice(tag).map_err(|_| invalid())?;
        let decoded = decode(payload).ok_or_else(invalid)?;
        if now > decoded.expires_at {
            return Err(CoreError::HandleExpired);
        }
        if decoded.expires_at > now.saturating_add(LIFETIME_NS + CLOCK_MARGIN_NS) {
            return Err(CoreError::HandleInvalid(
                "the handle expires later than any handle made by now can: the clock has been \
                 set back since it was made"
                    .to_owned(),
            ));
        }
        Ok(decoded)
    }
}

/// The payload's fields, once the MAC has vouched for it.
fn decode(payload: &[u8]) -> Option<HandlePayload> {
    let (&version, rest) = payload.split_first()?;
    if version != VERSION {
        return None;
    }
    let word = |at: usize| -> Option<[u8; 8]> { rest.get(at..at + 8)?.try_into().ok() };
    let scan_len = usize::from(*rest.get(32)?);
    let scan = rest.get(33..33 + scan_len)?;
    Some(HandlePayload {
        expires_at: i64::from_be_bytes(word(0)?),
        dev: u64::from_be_bytes(word(8)?),
        ino: u64::from_be_bytes(word(16)?),
        allocated: u64::from_be_bytes(word(24)?),
        scan_id: String::from_utf8(scan.to_vec()).ok()?,
        path: rest.get(33 + scan_len..)?.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use proptest::prelude::*;

    use super::{Handle, HandlePayload, KEY_FILE, Key, LIFETIME_NS};
    use crate::CoreError;
    use crate::query::cursor::{base64url, from_base64url};

    fn payload() -> HandlePayload {
        HandlePayload {
            path: b"/home/a/caf\xc3\xa9/\xffraw".to_vec(),
            dev: 66,
            ino: 1_234_567,
            allocated: 4096 * 1000,
            scan_id: "3f9a0c1d2e4b".to_owned(),
            expires_at: 1_800_000_000_000_000_000 + LIFETIME_NS,
        }
    }

    #[test]
    fn p2_core_01_a_handle_round_trips_and_expires() {
        let key = Key::from_bytes([7; 32]);
        let token = Handle::issue(&key, &payload());
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let now = 1_800_000_000_000_000_000;
        assert_eq!(Handle::verify(&key, &token, now).unwrap(), payload());
        // Up to its expiry, then not.
        let last = now + LIFETIME_NS;
        assert!(Handle::verify(&key, &token, last).is_ok());
        assert!(matches!(
            Handle::verify(&key, &token, last + 1),
            Err(CoreError::HandleExpired)
        ));
        // Another key's handle, and what is no handle at all.
        let other = Key::from_bytes([8; 32]);
        for bad in [
            Handle::issue(&other, &payload()),
            String::new(),
            "!!".to_owned(),
            "AAAA".to_owned(),
        ] {
            assert!(matches!(
                Handle::verify(&key, &bad, now),
                Err(CoreError::HandleInvalid(_))
            ));
        }
    }

    /// A handle holds fifteen minutes from when it is made, so one that
    /// expires later than that from now was made by a clock ahead of this
    /// one: how old it is cannot be told. A minute is let pass.
    #[test]
    fn p5_core_28a_a_handle_that_expires_too_far_ahead_is_refused() {
        let key = Key::from_bytes([7; 32]);
        let token = Handle::issue(&key, &payload());
        let expires = payload().expires_at;
        let minute = 60 * 1_000_000_000;
        // The edge, fifteen minutes and one before the expiry, and the
        // nanosecond before it.
        let edge = expires - LIFETIME_NS - minute;
        assert_eq!(Handle::verify(&key, &token, edge).unwrap(), payload());
        for now in [edge - 1, edge - LIFETIME_NS, 0, i64::MIN] {
            assert!(
                matches!(
                    Handle::verify(&key, &token, now),
                    Err(CoreError::HandleInvalid(_))
                ),
                "{now}"
            );
        }
    }

    proptest! {
        #[test]
        fn p2_core_01_tampering_any_byte_fails_verification(at in any::<prop::sample::Index>(), flip in 1u8..=255) {
            let key = Key::from_bytes([9; 32]);
            let token = Handle::issue(&key, &payload());
            let mut bytes = from_base64url(&token).unwrap();
            let i = at.index(bytes.len());
            bytes[i] ^= flip;
            let tampered = base64url(&bytes);
            prop_assert!(matches!(
                Handle::verify(&key, &tampered, 0),
                Err(CoreError::HandleInvalid(_))
            ));
        }
    }

    /// P5-SEC-11: a FIFO put at the key's name once the key was
    /// looked at never holds the read, which refuses it. The read runs on a
    /// thread of its own, so a wait fails the test.
    #[test]
    fn p5_sec_11_a_fifo_put_at_the_handle_key_is_refused_not_waited_on() {
        let env = duscope_testkit::TestEnv::new();
        let home = env.tmp_dir().join("duscope");
        Key::open(&home).unwrap();
        let file = home.join(KEY_FILE);
        let found = std::fs::symlink_metadata(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        let made = env.command("mkfifo").arg(&file).status().unwrap();
        assert!(made.success(), "mkfifo {}", file.display());
        let (done, read) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(Key::read(&file, &found)).unwrap());
        let read = read.recv_timeout(std::time::Duration::from_secs(30));
        let err = read.expect("the read never ended").unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
    }

    /// P5-SEC-11: what is at the key's name is
    /// read one byte past the key and no further, so a large file of the
    /// user's own put there is refused without being held. The source would
    /// give bytes without end; it fails past 1 MiB, so a read to the end
    /// fails the test rather than filling memory.
    #[test]
    fn p5_sec_11_a_long_file_at_the_handle_key_is_read_one_byte_past_the_key() {
        struct Endless(usize);
        impl std::io::Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0 >= 1 << 20 {
                    return Err(std::io::Error::other("read past 1 MiB"));
                }
                buf.fill(7);
                self.0 += buf.len();
                Ok(buf.len())
            }
        }
        let mut endless = Endless(0);
        let refused = Key::bytes(&mut endless).unwrap_err();
        assert_eq!(refused, "not a key of 32 bytes");
        assert_eq!(endless.0, 33, "read {} bytes", endless.0);
        // Exactly a key is read; one byte short is refused.
        assert_eq!(Key::bytes(&[5u8; 32][..]).unwrap(), [5; 32]);
        assert!(Key::bytes(&[5u8; 31][..]).is_err());
    }

    #[test]
    fn p2_core_01_the_key_is_made_once_private_and_checked() {
        let env = duscope_testkit::TestEnv::new();
        let home = env.tmp_dir().join("duscope");
        let key = Key::open(&home).unwrap();
        let file = home.join(KEY_FILE);
        let meta = std::fs::metadata(&file).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(meta.len(), 32);
        assert_eq!(
            std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // The same key again: what one signed, the next opening verifies.
        let token = Handle::issue(&key, &payload());
        let again = Key::open(&home).unwrap();
        assert!(Handle::verify(&again, &token, payload().expires_at).is_ok());
        // No staged file is left beside it.
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 1);
        // A key others may read is refused, as is one of the wrong length.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = Key::open(&home).unwrap_err().to_string();
        assert!(err.contains("0644"), "{err}");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&file, b"short").unwrap();
        assert!(matches!(Key::open(&home), Err(CoreError::HandleKey { .. })));
        // A symbolic link in its place, dangling or not, is refused, not
        // followed or written through.
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(home.join("nowhere"), &file).unwrap();
        let err = Key::open(&home).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
        assert!(!home.join("nowhere").exists());
    }

    /// P5-CLI-07A: a key file that is there but no key this user alone
    /// holds is malformed, which a second read finds as it is; one that
    /// cannot be made is not.
    #[test]
    fn p5_cli_07a_a_key_a_rerun_finds_as_it_is_is_malformed() {
        let malformed = |home: &Path| match Key::open(home) {
            Err(CoreError::HandleKey { malformed, .. }) => malformed,
            other => panic!("{:?}", other.map(|_| ())),
        };
        let env = duscope_testkit::TestEnv::new();
        let home = env.tmp_dir().join("duscope");
        Key::open(&home).unwrap();
        let file = home.join(KEY_FILE);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(malformed(&home));
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, b"short").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(malformed(&home));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(malformed(&home));
        // Where its folder is a file, no key can be made there.
        let blocked = env.tmp_dir().join("blocked");
        std::fs::write(&blocked, b"").unwrap();
        assert!(!malformed(&blocked.join("duscope")));
    }
}
