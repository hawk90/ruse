//! The live-only id arenas (RFC-0040 R1, D-081): the workspace keeps its Documents and Views as
//! `(Id, T)` entries sorted by id. Ids only grow and are never reused, so a new entry is pushed at the
//! end and the order holds; a lookup is a binary search; retiring removes the entry. A walk over an arena
//! (`lend`, `view_for_buffer`, `remove_buffer`, the option setters) then costs the live objects only,
//! however many were retired before (MEM, M1s).
//!
//! The entries are stored as two parallel vectors, the ids and the values, so the binary search reads
//! only the ids and not a View (about 5 KB) per probe.
//!
//! An entry's value is `None` only while it is lent out for one command (the swap-trick,
//! [`Workspace::with_view`](super::Workspace)) or replaced in place (`reload_focused`,
//! `replace_snapshot`); never at rest, which `Workspace::assert_invariants` checks. A lookup of a lent
//! entry answers `None`, as a retired one does.

/// A live-only arena keyed by an id that only grows (`DocumentId`, `ViewId`).
pub(super) struct Arena<I, T> {
    /// The live ids, strictly increasing.
    ids: Vec<I>,
    /// `values[i]` is the value under `ids[i]` (`None` while lent out).
    values: Vec<Option<T>>,
}

impl<I: Copy + Ord + std::fmt::Debug, T> Arena<I, T> {
    /// An arena holding `value` under `id`.
    pub(super) fn with(id: I, value: T) -> Self {
        Arena {
            ids: vec![id],
            values: vec![Some(value)],
        }
    }

    /// An empty arena.
    pub(super) fn new() -> Self {
        Arena {
            ids: Vec::new(),
            values: Vec::new(),
        }
    }

    #[inline]
    fn index(&self, id: I) -> Option<usize> {
        self.ids.binary_search(&id).ok()
    }

    /// The value under `id`, or `None` when `id` is retired, never issued, or lent out.
    pub(super) fn get(&self, id: I) -> Option<&T> {
        self.values[self.index(id)?].as_ref()
    }

    /// [`Arena::get`], mutably.
    pub(super) fn get_mut(&mut self, id: I) -> Option<&mut T> {
        let i = self.index(id)?;
        self.values[i].as_mut()
    }

    /// Add `value` under `id`, keeping the order. A new id is the largest, so this is a push; an older id
    /// (a name given to an existing buffer) is inserted in place. Panics on an id already held: an id is
    /// issued once (INV-HANDLE).
    pub(super) fn insert(&mut self, id: I, value: T) {
        let at = match self.ids.last() {
            Some(last) if *last >= id => match self.ids.binary_search(&id) {
                Ok(_) => panic!("{id:?} is already held"),
                Err(at) => at,
            },
            _ => self.ids.len(),
        };
        self.ids.insert(at, id);
        self.values.insert(at, Some(value));
    }

    /// Retire `id`: remove its entry and return the value (`None` when `id` is not held).
    pub(super) fn remove(&mut self, id: I) -> Option<T> {
        let i = self.index(id)?;
        self.ids.remove(i);
        self.values.remove(i)
    }

    /// Lend the value under `id` out, leaving its entry for [`Arena::put`]. `None` when `id` is not held
    /// or already lent.
    #[inline]
    pub(super) fn take(&mut self, id: I) -> Option<T> {
        let i = self.index(id)?;
        self.values[i].take()
    }

    /// Put a lent value back under `id`. Panics when `id` has no entry (it was retired while lent).
    /// Inlined with [`Arena::take`]: a View is about 5 KB, and as a call each moved it once more per
    /// command (`Workspace::apply` measured 0.95 µs instead of 0.82 at N = 0).
    #[inline]
    pub(super) fn put(&mut self, id: I, value: T) {
        let i = self.index(id).expect("a lent entry stays in its arena");
        self.values[i] = Some(value);
    }

    /// The held values with their ids, in id order (a lent entry is skipped).
    pub(super) fn iter(&self) -> impl Iterator<Item = (I, &T)> {
        let values = self.values.iter();
        self.ids
            .iter()
            .zip(values)
            .filter_map(|(k, v)| v.as_ref().map(|v| (*k, v)))
    }

    /// The held values, mutably, in id order (a lent entry is skipped).
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.values.iter_mut().filter_map(Option::as_mut)
    }

    /// The held values, in id order (a lent entry is skipped).
    pub(super) fn values(&self) -> impl Iterator<Item = &T> {
        self.values.iter().filter_map(Option::as_ref)
    }

    /// The number of entries, lent ones included.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }

    /// Panics unless the ids strictly increase, each has one value, and no value is lent out: the
    /// arena's rest state.
    pub(super) fn assert_at_rest(&self, what: &str) {
        assert_eq!(
            self.ids.len(),
            self.values.len(),
            "{what} ids and values differ in number"
        );
        for pair in self.ids.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert!(a < b, "{what} ids out of order: {a:?} before {b:?}");
        }
        for (k, v) in self.ids.iter().zip(&self.values) {
            assert!(v.is_some(), "{what} {k:?} left lent out");
        }
    }
}
