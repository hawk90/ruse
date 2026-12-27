//! What every frontend cache reports (RFC-0039 R3, D-080; CACHE-006): its size and how its lookups went.
//!
//! The caches themselves stay where their job needs them (the highlighter, the search spans, the line
//! index, the indent folds, the image files); the inventory, with each one's key, invalidation and bound,
//! is in query-and-snapshot.md §8. Each counts its own lookups in a [`Counters`] and reports a
//! [`CacheStats`]; `:checkhealth` lists them ([`crate::app::health`]) and the `cache.stats` event logs them,
//! at most once a minute ([`crate::observe::log::cache_stats`]).
//!
//! The words mean the same for every cache: a **hit** is a lookup answered by the stored value as it is;
//! a **miss** is a lookup whose key moved, so the value was brought up to date; a **rebuild** is the part
//! of a miss that redid the cache's expensive step (named per cache in the inventory: a reparse, a regex
//! compile, a file read). A cache counts from when it was made: a buffer's highlighter that is dropped
//! takes its counts with it.

/// One cache's lookup counts (see the module docs for what each means).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub hits: u64,
    pub misses: u64,
    pub rebuilds: u64,
}

impl Counters {
    /// Count one lookup answered by the stored value.
    pub fn hit(&mut self) {
        self.hits += 1;
    }

    /// Count one lookup whose key moved.
    pub fn miss(&mut self) {
        self.misses += 1;
    }

    /// Count one redo of the cache's expensive step.
    pub fn rebuild(&mut self) {
        self.rebuilds += 1;
    }
}

/// What one cache reports: how many entries it holds and the bytes it can account for, with its
/// [`Counters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub entries: usize,
    pub bytes: usize,
    pub counts: Counters,
}

impl CacheStats {
    /// One entry of `bytes`, with its counts.
    #[must_use]
    pub fn one(bytes: usize, counts: Counters) -> CacheStats {
        CacheStats {
            entries: 1,
            bytes,
            counts,
        }
    }

    /// Fold `other`, another instance of the same cache (one per buffer), into this one.
    pub fn add(&mut self, other: CacheStats) {
        self.entries += other.entries;
        self.bytes += other.bytes;
        self.counts.hits += other.counts.hits;
        self.counts.misses += other.counts.misses;
        self.counts.rebuilds += other.counts.rebuilds;
    }

    /// The sum over several instances of one cache.
    #[must_use]
    pub fn sum(all: impl IntoIterator<Item = CacheStats>) -> CacheStats {
        let mut total = CacheStats::default();
        for s in all {
            total.add(s);
        }
        total
    }
}

/// The heap bytes a `Vec`'s buffer holds (its capacity, not its length: what the cache keeps allocated).
#[must_use]
pub fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}

/// Each cache by its fixed name (the `cache` field of `cache.stats`, the `:checkhealth` row label), in
/// inventory order.
pub type Report = Vec<(&'static str, CacheStats)>;
