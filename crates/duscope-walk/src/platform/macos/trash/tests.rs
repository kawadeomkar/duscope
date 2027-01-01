//! P5-CORE-06: a refused move to the Trash is told apart by its `NSError`'s
//! domain and code. The platform test reads the codes `NSFileManager`
//! answers on a disk image it attaches; nothing on the startup volume is ever
//! handed to it.
//!
//! P5-SEC-10: nothing but the planned entry moves, on images too; and an
//! item a file provider keeps stays where it is. What Foundation answers for
//! a provider's item is set by each test ([`answering`]), and the home the
//! user database records ([`at_home`]); on the startup volume the move itself
//! is never reached ([`no_move`]), or the test keeps what it would be given
//! ([`Moves`]).

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use duscope_testkit::TestEnv;
use objc2_foundation::{NSCocoaErrorDomain, NSInteger};

use super::{
    Answer, BEFORE, BY_ID_LONGEST, COCOA_ERROR_DOMAIN, Check, Home, Kept, MOVES, RECORD_FOR,
    RecordFor, STARTUP, TRASH_FOR, Unnamed, VOLFS, account_home, classify, dir_by_id, entry_id,
    ffi, foundation_trash_for, has_ids, longest, move_held, move_item, nofollow, provider_keeps,
    read_home, same_place, trash, url_text, volume, without_nofollow, worded,
};
use crate::TrashError;
use crate::platform::posix::system::effective_uid;
use crate::platform::posix::unlink::{CheckedDir, hook};

/// Whether [`classify`] calls a refusal of `domain` and `code`
/// `Unavailable`; its message is passed on either way.
fn unavailable(domain: &str, code: NSInteger) -> bool {
    let message = format!("{domain} {code}");
    let (unavailable, said) = match classify(domain, code, message.clone()) {
        TrashError::Unavailable(said) => (true, said),
        TrashError::Failed(said) => (false, said),
        other @ (TrashError::Changed { .. } | TrashError::ByPathOnly(_)) => {
            panic!("not a refusal: {other:?}")
        }
    };
    assert_eq!(said, message);
    unavailable
}

#[test]
fn p5_core_06_only_a_volume_without_a_trash_is_unavailable() {
    // NSFeatureUnsupportedError: the volume has no Trash.
    assert!(unavailable(COCOA_ERROR_DOMAIN, 3328));
    // No permission to write (a locked file too) or to read; no such file; a
    // Trash that cannot be made; a read-only volume; anything else, and 3328
    // of another domain.
    for code in [513, 257, 4, 512, 642, 0, -1, 3327, 3329] {
        assert!(!unavailable(COCOA_ERROR_DOMAIN, code), "{code}");
    }
    for domain in ["NSPOSIXErrorDomain", "NSOSStatusErrorDomain", ""] {
        assert!(!unavailable(domain, 3328), "{domain}");
    }
}

#[test]
fn p5_core_06_the_domain_is_foundations_own() {
    // SAFETY: `NSCocoaErrorDomain` is an immutable `NSString` constant that
    // Foundation exports and never changes; reading it has no other effect.
    let domain = unsafe { NSCocoaErrorDomain };
    assert_eq!(domain.to_string(), COCOA_ERROR_DOMAIN);
}

