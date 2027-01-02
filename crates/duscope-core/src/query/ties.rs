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
//! holds the ids of the directories above it ([`Chain`]), in runs it
//! shares with the rows taken before and after it, until it is listed or
//! dropped: a row adds to them the ids it does not share with the row
//! taken before it, and all rows together copy no more ids again than
//! they add and [`RUN`] for each, whatever rows the ranking keeps; a chain
//! holds at most twice the ids it reads.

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
    // Taken in any order, the rows are kept and listed by paths and
    // `seq`, which order any two rows; the order they are taken in keeps
    // the directories each climbs from those of the row taken before it.
    // A sort in place: a stable one would take half the rows again.
    rows.sort_unstable_by_key(|(seq, row)| (places.place(row).taken(), *seq));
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

/// The most ids of a chain's last run a row copies with those it does not
/// share with the row taken before it, to keep them in one run, so that
/// rows that part from the row before them a level or a few up, siblings
/// at the bottom of a chain, do not each add a run of a few ids.
const RUN: usize = 32;

/// Some of the ids of a chain: those from level `base` down, below the
/// first `base` ids of the chain `up` ends with. Runs are never changed
/// once made: chains that part below a run share it, and each reads it
/// down to its own length.
#[derive(Debug)]
struct Run {
    ids: Box<[u32]>,
    base: usize,
    up: Option<Rc<Run>>,
    /// A run further up, that a climb to a level above this run's skips
    /// to (a skew-binary jump: the climb to any level takes a number of
    /// steps in the logarithm of the runs between). The jumps keep the
    /// recursion that frees a chain's runs as shallow: a run frees those
    /// above it up to its jump's, which it holds, before letting that go.
    jump: Option<Rc<Run>>,
    /// The runs above it.
    depth: usize,
}

impl Run {
    fn new(ids: Box<[u32]>, base: usize, up: Option<Rc<Run>>) -> Run {
        #[cfg(test)]
        wrote(ids.len());
        let depth = up.as_ref().map_or(0, |up| up.depth + 1);
        let jump = up.as_ref().map(|up| {
            let further = up
                .jump
                .as_ref()
                .and_then(|jump| jump.jump.as_ref().map(|next| (jump, next)));
            match further {
                Some((jump, next)) if up.depth - jump.depth == jump.depth - next.depth => {
                    Rc::clone(next)
                }
                _ => Rc::clone(up),
            }
        });
        Run {
            ids,
            base,
            up,
            jump,
            depth,
        }
    }
}

/// The ids of the directories above a row's place, from its tree's top
/// down (for a leaf, down to its `under`): `len` of them, the first ids of
/// the runs that end at `last`, which rows taken one after another share.
#[derive(Debug, Clone, Default)]
struct Chain {
    last: Option<Rc<Run>>,
    len: usize,
}

impl Chain {
    /// The run that holds the id at `level`.
    fn run_at(&self, level: usize) -> Option<&Rc<Run>> {
        if level >= self.len {
            return None;
        }
        let mut run = self.last.as_ref()?;
        while run.base > level {
            run = match &run.jump {
                Some(jump) if jump.base > level => jump,
                _ => run.up.as_ref()?,
            };
        }
        Some(run)
    }

    /// The id at `level`: the top's at 0.
    fn at(&self, level: usize) -> Option<u32> {
        let run = self.run_at(level)?;
        run.ids.get(level - run.base).copied()
    }

    /// Its first `len` ids.
    fn prefix(&self, len: usize) -> Chain {
        if len >= self.len {
            return self.clone();
        }
        Chain {
            last: len
                .checked_sub(1)
                .and_then(|level| self.run_at(level).cloned()),
            len,
        }
    }

    /// How many of the first `shortest` ids it shares with `other`. Two
    /// chains of one tree are climbs from its top by each directory's
    /// parent, so they are one down to a level and part below it: it is
    /// sought from the deepest level up, in steps that double, then by
    /// halves, for rows taken one after another mostly part a level or two
    /// above their places.
    fn shared(&self, other: &Chain, shortest: usize) -> usize {
        let same = |level: usize| {
            let id = self.at(level);
            id.is_some() && id == other.at(level)
        };
        let (mut from, mut to) = (0, shortest);
        let mut step = 1;
        while step <= to - from {
            let probe = to - step;
            if same(probe) {
                from = probe + 1;
                break;
            }
            to = probe;
            step *= 2;
        }
        while from < to {
            let mid = from + (to - from) / 2;
            if same(mid) {
                from = mid + 1;
            } else {
                to = mid;
            }
        }
        from
    }
}

