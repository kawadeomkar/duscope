//! The selected path: the entries from the scan's root down to an item,
//! and the cursor, one of them, at the cursor depth. This is
//! `GrandPerspective`'s path model made keyboard-first: `⌫` moves the
//! cursor up the path and `⏎` back down it, so the part below the cursor
//! is remembered until the cursor moves sideways; where the path ends at
//! the cursor, `⏎` takes the folder's largest child, the first the siblings
//! pane lists. The visible root, the third part of the model, is the zoom's
//! ([`crate::zoom`]).
//!
//! The largest is the one the folder counts the most bytes for, as the map
//! weighs its tiles and `tree` sorts its rows: a file whose bytes are
//! charged at another hard link or clone counts as empty. Equals go by
//! their names, files and folders alike ([`largest_first`]).
//!
//! A folder's children are read as the queries read them: its files are
//! the ids after it up to `files_end`, and its subfolders one query on the
//! index's `dirs` (`TreeView::child_dirs`), so descending reads the folder
//! descended into and nothing under it.

use std::cmp::{Ordering, Reverse};

use duscope_core::query::{Node, SizeKind, TreeView, children};
#[cfg(test)]
use duscope_core::query::{SortKey, sort_siblings_by};

/// The selected path and the cursor on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// From the scan's root (0) down to the item, each the parent of the
    /// next: the entry at index `d` is at depth `d`.
    ids: Vec<u32>,
    /// The cursor's index in `ids`: its depth.
    at: usize,
}

impl Default for Path {
    /// The root alone, the cursor on it.
    fn default() -> Path {
        Path {
            ids: vec![0],
            at: 0,
        }
    }
}

impl Path {
    /// The path the viewer opens on: down from the root through the
    /// largest child at every level to the largest file, the cursor on it.
    #[must_use]
    pub fn largest(view: &dyn TreeView, size: SizeKind) -> Path {
        let mut path = Path::default();
        if !view.is_empty() {
            while path.down(view, size) {}
        }
        path
    }

    /// The path from the root to `id`, the cursor on `id`.
    #[must_use]
    pub fn to(view: &dyn TreeView, id: u32) -> Path {
        let mut ids = vec![id];
        let mut at = id;
        while at != 0 {
            let parent = view.node(at).parent;
            // A view's root is its own parent; an entry an index could not
            // read is a child of the root.
            if parent >= at {
                break;
            }
            ids.push(parent);
            at = parent;
        }
        if ids.last() != Some(&0) {
            ids.push(0);
        }
        ids.reverse();
        let at = ids.len() - 1;
        Path { ids, at }
    }

    /// The entry under the cursor.
    #[must_use]
    pub fn cursor(&self) -> u32 {
        self.ids[self.at]
    }

    /// The cursor depth.
    #[cfg(test)]
    pub fn depth(&self) -> usize {
        self.at
    }

    /// The path, root first, down to the item.
    #[cfg(test)]
    pub fn ids(&self) -> &[u32] {
        &self.ids
    }

    /// The cursor's ancestors, root first.
    #[must_use]
    pub fn ancestors(&self) -> &[u32] {
        &self.ids[..self.at]
    }

    /// The cursor's parent; `None` on the root.
    #[must_use]
    pub fn parent(&self) -> Option<u32> {
        self.at.checked_sub(1).map(|i| self.ids[i])
    }

    /// Moves the cursor up to its parent, remembering the path below;
    /// false on the root.
    pub fn up(&mut self) -> bool {
        if self.at == 0 {
            return false;
        }
        self.at -= 1;
        true
    }

    /// Moves the cursor down: along the path where it goes on below the
    /// cursor, else to the largest child of the folder under the cursor;
    /// false on a file or an empty folder.
    pub fn down(&mut self, view: &dyn TreeView, size: SizeKind) -> bool {
        if self.at + 1 < self.ids.len() {
            self.at += 1;
            return true;
        }
        match largest_child(view, self.cursor(), size) {
            Some(child) => {
                self.ids.push(child);
                self.at += 1;
                true
            }
            None => false,
        }
    }

    /// Puts the cursor on `id`, one of its siblings or itself: the path
    /// then ends there.
    pub fn select(&mut self, id: u32) {
        self.ids.truncate(self.at);
        self.ids.push(id);
    }

    /// Puts the cursor on `id`, anywhere in the scan: on the path where
    /// `id` is on it (the path below kept), else on a new path to `id`.
    pub fn jump(&mut self, view: &dyn TreeView, id: u32) {
        let depth = view.node(id).depth as usize;
        if self.ids.get(depth) == Some(&id) {
            self.at = depth;
        } else {
            *self = Path::to(view, id);
        }
    }
}