#[test]
fn p5_core_06_a_path_that_ends_in_no_name_is_never_handed_on() {
    for path in ["", "/", "/a/..", "a/..", ".."] {
        assert_eq!(url_text(Path::new(path)), None, "{path:?}");
    }
    let not_utf8 = Path::new(OsStr::from_bytes(b"/a/\xff.bin"));
    assert_eq!(url_text(not_utf8), None);
    for path in ["/a/b.bin", "/a/b/", "/a/./b", "b.bin", "/a/Café.bin"] {
        assert_eq!(url_text(Path::new(path)), Some(path), "{path:?}");
    }
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_core_06_macos_an_image_answers_by_code() {
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("image.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"16m",
        &"-fs",
        &"APFS",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    let uid = fs::metadata(&work).unwrap().uid().to_string();
    let kept = mount.join("kept.bin");
    {
        env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
        let _detach = Detach(&env, mount.clone());
        // `move_item` has no guard of its own: nothing is handed to it
        // unless the image is mounted.
        assert_ne!(dev(&mount), dev(&work));
        // Through the whole move: a file goes to the volume's Trash, and a
        // locked one, in a folder this user may write to, is refused by
        // `NSFileManager` for want of permission.
        let moved = mount.join("moved.bin");
        fs::write(&moved, [1u8; 100]).unwrap();
        trash(&moved, ident(&moved), true).unwrap();
        assert!(!moved.exists());
        let in_trash = mount.join(".Trashes").join(&uid).join("moved.bin");
        assert_eq!(fs::read(in_trash).unwrap(), [1u8; 100]);
        let locked = mount.join("locked.bin");
        fs::write(&locked, [2u8; 100]).unwrap();
        chflags(&env, "uchg", &locked);
        let refused = failed(trash(&locked, ident(&locked), true));
        assert!(refused.contains("(NSCocoaErrorDomain 513)"), "{refused}");
        assert_eq!(fs::read(&locked).unwrap(), [2u8; 100]);
        chflags(&env, "nouchg", &locked);
        // Past the checks before the call: a folder locked too, which no
        // one may change (root included, as CI runs this), and an entry
        // that is not there.
        let shut = mount.join("shut");
        fs::create_dir(&shut).unwrap();
        fs::write(shut.join("a.bin"), [3u8; 100]).unwrap();
        chflags(&env, "uchg", &shut);
        let refused = failed(move_item(&shut.join("a.bin")));
        assert!(refused.contains("(NSCocoaErrorDomain 513)"), "{refused}");
        assert_eq!(fs::read(shut.join("a.bin")).unwrap(), [3u8; 100]);
        chflags(&env, "nouchg", &shut);
        let refused = failed(move_item(&mount.join("missing.bin")));
        assert!(refused.contains("(NSCocoaErrorDomain 4)"), "{refused}");
        fs::write(&kept, [4u8; 100]).unwrap();
        env.hdiutil(&[&"detach", &mount]);
    }
    // Read-only, the volume has no Trash: the one refusal that is
    // `Unavailable`. (`trash` itself refuses earlier, as the folder is not
    // writable; `NSFileManager` is asked here directly.)
    env.hdiutil(&[
        &"attach",
        &"-readonly",
        &"-nobrowse",
        &"-mountpoint",
        &mount,
        &image,
    ]);
    let detach = Detach(&env, mount.clone());
    assert_ne!(dev(&mount), dev(&work));
    match move_item(&kept) {
        Err(TrashError::Unavailable(message)) => {
            assert!(message.contains("(NSCocoaErrorDomain 3328)"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fs::read(&kept).unwrap(), [4u8; 100]);
    drop(detach);
}

/// The device `path` is on.
fn dev(path: &Path) -> u64 {
    fs::metadata(path).unwrap().dev()
}

/// The device and inode of `path` itself, as a plan records them.
fn ident(path: &Path) -> (u64, u64) {
    let meta = fs::symlink_metadata(path).unwrap();
    (meta.dev(), meta.ino())
}

/// The message of a [`TrashError::Failed`].
fn failed(result: Result<(), TrashError>) -> String {
    match result {
        Err(TrashError::Failed(message)) => message,
        other => panic!("{other:?}"),
    }
}

/// Sets or clears a file flag on `path` with `chflags(1)`.
fn chflags(env: &TestEnv, flag: &str, path: &Path) {
    let out = env.command("chflags").arg(flag).arg(path).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Detaches the disk image mounted at its path when dropped.
struct Detach<'a>(&'a TestEnv, PathBuf);

impl Drop for Detach<'_> {
    fn drop(&mut self) {
        let _ = self
            .0
            .command("hdiutil")
            .args(["detach", "-force"])
            .arg(&self.1)
            .output();
    }
}

/// A disk image of `format`, attached for one test and detached when dropped;
/// `None` where the platform tests are not asked for. While it is attached,
/// the user database records, for the account, a home of the test's own on
/// the startup volume, which holds a `.Trash` folder ([`at_home`]): duscope's
/// own code looks at no real home in a test.
struct Image<'a> {
    mount: PathBuf,
    /// The volume's Trash of the user running the test.
    trash: PathBuf,
    _detach: Detach<'a>,
    _home: Recorded,
}

impl<'a> Image<'a> {
    fn attach(env: &'a TestEnv, format: &str) -> Option<Image<'a>> {
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
            eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
            return None;
        }
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join(format);
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = work.join("image.dmg");
        // FAT32 needs the room.
        env.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &"64m",
            &"-fs",
            &format,
            &"-volname",
            &"DUSCOPE",
            &image,
        ]);
        // With owners, a second image can be mounted inside.
        env.hdiutil(&[
            &"attach",
            &"-nobrowse",
            &"-owners",
            &"on",
            &"-mountpoint",
            &mount,
            &image,
        ]);
        let detach = Detach(env, mount.clone());
        // Nothing is moved unless the image is mounted.
        assert_ne!(dev(&mount), dev(&work));
        let uid = fs::metadata(&work).unwrap().uid().to_string();
        let home = work.join("home");
        fs::create_dir_all(home.join(".Trash")).unwrap();
        Some(Image {
            trash: mount.join(".Trashes").join(uid),
            mount,
            _detach: detach,
            _home: at_home(Some(&home)),
        })
    }

    /// `name`, a new directory of the volume, holding `a.bin` of `bytes`.
    fn dir(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let dir = self.mount.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a.bin"), bytes).unwrap();
        dir
    }
}

/// Swaps the directory `dir` for a symbolic link to `to`, leaving it at
/// `dir.away`.
fn swap(dir: &Path, to: &Path) {
    fs::rename(dir, dir.with_extension("away")).unwrap();
    std::os::unix::fs::symlink(to, dir).unwrap();
}

/// Runs `race` once the move of `item` is past every check, just before
/// Foundation is called, until the returned guard drops.
fn on_move(item: &Path, race: impl Fn() + 'static) -> hook::Guard {
    let item = item.to_owned();
    hook::on_step(move |at| {
        if at == item {
            race();
        }
    })
}

/// Whether `result` is [`TrashError::Changed`].
fn changed(result: &Result<(), TrashError>) -> bool {
    matches!(result, Err(TrashError::Changed { .. }))
}

#[test]
fn p5_sec_10_a_directory_is_named_by_its_id_wherever_its_path_leads() {
    // Read only: nothing is handed to Foundation.
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let (dir, other) = (base.join("dir"), base.join("other"));
    for at in [&dir, &other] {
        fs::create_dir(at).unwrap();
        fs::write(at.join("a.bin"), b"a").unwrap();
    }
    let planned = ident(&dir.join("a.bin"));
    let held = CheckedDir::open(&dir).unwrap();
    swap(&dir, &other);
    let by_id = named(&held);
    assert_eq!(ident(&by_id.join("a.bin")), planned, "{}", by_id.display());
    assert_ne!(ident(&dir.join("a.bin")), planned);
}

/// The name [`dir_by_id`] gives `held`.
fn named(held: &CheckedDir) -> PathBuf {
    match dir_by_id(held) {
        Ok(Some(by_id)) => by_id,
        Ok(None) => panic!("no names by id"),
        Err(e) => panic!("{e:?}"),
    }
}

/// Sets where the system names a directory by its id, for this thread.
fn volfs_at(path: &Path) {
    VOLFS.set(Box::leak(
        path.to_str().unwrap().to_owned().into_boxed_str(),
    ));
}

#[test]
fn p5_sec_10_only_a_volume_without_ids_is_refused_as_one() {
    // Read only: nothing is handed to Foundation. Each lookup by id that
    // fails, as one that races a folder exchanged on the way fails, says
    // nothing of the volume but in one case: no such name, for a folder
    // still there.
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let dir = base.join("dir");
    fs::create_dir(&dir).unwrap();
    let held = CheckedDir::open(&dir).unwrap();
    named(&held);
    // A file met on the way.
    let file = base.join("file");
    fs::write(&file, b"").unwrap();
    volfs_at(&file);
    assert!(matches!(dir_by_id(&held), Err(Unnamed::Changed)));
    // A link met on the way, where the system follows none.
    let link = base.join("link");
    std::os::unix::fs::symlink("/.vol", &link).unwrap();
    volfs_at(&link);
    if super::nofollow::nofollow_prefix().is_empty() {
        eprintln!("this system follows a link in a lookup by id: not tried");
    } else {
        assert!(matches!(dir_by_id(&held), Err(Unnamed::Changed)));
    }
    // A folder that may not be searched: the system's error.
    let closed = base.join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    volfs_at(&closed);
    if fs::read_dir(&closed).is_ok() {
        eprintln!("this user may search any folder: not tried");
    } else {
        match dir_by_id(&held) {
            Err(Unnamed::Io(e)) => assert_eq!(e.raw_os_error(), Some(libc::EACCES)),
            other => panic!("{other:?}"),
        }
    }
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    // No such name, for a folder still there: no names by id.
    VOLFS.set("/.vol-gone");
    assert!(matches!(dir_by_id(&held), Ok(None)));
    // The system's names, and a folder removed while held: it has changed.
    VOLFS.set("/.vol");
    let gone = base.join("gone");
    fs::create_dir(&gone).unwrap();
    let gone = CheckedDir::open(&gone).unwrap();
    fs::remove_dir(base.join("gone")).unwrap();
    assert!(matches!(dir_by_id(&gone), Err(Unnamed::Changed)));
}

/// A volume that says it cannot find a folder by its id gives no name by
/// id, so an item of it is refused as `ByPathOnly` ([`move_held`]), which
/// clean reports as `trash_unavailable`: devfs (`/dev`), whose capabilities
/// leave `VOL_CAP_FMT_PATH_FROM_ID` out and mark it known, as FAT32, exFAT
/// and UDF do. Read only: nothing is handed to Foundation. Beside it, the
/// test's own volume can. A volume that does not say (the bit left out of
/// the known ones) has no stand-in here.
#[test]
fn p5_test_08a_a_volume_that_says_it_has_no_ids_gives_no_name_by_id() {
    let dev = CheckedDir::open(Path::new("/dev")).unwrap();
    assert!(!has_ids(&dev).unwrap());
    assert!(matches!(dir_by_id(&dev), Ok(None)));
    let env = TestEnv::new();
    let own = CheckedDir::open(&fs::canonicalize(env.tmp_dir()).unwrap()).unwrap();
    assert!(has_ids(&own).unwrap());
    named(&own);
}

#[test]
fn p5_sec_10_a_folder_is_named_by_its_id_through_a_lookup_that_follows_no_link() {
    // A link met while the system looks up the name by id is refused there
    // only through the prefix (macOS 15.2): no test can put one on the way
    // inside that one system call, so the prefix itself is checked, and
    // what it does on this system.
    let knows = |path: &str| {
        fs::symlink_metadata(path)
            .map(|meta| (meta.dev(), meta.ino()))
            .ok()
    };
    if knows("/.nofollow/").is_none() || knows("/.nofollow/") != knows("/") {
        eprintln!("skipped: this system has no /.nofollow (before macOS 15.2)");
        return;
    }
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let dir = base.join("dir");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a.bin"), b"a").unwrap();
    let link = base.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let through = link.join("a.bin");
    assert!(fs::symlink_metadata(&through).is_ok());
    let refused =
        fs::symlink_metadata(Path::new("/.nofollow").join(through.strip_prefix("/").unwrap()));
    assert_eq!(refused.unwrap_err().raw_os_error(), Some(libc::ELOOP));
    let by_id = named(&CheckedDir::open(&dir).unwrap());
    assert!(by_id.starts_with("/.nofollow/.vol"), "{}", by_id.display());
}

#[test]
fn p5_sec_10_one_place_is_known_by_either_path() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.tmp_dir()).unwrap().join("home");
    let (trash, other) = (home.join("trash"), home.join("other"));
    fs::create_dir_all(&trash).unwrap();
    fs::create_dir_all(&other).unwrap();
    let link = home.with_extension("link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    // Nothing is at any of the names: only their directories are read.
    let at = trash.join("item");
    assert!(same_place(&at, &at));
    assert!(same_place(&at, &link.join("trash/item")));
    assert!(!same_place(&at, &link.join("trash/item 2")));
    assert!(!same_place(&at, &link.join("other/item")));
    assert!(!same_place(&at, &link.join("gone/item")));
    assert!(!same_place(
        &home.join("gone/item"),
        &link.join("gone/item")
    ));
}

#[test]
fn p5_sec_10_no_message_names_a_directory_by_its_id() {
    let item = Path::new("/Users/u/logs/old.log");
    let url = Path::new("/.nofollow/.vol/16777234/1234/old.log");
    for (said, shown) in [
        (
            "\u{201c}old.log\u{201d} couldn\u{2019}t be moved.",
            "\u{201c}old.log\u{201d} couldn\u{2019}t be moved",
        ),
        (
            "No access to /.nofollow/.vol/16777234/1234/old.log.",
            "No access to /Users/u/logs/old.log",
        ),
        (
            "No access to the folder /.vol/16777234/1234",
            "No access to the folder /Users/u/logs",
        ),
    ] {
        assert_eq!(worded(said, url, item), shown);
    }
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_the_trash_moves_nothing_through_a_parent_swapped_for_a_symlink() {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let dir = image.dir("dir", b"planned");
    let item = dir.join("a.bin");
    let expect = ident(&item);
    // Where the link leads, another hard link of the planned file at the same
    // name: by path the planned identity.
    let other = image.mount.join("other");
    fs::create_dir(&other).unwrap();
    fs::hard_link(&item, other.join("a.bin")).unwrap();
    swap(&dir, &other);
    assert_eq!(ident(&item), expect);
    let moved = trash(&item, expect, true);
    assert!(changed(&moved), "{moved:?}");
    assert!(other.join("a.bin").exists());
    assert!(dir.with_extension("away").join("a.bin").exists());
    assert!(!image.trash.join("a.bin").exists());
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_parent_swapped_during_the_move_leads_it_nowhere() {
    let env = TestEnv::new();
    for format in ["APFS", "HFS+"] {
        let Some(image) = Image::attach(&env, format) else {
            return;
        };
        let dir = image.dir("dir", b"planned");
        let other = image.dir("other", b"another's");
        let item = dir.join("a.bin");
        let expect = ident(&item);
        let (from, to) = (dir.clone(), other.clone());
        let _race = on_move(&item, move || swap(&from, &to));
        trash(&item, expect, true).unwrap();
        assert_eq!(
            fs::read(other.join("a.bin")).unwrap(),
            b"another's",
            "{format}"
        );
        assert!(
            !dir.with_extension("away").join("a.bin").exists(),
            "{format}"
        );
        assert_eq!(
            fs::read(image.trash.join("a.bin")).unwrap(),
            b"planned",
            "{format}"
        );
    }
}

/// The answer when what was moved could not be shown to be the item at
/// `item`: it names the item and the Trash, and no path in the Trash.
fn not_shown(item: &Path) -> String {
    format!(
        "what was moved to the Trash from {} could not be shown to be the item the plan saw: \
         another item may have taken its name just before the move, so look in the Trash, where \
         that item would be",
        item.display()
    )
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_an_entry_that_took_the_name_stays_in_the_trash() {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let dir = image.dir("dir", b"planned");
    let item = dir.join("a.bin");
    let expect = ident(&item);
    // Another entry at the name before the move: nothing is moved.
    {
        let _none = on_move(&item, || {
            panic!("another entry than the planned one is moved")
        });
        let moved = trash(&item, ident(&dir), true);
        assert!(changed(&moved), "{moved:?}");
    }
    // In the directory itself, which is held: the name is taken by another
    // entry just before the move, the planned one moved aside. The other
    // entry goes to the Trash and stays there, and the answer says to look
    // there.
    let at = item.clone();
    let _race = on_move(&item, move || {
        fs::rename(&at, at.with_extension("kept")).unwrap();
        fs::write(&at, b"another's").unwrap();
    });
    let message = failed(trash(&item, expect, true));
    assert_eq!(message, not_shown(&item));
    assert!(fs::symlink_metadata(&item).is_err());
    assert_eq!(fs::read(image.trash.join("a.bin")).unwrap(), b"another's");
    assert_eq!(fs::read(item.with_extension("kept")).unwrap(), b"planned");
}

/// Runs `act` just before the comparison `check`, on this thread, until the
/// guard is dropped.
fn before(check: Check, act: impl FnMut() + 'static) -> impl Drop {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            BEFORE.with(|hook| hook.borrow_mut().take());
        }
    }
    let mut act = act;
    BEFORE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |now| {
            if now == check {
                act();
            }
        }));
    });
    Clear
}

