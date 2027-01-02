//! A class's largest files, kept while `by-type` reads the files of a
//! tree: ranked by the bytes each counts, down, then by path.
//!
//! A scan may hold hundreds of thousands of files of one size, which only
//! their paths order, and a path costs many times what a file's row does.
//! So the files that tie with the least one kept are put in order a few at
//! a time, and the last of those that stay is the [`Bar`] the files to come
//! are held to. Ids say where a path lies: they run in pre-order, a
//! directory's own files before its subdirectories, each in the order of
//! their names (`docs/index-format.md`, Ids). One file that ranks after the
//! bar so speaks for the ids that follow it, up to the end of its
//! directory's files, of its directory or of one further up
//! ([`Bar::place`]), and the files read from those are dropped by their ids
//! alone.

use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};

use super::super::ties::{self, Spell, Speller};
use super::super::{Best, TreeView};
use super::Examples;

/// The fewest files that tie with the least one kept, beside those kept,
/// before they are put in order.
const ROOM: usize = 32;

/// A class's largest files: each one's id and the bytes it counts.
pub(super) struct Largest {
    examples: usize,
    best: Best<Reverse<u64>, (u32, u64)>,
    /// How many files may tie with the least one kept, beside those kept,
    /// before they are put in order. It doubles each time, so that all the
    /// files of a scan are put in order a few times at most, each time with
    /// a climb to the root, however deep their directories.
    room: usize,
    bar: Option<Bar>,
    /// The files kept, in order, while none came since they were put so.
    settled: Vec<(u32, u64)>,
}

impl Largest {
    /// Keeps the `examples` largest.
    pub(super) fn new(examples: usize) -> Largest {
        Largest {
            examples,
            best: Best::new(examples, false),
            room: ROOM.max(examples),
            bar: None,
            settled: Vec::new(),
        }
    }

    /// Offers file `id` of `view`, which counts `size` bytes.
    pub(super) fn offer(&mut self, view: &(impl TreeView + ?Sized), size: u64, id: u32) {
        if let Some(&Reverse(least)) = self.best.worst()
            && (size < least || (size == least && self.passed(view, size, id).is_some()))
        {
            return;
        }
        self.settled.clear();
        self.best.offer(Reverse(size), u64::from(id), (id, size));
        if self.best.tied() > self.room {
            self.room = self.room.saturating_mul(2);
            self.settle(view);
        }
    }

    /// The last of the ids from `id` on whose files, where they count
    /// `size` bytes, the least any file kept counts, all rank after those
    /// kept; `None` where `id`'s own may not.
    pub(super) fn passed(
        &mut self,
        view: &(impl TreeView + ?Sized),
        size: u64,
        id: u32,
    ) -> Option<u32> {
        let bar = self.bar.as_mut().filter(|bar| bar.size == size)?;
        bar.passed(view, id)
    }

    /// Puts the files kept in order, drops those past the `examples`
    /// largest, and holds the files to come to the last one that stays.
    pub(super) fn settle(&mut self, view: &(impl TreeView + ?Sized)) {
        if self.best.worst().is_none() {
            return;
        }
        let best = std::mem::replace(&mut self.best, Best::new(self.examples, false));
        let files = in_order(best, view);
        if let Some(&(id, size)) = files.last() {
            self.bar = Bar::new(view, id, size, self.bar.take());
        }
        for &(id, size) in &files {
            self.best.offer(Reverse(size), u64::from(id), (id, size));
        }
        self.settled = files;
    }

    /// The files kept, in order: the bytes each counts, and its id.
    pub(super) fn into_rows(self, view: &(impl TreeView + ?Sized)) -> Vec<(u64, u32)> {
        let files = if self.settled.is_empty() {
            in_order(self.best, view)
        } else {
            self.settled
        };
        files.into_iter().map(|(id, size)| (size, id)).collect()
    }
}

/// The files `best` keeps, in order.
fn in_order(
    best: Best<Reverse<u64>, (u32, u64)>,
    view: &(impl TreeView + ?Sized),
) -> Vec<(u32, u64)> {
    #[cfg(test)]
    super::tests::ORDERED.set(super::tests::ORDERED.get() + best.held());
    let speller = RefCell::new(Speller::new(Spell::Rel));
    best.into_rows(&Examples(ties::Ids {
        view,
        speller: &speller,
        top: 0,
    }))
}

/// A directory above the [`Bar`]'s file: its id, that of its last own file
/// (its own when it has none) and the last of its subtree.
#[derive(Debug, Clone, Copy)]
struct Above {
    id: u32,
    files_end: u32,
    last: u32,
}

/// Ids in a row whose files all rank after the bar's, or may all rank
/// before it.
#[derive(Debug, Clone, Copy)]
struct Side {
    first: u32,
    last: u32,
    after: bool,
}

