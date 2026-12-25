//! Orders the rows of a ranking whose keys tie by their paths without
//! spelling each path whole, and spells the paths of rows listed one after
//! another from what they share.
//!
//! Two paths are one down to the deepest directory both rows lie below;
//! below it one name of each decides between them, as among siblings
//! ([`super::sort_siblings`]). That name is the row's own, or that of the
//! directory below the shared one that holds it. Only a damaged scan's
//! names (empty, holding a `/`, or one name twice in a directory) leave the
//! two names undecided, and then both paths are spelled whole. The rows are
//! taken in the order of their places in the tree ([`Cursor`]), so that a
//! directory above many of them is climbed once for all, and each row kept
//! holds the ids of the directories above it, shared with the rows kept
//! beside it, until it is listed or dropped.

use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::os::unix::ffi::OsStrExt;
use std::rc::Rc;

use super::{Node, TreeView};

/// How a path is spelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spell {
    /// Relative to the root, as [`TreeView::path`] spells it: the names
    /// joined by `/`, with none before the first name of a path still
    /// empty.
    Rel,
    /// Absolute, as the caches pass spells it: the root's path, then each
    /// name after a `/` unless the path so far ends in one.
    Abs,
}

/// A directory on the path a [`Speller`] spelled last.
#[derive(Debug, Clone, Copy)]
struct Link {
    id: u32,
    /// Its path's length.
    len: usize,
    /// Whether a name on its path is empty.
    blank: bool,
}

/// Spells the paths of one view, each from where it parts from the last
/// one: the directories on the path spelled last are kept, each with its
/// path's length, so that the next path climbs only to the deepest of
/// them above it, and copies the rest of its names. Rows spelled in their
/// order in the tree, or in the order of their paths, share their climbs.
/// Each path is returned at its exact length.
#[derive(Debug, Clone)]
pub(crate) struct Speller {
    spell: Spell,
    /// The directories of the last path, from the root down; empty before
    /// the first.
    chain: Vec<Link>,
    /// The last path.
    buf: Vec<u8>,
}

impl Speller {
    /// A speller of `spell`'s paths.
    pub(crate) fn new(spell: Spell) -> Speller {
        Speller {
            spell,
            chain: Vec::new(),
            buf: Vec::new(),
        }
    }

    /// The path of `id` of `view`.
    pub(crate) fn spell(&mut self, view: &(impl TreeView + ?Sized), id: u32) -> Vec<u8> {
        if self.chain.is_empty() {
            self.buf.clear();
            if self.spell == Spell::Abs {
                self.buf
                    .extend_from_slice(view.root_path().as_os_str().as_bytes());
            }
            self.chain.push(Link {
                id: 0,
                len: self.buf.len(),
                blank: false,
            });
        }
        // Up to the deepest directory of the last path: ids grow down a
        // path, so the chain is sorted. The names read on the way, from the
        // row up, one after another, and each one's id and length. On a
        // saved scan each step is held to the layout, as a path's is
        // ([`super::climbed`]).
        let saved = view.as_index().is_some();
        let mut names: Vec<u8> = Vec::new();
        let mut climbed: Vec<(u32, usize)> = Vec::new();
        let mut at = id;
        let mut node = None;
        let shared = loop {
            if let Ok(shared) = self.chain.binary_search_by_key(&at, |link| link.id) {
                break shared;
            }
            let name = view.name(at);
            names.extend_from_slice(&name);
            climbed.push((at, name.len()));
            let child = node.take().unwrap_or_else(|| view.node(at));
            // A parent at or after its child is a damaged row, which the
            // view reports: the path is the view's own.
            if child.parent >= at {
                return self.whole(view, id);
            }
            if saved {
                node = Some(super::climbed(view, at, &child));
            }
            at = child.parent;
        };
        self.chain.truncate(shared + 1);
        let Some(&Link { len, mut blank, .. }) = self.chain.last() else {
            return self.whole(view, id);
        };
        self.buf.truncate(len);
        let mut end = names.len();
        for &(at, name_len) in climbed.iter().rev() {
            let start = end.saturating_sub(name_len);
            let name = names.get(start..end).unwrap_or_default();
            end = start;
            let slash = match self.spell {
                Spell::Rel => !self.buf.is_empty(),
                Spell::Abs => self.buf.last() != Some(&b'/'),
            };
            if slash {
                self.buf.push(b'/');
            }
            self.buf.extend_from_slice(name);
            blank |= name.is_empty();
            self.chain.push(Link {
                id: at,
                len: self.buf.len(),
                blank,
            });
        }
        // A path with an empty name, which only a damaged scan holds, is
        // spelled as the view spells it.
        if blank && self.spell == Spell::Rel {
            return view.path(id);
        }
        self.buf.clone()
    }