/// Has another entry take `item`'s name, the planned one set aside at
/// `.kept`.
fn take_the_name(item: &Path) -> impl FnMut() + 'static {
    let at = item.to_owned();
    move || {
        fs::rename(&at, at.with_extension("kept")).unwrap();
        fs::write(&at, b"another's").unwrap();
    }
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_the_check_after_the_move_looks_for_the_planned_entry() {
    // Another entry takes the name after the name by id is compared, as the
    // entry's id is read, and stays: it is never moved and answered as the
    // item, which the check would find where Foundation put it, by its own
    // id.
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let item = image.dir("dir", b"planned").join("a.bin");
    let expect = ident(&item);
    let moved = {
        let _taken = before(Check::Id, take_the_name(&item));
        trash(&item, expect, true)
    };
    assert!(changed(&moved), "{moved:?}");
    assert_eq!(fs::read(&item).unwrap(), b"another's");
    assert_eq!(fs::read(item.with_extension("kept")).unwrap(), b"planned");
    assert!(!image.trash.join("a.bin").exists());
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_the_name_by_id_is_compared_where_it_leads() {
    // The system finds a folder by its id by writing its path out and
    // walking it again, inside one system call: a folder exchanged in that
    // instant has the name by id lead to another. No test can put one there
    // inside the call, so a folder of the test's stands in for the system's
    // names, at the path the name by id gives, and is exchanged just before
    // the comparison: the entry the name leads to is not the planned one,
    // and nothing is moved.
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let made = image.dir("made", b"planned");
    let (dev, ino) = ident(&made);
    let names = image.mount.join("names");
    let dir = names.join(dev.to_string()).join(ino.to_string());
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    fs::rename(&made, &dir).unwrap();
    volfs_at(&names);
    let item = dir.join("a.bin");
    let expect = ident(&item);
    let away = image.mount.join("away");
    let (at, to) = (dir.clone(), away.clone());
    let moved = {
        let _exchanged = before(Check::Name, move || {
            fs::rename(&at, &to).unwrap();
            fs::create_dir(&at).unwrap();
            fs::write(at.join("a.bin"), b"another's").unwrap();
        });
        trash(&item, expect, true)
    };
    VOLFS.set("/.vol");
    assert!(changed(&moved), "{moved:?}");
    assert_eq!(fs::read(&item).unwrap(), b"another's");
    assert_eq!(fs::read(away.join("a.bin")).unwrap(), b"planned");
    assert!(!image.trash.join("a.bin").exists());
}

/// Sets `.Trashes` at the volume's root `root` aside at `.Trashes.away`, and
/// puts a folder of its own in its place, whose entry for this user `make`
/// makes: what whoever may write the volume's root can do.
fn replace_trashes(root: &Path, uid: &OsStr, make: &dyn Fn(&Path)) {
    fs::rename(root.join(".Trashes"), root.join(".Trashes.away")).unwrap();
    fs::create_dir(root.join(".Trashes")).unwrap();
    make(&root.join(".Trashes").join(uid));
}

#[test]
#[ignore = "attaches disk images; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_trash_replaced_after_the_move_takes_nothing_back() {
    // `.Trashes` exchanged by whoever may write the volume's root, after the
    // move and before its check: for a folder whose entry for this user is
    // a link to a private folder, and for a real folder holding an entry of
    // its own. Nothing leaves either, the item's name stays free, and the
    // answer is a failure.
    let env = TestEnv::new();
    for format in ["APFS", "HFS+"] {
        let Some(image) = Image::attach(&env, format) else {
            return;
        };
        let root = image.mount.clone();
        let uid = image.trash.file_name().unwrap().to_owned();
        let private = root.join("private");
        fs::create_dir(&private).unwrap();
        fs::write(private.join("a.bin"), b"private, never planned").unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        let to = private.clone();
        let link: Box<dyn Fn(&Path)> = Box::new(move |at| {
            std::os::unix::fs::symlink(&to, at).unwrap();
        });
        let planted: Box<dyn Fn(&Path)> = Box::new(|at| {
            fs::create_dir(at).unwrap();
            fs::write(at.join("a.bin"), b"planted").unwrap();
            fs::set_permissions(at, fs::Permissions::from_mode(0o777)).unwrap();
        });
        for (n, make) in [link, planted].into_iter().enumerate() {
            // A first move makes the volume's Trash.
            let first = image.mount.join(format!("first{n}.bin"));
            fs::write(&first, b"first").unwrap();
            trash(&first, ident(&first), true).unwrap();
            let item = image.dir(&format!("shared{n}"), b"planned").join("a.bin");
            let (at, mine) = (root.clone(), uid.clone());
            let _moved = hook::on_moved(move || replace_trashes(&at, &mine, &*make));
            let message = failed(trash(&item, ident(&item), true));
            assert_eq!(message, not_shown(&item), "{format} {n}");
            assert!(fs::symlink_metadata(&item).is_err(), "{format} {n}");
            assert_eq!(
                fs::read(private.join("a.bin")).unwrap(),
                b"private, never planned",
                "{format} {n}"
            );
            let away = root.join(".Trashes.away").join(&uid);
            assert_eq!(
                fs::read(away.join("a.bin")).unwrap(),
                b"planned",
                "{format} {n}"
            );
            if n == 1 {
                let fake = root.join(".Trashes").join(&uid).join("a.bin");
                assert_eq!(fs::read(fake).unwrap(), b"planted", "{format}");
            }
            // The Trash put back, the replacement set aside.
            fs::rename(root.join(".Trashes"), root.join(format!(".Trashes.{n}"))).unwrap();
            fs::rename(root.join(".Trashes.away"), root.join(".Trashes")).unwrap();
        }
    }
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_move_that_cannot_be_checked_is_no_success() {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    // Gone from the Trash before it is checked: what moved is not known.
    let item = image.dir("dir", b"planned").join("a.bin");
    let gone = image.trash.join("a.bin");
    let in_trash = gone.clone();
    {
        let _moved = hook::on_moved(move || fs::remove_file(&in_trash).unwrap());
        let message = failed(trash(&item, ident(&item), true));
        assert_eq!(message, not_shown(&item));
    }
    // Renamed out of its folder before Foundation is called, which answers
    // that the file does not exist: where it went is not said, as it may lie
    // outside an MCP client's roots.
    let outside = image.mount.join("outside");
    fs::create_dir(&outside).unwrap();
    let away = outside.join("secret name.bin");
    let item = image.dir("named", b"planned").join("a.bin");
    let (at, to) = (item.clone(), away.clone());
    let _race = on_move(&item, move || fs::rename(&at, &to).unwrap());
    let message = failed(trash(&item, ident(&item), true));
    assert!(message.contains("(NSCocoaErrorDomain 4)"), "{message}");
    assert!(
        message.starts_with(&format!("cannot move {}: ", item.display())),
        "{message}"
    );
    for named in ["outside", "secret name"] {
        assert!(!message.contains(named), "{message}");
    }
    assert_eq!(fs::read(away).unwrap(), b"planned");
    // Deleted there instead: it has gone.
    let item = image.dir("deleted", b"planned").join("a.bin");
    let at = item.clone();
    let _race = on_move(&item, move || fs::remove_file(&at).unwrap());
    let moved = trash(&item, ident(&item), true);
    assert!(changed(&moved), "{moved:?}");
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_either_half_of_the_check_after_the_move_shows_the_item() {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let dir = image.dir("dir", b"planned");
    // The read of what is in the Trash refused, as the privacy protections
    // can (root reads it all the same): the item's id finds it there.
    let item = dir.join("a.bin");
    let mut refuse = env.command("/bin/chmod");
    refuse
        .args(["+a", "everyone deny readattr"])
        .arg(image.trash.join("a.bin"));
    {
        let _moved = hook::on_moved(move || assert!(refuse.status().unwrap().success()));
        trash(&item, ident(&item), true).unwrap();
    }
    // One of several hard links, made anew in the Trash: the id of the link
    // that moved is gone, and the read finds the same file there.
    let item = dir.join("b.bin");
    fs::write(&item, b"linked").unwrap();
    fs::hard_link(&item, dir.join("other.bin")).unwrap();
    let expect = ident(&item);
    let (at, other) = (image.trash.join("b.bin"), dir.join("other.bin"));
    let _moved = hook::on_moved(move || {
        fs::remove_file(&at).unwrap();
        fs::hard_link(&other, &at).unwrap();
    });
    trash(&item, expect, true).unwrap();
}

#[test]
#[ignore = "attaches disk images; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_volume_without_ids_keeps_its_items() {
    let env = TestEnv::new();
    for format in ["MS-DOS FAT32", "ExFAT", "UDF"] {
        let Some(image) = Image::attach(&env, format) else {
            return;
        };
        let item = image.dir("dir", b"planned").join("a.bin");
        match trash(&item, ident(&item), true) {
            Err(TrashError::ByPathOnly(message)) => assert_eq!(
                message,
                format!(
                    "{} was not moved to the Trash: its volume cannot name a folder by its id, \
                     and by its path another item could be moved in its place",
                    item.display()
                )
            ),
            other => panic!("{format}: {other:?}"),
        }
        assert_eq!(fs::read(&item).unwrap(), b"planned", "{format}");
    }
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_name_by_id_that_leads_nowhere_is_never_replaced_by_the_path() {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let item = image.dir("dir", b"planned").join("a.bin");
    // The volume says it can name a directory by its id, and the system's
    // names lead nowhere: no names by id.
    VOLFS.set("/.vol-gone");
    let moved = trash(&item, ident(&item), true);
    assert!(matches!(moved, Err(TrashError::ByPathOnly(_))), "{moved:?}");
    // A file met on the way to them, as a folder exchanged there would be:
    // changed, never a volume without names by id.
    let file = image.mount.join("file");
    fs::write(&file, b"").unwrap();
    volfs_at(&file);
    let moved = trash(&item, ident(&item), true);
    assert!(changed(&moved), "{moved:?}");
    // A folder on the way to them that may not be searched: the error.
    let closed = image.mount.join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    volfs_at(&closed);
    if fs::read_dir(&closed).is_ok() {
        eprintln!("this user may search any folder: not tried");
    } else {
        assert_eq!(
            failed(trash(&item, ident(&item), true)),
            format!(
                "cannot move {}: its folder cannot be named by its id: Permission denied (os \
                 error 13)",
                item.display()
            )
        );
    }
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
    VOLFS.set("/.vol");
    assert_eq!(fs::read(&item).unwrap(), b"planned");
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_path_too_long_for_the_trash_is_said_so() {
    // The system can find an item by its folder's id only where its path is
    // short enough: an item whose path is longer stays, and the answer says
    // why, and not how long that path is, which may lie outside an MCP
    // client's roots by now.
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let longest = longest();
    let mut dir = image.mount.join("deep");
    fs::create_dir(&dir).unwrap();
    // Names of at most 250 bytes for the items, a few past the longest.
    while longest + 60 > dir.as_os_str().len() + 1 + 250 {
        let room = longest - 100 - dir.as_os_str().len() - 1;
        dir.push("d".repeat(room.min(200)));
        fs::create_dir(&dir).unwrap();
    }
    // The folder's path as the system names it.
    let held = CheckedDir::open(&dir).unwrap();
    let fsid = ffi::fstatfs(held.fd()).unwrap().f_fsid;
    let named = ffi::path_by_id(fsid, ident(&dir).1).unwrap();
    assert_eq!(named, dir.as_os_str().as_bytes());
    // Past 1,023 bytes no path leads to the item: it is made, and read,
    // through its folder.
    for (n, length) in [longest + 1, longest + 60, longest].into_iter().enumerate() {
        let name = format!("{n}{}", "f".repeat(length - dir.as_os_str().len() - 2));
        let item = dir.join(&name);
        assert_eq!(item.as_os_str().len(), length);
        let name = OsStr::new(&name);
        std::io::Write::write_all(&mut crate::create_checked(&held, name).unwrap(), b"planned")
            .unwrap();
        let expect = held.stat(name).unwrap().ident();
        let moved = trash(&item, expect, true);
        if length == longest {
            moved.unwrap();
            assert!(held.stat(name).is_err());
        } else {
            assert_eq!(
                failed(moved),
                format!(
                    "{} was not moved to the Trash: its path is longer than the {longest} bytes \
                     the Trash can take",
                    item.display()
                )
            );
            assert_eq!(held.stat(name).unwrap().ident(), expect);
        }
    }
}

#[test]
#[ignore = "attaches disk images; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_each_kind_of_entry_moves_as_itself() {
    let env = TestEnv::new();
    for format in ["APFS", "HFS+"] {
        let Some(image) = Image::attach(&env, format) else {
            return;
        };
        let dir = image.dir("dir", b"shared");
        // A symbolic link: itself, and what it leads to stays.
        let link = dir.join("link");
        std::os::unix::fs::symlink(dir.join("a.bin"), &link).unwrap();
        // One of several hard links, another looked up before the check: the
        // system then finds the file by that one, and the link by its own id.
        let hard = dir.join("hard.bin");
        fs::hard_link(dir.join("a.bin"), &hard).unwrap();
        // The link's own id finds that link, the other one looked up last.
        let held = CheckedDir::open(&dir).unwrap();
        let fsid = ffi::fstatfs(held.fd()).unwrap().f_fsid;
        let id = entry_id(&held, OsStr::new("hard.bin"), ident(&hard).1).unwrap();
        fs::File::open(dir.join("a.bin")).unwrap();
        assert_eq!(
            ffi::path_by_id(fsid, id).unwrap(),
            hard.as_os_str().as_bytes(),
            "{format}"
        );
        let other = dir.join("a.bin");
        let _looked_up = hook::on_moved(move || {
            fs::File::open(&other).unwrap();
        });
        // A file no one may read, a FIFO, a folder, and a name that is not
        // ASCII, composed and decomposed.
        let shut = dir.join("shut.bin");
        fs::write(&shut, b"shut").unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        let fifo = dir.join("fifo");
        assert!(env.command("mkfifo").arg(&fifo).status().unwrap().success());
        let folder = image.dir("dir/folder", b"inside");
        let (composed, decomposed) = (dir.join("caf\u{e9}.bin"), dir.join("cafe\u{301}e.bin"));
        fs::write(&composed, b"composed").unwrap();
        fs::write(&decomposed, b"decomposed").unwrap();
        for item in [&link, &hard, &shut, &fifo, &folder, &composed, &decomposed] {
            let expect = ident(item);
            trash(item, expect, true)
                .unwrap_or_else(|e| panic!("{format} {}: {e}", item.display()));
            assert!(
                fs::symlink_metadata(item).is_err(),
                "{format} {}",
                item.display()
            );
            let moved = image.trash.join(item.file_name().unwrap());
            assert_eq!(ident(&moved), expect, "{format} {}", item.display());
        }
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"shared", "{format}");
        // A second item of a name already in the Trash, under Foundation's
        // name for it.
        fs::write(&shut, b"again").unwrap();
        trash(&shut, ident(&shut), true).unwrap();
        assert!(!shut.exists(), "{format}");
    }
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_volume_mounted_in_the_item_is_found_wherever_its_path_leads() {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let dir = image.dir("dir", b"a");
    let inner = dir.join("item/inner");
    fs::create_dir_all(&inner).unwrap();
    let other = image.mount.join("other");
    fs::create_dir_all(other.join("item")).unwrap();
    let second = fs::canonicalize(env.tmp_dir()).unwrap().join("second.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"16m",
        &"-fs",
        &"APFS",
        &"-volname",
        &"SECOND",
        &second,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &inner, &second]);
    let _inner = Detach(&env, inner.clone());
    let held = CheckedDir::open(&dir).unwrap();
    let item = OsStr::new("item");
    assert_eq!(held.mount_point_under(item).unwrap(), Some(inner));
    swap(&dir, &other);
    let found = held.mount_point_under(item).unwrap();
    let none = held.mount_point_under(OsStr::new("a.bin")).unwrap();
    // A volume whose mount point moved is busy until it is put back.
    fs::remove_file(&dir).unwrap();
    fs::rename(dir.with_extension("away"), &dir).unwrap();
    let away = dir.with_extension("away").join("item/inner");
    assert_eq!((found, none), (Some(away), None));
}

/// Exchanges the entries at its first two arguments, in one system call each
/// time, until a file at its third exists; then leaves them as they began.
const EXCHANGER: &str = r#"
import ctypes, os, sys
a, b, stop = (p.encode() for p in sys.argv[1:4])
libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
n = 0
while n % 2 or not os.path.exists(stop):
    if libc.renamex_np(a, b, 0x2) != 0:
        sys.exit(os.strerror(ctypes.get_errno()))
    n += 1
print(n)
"#;

#[test]
#[ignore = "a race loop, run by hand; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_stress_no_move_is_led_elsewhere() {
    // `dir` and a link to `other` exchanged in one system call, as fast as
    // the system does it, while items of `dir` are moved to the Trash. Run
    // with
    //
    //   DUSCOPE_TEST_PLATFORM=1 cargo test --release -p duscope-walk --lib \
    //     p5_sec_10_stress -- --ignored --nocapture
    exchanged_while_moving(false, 400);
}

