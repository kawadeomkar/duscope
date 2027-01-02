//! The crate's error enums and the per-entry error record.

use std::io;
use std::path::PathBuf;

use crate::{DirId, NameRef};

/// Why a walk did not complete.
#[derive(Debug, thiserror::Error)]
pub enum WalkError {
    /// No provider is built for this platform yet.
    #[error("no scanner is built for this platform yet")]
    NoProvider,
    /// The root could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Root {
        /// The root as given.
        path: PathBuf,
        /// The error reading it.
        source: io::Error,
    },
    /// The root [`WalkOptions::held_root`](crate::WalkOptions::held_root)
    /// holds is gone, or is no longer of the kind it was held as (a
    /// directory, or not), or is a symbolic link. Nothing under it was read.
    #[error("{} is no longer the directory it was", path.display())]
    RootChanged {
        /// The root as given.
        path: PathBuf,
    },
    /// A worker thread could not be started.
    #[error("cannot start a scanner thread: {0}")]
    Spawn(#[source] io::Error),
    /// The cancellation flag was set.
    #[error("the scan was cancelled")]
    Cancelled,
    /// The tree has more directories than a [`DirId`] can number.
    #[error("the tree has more than {} directories", u32::MAX)]
    TooManyDirectories,
}

/// Why an item was not moved to the Trash. Nothing was removed; each variant
/// says whether anything was moved.
#[derive(Debug, thiserror::Error)]
pub enum TrashError {
    /// The item is not what the plan saw: gone, another device and inode,
    /// or a directory on the way to it replaced by a symbolic link or a file.
    /// Nothing was moved, or, on Linux, what was moved in its place has been
    /// moved back.
    #[error("{} is not what the plan saw: it has gone or been replaced", path.display())]
    Changed {
        /// The item's path, or one on the way to it.
        path: PathBuf,
    },
    /// The item's volume has no Trash duscope can move it into: on macOS
    /// the system answers that the volume has none
    /// (`NSFeatureUnsupportedError`); on Linux, for an item off the home
    /// Trash's filesystem, the volume's own Trash (`.Trash/$uid` or
    /// `.Trash-$uid` at its top) can be neither used nor made, or the
    /// rename into a Trash would cross into another mount (`EXDEV`); on
    /// another platform duscope has no Trash. A test run's guard, which
    /// keeps items out of the user's Trash, answers it too. Any other
    /// refusal of the move is [`TrashError::Failed`]. Nothing was moved.
    #[error("{0}")]
    Unavailable(String),
    /// On macOS, the item's volume cannot name its folder by its id (FAT32,
    /// exFAT, UDF), so duscope does not move it to the Trash: by its path
    /// another item could be moved in its place. Or a file provider keeps the
    /// item (the system gives it the provider's own Trash, iCloud's, or none
    /// on the home's volume, as for a provider's own folder such as
    /// `~/Desktop` in iCloud), and duscope's move would take it out of the
    /// provider's folder; or the account's home, which tells such an item
    /// apart, cannot be found, is a symbolic link, or holds no `.Trash`. The
    /// system's file manager, which moves by path, still can where the volume
    /// has a Trash, and moves a provider's item to the provider's own.
    /// Nothing was moved. For a
    /// volume, answered before the item is compared with what the plan saw,
    /// so for one that has changed too; for a provider, once the item is shown
    /// to be the planned one.
    #[error("{0}")]
    ByPathOnly(String),
    /// The item could not be read or moved. Rarely, an entry that took the
    /// item's place while it was being moved went to the Trash in its stead,
    /// as the message says: on Linux it is moved back, and on macOS it stays
    /// in the Trash. Where it stays, or cannot be moved back, the message says
    /// to look in the Trash and names no path there.
    #[error("{0}")]
    Failed(String),
}