    /// The length of the path of `id`, a directory on the path spelled
    /// last, if it is one: that path's first bytes are its.
    pub(crate) fn above_len(&self, id: u32) -> Option<usize> {
        let at = self.chain.binary_search_by_key(&id, |link| link.id).ok()?;
        let link = self.chain.get(at)?;
        if link.blank && self.spell == Spell::Rel {
            return None;
        }
        (link.len <= self.buf.len()).then_some(link.len)
    }

    /// The path of `id`, spelled whole.
    fn whole(&self, view: &(impl TreeView + ?Sized), id: u32) -> Vec<u8> {
        match self.spell {
            Spell::Rel => view.path(id),
            Spell::Abs => super::caches::spelled(view, id),
        }
    }
}

/// The [`Speller`] a list's rows share as they are built, one at a time,
/// in the list's order, each from the view the list was ranked on. Lists
/// compare equal whatever their spellers hold; a copy starts afresh.
#[derive(Debug)]
pub(crate) struct Shared(RefCell<Speller>);

impl Shared {
    /// A speller of `spell`'s paths.
    pub(crate) fn new(spell: Spell) -> Shared {
        Shared(RefCell::new(Speller::new(spell)))
    }

    /// The path of `id` of `view`.
    pub(crate) fn spell(&self, view: &(impl TreeView + ?Sized), id: u32) -> Vec<u8> {
        self.0.borrow_mut().spell(view, id)
    }
}

impl Clone for Shared {
    fn clone(&self) -> Shared {
        Shared::new(self.0.borrow().spell)
    }
}

impl Default for Shared {
    fn default() -> Shared {
        Shared::new(Spell::Rel)
    }
}

impl PartialEq for Shared {
    fn eq(&self, _: &Shared) -> bool {
        true
    }
}

impl Eq for Shared {}

/// Where a row's path is, in the trees a ranking's order climbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// In no tree: [`Places::decide`] orders it against every row.
    Apart,
    /// Entry `id` of tree `tree`.
    Node { tree: u8, id: u32 },
    /// A name, [`Places::leaf_name`]'s, below entry `under` of tree
    /// `tree`, which no entry of that tree holds: a row `diff` found
    /// removed, below the new scan's directory at its parent's path.
    Leaf { tree: u8, under: u32 },
}

impl Place {
    /// The order rows are taken in: those apart first, then by tree, and
    /// in each by where their climbs start, so that the rows below a
    /// directory come one after another.
    pub(crate) fn taken(self) -> (u8, u8, u32) {
        match self {
            Place::Apart => (0, 0, 0),
            Place::Node { tree, id } => (1, tree, id),
            Place::Leaf { tree, under } => (1, tree, under),
        }
    }

    fn tree(self) -> Option<u8> {
        match self {
            Place::Apart => None,
            Place::Node { tree, .. } | Place::Leaf { tree, .. } => Some(tree),
        }
    }

    /// The entry itself, unless a leaf.
    fn entry(self) -> Option<u32> {
        match self {
            Place::Node { id, .. } => Some(id),
            Place::Apart | Place::Leaf { .. } => None,
        }
    }
}