#[test]
#[ignore = "a race loop, run by hand; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_stress_a_folder_above_exchanged_is_no_volume_without_ids() {
    // The same, with the folder above `dir` exchanged: the lookup by id then
    // meets a link at times, which is a change, never a volume without
    // names by id.
    exchanged_while_moving(true, 1000);
}

/// Moves `rounds` items of `above/dir` to the Trash on an image while
/// `above/dir` (or `above` itself, when `above_too`) is exchanged with a
/// link to its namesake under `other`, and fails on any move led there, or
/// any answer but a move, `path_changed`, and a failure that leaves the item
/// in its place, as Foundation's own while a folder above is exchanged.
fn exchanged_while_moving(above_too: bool, rounds: usize) {
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let (above, other) = (image.mount.join("above"), image.mount.join("other"));
    let (dir, elsewhere) = (above.join("dir"), other.join("dir"));
    for at in [&dir, &elsewhere] {
        fs::create_dir_all(at).unwrap();
        for n in 0..rounds {
            fs::write(at.join(format!("{n}.bin")), at.as_os_str().as_bytes()).unwrap();
        }
    }
    // `dir` itself, wherever an exchange puts it.
    let held = CheckedDir::open(&dir).unwrap();
    let idents: Vec<_> = (0..rounds)
        .map(|n| ident(&dir.join(format!("{n}.bin"))))
        .collect();
    let (swapped, to) = if above_too {
        (&above, &other)
    } else {
        (&dir, &elsewhere)
    };
    let link = image.mount.join("link");
    std::os::unix::fs::symlink(to, &link).unwrap();
    let stop = image.mount.join("stop");
    let exchanger = env
        .command("/usr/bin/python3")
        .args(["-I", "-c", EXCHANGER])
        .args([swapped, &link, &stop])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    while !fs::symlink_metadata(swapped).unwrap().is_symlink() {
        std::thread::yield_now();
    }
    let (mut moved, mut refused, mut failed) = (0, 0, 0);
    for (n, &expect) in idents.iter().enumerate() {
        let name = format!("{n}.bin");
        match trash(&dir.join(&name), expect, true) {
            Ok(()) => moved += 1,
            Err(TrashError::Changed { .. }) => refused += 1,
            Err(TrashError::Failed(_))
                if held.stat(OsStr::new(&name)).unwrap().ident() == expect =>
            {
                failed += 1;
            }
            other => panic!("{n}: {other:?}"),
        }
    }
    fs::write(&stop, b"").unwrap();
    let out = exchanger.wait_with_output().unwrap();
    assert!(out.status.success(), "the exchanger failed");
    let left = fs::read_dir(&elsewhere).unwrap().count();
    eprintln!(
        "{rounds} moves: {moved} moved, {refused} path_changed, {failed} failed in place, {} \
         redirected; {} exchanges",
        rounds - left,
        String::from_utf8_lossy(&out.stdout).trim()
    );
    assert_eq!(left, rounds);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), rounds - moved);
    assert!(moved > 0, "no move met a directory");
}