/// The children of `dir` as `tree` orders them, by the same call, as the
/// siblings pane lists them without a mask; none for a file. The viewer
/// reads them through [`crate::views::Viewing::listed`], which keeps them;
/// the tests check its order against this.
#[cfg(test)]
#[must_use]
pub fn siblings(view: &dyn TreeView, dir: u32, size: SizeKind) -> Vec<u32> {
    let node = view.node(dir);
    if !node.is_dir() {
        return Vec::new();
    }
    let mut kids: Vec<u32> = children(view, &node).collect();
    sort_siblings_by(view, &mut kids, SortKey::Size, false, |n| n.counted(size));
    kids
}

/// Sorts `kids`, children of one folder in id order, each with the bytes
/// the folder counts for it, as `tree` sorts them: the most bytes first,
/// equals by their names' bytes. `files_end` is the folder's last own file.
///
/// A scan numbers a folder's files in the order of their names, then its
/// subfolders in theirs, so equals of one kind stand in order as they are,
/// and names are read only where files and folders tie.
pub fn largest_first(view: &dyn TreeView, files_end: u32, kids: &mut [(u32, u64)]) {
    // Stable: equals keep the order of their ids, the files first.
    kids.sort_by_key(|&(_, bytes)| Reverse(bytes));
    for equals in kids.chunk_by_mut(|a, b| a.1 == b.1) {
        let files = equals.partition_point(|&(id, _)| id <= files_end);
        if files > 0 && files < equals.len() {
            let merged = by_name(view, &equals[..files], &equals[files..]);
            equals.copy_from_slice(&merged);
        }
    }
}

/// `files` and `folders` of one folder, each in the order of their names,
/// as one list in that order. Each of the fewer kind is looked up among the
/// others from where the one before it went, in steps that double and then
/// halve: some twenty to forty names read for one among a million, and a few
/// for each entry where the two are as many.
fn by_name(view: &dyn TreeView, files: &[(u32, u64)], folders: &[(u32, u64)]) -> Vec<(u32, u64)> {
    let (few, mut rest) = if folders.len() < files.len() {
        (folders, files)
    } else {
        (files, folders)
    };
    let mut out = Vec::with_capacity(files.len() + folders.len());
    for &kid in few {
        let name = view.name(kid.0);
        let before = |&(other, _): &(u32, u64)| view.name(other) < name;
        let mut reach = 1;
        while rest.get(reach - 1).is_some_and(before) {
            reach *= 2;
        }
        // Those before half the reach were passed on the way.
        let (from, to) = (reach / 2, rest.len().min(reach));
        let (ahead, after) = rest.split_at(from + rest[from..to].partition_point(before));
        out.extend_from_slice(ahead);
        out.push(kid);
        rest = after;
    }
    out.extend_from_slice(rest);
    out
}

/// The first of a folder's children in [`largest_first`]'s order, found as
/// they are read: the first of the largest files and of the largest
/// folders, each with its bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct Largest {
    file: Option<(u32, u64)>,
    folder: Option<(u32, u64)>,
}

impl Largest {
    /// Takes in `kid`, the next child in id order, by what its folder
    /// counts for it in `size`.
    pub fn read(&mut self, kid: &Node, size: SizeKind) {
        let largest = if kid.is_dir() {
            &mut self.folder
        } else {
            &mut self.file
        };
        let bytes = kid.counted(size);
        if largest.is_none_or(|(_, most)| bytes > most) {
            *largest = Some((kid.id, bytes));
        }
    }

    /// The largest of those read; `None` of none. Two names are read where
    /// a file and a folder tie.
    #[must_use]
    pub fn id(self, view: &dyn TreeView) -> Option<u32> {
        let (Some((file, file_bytes)), Some((folder, folder_bytes))) = (self.file, self.folder)
        else {
            return self.file.or(self.folder).map(|(id, _)| id);
        };
        let first = folder_bytes
            .cmp(&file_bytes)
            .then_with(|| view.name(file).cmp(&view.name(folder)));
        Some(if first == Ordering::Greater {
            folder
        } else {
            file
        })
    }
}

/// The largest child of `dir` by what it counts in `size`, the first of
/// [`largest_first`]'s order; `None` for a file or an empty folder.
#[must_use]
pub fn largest_child(view: &dyn TreeView, dir: u32, size: SizeKind) -> Option<u32> {
    let node = view.node(dir);
    if !node.is_dir() {
        return None;
    }
    let mut largest = Largest::default();
    for id in children(view, &node) {
        largest.read(&view.node(id), size);
    }
    largest.id(view)
}
