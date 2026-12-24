//! The names a walk takes from a directory's listing. A name is how the
//! walk reaches what its directory holds: it is opened or read relative to
//! the directory's descriptor, joined onto a path, matched by the excludes
//! and stored in the index. A listing gives names of one path component; a
//! name that is not one (empty, `.`, `..`, or holding `/` or NUL), from a
//! filesystem, its driver or a record decoded wrongly, would name another
//! place than an entry of the directory. Such a name is never an entry: it
//! is not opened, not read and not stored. The walk warns of it and counts
//! it as an entry that could not be read, with no name, as it counts a bulk
//! record that carries none.
//!
//! The removal code checks the names it is given in its own way
//! (`CheckedDir`'s); the two may share this one.

use crate::{DirHandle, NameRef, ScanError};

/// Whether `name`, as a listing gave it, names one entry of its directory:
/// not empty, neither `.` nor `..`, and holding neither `/` nor NUL.
pub(crate) fn one_component(name: &[u8]) -> bool {
    !matches!(name, b"" | b"." | b"..") && !name.contains(&b'/') && !name.contains(&0)
}

/// What a name the listing of `dir` gave, and that is not one path
/// component ([`one_component`]), becomes, after a warning naming it and
/// `dir`: an entry of `dir` that could not be read (`EIO`), with no name.
pub(crate) fn refused(dir: &DirHandle, name: &[u8]) -> ScanError {
    log::warn!(
        "{}: the directory's listing gave the name \"{}\", which is not one path component; \
         it is skipped",
        dir.path().display(),
        name.escape_ascii()
    );
    #[cfg(test)]
    tests::note(name);
    ScanError {
        dir: dir.id(),
        name: NameRef::new(b""),
        errno: crate::EIO,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::one_component;

    /// Every name refused so far in this process, for the tests that look
    /// for theirs: the walk refuses on its workers.
    static REFUSED: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

    pub(crate) fn note(name: &[u8]) {
        REFUSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(name.to_vec());
    }

    /// Whether `name` has been refused in this process.
    pub(crate) fn was_refused(name: &[u8]) -> bool {
        REFUSED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|refused| refused == name)
    }

    #[test]
    fn p5_sec_12_a_name_is_one_path_component() {
        for name in [&b"a"[..], b"...", b".a", b"a.", b" ", b"\xff\xfe", b"a\\b"] {
            assert!(one_component(name), "{}", name.escape_ascii());
        }
        for name in [
            &b""[..],
            b".",
            b"..",
            b"a/b",
            b"/etc",
            b"a/",
            b"/",
            b"a\0b",
            b"\0",
        ] {
            assert!(!one_component(name), "{}", name.escape_ascii());
        }
    }
}