/// Has Foundation answer `answer` for the Trash of the item it is asked
/// about, on this thread, until the guard drops.
fn answering(answer: impl Fn(&Path) -> Answer + 'static) -> impl Drop {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            TRASH_FOR.with(|answer| answer.borrow_mut().take());
        }
    }
    TRASH_FOR.with(|slot| *slot.borrow_mut() = Some(Box::new(answer)));
    Clear
}

/// Has the user database answer as `record` does when asked for a user's
/// home, on this thread, until the guard drops.
fn recording(record: impl Fn(u32) -> Option<Vec<u8>> + 'static) -> Recorded {
    Recorded(RECORD_FOR.with(|slot| slot.borrow_mut().replace(Box::new(record))))
}

/// What [`recording`] replaced, put back when dropped.
struct Recorded(RecordFor);

impl Drop for Recorded {
    fn drop(&mut self) {
        let before = self.0.take();
        RECORD_FOR.with(|slot| *slot.borrow_mut() = before);
    }
}

/// Has the user database record `home` for the account, the effective user
/// (`None`: none, as where it cannot be reached), and no home for any other
/// user, on this thread, until the guard drops.
fn at_home(home: Option<&Path>) -> Recorded {
    let home = home.map(|home| home.as_os_str().as_bytes().to_vec());
    let account = effective_uid();
    recording(move |uid| if uid == account { home.clone() } else { None })
}

/// What [`provider_keeps`] says of `url`, an item on `dev`, when Foundation
/// names `item` for its Trash and the user database records `home`.
fn keeps(url: &Path, dev: u64, item: Answer, home: Option<&Path>) -> Option<Kept> {
    let _answer = answering(move |_| item.clone());
    let _home = at_home(home);
    provider_keeps(url, dev)
}

/// Keeps the names Foundation's move is given, in its place, on this
/// thread, until dropped: nothing is moved, and each move fails.
struct Moves;

impl Moves {
    fn keep() -> Moves {
        MOVES.with(|moves| *moves.borrow_mut() = Some(Vec::new()));
        Moves
    }
}

/// The names Foundation's move was given since [`Moves::keep`].
fn moves_given() -> Vec<PathBuf> {
    MOVES.with(|moves| moves.borrow().clone().unwrap_or_default())
}

impl Drop for Moves {
    fn drop(&mut self) {
        MOVES.with(|moves| moves.borrow_mut().take());
    }
}

/// An item `a.bin` in a folder of the test environment, on the startup
/// volume, that folder held open as a move holds it.
struct Held {
    base: PathBuf,
    item: PathBuf,
    expect: (u64, u64),
    dir: CheckedDir,
}

impl Held {
    fn new(env: &TestEnv) -> Held {
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        let dir = base.join("dir");
        fs::create_dir(&dir).unwrap();
        let item = dir.join("a.bin");
        fs::write(&item, b"planned").unwrap();
        Held {
            expect: ident(&item),
            dir: CheckedDir::open(&dir).unwrap(),
            item,
            base,
        }
    }

    /// [`move_held`] of the item, which fails the test if it reaches
    /// Foundation's move: nothing on the startup volume is handed to it.
    fn move_held(&self) -> Result<(), TrashError> {
        let _no_move =
            hook::on_step(|at| panic!("the move of {} was handed to Foundation", at.display()));
        move_held(&self.item, &self.dir, OsStr::new("a.bin"), self.expect)
    }

    /// `home`, a folder beside the item's for the account's home, which
    /// holds a `.Trash` folder, as an account's does.
    fn home(&self) -> PathBuf {
        let home = self.base.join("home");
        fs::create_dir_all(home.join(".Trash")).unwrap();
        home
    }

    /// `.Trash` in a new folder `name` beside the item's.
    fn trash_in(&self, name: &str) -> PathBuf {
        let at = self.base.join(name);
        fs::create_dir_all(&at).unwrap();
        at.join(".Trash")
    }

    /// The name by its folder's id that Foundation is asked about the item
    /// by.
    fn by_id(&self) -> PathBuf {
        let (dev, ino) = ident(self.item.parent().unwrap());
        PathBuf::from(format!("/.vol/{dev}/{ino}/a.bin"))
    }

    /// That the item was left in place, for a provider.
    fn left_for_a_provider(&self, result: Result<(), TrashError>) {
        self.left(result, FOR_A_PROVIDER);
    }

    /// That the item was left in place, the account's home not found.
    fn left_without_a_home(&self, result: Result<(), TrashError>) {
        self.left(
            result,
            "the account's home folder cannot be found, so whether iCloud or another provider \
             keeps it in sync cannot be told",
        );
    }

    /// That the item was left in place, the account's home a link.
    fn left_with_a_linked_home(&self, result: Result<(), TrashError>) {
        self.left(result, WITH_A_LINKED_HOME);
    }

    /// That the item was left in place, the account's home holding no
    /// `.Trash`.
    fn left_without_a_trash(&self, result: Result<(), TrashError>) {
        self.left(result, WITHOUT_A_TRASH);
    }

    /// That the item was left in place, `why`.
    fn left(&self, result: Result<(), TrashError>, why: &str) {
        assert_eq!(
            by_path_only(result),
            format!("{} was not moved to the Trash: {why}", self.item.display())
        );
        assert_eq!(fs::read(&self.item).unwrap(), b"planned");
    }
}

/// Why an item a provider keeps is left in place.
const FOR_A_PROVIDER: &str = "iCloud or another provider keeps it in sync, and this move would \
                              take it out of the provider's folder, downloading what is kept \
                              online only";

/// Why an item is left in place where the account's home is a link.
const WITH_A_LINKED_HOME: &str = "the account's home folder is a symbolic link, so whether iCloud \
                                  or another provider keeps it in sync cannot be told";

/// Why an item is left in place where the account's home holds no
/// `.Trash`.
const WITHOUT_A_TRASH: &str = "the account's home folder holds no Trash folder (.Trash), so \
                               whether iCloud or another provider keeps it in sync cannot be \
                               told";

/// The message of a [`TrashError::ByPathOnly`].
fn by_path_only(result: Result<(), TrashError>) -> String {
    match result {
        Err(TrashError::ByPathOnly(message)) => message,
        other => panic!("{other:?}"),
    }
}