/// What orders two rows' paths before their places in a tree do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decided {
    /// Their paths are in this order.
    Order(Ordering),
    /// Their places in one tree order them.
    Tree,
    /// Only their paths, spelled whole, do.
    Spell,
}

/// The rows a ranking orders by path: where each one's path is, what
/// orders two of them before their places do, and how a path is spelled
/// whole.
pub(crate) trait Places {
    /// A row.
    type Row;
    /// A row's path, spelled whole.
    type Path: Ord;
    /// Where `row`'s path is.
    fn place(&self, row: &Self::Row) -> Place;
    /// What orders the paths of `a` and `b`; [`Decided::Order`] for one
    /// apart, [`Decided::Tree`] for two of one tree whose places, with
    /// their names, order them as their paths.
    fn decide(&self, a: &Self::Row, b: &Self::Row) -> Decided;
    /// Entry `id` of tree `tree`.
    fn node(&self, tree: u8, id: u32) -> Node;
    /// The name of entry `id` of tree `tree`.
    fn name(&self, tree: u8, id: u32) -> Cow<'_, [u8]>;
    /// The name of a [`Place::Leaf`] row.
    fn leaf_name(&self, row: &Self::Row) -> Cow<'_, [u8]>;
    /// `row`'s path, spelled whole.
    fn spell(&self, row: &Self::Row) -> Self::Path;
    /// The directory of tree `tree` that every row's place lies below (or
    /// is): their paths are one down to it, so a climb from a row stops
    /// there. The root, unless the rows are of one directory's.
    fn top(&self, _tree: u8) -> u32 {
        0
    }
}

/// The ids of a view, as a ranking of its entries places them, each path
/// spelled by `speller`: entries below `top`, the root or a directory
/// that holds every one of them.
pub(crate) struct Ids<'a, V: TreeView + ?Sized> {
    pub(crate) view: &'a V,
    pub(crate) speller: &'a RefCell<Speller>,
    pub(crate) top: u32,
}

impl<V: TreeView + ?Sized> Places for Ids<'_, V> {
    type Row = u32;
    type Path = Vec<u8>;

    fn place(&self, &id: &u32) -> Place {
        Place::Node { tree: 0, id }
    }

    fn decide(&self, _: &u32, _: &u32) -> Decided {
        Decided::Tree
    }

    fn node(&self, _: u8, id: u32) -> Node {
        self.view.node(id)
    }

    fn name(&self, _: u8, id: u32) -> Cow<'_, [u8]> {
        self.view.name(id)
    }

    fn leaf_name(&self, _: &u32) -> Cow<'_, [u8]> {
        Cow::Borrowed(&[])
    }

    fn spell(&self, &id: &u32) -> Vec<u8> {
        self.speller.borrow_mut().spell(self.view, id)
    }

    fn top(&self, _: u8) -> u32 {
        self.top
    }
}

/// Hands `each` the first `left` of `rows`, rows of one key of which only
/// some are listed, in the order of their paths (from the last when
/// `reversed`), and rows of one path in the order of their `seq`; each
/// with its path when it was spelled whole.
///
/// The first `left` so far are kept in a heap whose top is the worst of
/// them, and each row is placed against it from the directory they share
/// down, by a name of each. (The rows of a key listed whole are sorted by
/// their paths once those are spelled: [`super::Listing`].)
pub(crate) fn order<P: Places + ?Sized>(
    places: &P,
    mut rows: Vec<(u64, P::Row)>,
    left: usize,
    reversed: bool,
    mut each: impl FnMut(Option<P::Path>, P::Row),
) {
    if left == 0 {
        return;
    }
    rows.sort_by_key(|(seq, row)| (places.place(row).taken(), *seq));
    let mut cursor = Cursor::default();
    let mut kept: BinaryHeap<Tie<'_, P>> = BinaryHeap::new();
    for (seq, row) in rows {
        let place = places.place(&row);
        let tie = Tie {
            places,
            reversed,
            seq,
            chain: cursor.chain(places, place),
            row,
            place,
            name: OnceCell::new(),
            below: RefCell::new(None),
            path: OnceCell::new(),
        };
        if kept.len() < left {
            kept.push(tie);
        } else if let Some(mut worst) = kept.peek_mut()
            && tie < *worst
        {
            *worst = tie;
        }
    }
    for tie in kept.into_sorted_vec() {
        each(tie.path.into_inner(), tie.row);
    }
}