/// Why [`fsevents::replay`](crate::fsevents::replay) read no history.
#[derive(Debug, thiserror::Error)]
pub enum FsEventsError {
    /// The platform keeps no `FSEvents` history.
    #[error("FSEvents history exists only on macOS")]
    Unsupported,
    /// The directory to replay cannot be opened or placed on its volume.
    #[error("cannot read {}: {source}", path.display())]
    Path {
        /// The directory.
        path: PathBuf,
        /// The error opening or placing it.
        source: io::Error,
    },
    /// The directory is on another device than the one the mark is of.
    #[error("{} is on device {found}, not device {dev}", path.display())]
    OtherDevice {
        /// The directory.
        path: PathBuf,
        /// The device of the mark.
        dev: u64,
        /// The device the directory is on.
        found: u64,
    },
    /// `FSEvents` logging is off on the volume: `.fseventsd/no_log` exists
    /// at its root.
    #[error("FSEvents logging is off on the volume at {} (.fseventsd/no_log)", mount_point.display())]
    Disabled {
        /// Where the volume is mounted.
        mount_point: PathBuf,
    },
    /// The device's history is no longer kept (no `FSEvents` UUID).
    #[error("device {dev} has no FSEvents history")]
    NoHistory {
        /// The device.
        dev: u64,
    },
    /// The device's history is another one than the mark's.
    #[error("device {dev} has the FSEvents history {found}, not {recorded}")]
    OtherHistory {
        /// The device.
        dev: u64,
        /// The mark's UUID.
        recorded: String,
        /// The UUID now.
        found: String,
    },
    /// The system was upgraded or replaced since the mark.
    #[error("the system is build {found:?}, not {recorded}, which took the mark")]
    OtherSystem {
        /// The mark's build.
        recorded: String,
        /// The build now; empty when it cannot be read.
        found: String,
    },
    /// The system's event ids are behind the mark's.
    #[error("the latest FSEvents event id {current} is behind the mark's {since}")]
    IdsBehind {
        /// The mark's event id.
        since: u64,
        /// The system's latest.
        current: u64,
    },
    /// The stream could not be created or started.
    #[error("cannot open an FSEvents stream on device {dev}")]
    Stream {
        /// The device.
        dev: u64,
    },
}

impl FsEventsError {
    /// The reason a rescan gives for its full scan; `None` where the
    /// platform keeps no history, which is no failed check.
    #[must_use]
    pub fn fallback(&self) -> Option<crate::fsevents::Fallback> {
        use crate::fsevents::Fallback;
        match self {
            FsEventsError::Unsupported => None,
            FsEventsError::Path { .. }
            | FsEventsError::OtherDevice { .. }
            | FsEventsError::NoHistory { .. }
            | FsEventsError::OtherHistory { .. } => Some(Fallback::VolumeChanged),
            FsEventsError::Disabled { .. } => Some(Fallback::FseventsDisabled),
            FsEventsError::OtherSystem { .. }
            | FsEventsError::IdsBehind { .. }
            | FsEventsError::Stream { .. } => Some(Fallback::HistoryGone),
        }
    }
}

/// Why an entry was not removed, or not wholly: what was removed before the
/// failure stays removed.
#[derive(Debug, thiserror::Error)]
pub enum RemoveError {
    /// What is at `path` is not what was expected: gone, another device and
    /// inode, or a symbolic link or a file where a directory was.
    #[error("{} is not what the plan saw: it has gone or been replaced", path.display())]
    Changed {
        /// The path, the entry's or one on the way to it or under it.
        path: PathBuf,
    },
    /// A mount point under the directory being removed: never entered, so
    /// it and every directory above it stay.
    #[error("{} is a mount point, which is never crossed", path.display())]
    Mount {
        /// The mount point.
        path: PathBuf,
    },
    /// A directory under the one being removed, or that one, on another
    /// device than the directory above it and, as the system tells it, no
    /// mount's root: a btrfs subvolume (Linux). Never entered, as a mount
    /// point is not, so it and every directory above it stay. Where the
    /// system cannot tell whether such a directory is a mount's root, it
    /// is a [`Mount`](RemoveError::Mount).
    #[error("{} is a subvolume, which is never crossed", path.display())]
    Subvolume {
        /// The subvolume's root.
        path: PathBuf,
    },
    /// A directory under the one being removed, or that one, whose mount
    /// nothing can tell (Linux before 5.8, or without `statx`, where
    /// neither a file handle nor the mount table answers): never entered,
    /// as a mount point would not be, so it and every directory above it
    /// stay.
    #[error(
        "cannot tell whether {} is a mount point: the kernel reports no mount-root attribute \
         or file handle, and the mount table cannot be read ({source})",
        path.display()
    )]
    MountUnknown {
        /// The directory.
        path: PathBuf,
        /// Why the mount table could not be read.
        source: io::Error,
    },
    /// A folder under the one being removed, or that one, with more than one
    /// hard link (HFS+, macOS): its other links keep it, and emptying it
    /// would empty it under each of them, so it is not emptied, and it and
    /// every directory above it stay.
    #[error("{} has more than one hard link, and would be emptied under each", path.display())]
    Linked {
        /// The folder.
        path: PathBuf,
    },
    /// The system refused to open, read or remove `path`.
    #[error("cannot remove {}: {source}", path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
}

/// An entry that was listed but could not be read: one `scan_errors` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanError {
    /// The directory that listed it.
    pub dir: DirId,
    /// The entry's name.
    pub name: NameRef,
    /// The error number.
    pub errno: i32,
}