/// That the item stays for a provider when Foundation answers `answer` for
/// it and the user database records a home with a `.Trash` on its volume,
/// and that Foundation is asked about the item alone, by its folder's id:
/// never about the account's own Trash.
fn left_for_a_provider_asked_alone(held: &Held, answer: Answer) {
    let asked = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&asked);
    let _answer = answering(move |url| {
        seen.borrow_mut().push(url.to_owned());
        answer.clone()
    });
    let _home = at_home(Some(&held.home()));
    held.left_for_a_provider(held.move_held());
    assert_eq!(*asked.borrow(), [held.by_id()]);
}

#[test]
fn p5_sec_10_an_item_a_provider_keeps_is_left_in_place() {
    // Foundation names a Trash for the item that is neither the account's
    // nor a volume's, as `~/Desktop/.Trash` for an item in Desktop in
    // iCloud: the item stays, and nothing is handed to Foundation's move.
    let env = TestEnv::new();
    let held = Held::new(&env);
    left_for_a_provider_asked_alone(&held, Answer::Trash(held.trash_in("provider")));
}

#[test]
fn p5_sec_10_a_providers_root_on_the_homes_volume_is_left_in_place() {
    // No Trash for the item, on the volume of the account's home, as
    // Foundation answers for `~/Desktop` itself when Desktop is in iCloud:
    // the item stays.
    let env = TestEnv::new();
    let held = Held::new(&env);
    assert_eq!(dev(&held.home()), held.expect.0);
    left_for_a_provider_asked_alone(&held, Answer::Unsupported);
}

#[test]
fn p5_sec_10_no_trash_off_the_homes_volume_is_no_providers() {
    // No Trash for the item, off the volume of the account's home, as
    // Foundation answers for an item on a disk image before the image has a
    // `.Trashes`: the item is moved as any other. `/dev` is a device of its
    // own.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, dev) = (held.item.as_path(), held.expect.0);
    let elsewhere = Path::new("/dev");
    assert_ne!(fs::metadata(elsewhere).unwrap().dev(), dev);
    assert_eq!(keeps(item, dev, Answer::Unsupported, Some(elsewhere)), None);
    // The same answer on the home's volume leaves it.
    let home = held.home();
    let kept = keeps(item, dev, Answer::Unsupported, Some(&home));
    assert_eq!(kept, Some(Kept::Provider));
}

#[test]
fn p5_sec_10_the_accounts_trash_is_no_providers() {
    // Foundation names the account's own Trash for the item, `.Trash` in its
    // home, as for any item in the home outside a provider's folders: it is
    // moved as any other, however the path to that Trash is spelled.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, dev) = (held.item.as_path(), held.expect.0);
    let home = held.home();
    let named = |at: PathBuf| keeps(item, dev, Answer::Trash(at), Some(&home));
    assert_eq!(named(home.join(".Trash")), None);
    let via = held.base.join("via");
    std::os::unix::fs::symlink(&held.base, &via).unwrap();
    assert_eq!(named(via.join("home").join(".Trash")), None);
    // Another folder's `.Trash` is a provider's, and so is another name in
    // the home.
    assert_eq!(named(held.trash_in("provider")), Some(Kept::Provider));
    assert_eq!(named(home.join(".Trash 2")), Some(Kept::Provider));
}

#[test]
fn p5_sec_10_a_volumes_trashes_is_no_providers() {
    // Foundation names a volume's `.Trashes`, as on a disk image that has
    // one: the item is moved as any other, whether that folder is there yet
    // or not, and whether the account's home can be found or not.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, dev) = (held.item.as_path(), held.expect.0);
    let home = held.home();
    let volume = held.base.join("volume");
    fs::create_dir_all(volume.join(".Trashes").join("501")).unwrap();
    for uid in ["501", "0"] {
        for home in [Some(home.as_path()), None] {
            let trashes = Answer::Trash(volume.join(".Trashes").join(uid));
            assert_eq!(keeps(item, dev, trashes, home), None, "{uid} {home:?}");
        }
    }
}

#[test]
fn p5_sec_10_an_answer_foundation_cannot_give_is_no_providers() {
    // Any other error, or no path, for the item: it is moved as any other,
    // whether the account's home can be found or not, is a link, or holds no
    // `.Trash`.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, dev) = (held.item.as_path(), held.expect.0);
    let home = held.home();
    let linked = held.base.join("linked");
    std::os::unix::fs::symlink(&home, &linked).unwrap();
    let bare = held.base.join("bare");
    fs::create_dir(&bare).unwrap();
    for home in [
        Some(home.as_path()),
        None,
        Some(linked.as_path()),
        Some(bare.as_path()),
    ] {
        assert_eq!(keeps(item, dev, Answer::Unknown, home), None, "{home:?}");
    }
    // A path Foundation is never given: it cannot hold text that is not UTF-8.
    let not_utf8 = Path::new(OsStr::from_bytes(b"/.vol/1/2/\xff.bin"));
    assert_eq!(foundation_trash_for(not_utf8), Answer::Unknown);
}

#[test]
fn p5_sec_10_an_item_stays_where_the_user_database_cannot_be_reached() {
    // A process that cannot reach the user database (opendirectoryd) finds
    // no home for the account, and Foundation then names the account's
    // Trash for every item, a provider's too (measured): no answer the home
    // would tell apart from a provider's moves the item, and the message
    // says why. A volume's `.Trashes`, and an answer Foundation cannot give,
    // need no home, and move as before.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, dev) = (held.item.as_path(), held.expect.0);
    let home = held.home();
    // No home recorded, or one that leads nowhere: nothing there, or a link
    // to nothing.
    let gone = held.base.join("gone");
    let dangling = held.base.join("dangling");
    std::os::unix::fs::symlink(&gone, &dangling).unwrap();
    for answer in [
        Answer::Trash(home.join(".Trash")),
        Answer::Trash(held.trash_in("provider")),
        Answer::Unsupported,
    ] {
        for recorded in [None, Some(gone.as_path()), Some(dangling.as_path())] {
            let kept = keeps(item, dev, answer.clone(), recorded);
            assert_eq!(kept, Some(Kept::NoHome), "{answer:?} {recorded:?}");
        }
        let _answer = answering(move |_| answer.clone());
        let _home = at_home(None);
        held.left_without_a_home(held.move_held());
    }
    let trashes = Answer::Trash(held.base.join("volume").join(".Trashes").join("501"));
    for answer in [trashes, Answer::Unknown] {
        assert_eq!(keeps(item, dev, answer.clone(), None), None, "{answer:?}");
    }
}

#[test]
fn p5_sec_10_a_home_that_is_a_link_keeps_the_items_of_its_two_volumes() {
    // The home the user database records may be a symbolic link to its
    // folder, as a home moved to another volume and linked from where it
    // was. Foundation then sees no provider's folder (measured, with the
    // record changed in the asking process): it names the account's Trash,
    // spelled through the link, for every item on the link's volume, a
    // provider's too, and a volume's `.Trashes`, or none, for every item on
    // the volume the link leads to. So an item on either volume stays,
    // whatever Foundation names for it but an error; on another volume the
    // home is the folder the link leads to. `/dev` is a device of its own,
    // and the third is a number neither is.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, here) = (held.item.as_path(), held.expect.0);
    let away = held.base.join("away");
    std::os::unix::fs::symlink("/dev", &away).unwrap();
    let there = dev(Path::new("/dev"));
    assert_ne!(here, there);
    let third = here.max(there) + 1;
    let answers = [
        Answer::Trash(away.join(".Trash")),
        Answer::Trash(PathBuf::from("/dev/.Trashes/501")),
        Answer::Unsupported,
        Answer::Trash(held.trash_in("provider")),
    ];
    for on in [here, there] {
        for answer in &answers {
            let kept = keeps(item, on, answer.clone(), Some(&away));
            assert_eq!(kept, Some(Kept::LinkedHome), "{on} {answer:?}");
        }
        assert_eq!(keeps(item, on, Answer::Unknown, Some(&away)), None, "{on}");
    }
    // Elsewhere the account's Trash through the link, a volume's, and none
    // move the item; a provider's keeps it.
    let [answers @ .., provider] = answers;
    for answer in answers {
        let kept = keeps(item, third, answer.clone(), Some(&away));
        assert_eq!(kept, None, "{answer:?}");
    }
    let kept = keeps(item, third, provider, Some(&away));
    assert_eq!(kept, Some(Kept::Provider));
    // A link to a folder on the item's own volume, however the record spells
    // it; a link higher on the home's path hides nothing (measured): that
    // home is its folder.
    let home = held.home();
    let linked = held.base.join("linked");
    std::os::unix::fs::symlink(&home, &linked).unwrap();
    let spelled = [
        linked.clone(),
        linked.join("."),
        PathBuf::from(format!("{}/", linked.display())),
    ];
    for recorded in &spelled {
        for answer in [Answer::Trash(linked.join(".Trash")), Answer::Unsupported] {
            let kept = keeps(item, here, answer.clone(), Some(recorded));
            let recorded = recorded.display();
            assert_eq!(kept, Some(Kept::LinkedHome), "{recorded} {answer:?}");
        }
    }
    let via = held.base.join("via");
    std::os::unix::fs::symlink(&held.base, &via).unwrap();
    let above = via.join("home");
    let account = Answer::Trash(above.join(".Trash"));
    assert_eq!(keeps(item, here, account, Some(&above)), None);
    let root = keeps(item, here, Answer::Unsupported, Some(&above));
    assert_eq!(root, Some(Kept::Provider));
    // The item stays, and the message says why.
    let account = linked.join(".Trash");
    let _answer = answering(move |_| Answer::Trash(account.clone()));
    let _home = at_home(Some(&linked));
    held.left_with_a_linked_home(held.move_held());
}