/// The ids of the directories above a row's place, from its tree's top
/// down (for a leaf, down to its `under`): the first `len` of `ids`, which
/// rows taken one after another share.
#[derive(Debug, Clone)]
struct Chain {
    ids: Rc<RefCell<Vec<u32>>>,
    len: usize,
}

/// The directories above the row taken last, from the tree's top down,
/// each with the last id of its subtree: the next row, taken in the order
/// of their places, climbs only to the deepest of them above it, so that
/// each directory is read once for all the rows below it, and none above
/// the top.
#[derive(Debug, Default)]
struct Cursor {
    tree: Option<u8>,
    ids: Rc<RefCell<Vec<u32>>>,
    lasts: Vec<u32>,
    len: usize,
    /// The longest chain handed out of `ids`: the rows that hold it read
    /// that many of its ids.
    held: usize,
}

impl Cursor {
    /// The chain of a row at `place`; none for a row apart, or one whose
    /// climb met a damaged row.
    fn chain<P: Places + ?Sized>(&mut self, places: &P, place: Place) -> Option<Chain> {
        let (tree, to) = match place {
            Place::Apart => return None,
            Place::Node { tree, id } if id == places.top(tree) => (tree, None),
            Place::Node { tree, id } => {
                let parent = places.node(tree, id).parent;
                if parent >= id {
                    return None;
                }
                (tree, Some(parent))
            }
            Place::Leaf { tree, under } => (tree, Some(under)),
        };
        if self.tree != Some(tree) {
            self.tree = Some(tree);
            self.cut(0);
        }
        if !self.reach(places, tree, to) {
            return None;
        }
        self.held = self.held.max(self.len);
        Some(Chain {
            ids: Rc::clone(&self.ids),
            len: self.len,
        })
    }

    /// Makes the cursor the directories from the tree's top
    /// ([`Places::top`]) down to `to` (none, for the top's own row); false
    /// where the climb met a damaged row, or passed the top without
    /// meeting it, which only a damaged scan's rows do.
    fn reach<P: Places + ?Sized>(&mut self, places: &P, tree: u8, to: Option<u32>) -> bool {
        let Some(to) = to else {
            self.cut(0);
            return true;
        };
        // The directories whose subtrees hold `to` stay.
        let mut keep = self.len;
        {
            let ids = self.ids.borrow();
            while keep > 0 {
                let (Some(&id), Some(&last)) = (ids.get(keep - 1), self.lasts.get(keep - 1)) else {
                    break;
                };
                if id <= to && to <= last {
                    break;
                }
                keep -= 1;
            }
        }
        // Where a climb stops: the directory every row lies below.
        let stop = places.top(tree);
        let mut climbed: Vec<(u32, u32)> = Vec::new();
        let mut at = to;
        loop {
            if keep > 0 {
                let top = self.ids.borrow().get(keep - 1).copied();
                match top {
                    Some(top) if top == at => break,
                    Some(top) if at < top => {
                        keep -= 1;
                        continue;
                    }
                    _ => {}
                }
            }
            // Ids grow down a path: a climb past the top is not below it.
            if at < stop {
                self.cut(keep);
                return false;
            }
            let node = places.node(tree, at);
            climbed.push((at, node.last_id));
            if at == stop {
                break;
            }
            if node.parent >= at {
                self.cut(keep);
                return false;
            }
            at = node.parent;
        }
        self.cut(keep);
        for &(id, last) in climbed.iter().rev() {
            self.push(id, last);
        }
        true
    }

    fn cut(&mut self, len: usize) {
        self.len = len;
        self.lasts.truncate(len);
    }