/// The last in path order of the files kept of the least size kept: where
/// its path lies says which files of its size to come rank after it. Once
/// larger files take the places of some beside it, or more of its size come
/// that rank before it, the last kept is another, before it, and what ranks
/// after it ranks after that one.
#[derive(Debug)]
struct Bar {
    id: u32,
    size: u64,
    /// The directories above it, from the root down.
    above: Vec<Above>,
    /// The ids the last file held to it spoke for.
    side: Option<Side>,
    /// The last directory met that ranks whole after the bar, its parent
    /// first, which is above the bar too.
    lost: Option<(u32, u32)>,
}

impl Bar {
    /// The bar at file `id`, of `size` bytes, in place of `old`; `None`
    /// where a damaged row ends the climb from it, and no file is held to
    /// it.
    fn new(view: &(impl TreeView + ?Sized), id: u32, size: u64, old: Option<Bar>) -> Option<Bar> {
        let mut above = Vec::new();
        let (mut at, mut node) = (id, view.node(id));
        while at != 0 {
            let parent = node.parent;
            if parent >= at {
                return None;
            }
            node = view.node(parent);
            above.push(Above {
                id: parent,
                files_end: node.files_end,
                last: node.last_id,
            });
            at = parent;
        }
        above.reverse();
        let mut bar = Bar {
            id,
            size,
            above,
            side: None,
            lost: None,
        };
        // What ranks after the old bar of this size ranks after this one.
        if let Some(old) = old.filter(|old| old.size == size) {
            bar.side = old.side.filter(|side| side.after);
            bar.lost = old.lost;
        }
        Some(bar)
    }

    /// The last of the ids from `id` on whose files all rank after the bar,
    /// those of its size; `None` where `id`'s own may not.
    fn passed(&mut self, view: &(impl TreeView + ?Sized), id: u32) -> Option<u32> {
        let side = match self.side {
            Some(side) if side.first <= id && id <= side.last => side,
            _ => {
                let (last, after) = self.place(view, id).unwrap_or((id, false));
                *self.side.insert(Side {
                    first: id,
                    last,
                    after,
                })
            }
        };
        side.after.then_some(side.last)
    }

    /// Whether the path of file `id` ranks after the bar's, and the last id
    /// it speaks for; `None` where a damaged row leaves it open.
    ///
    /// The two paths are one down to the deepest directory above both, and
    /// part there, each at a name: a file's own, or a subdirectory's, which
    /// a `/` follows. With that directory's entries in the order of their
    /// names:
    /// - after one of its own files that ranks after the bar, so do the
    ///   rest of them;
    /// - a subdirectory ranks whole, before the bar or after it;
    /// - after a subdirectory `b` that ranks after the bar, a later one `c`
    ///   ranks before it only where `c`'s name begins with `b`'s (`a-b/`
    ///   comes before `a.txt`, and `a/` after), as the names that do come
    ///   one after another: past the first that does not, no later one
    ///   ranks before the bar. Nor does any where the bar lies below a
    ///   subdirectory `s` before `b`: a name between `s` and a later one
    ///   that begins with `s` and a byte before `/` begins so itself.
    fn place(&mut self, view: &(impl TreeView + ?Sized), id: u32) -> Option<(u32, bool)> {
        let level = self
            .above
            .partition_point(|dir| dir.id < id && id <= dir.last);
        let dir = *self.above.get(level.checked_sub(1)?)?;
        let (bar, below) = match self.above.get(level) {
            Some(next) => (next.id, true),
            None => (self.id, false),
        };
        let own = id <= dir.files_end;
        let (at, last) = if own {
            // Nothing held a saved scan's `files_end` to its rows before
            // this, in a walk or where a rule's directory lies above the
            // root.
            let held = |file: u32| view.node(file).parent == dir.id;
            if !held(id) || !held(dir.files_end) {
                return None;
            }
            (id, dir.files_end)
        } else {
            subdir_above(view, dir.id, id)?
        };
        let name = view.name(at);
        match ties::parted(Some((&name, !own)), Some((&view.name(bar), below)))? {
            Ordering::Equal => None,
            Ordering::Less => Some((if own { id } else { last }, false)),
            Ordering::Greater if own => Some((last, true)),
            Ordering::Greater => {
                let apart = |lost: u32| lost < at && !name.starts_with(&view.name(lost));
                let rest = (below && bar < at)
                    || self
                        .lost
                        .is_some_and(|(parent, lost)| parent == dir.id && apart(lost));
                self.lost = Some((dir.id, at));
                Some((if rest { dir.last } else { last }, true))
            }
        }
    }
}

/// The subdirectory of `dir` above entry `id`, and the last id of its
/// subtree; `None` where a damaged row ends the climb to it.
fn subdir_above(view: &(impl TreeView + ?Sized), dir: u32, id: u32) -> Option<(u32, u32)> {
    let (mut at, mut node) = (id, view.node(id));
    while node.parent != dir {
        if node.parent >= at || node.parent < dir {
            return None;
        }
        at = node.parent;
        node = view.node(at);
    }
    (at < id && id <= node.last_id).then_some((at, node.last_id))
}