#[test]
fn p5_sec_10_a_home_without_a_trash_folder_keeps_the_items_of_its_volume() {
    // Where the home the user database records holds no `.Trash` folder
    // (none, a link that leads nowhere or to a file, a file), Foundation
    // names no Trash for any item on the home's volume, a provider's too
    // (measured, with the record changed in the asking process), as it
    // names none for a provider's root: the item stays, and the message
    // says why. Off the home's volume that answer is a volume's, and the
    // item moves; a `.Trash` that is a link to a folder is a Trash.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let (item, dev) = (held.item.as_path(), held.expect.0);
    let elsewhere = fs::metadata("/dev").unwrap().dev();
    let (file, folder) = (held.base.join("file"), held.base.join("folder"));
    fs::write(&file, b"").unwrap();
    fs::create_dir(&folder).unwrap();
    let home = |name: &str, trash: &dyn Fn(&Path)| {
        let home = held.base.join(name);
        fs::create_dir(&home).unwrap();
        trash(&home.join(".Trash"));
        home
    };
    let link_to = |to: PathBuf| move |trash: &Path| std::os::unix::fs::symlink(&to, trash).unwrap();
    let without = [
        home("none", &|_| {}),
        home("dangling", &link_to(held.base.join("gone"))),
        home("to-a-file", &link_to(file.clone())),
        home("a-file", &|trash| fs::write(trash, b"").unwrap()),
    ];
    for home in &without {
        let kept = keeps(item, dev, Answer::Unsupported, Some(home));
        assert_eq!(kept, Some(Kept::NoTrash), "{}", home.display());
        let kept = keeps(item, elsewhere, Answer::Unsupported, Some(home));
        assert_eq!(kept, None, "{}", home.display());
    }
    let with = home("to-a-folder", &link_to(folder));
    let kept = keeps(item, dev, Answer::Unsupported, Some(&with));
    assert_eq!(kept, Some(Kept::Provider));
    // The item stays, and the message says why.
    let _answer = answering(|_| Answer::Unsupported);
    let _home = at_home(Some(&without[0]));
    held.left_without_a_trash(held.move_held());
}

#[test]
fn p5_sec_10_the_home_is_the_one_the_user_database_records_for_the_effective_user() {
    // The account's home is the folder the user database records for the
    // effective user, as it spells it: the database is asked about that user
    // alone. Only the database is read: nothing at the home's path is looked
    // at.
    let asked = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&asked);
    let _record = recording(move |uid| {
        let record = ffi::home_of(uid);
        seen.borrow_mut().push((uid, record.clone()));
        record
    });
    let home = account_home();
    let account = effective_uid();
    let record = ffi::home_of(account);
    assert_eq!(*asked.borrow(), [(account, record.clone())]);
    let record = record.expect("the user database records a home for the effective user");
    let record = PathBuf::from(OsString::from_vec(record));
    assert!(record.is_absolute(), "{}", record.display());
    assert_eq!(home, Some(record));
}

#[test]
fn p5_sec_10_a_test_that_records_no_home_finds_the_systems_empty_folder() {
    // Where a test sets no record, the home the user database records for
    // the account is the system's empty folder (`/var/empty`), a folder of
    // its own on the startup volume: never the database's record, so that
    // duscope's own code reads no account's home in a test, and off every
    // disk image a test attaches. Nothing is read at that path until the home
    // is known to be it. The home outside tests, the shipping `home_record`
    // in trash.rs, which asks the database (`ffi::home_of`), is run by no
    // test of this crate: that line is checked by reading.
    assert!(RECORD_FOR.with(|record| record.borrow().is_none()));
    let empty = Path::new("/var/empty");
    assert_eq!(account_home().as_deref(), Some(empty));
    assert_eq!(read_home(empty), Some(Home::Own(ident(empty))));
    let mount = volume::of(empty).unwrap().mount_point;
    let startup = STARTUP.iter().any(|startup| mount == Path::new(startup));
    assert!(startup, "{}", mount.display());
}

#[test]
fn p5_sec_10_an_item_changed_while_its_trash_is_asked_has_changed() {
    // The entry the name leads to goes, or another takes its name, between
    // the comparison with the plan and the answer that leaves it to a
    // provider: the answer is that it has changed, and nothing moves.
    for replaced in [false, true] {
        let env = TestEnv::new();
        let held = Held::new(&env);
        let item = held.item.clone();
        let _answer = answering(move |_| {
            fs::rename(&item, item.with_extension("kept")).unwrap();
            if replaced {
                fs::write(&item, b"another's").unwrap();
            }
            Answer::Unsupported
        });
        let _home = at_home(Some(&held.home()));
        let moved = held.move_held();
        assert!(changed(&moved), "{replaced}: {moved:?}");
        let kept = held.item.with_extension("kept");
        assert_eq!(fs::read(kept).unwrap(), b"planned");
    }
}

#[test]
fn p5_sec_10_a_providers_trash_is_asked_of_the_item_by_its_folders_id() {
    // Foundation is asked about the item through its folder's id, without
    // the prefix that has the lookup follow no link, through which it names
    // the account's Trash for every item; and about nothing else.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let provider = held.trash_in("provider");
    let asked = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&asked);
    let _answer = answering(move |url| {
        seen.borrow_mut().push(url.to_owned());
        Answer::Trash(provider.clone())
    });
    let _home = at_home(Some(&held.home()));
    held.left_for_a_provider(held.move_held());
    assert_eq!(*asked.borrow(), [held.by_id()]);
    // The name by id loses that prefix alone.
    let prefixed = PathBuf::from(format!("{}/.vol/1/2", nofollow::nofollow_prefix()));
    assert_eq!(without_nofollow(&prefixed), Path::new("/.vol/1/2"));
    assert_eq!(
        without_nofollow(Path::new("/.vol/1/2")),
        Path::new("/.vol/1/2")
    );
}

#[test]
fn p5_sec_10_the_move_names_the_item_through_a_lookup_that_follows_no_link() {
    // The question is asked by a name without the prefix that has the
    // lookup follow no link; the move is given the item's name in its
    // folder named by its id behind that prefix, where the system has it
    // (macOS 15.2). Foundation moves nothing here: the test keeps the name
    // it would be given, and the move fails.
    let env = TestEnv::new();
    let held = Held::new(&env);
    let home = held.home();
    let account = home.join(".Trash");
    let _answer = answering(move |_| Answer::Trash(account.clone()));
    let _home = at_home(Some(&home));
    let _moves = Moves::keep();
    let result = move_held(&held.item, &held.dir, OsStr::new("a.bin"), held.expect);
    let message = failed(result);
    assert!(message.ends_with("the test keeps it"), "{message}");
    assert_eq!(fs::read(&held.item).unwrap(), b"planned");
    let by_id = held.by_id();
    let nofollow = format!("{}{}", nofollow::nofollow_prefix(), by_id.display());
    assert_eq!(moves_given(), [PathBuf::from(nofollow)]);
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_an_image_is_no_providers_folder() {
    // As Foundation itself answers: an item on a disk image, before the
    // volume has a `.Trashes` and after, is no provider's, and moves to the
    // volume's Trash. The account's home is the test's own, on the startup
    // volume ([`Image`]).
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    for name in ["first", "second"] {
        let item = image.dir(name, name.as_bytes()).join("a.bin");
        let held = CheckedDir::open(item.parent().unwrap()).unwrap();
        let by_id = without_nofollow(&named(&held)).join("a.bin");
        let answer = foundation_trash_for(&by_id);
        eprintln!("{name}: Foundation names {answer:?}");
        assert_eq!(
            provider_keeps(&by_id, dev(&item)),
            None,
            "{name}: {answer:?}"
        );
        trash(&item, ident(&item), true).unwrap();
        assert!(!item.exists(), "{name}");
    }
    assert!(image.trash.is_dir());
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_no_trash_off_the_homes_volume_moves_as_before() {
    // Foundation answers no Trash for the item, on an image, and the user
    // database records the account's home on the startup volume (the
    // test's own, [`Image`]): the item is moved to its volume's Trash, as
    // before.
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let item = image.dir("dir", b"planned").join("a.bin");
    let _answer = answering(|_| Answer::Unsupported);
    trash(&item, ident(&item), true).unwrap();
    assert_eq!(fs::read(image.trash.join("a.bin")).unwrap(), b"planned");
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_the_homes_volume_is_the_one_of_the_home_the_user_database_records() {
    // The user database records the account's home on the test's own image
    // (as this process reads it: the test's record). Foundation answers no
    // Trash for an item on the image, as for a provider's root on the home's
    // volume: the item stays, whether that home holds a `.Trash` or not,
    // each with its message. With the home back on the startup volume, the
    // same item moves to the image's Trash.
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    let item = image.dir("dir", b"planned").join("a.bin");
    let home = image.mount.join("home");
    fs::create_dir_all(home.join(".Trash")).unwrap();
    let _answer = answering(|_| Answer::Unsupported);
    let kept = |why: &str| {
        let _home = at_home(Some(&home));
        let message = by_path_only(trash(&item, ident(&item), true));
        assert!(message.ends_with(why), "{message}");
        assert_eq!(fs::read(&item).unwrap(), b"planned");
    };
    kept(FOR_A_PROVIDER);
    fs::remove_dir(home.join(".Trash")).unwrap();
    kept(WITHOUT_A_TRASH);
    assert!(!image.trash.exists());
    trash(&item, ident(&item), true).unwrap();
    assert_eq!(fs::read(image.trash.join("a.bin")).unwrap(), b"planned");
}

#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_10_macos_a_home_that_is_a_link_keeps_the_items_of_its_volume() {
    // The user database records, for the account, a symbolic link on the
    // test's own image to a folder there (as this process reads it: the
    // test's record). Whatever Foundation names for an item on that volume,
    // before the volume's first move to the Trash and after it, the item
    // stays, with a message that says why; with the home back on the startup
    // volume, another item there moves.
    let env = TestEnv::new();
    let Some(image) = Image::attach(&env, "APFS") else {
        return;
    };
    fs::create_dir_all(image.mount.join("home").join(".Trash")).unwrap();
    let link = image.mount.join("home-link");
    std::os::unix::fs::symlink("home", &link).unwrap();
    let kept = image.dir("kept", b"kept").join("a.bin");
    let linked = || {
        let _home = at_home(Some(&link));
        let held = CheckedDir::open(kept.parent().unwrap()).unwrap();
        let answer = foundation_trash_for(&without_nofollow(&named(&held)).join("a.bin"));
        eprintln!("Foundation names {answer:?}");
        let message = by_path_only(trash(&kept, ident(&kept), true));
        assert!(message.ends_with(WITH_A_LINKED_HOME), "{message}");
        assert_eq!(fs::read(&kept).unwrap(), b"kept");
    };
    linked();
    let moved = image.dir("moved", b"moved").join("a.bin");
    trash(&moved, ident(&moved), true).unwrap();
    assert_eq!(fs::read(image.trash.join("a.bin")).unwrap(), b"moved");
    linked();
}

/// Has the system answer, on this thread until the guard drops, as macOS 26
/// does for a path past `MAXPATHLEN` (1,024 bytes, its NUL included): a
/// lookup through a folder's id that would resolve to a longer path, and
/// the path of an id that is longer, are refused (`ENAMETOOLONG`).
fn as_macos_26() -> impl Drop {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            BY_ID_LONGEST.set(None);
        }
    }
    BY_ID_LONGEST.set(Some(1023));
    Clear
}