    fn push(&mut self, id: u32, last: u32) {
        let at = self.len;
        #[cfg(test)]
        wrote(1);
        // A row held reads the id this one replaces: the ids above it
        // are copied, and the rows held keep theirs.
        if self.held > at && Rc::strong_count(&self.ids) > 1 {
            #[cfg(test)]
            wrote(at);
            let above: Vec<u32> = self.ids.borrow().iter().take(at).copied().collect();
            self.ids = Rc::new(RefCell::new(above));
            self.held = 0;
        }
        {
            let mut ids = self.ids.borrow_mut();
            ids.truncate(at);
            ids.push(id);
        }
        self.lasts.push(last);
        self.len += 1;
    }
}

/// A row of a key that others share, placed among them.
struct Tie<'p, P: Places + ?Sized> {
    places: &'p P,
    reversed: bool,
    seq: u64,
    row: P::Row,
    place: Place,
    chain: Option<Chain>,
    /// Its own name, read once.
    name: OnceCell<Rc<[u8]>>,
    /// The directory below the one it shares with the row it was placed
    /// against last, and its name: the next row it meets below that one
    /// reads it no more.
    below: RefCell<Option<(u32, Rc<[u8]>)>>,
    /// Its path, spelled whole where its place could not order it.
    path: OnceCell<P::Path>,
}

/// What a path holds below a directory it shares with another.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// The directory below it, above the row's place.
    Below(u32),
    /// The row's own name.
    Own,
    /// Nothing: the path ends there.
    End,
}

impl<P: Places + ?Sized> Tie<'_, P> {
    fn spelled(&self) -> &P::Path {
        self.path.get_or_init(|| self.places.spell(&self.row))
    }

    fn own_name(&self) -> Rc<[u8]> {
        let name = self.name.get_or_init(|| match self.place {
            Place::Node { tree, id } => Rc::from(self.places.name(tree, id).as_ref()),
            Place::Leaf { .. } => Rc::from(self.places.leaf_name(&self.row).as_ref()),
            Place::Apart => Rc::from(&[][..]),
        });
        Rc::clone(name)
    }

    /// The name of `id` of `tree`, a directory above the row.
    fn below_name(&self, tree: u8, id: u32) -> Rc<[u8]> {
        let mut below = self.below.borrow_mut();
        if let Some((at, name)) = below.as_ref()
            && *at == id
        {
            return Rc::clone(name);
        }
        let name: Rc<[u8]> = Rc::from(self.places.name(tree, id).as_ref());
        *below = Some((id, Rc::clone(&name)));
        name
    }

    /// How the paths of `self` and `other` compare, from the last when
    /// reversed.
    fn paths(&self, other: &Self) -> Ordering {
        let order = match self.places.decide(&self.row, &other.row) {
            Decided::Order(order) => Some(order),
            Decided::Tree => self.in_tree(other),
            Decided::Spell => None,
        };
        let order = order.unwrap_or_else(|| self.spelled().cmp(other.spelled()));
        if self.reversed {
            order.reverse()
        } else {
            order
        }
    }

    /// How the paths of `self` and `other`, two places of one tree,
    /// compare: below the deepest directory both lie below, by a name of
    /// each; `None` where those names do not decide.
    fn in_tree(&self, other: &Self) -> Option<Ordering> {
        let (a, b) = (self.chain.as_ref()?, other.chain.as_ref()?);
        let tree = self.place.tree()?;
        if other.place.tree() != Some(tree) {
            return None;
        }
        let (a_ids, b_ids) = (a.ids.borrow(), b.ids.borrow());
        let (a_up, b_up) = (a_ids.get(..a.len)?, b_ids.get(..b.len)?);
        let shortest = a_up.len().min(b_up.len());
        // Two chains agree down to the deepest directory they share, and
        // part below it; chains of one buffer are both its first ids.
        let mut shared = shortest;
        if !Rc::ptr_eq(&a.ids, &b.ids) {
            let mut from = 0;
            while from < shared {
                let mid = from + (shared - from) / 2;
                if a_up.get(mid) == b_up.get(mid) {
                    from = mid + 1;
                } else {
                    shared = mid;
                }
            }
        }
        if shared == shortest {
            // One chain holds the other: the row at the shorter one's end
            // is the other's directory there, or beside it.
            let (a_own, b_own) = (self.place.entry(), other.place.entry());
            let one = match a_up.len().cmp(&b_up.len()) {
                Ordering::Less => a_own.is_some() && a_own == b_up.get(shortest).copied(),
                Ordering::Greater => b_own.is_some() && b_own == a_up.get(shortest).copied(),
                Ordering::Equal => a_own.is_some() && a_own == b_own,
            };
            if one {
                shared += 1;
            }
        }
        let step = |up: &[u32]| match up.get(shared) {
            Some(&id) => Step::Below(id),
            None if shared == up.len() => Step::Own,
            None => Step::End,
        };
        let (a_step, b_step) = (step(a_up), step(b_up));
        let a_name = self.token(tree, a_step);
        let b_name = other.token(tree, b_step);
        parted(
            a_name.as_ref().map(|(name, on)| (name.as_ref(), *on)),
            b_name.as_ref().map(|(name, on)| (name.as_ref(), *on)),
        )
    }

    /// The name `step` reads, and whether the path goes on below it.
    fn token(&self, tree: u8, step: Step) -> Option<(Rc<[u8]>, bool)> {
        match step {
            Step::Below(id) => Some((self.below_name(tree, id), true)),
            Step::Own => Some((self.own_name(), false)),
            Step::End => None,
        }
    }
}

