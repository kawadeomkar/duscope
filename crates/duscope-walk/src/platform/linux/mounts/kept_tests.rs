//! The mount table a checked walk keeps, against a kernel made up: what it
//! answers from the table held, and when it reads the table again.

use std::io;
use std::os::fd::AsFd as _;
use std::path::Path;
use std::sync::{Arc, Barrier, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use duscope_testkit::TestEnv;

use super::{Kept, Mount, MountInfo, READS, TableFile, holding, parse_mountinfo};

/// The made-up kernel: its mounts, and the mark of the one open file.
#[derive(Debug, Default)]
struct Kernel {
    mounts: Vec<Mount>,
    /// Whether a change was made that no poll has reported.
    marked: bool,
    /// Whether the file has a mark at all.
    unmarkable: bool,
    /// What the next reads meet, the last first: an error, or a table that
    /// takes the place of the one read, once it is read.
    meets: Vec<io::Result<Vec<Mount>>>,
    opens: usize,
    reads: usize,
}

/// Its file, open.
#[derive(Debug, Clone, Default)]
struct File(Arc<Mutex<Kernel>>);

impl File {
    fn kernel(&self) -> MutexGuard<'_, Kernel> {
        self.0.lock().unwrap()
    }

    /// Changes the mounts to `mounts`, as a mount or an unmount does.
    fn change(&self, mounts: &[Mount]) {
        let mut kernel = self.kernel();
        kernel.mounts = mounts.to_vec();
        kernel.marked = true;
    }

    /// The type of the mount of id `id` by `kept`, and how often the table
    /// has been read.
    fn look(&self, kept: &mut Kept<File>, id: u64) -> (Result<String, io::ErrorKind>, usize) {
        let (found, reads) = self.look_where(kept, id, |_| true);
        (found.map(|m| m.fs_type), reads)
    }

    /// The mount of id `id` by `kept`, seen where `here` says, and how often
    /// the table has been read.
    fn look_where(
        &self,
        kept: &mut Kept<File>,
        id: u64,
        here: impl Fn(&Mount) -> bool,
    ) -> (Result<Mount, io::ErrorKind>, usize) {
        let open = || {
            self.kernel().opens += 1;
            self.kernel().marked = false;
            Ok(self.clone())
        };
        let found = kept.mount(
            open,
            |mounts| holding(mounts, Path::new(""), Some(id), false),
            here,
        );
        (found.map_err(|e| e.kind()), self.kernel().reads)
    }
}