/// The directories above the row taken last, from the tree's top down,
/// each with the last id of its subtree: the next row, taken in the order
/// of their places, climbs only to the deepest of them above it, so that
/// each directory is read once for all the rows below it, and none above
/// the top.
#[derive(Debug, Default)]
struct Cursor {
    tree: Option<u8>,
    ids: Vec<u32>,
    lasts: Vec<u32>,
    /// The first ids of `ids`, as the rows taken hold them.
    held: Chain,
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
        Some(self.hold())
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
        let mut keep = self.ids.len();
        while keep > 0 {
            let (Some(&id), Some(&last)) = (self.ids.get(keep - 1), self.lasts.get(keep - 1))
            else {
                break;
            };
            if id <= to && to <= last {
                break;
            }
            keep -= 1;
        }
        // Where a climb stops: the directory every row lies below.
        let stop = places.top(tree);
        let mut climbed: Vec<(u32, u32)> = Vec::new();
        let mut at = to;
        loop {
            if keep > 0 {
                let top = self.ids.get(keep - 1).copied();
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

    /// The cursor's ids as a chain a row holds: those climbed since the
    /// last row was handed its chain are copied into a run below the
    /// chain held. The ids the chain reads of its last run are copied with
    /// them into one where the two are no more than [`RUN`], and, climbed
    /// or not, where that run, cut short, holds more ids below the chain
    /// than in it: so no run a chain holds is more than twice what the
    /// chain reads of it. A run copied leaves the cursor's chain for good,
    /// and holds more ids it drops than it hands on, so ids copied so are
    /// fewer than those climbed and the [`RUN`] for each row.
    fn hold(&mut self) -> Chain {
        let (held, len) = (self.held.len, self.ids.len());
        let climbed = self.ids.get(held..).unwrap_or_default();
        let run = match &self.held.last {
            Some(last) => {
                let read = held - last.base;
                let below = last.ids.len().saturating_sub(read);
                if below > read || (!climbed.is_empty() && read + climbed.len() <= RUN) {
                    let kept = last.ids.get(..read).unwrap_or_default();
                    let ids = kept.iter().chain(climbed).copied().collect();
                    Some(Run::new(ids, last.base, last.up.clone()))
                } else if climbed.is_empty() {
                    None
                } else {
                    Some(Run::new(climbed.into(), held, Some(Rc::clone(last))))
                }
            }
            None => (!climbed.is_empty()).then(|| Run::new(climbed.into(), held, None)),
        };
        if let Some(run) = run {
            self.held = Chain {
                last: Some(Rc::new(run)),
                len,
            };
        }
        self.held.clone()
    }

    fn cut(&mut self, len: usize) {
        self.ids.truncate(len);
        self.lasts.truncate(len);
        if self.held.len > len {
            self.held = self.held.prefix(len);
        }
    }

    fn push(&mut self, id: u32, last: u32) {
        self.ids.push(id);
        self.lasts.push(last);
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
        let shortest = a.len.min(b.len);
        // Two chains agree down to the deepest directory they share, and
        // part below it; chains that end in one run are both its first ids.
        let one_run = match (&a.last, &b.last) {
            (Some(a_last), Some(b_last)) => Rc::ptr_eq(a_last, b_last),
            _ => true,
        };
        let mut shared = if one_run {
            shortest
        } else {
            a.shared(b, shortest)
        };
        if shared == shortest {
            // One chain holds the other: the row at the shorter one's end
            // is the other's directory there, or beside it.
            let (a_own, b_own) = (self.place.entry(), other.place.entry());
            let one = match a.len.cmp(&b.len) {
                Ordering::Less => a_own.is_some() && a_own == b.at(shortest),
                Ordering::Greater => b_own.is_some() && b_own == a.at(shortest),
                Ordering::Equal => a_own.is_some() && a_own == b_own,
            };
            if one {
                shared += 1;
            }
        }
        let step = |chain: &Chain| match chain.at(shared) {
            Some(id) => Step::Below(id),
            None if shared == chain.len => Step::Own,
            None => Step::End,
        };
        let (a_step, b_step) = (step(a), step(b));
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
pub(super) fn parted(a: Option<(&[u8], bool)>, b: Option<(&[u8], bool)>) -> Option<Ordering> {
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{Chain, Cursor};

    proptest! {
        /// P5-SEC-19: each chain a cursor hands out reads at each level the
        /// id the cursor held there when it was handed out, and two chains
        /// share the ids they have in common, however the cursor was cut
        /// and climbed between them; each id climbed is a directory of its
        /// own, as in a tree.
        #[test]
        fn p5_sec_19_a_held_chain_reads_the_ids_it_was_handed(
            steps in prop::collection::vec((0usize..80, 0usize..80), 1..60),
        ) {
            let mut cursor = Cursor::default();
            let mut next = 0u32;
            let mut held: Vec<(Chain, Vec<u32>)> = Vec::new();
            for (cut, climb) in steps {
                let len = cursor.ids.len();
                cursor.cut(len - cut.min(len));
                for _ in 0..climb {
                    cursor.push(next, u32::MAX);
                    next += 1;
                }
                let chain = cursor.hold();
                held.push((chain, cursor.ids.clone()));
            }
            for (chain, ids) in &held {
                prop_assert_eq!(chain.len, ids.len());
                let held = holds(chain);
                prop_assert!(held <= 2 * chain.len, "{held} ids held for {}", chain.len);
                for (level, &id) in ids.iter().enumerate() {
                    prop_assert_eq!(chain.at(level), Some(id));
                }
                prop_assert_eq!(chain.at(ids.len()), None);
            }
            for (a, a_ids) in &held {
                for (b, b_ids) in &held {
                    let shortest = a_ids.len().min(b_ids.len());
                    let common = a_ids.iter().zip(b_ids).take_while(|(x, y)| x == y).count();
                    prop_assert_eq!(a.shared(b, shortest), common);
                }
            }
        }
    }

    /// The ids the runs of `chain` hold.
    fn holds(chain: &Chain) -> usize {
        let (mut holds, mut run) = (0, chain.last.as_ref());
        while let Some(at) = run {
            holds += at.ids.len();
            run = at.up.as_ref();
        }
        holds
    }

    /// P5-SEC-19: rows at the bottoms of branches 2,000 levels down, each
    /// parting from the row taken before it one level deeper (a comb),
    /// hand each row a chain that holds at most twice the ids it reads,
    /// and copy no more ids again than they climb and 32 a row: each run
    /// cut short and kept whole would hold two million ids for the last.
    #[test]
    fn p5_sec_19_a_chain_holds_at_most_twice_the_ids_it_reads() {
        const DEPTH: usize = 2_000;
        let mut cursor = Cursor::default();
        let mut chain = Chain::default();
        let (mut next, mut climbed) = (0, 0);
        super::ids_written();
        for row in 0..DEPTH {
            cursor.cut(row);
            while cursor.ids.len() < DEPTH {
                cursor.push(next, u32::MAX);
                next += 1;
                climbed += 1;
            }
            chain = cursor.hold();
            let held = holds(&chain);
            assert!(held <= 2 * DEPTH, "row {row}: {held} ids held");
        }
        let written = super::ids_written();
        let bound = 2 * climbed + (super::RUN * DEPTH) as u64;
        assert!(written <= bound, "{written} ids written, more than {bound}");
        assert_eq!(chain.at(DEPTH - 1), Some(next - 1));
    }

    /// P5-SEC-19: a chain a million levels deep, handed out at each level,
    /// so held in runs of a few dozen ids, is freed on a thread of a
    /// 128 KiB stack: its runs' jumps keep the recursion of their drops to
    /// a few KiB, where runs that each jumped to the one above would free
    /// its 31,250 runs in a recursion as deep, several MiB.
    #[test]
    fn p5_sec_19_a_deep_chain_is_freed_without_a_deep_recursion() {
        let thread = std::thread::Builder::new().stack_size(128 << 10).spawn(|| {
            let mut cursor = Cursor::default();
            let mut chain = Chain::default();
            for id in 0..1_000_000 {
                cursor.push(id, u32::MAX);
                chain = cursor.hold();
            }
            assert_eq!(chain.len, 1_000_000);
            assert_eq!(chain.at(0), Some(0));
            assert_eq!(chain.at(999_999), Some(999_999));
            drop(cursor);
            drop(chain);
        });
        thread.unwrap().join().unwrap();
    }

    /// P5-SEC-19: a chain handed out at each level of a descent of 1,000
    /// levels holds its ids in runs of 32, not in a run a level: a hold
    /// copies the run it parts from with the ids it climbed while the two
    /// hold no more than 32 ids together, so the runs a chain reads and
    /// frees, and the steps to reach a level, stay few.
    #[test]
    fn p5_sec_19_a_descent_of_one_level_a_hold_keeps_its_ids_in_runs_of_32() {
        const LEVELS: usize = 1_000;
        let mut cursor = Cursor::default();
        let mut chain = Chain::default();
        for id in 0..LEVELS {
            cursor.push(u32::try_from(id).unwrap(), u32::MAX);
            chain = cursor.hold();
        }
        let runs = chain.last.as_ref().map_or(0, |run| run.depth + 1);
        assert_eq!(chain.len, LEVELS);
        for level in [0, 31, 32, 33, 500, 999] {
            assert_eq!(chain.at(level), u32::try_from(level).ok());
        }
        assert!(
            runs <= LEVELS.div_ceil(super::RUN),
            "{runs} runs for {LEVELS} levels"
        );
    }
}