/// A folder `deep` in the test environment, with folders below it until the
/// last one's path is `length` bytes long, each made in the one above it,
/// whose path is at least 99 bytes shorter: never past 1,023 bytes. The
/// whole tree is removed when dropped, by `rm`, which walks it by
/// descriptor: the test environment removes a tree by its paths, and a path
/// past 1,023 bytes leads to nothing.
struct Deep<'a> {
    env: &'a TestEnv,
    top: PathBuf,
    path: PathBuf,
}

impl<'a> Deep<'a> {
    fn new(env: &'a TestEnv, length: usize) -> Deep<'a> {
        let top = fs::canonicalize(env.tmp_dir()).unwrap().join("deep");
        fs::create_dir(&top).unwrap();
        let mut dir = top.clone();
        while dir.as_os_str().len() < length {
            let room = length - dir.as_os_str().len() - 1;
            let name = "d".repeat(if room <= 200 {
                room
            } else {
                (room - 100).min(200)
            });
            let out = env
                .command("mkdir")
                .current_dir(&dir)
                .arg(&name)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            dir.push(name);
        }
        assert_eq!(dir.as_os_str().len(), length);
        Deep {
            env,
            top,
            path: dir,
        }
    }
}

impl Drop for Deep<'_> {
    fn drop(&mut self) {
        let _ = self
            .env
            .command("rm")
            .arg("-rf")
            .arg("deep")
            .current_dir(self.top.parent().unwrap())
            .output();
    }
}

/// The planned entry `n...` of a path `length` bytes long, made in `held`,
/// the folder `dir`: its path, its name and its device and inode.
fn long_item(
    held: &CheckedDir,
    dir: &Path,
    n: usize,
    length: usize,
) -> (PathBuf, OsString, (u64, u64)) {
    let name = format!("{n}{}", "f".repeat(length - dir.as_os_str().len() - 2));
    let item = dir.join(&name);
    assert_eq!(item.as_os_str().len(), length);
    let name = OsString::from(name);
    std::io::Write::write_all(&mut crate::create_checked(held, &name).unwrap(), b"planned")
        .unwrap();
    let expect = held.stat(&name).unwrap().ident();
    (item, name, expect)
}

/// [`move_held`] of the entry `name` in `held`, the item at `item`, when it
/// is `expect`, which fails the test if it reaches Foundation's move;
/// Foundation's answer for the item's Trash is none a provider gives.
fn held_move(
    held: &CheckedDir,
    item: &Path,
    name: &OsStr,
    expect: (u64, u64),
) -> Result<(), TrashError> {
    let _no_move =
        hook::on_step(|at| panic!("the move of {} was handed to Foundation", at.display()));
    let _answer = answering(|_| Answer::Unknown);
    move_held(item, held, name, expect)
}

/// The answer for an item whose path is too long for the Trash.
fn too_long(item: &Path) -> String {
    format!(
        "{} was not moved to the Trash: its path is longer than the {} bytes the Trash can take",
        item.display(),
        longest()
    )
}

#[test]
fn p5_sec_10b_a_path_too_long_for_a_lookup_by_id_is_said_so() {
    // On macOS 26 the system finds nothing by a name through the folder's id
    // that resolves past 1,023 bytes, where macOS 27 finds the item: either
    // way, an item past the longest stays, and the answer is the length's,
    // before anything is looked up through that name. On the startup volume,
    // nothing is handed to Foundation's move.
    let env = TestEnv::new();
    let longest = longest();
    let deep = Deep::new(&env, 880);
    let dir = &deep.path;
    let held = CheckedDir::open(dir).unwrap();
    let mut n = 0;
    for macos_26 in [true, false] {
        let _system = macos_26.then(as_macos_26);
        // Past the longest, at MAXPATHLEN and past it.
        for length in [longest + 1, longest + 11, longest + 60] {
            let (item, name, expect) = long_item(&held, dir, n, length);
            n += 1;
            assert_eq!(
                failed(held_move(&held, &item, &name, expect)),
                too_long(&item),
                "{length}, as macOS 26: {macos_26}"
            );
            assert_eq!(held.stat(&name).unwrap().ident(), expect);
        }
        // The longest reaches the move, which the test keeps.
        let (item, name, expect) = long_item(&held, dir, n, longest);
        n += 1;
        let _moves = Moves::keep();
        let _answer = answering(|_| Answer::Unknown);
        assert_eq!(
            failed(move_held(&item, &held, &name, expect)),
            format!("cannot move {}: the test keeps it", item.display())
        );
        assert_eq!(moves_given(), [named(&held).join(&name)]);
        assert_eq!(held.stat(&name).unwrap().ident(), expect);
    }
}

#[test]
fn p5_sec_10b_a_folder_past_maxpathlen_keeps_its_items_as_too_long() {
    // macOS 26 cannot name a folder whose own path is past 1,023 bytes by
    // its id; macOS 27 can. Either way its items stay, as too long.
    let env = TestEnv::new();
    let deep = Deep::new(&env, 1030);
    let dir = &deep.path;
    let held = CheckedDir::open(dir).unwrap();
    let name = OsStr::new("a.bin");
    std::io::Write::write_all(&mut crate::create_checked(&held, name).unwrap(), b"planned")
        .unwrap();
    let expect = held.stat(name).unwrap().ident();
    let item = dir.join(name);
    for macos_26 in [true, false] {
        let _system = macos_26.then(as_macos_26);
        assert_eq!(
            failed(held_move(&held, &item, name, expect)),
            too_long(&item),
            "as macOS 26: {macos_26}"
        );
        assert_eq!(held.stat(name).unwrap().ident(), expect);
    }
}

#[test]
fn p5_sec_10b_a_path_by_id_unread_before_the_move_is_no_move() {
    // The planned entry's path by its id, read just before the move, is a
    // refusal when the system cannot give it: too long where the folder was
    // moved deeper after the first check (macOS 26 gives no such path), the
    // entry changed where it is gone. Never a move unchecked.
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let deep = Deep::new(&env, 1015);
    for macos_26 in [true, false] {
        let _system = macos_26.then(as_macos_26);
        let dir = base.join("dir");
        fs::create_dir(&dir).unwrap();
        let item = dir.join("a.bin");
        fs::write(&item, b"planned").unwrap();
        let held = CheckedDir::open(&dir).unwrap();
        let name = OsStr::new("a.bin");
        let expect = ident(&item);
        let deeper = deep.path.join("dir");
        let to = deeper.clone();
        let from = dir.clone();
        let moved_deeper = before(Check::Id, move || fs::rename(&from, &to).unwrap());
        assert_eq!(
            failed(held_move(&held, &item, name, expect)),
            too_long(&item),
            "as macOS 26: {macos_26}"
        );
        drop(moved_deeper);
        assert_eq!(held.stat(name).unwrap().ident(), expect);
        // Back where it was, and gone: changed.
        fs::rename(&deeper, &dir).unwrap();
        let gone = item.clone();
        let _gone = before(Check::Id, move || fs::remove_file(&gone).unwrap());
        let moved = held_move(&held, &item, name, expect);
        assert!(changed(&moved), "{moved:?}, as macOS 26: {macos_26}");
        assert!(held.stat(name).is_err());
        drop(held);
        fs::remove_dir(&dir).unwrap();
    }
}