impl TableFile for File {
    fn changed(&self) -> io::Result<bool> {
        let mut kernel = self.kernel();
        if kernel.unmarkable {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(std::mem::take(&mut kernel.marked))
    }

    fn read(&self) -> io::Result<Vec<Mount>> {
        let mut kernel = self.kernel();
        kernel.reads += 1;
        let table = kernel.mounts.clone();
        match kernel.meets.pop() {
            Some(Err(error)) => return Err(error),
            Some(Ok(mounts)) => {
                kernel.mounts = mounts;
                kernel.marked = true;
            }
            None => {}
        }
        drop(kernel);
        // Long enough for another thread to come in between, if one could.
        thread::sleep(Duration::from_millis(2));
        Ok(table)
    }
}

/// A table of `/` and one mount more at `/m`, of id 51 and the device 0:70,
/// of `fs_type`.
fn table(fs_type: &str) -> Vec<Mount> {
    let text = format!(
        "29 1 259:2 / / rw,relatime - ext4 /dev/sda1 rw\n\
         51 29 0:70 / /m rw,relatime - {fs_type} {fs_type} rw\n"
    );
    parse_mountinfo(text.as_bytes())
}

fn is(fs_type: &str, reads: usize) -> (Result<String, io::ErrorKind>, usize) {
    (Ok(fs_type.to_owned()), reads)
}

#[test]
fn p5_walk_20_a_mount_on_a_reused_id_is_read_again() {
    // A network share mounted where a tmpfs was: the kernel gives it the
    // tmpfs's id and device too, so that nothing but the mark tells them
    // apart.
    let (file, mut kept) = (File::default(), Kept::new());
    file.change(&table("tmpfs"));
    for id in [51, 29, 51] {
        let fs_type = if id == 51 { "tmpfs" } else { "ext4" };
        assert_eq!(file.look(&mut kept, id), is(fs_type, 1), "read once");
    }
    file.change(&table("nfs4"));
    assert_eq!(file.look(&mut kept, 51), is("nfs4", 2));
    assert_eq!(file.look(&mut kept, 51), is("nfs4", 2), "and held again");
    assert_eq!(file.kernel().opens, 1);
}

#[test]
fn p5_walk_20_a_read_that_fails_leaves_no_older_table() {
    // The mark is taken, the read it asks for fails, and the next poll says
    // that nothing changed: the table from before the change is not there.
    let (file, mut kept) = (File::default(), Kept::new());
    file.change(&table("tmpfs"));
    assert_eq!(file.look(&mut kept, 51), is("tmpfs", 1));
    file.change(&table("nfs4"));
    file.kernel().meets = vec![Err(io::ErrorKind::OutOfMemory.into())];
    assert_eq!(
        file.look(&mut kept, 51),
        (Err(io::ErrorKind::OutOfMemory), 2)
    );
    assert!(!file.kernel().marked);
    assert_eq!(file.look(&mut kept, 51), is("nfs4", 3));
}

#[test]
fn p5_walk_20_a_change_during_a_read_is_read_again() {
    let (file, mut kept) = (File::default(), Kept::new());
    file.change(&table("tmpfs"));
    // Changed during the first read: read once more, and held.
    file.kernel().meets = vec![Ok(table("nfs4"))];
    assert_eq!(file.look(&mut kept, 51), is("nfs4", 2));
    assert_eq!(file.look(&mut kept, 51), is("nfs4", 2));
    // Changed during every read: a bounded number, and the last one's answer
    // is not held for the next lookup.
    file.change(&table("ramfs"));
    file.kernel().meets = vec![Ok(table("fuse")), Ok(table("overlay"))];
    assert_eq!(file.look(&mut kept, 51), is("overlay", 2 + READS));
    assert_eq!(file.look(&mut kept, 51), is("fuse", 3 + READS));
    assert_eq!(file.look(&mut kept, 51), is("fuse", 3 + READS));
    assert_eq!(file.kernel().opens, 1);
}

#[test]
fn p5_walk_20_a_mount_not_marked_yet_is_found() {
    // A mount made since the table was read, which the walk met before the
    // kernel marked it: the table held does not have its id, and is read
    // again though the poll says that nothing changed.
    let (file, mut kept) = (File::default(), Kept::new());
    file.change(&table("tmpfs")[..1]);
    assert_eq!(file.look(&mut kept, 29), is("ext4", 1));
    file.kernel().mounts = table("tmpfs");
    assert_eq!(file.look(&mut kept, 51), is("tmpfs", 2));
    assert_eq!(file.look(&mut kept, 51), is("tmpfs", 2));
    // One the table read again does not have either (unmounted lazily while
    // the walk was in it) costs a read each time, and no more.
    for reads in [3, 4] {
        let gone = file.look(&mut kept, 60);
        assert_eq!(gone, (Err(io::ErrorKind::NotFound), reads));
    }
    assert_eq!(file.look(&mut kept, 51), is("tmpfs", 4));
}

#[test]
fn p5_walk_20_a_mount_held_elsewhere_than_it_is_seen_is_read_again_once() {
    // A folder above the mount renamed since the table was read, which the
    // kernel does not mark: the mount is seen at `/n/m`, held at `/m`.
    let (file, mut kept) = (File::default(), Kept::new());
    file.change(&table("tmpfs"));
    assert_eq!(file.look(&mut kept, 51), is("tmpfs", 1));
    file.kernel().mounts[1].path = "/n/m".into();
    let mut look = |at: &str| {
        let (found, reads) = file.look_where(&mut kept, 51, |m| m.path == Path::new(at));
        (found.unwrap().path, reads)
    };
    assert_eq!(look("/n/m"), ("/n/m".into(), 2));
    assert_eq!(look("/n/m"), ("/n/m".into(), 2), "and held again");
    // Seen where no table has it: one read a lookup, whose answer stands.
    assert_eq!(look("/o/m"), ("/n/m".into(), 3));
    assert_eq!(look("/o/m"), ("/n/m".into(), 4));
    assert_eq!(look("/n/m"), ("/n/m".into(), 4));
}

#[test]
fn p5_walk_20_a_file_without_a_change_mark_is_read_each_time() {
    let (file, mut kept) = (File::default(), Kept::new());
    file.kernel().unmarkable = true;
    for (reads, fs_type) in [(1, "tmpfs"), (2, "nfs4"), (3, "nfs4")] {
        file.kernel().mounts = table(fs_type);
        assert_eq!(file.look(&mut kept, 51), is(fs_type, reads));
    }
    // The system's own answers: of its mount table, which has the mark, and
    // of files that have none, a plain one and a device.
    MountInfo::open().unwrap().changed().unwrap();
    let env = TestEnv::new();
    let plain = env.tmp_dir().join("plain");
    std::fs::write(&plain, b"29 1 259:2 / / rw - ext4 /dev/sda1 rw\n").unwrap();
    for path in [plain.as_path(), Path::new("/dev/null")] {
        let other = MountInfo(std::fs::File::options().read(true).open(path).unwrap());
        assert!(other.changed().is_err(), "{path:?}");
    }
}

#[test]
fn p5_walk_20_two_threads_that_meet_one_change_both_see_it() {
    for _ in 0..20 {
        let file = File::default();
        let kept = Mutex::new(Kept::new());
        file.change(&table("tmpfs"));
        assert_eq!(file.look(&mut kept.lock().unwrap(), 51), is("tmpfs", 1));
        file.change(&table("nfs4"));
        let start = Barrier::new(2);
        let look = || {
            start.wait();
            file.look(&mut kept.lock().unwrap(), 51)
        };
        let seen = thread::scope(|scope| {
            let threads = [scope.spawn(look), scope.spawn(look)];
            threads.map(|thread| thread.join().unwrap())
        });
        assert_eq!(seen, [is("nfs4", 2), is("nfs4", 2)]);
    }
}

#[test]
fn p5_walk_20_a_walks_table_answers_as_one_read_for_each_lookup() {
    // A mount's root, and a directory that is none, by both of a checked
    // walk's reads, from one table and from a table each.
    let env = TestEnv::new();
    let own = env.tmp_dir().canonicalize().unwrap();
    std::fs::create_dir(own.join("sub")).unwrap();
    let kept = super::WalkTable::default();
    for (parent, name) in [(Path::new("/"), "proc"), (&own, "sub")] {
        let held = std::fs::File::open(parent.join(name)).unwrap();
        let parent = std::fs::File::open(parent).unwrap();
        let name = crate::NameRef::from(name);
        let (by_fd, at) = (
            super::volume_of_fd(held.as_fd()).unwrap(),
            super::mount_info_at(parent.as_fd(), &name).unwrap(),
        );
        for _ in 0..2 {
            let again = kept.volume_of_fd(held.as_fd()).unwrap();
            assert_eq!(
                (again.mnt_id, &again.fs_type, &again.mount_point),
                (by_fd.mnt_id, &by_fd.fs_type, &by_fd.mount_point)
            );
            let again = kept.mount_info_at(parent.as_fd(), &name).unwrap();
            assert_eq!(
                (again.mnt_id, &again.fs_type, &again.mount_point),
                (at.mnt_id, &at.fs_type, &at.mount_point)
            );
        }
    }
}

impl File {
    /// How often the table changed, by `kept`, and how often it has been
    /// opened.
    fn count(&self, kept: &mut Kept<File>) -> (Option<u64>, usize) {
        let changes = kept.changes(|| {
            self.kernel().opens += 1;
            self.kernel().marked = false;
            Ok(self.clone())
        });
        (changes, self.kernel().opens)
    }
}

#[test]
fn p5_walk_21_each_mark_of_a_change_is_counted_once_whoever_takes_it() {
    let (file, mut kept) = (File::default(), Kept::new());
    file.change(&table("tmpfs"));
    let (first, opens) = file.count(&mut kept);
    assert!(first.is_some());
    assert_eq!(opens, 1);
    assert_eq!(file.count(&mut kept), (first, 1), "nothing changed");
    assert_eq!(file.look(&mut kept, 51), is("tmpfs", 1));
    assert_eq!(file.count(&mut kept), (first, 1), "nor by a read");
    // The count takes the mark, and the table held from before the change
    // goes with it.
    file.change(&table("nfs4"));
    let (second, _) = file.count(&mut kept);
    assert!(second > first, "{second:?} after {first:?}");
    assert_eq!(file.look(&mut kept, 51), is("nfs4", 2));
    assert_eq!(file.count(&mut kept), (second, 1));
    // A lookup takes the mark, before its read and after it: counted too.
    file.change(&table("ramfs"));
    assert_eq!(file.look(&mut kept, 51), is("ramfs", 3));
    let (third, _) = file.count(&mut kept);
    assert!(third > second, "{third:?} after {second:?}");
    file.kernel().meets = vec![Ok(table("fuse"))];
    file.kernel().marked = true;
    assert_eq!(file.look(&mut kept, 51), is("fuse", 5));
    let (fourth, _) = file.count(&mut kept);
    assert!(fourth > third, "{fourth:?} after {third:?}");
    // A failed read closes the file. Opened again, it says nothing of what
    // changed in between, so that counts as a change.
    file.change(&table("tmpfs"));
    file.kernel().meets = vec![Err(io::ErrorKind::OutOfMemory.into())];
    file.look(&mut kept, 51).0.unwrap_err();
    let closed = Some(kept.changes);
    assert!(closed > fourth, "{closed:?} after {fourth:?}");
    file.change(&table("nfs4"));
    let (fifth, opens) = file.count(&mut kept);
    assert!(fifth > closed, "{fifth:?} after {closed:?}");
    assert_eq!(opens, 2);
}

#[test]
fn p5_walk_21_a_file_that_cannot_say_whether_it_changed_counts_nothing() {
    let (file, mut kept) = (File::default(), Kept::new());
    file.kernel().unmarkable = true;
    assert_eq!(file.count(&mut kept), (None, 1));
    assert_eq!(file.count(&mut kept), (None, 2));
    let refused = || Err(io::ErrorKind::PermissionDenied.into());
    assert_eq!(Kept::<File>::new().changes(refused), None);
    // The system's table says.
    let own = super::WalkTable::default();
    assert!(own.changes().is_some());
}

#[test]
fn p5_walk_21_what_was_read_answers_for_an_id_while_the_id_is_that_mounts() {
    use crate::platform::{WalkMounts, answers_for, mount_changes};
    let mounts = WalkMounts::default();
    // No id, an id of the table's, and the first one never given again, of
    // which the table is not asked.
    let unique = u64::from(u32::MAX >> 1) + 1;
    assert_eq!(mount_changes(&mounts, 0), None);
    assert_eq!(mount_changes(&mounts, unique), Some(0));
    let counted = mount_changes(&mounts, unique - 1);
    assert!(counted > Some(0), "{counted:?}");
    // What is read of /proc answers for an entry on its id, and for one of
    // its place and device whatever id a provider gives; not for another id
    // met elsewhere, nor for one on another device. A failed read answers for
    // no id that is given again.
    let proc = Path::new("/proc");
    let provider = crate::platform::native().unwrap();
    let mut entry = provider.root(proc, &crate::WalkOptions::default()).unwrap();
    let read = provider.mount_info(proc, entry.dev).unwrap();
    let elsewhere = Path::new("/elsewhere");
    entry.mnt_id = read.mnt_id;
    assert!(answers_for(Some(&read), &entry, elsewhere));
    assert!(!answers_for(None, &entry, proc));
    entry.mnt_id += 1;
    assert!(!answers_for(Some(&read), &entry, elsewhere));
    assert!(answers_for(Some(&read), &entry, proc));
    entry.dev += 1;
    assert!(!answers_for(Some(&read), &entry, proc));
    entry.mnt_id = unique;
    assert!(answers_for(None, &entry, elsewhere));
}