/// How two paths compare that are one down to a directory and go on below
/// it with `a` and `b`: each a name, and whether the path goes on below it
/// (a `/` follows it), or `None` where the path ends at the directory.
/// `None` where a name is empty or holds a `/`, or both are one name and
/// both paths go on below it: one name each does not decide.
fn parted(a: Option<(&[u8], bool)>, b: Option<(&[u8], bool)>) -> Option<Ordering> {
    let plain = |name: &[u8]| !name.is_empty() && !name.contains(&b'/');
    match (a, b) {
        (None, None) => Some(Ordering::Equal),
        (None, Some((name, _))) => plain(name).then_some(Ordering::Less),
        (Some((name, _)), None) => plain(name).then_some(Ordering::Greater),
        (Some((first, first_on)), Some((second, second_on))) => {
            if !plain(first) || !plain(second) {
                return None;
            }
            let shorter = first.len().min(second.len());
            match first.get(..shorter).cmp(&second.get(..shorter)) {
                Ordering::Equal => {}
                order => return Some(order),
            }
            // The byte after the shorter name: a `/` if its path goes on,
            // else its end, which sorts first.
            let next = |name: &[u8], on: bool| name.get(shorter).copied().or(on.then_some(b'/'));
            let (first_next, second_next) = (next(first, first_on), next(second, second_on));
            if first_next == second_next {
                return first_next.is_none().then_some(Ordering::Equal);
            }
            Some(first_next.cmp(&second_next))
        }
    }
}

impl<P: Places + ?Sized> Ord for Tie<'_, P> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.paths(other).then(self.seq.cmp(&other.seq))
    }
}

impl<P: Places + ?Sized> PartialOrd for Tie<'_, P> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<P: Places + ?Sized> PartialEq for Tie<'_, P> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl<P: Places + ?Sized> Eq for Tie<'_, P> {}

#[cfg(test)]
thread_local! {
    /// The ids written into the chains rows hold, in this thread.
    static WRITTEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn wrote(ids: usize) {
    WRITTEN.with(|written| written.set(written.get() + ids as u64));
}

/// The ids this thread wrote into the chains rows hold since it asked
/// last.
#[cfg(test)]
pub(crate) fn ids_written() -> u64 {
    WRITTEN.with(|written| written.replace(0))
}
