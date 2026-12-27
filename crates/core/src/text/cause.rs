//! Change causes and the change-metadata record (RFC-0040 R6, D-081, #949).
//!
//! The frontend numbers each input it handles (a key, a paste, one pass of lane output) with a [`Cause`]
//! from its [`CauseSeq`] and sets it on the workspace ([`crate::Workspace::set_cause`]) before running
//! it. Every Document stamps the cause it holds on each change: on the journal's
//! [`crate::ChangeEntry::cause`] and on the [`ChangeMeta`] record below. The transaction id is
//! `(DocumentId, result Revision)`; with the cause, the diagnostic log links input → change → frame.
//!
//! A `Cause` is session scope: never reused within a process, logged, **never persisted** (RJ01 does not
//! write it) and never sent (the `no-process-ids` scan, ID-003). The core reads no clock.
//!
//! **The record.** The journal's change log exists only for journaled buffers, so the log reads a record
//! of its own (D-081's #949 amendment): per change, the cause, the base and result revisions and the
//! origin, with no edits, so nothing is cloned. It is off by default (one branch per change) and bounded
//! by [`CHANGE_META_CAP`]: past it, changes are counted, not kept, until the next drain.

use std::num::NonZeroU64;

use crate::text::pos::Revision;
use crate::text::transaction::TransactionOrigin;

/// What made a change: one input the frontend handled. Session scope; logged, never persisted (R6).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Cause(NonZeroU64);

impl Cause {
    /// The number, for the log.
    #[must_use]
    pub fn get(self) -> u64 {
        self.0.get()
    }
}

/// The session's cause counter: each [`CauseSeq::next_cause`] is greater than every earlier one, so a cause is
/// never reused within the session. Lives on the session, not in a static (INV-NO-GLOBAL-STATE).
#[derive(Debug, Default)]
pub struct CauseSeq {
    last: u64,
}

impl CauseSeq {
    /// A counter whose first cause is 1.
    #[must_use]
    pub fn new() -> CauseSeq {
        CauseSeq::default()
    }

    /// The next cause.
    ///
    /// # Panics
    /// After `u64::MAX` causes, rather than reuse one (a session would need centuries to get there).
    pub fn next_cause(&mut self) -> Cause {
        self.last = self.last.checked_add(1).expect("causes never run out");
        Cause(NonZeroU64::new(self.last).expect("the counter starts at 1"))
    }
}

/// One change as the diagnostic log names it: `forward` took the document from `base_revision` to
/// `result_revision`, under `cause`. `origin` is who made it (INV-ORIGIN, #2476), and every change has
/// one: the transaction's; an undo step's, the origin of the node whose edits it re-applies; a replace's
/// ([`crate::Document::replacing`]: a re-read or a terminal snapshot), the one its caller names. No
/// `Default`: a record cannot be built without it. The planted violations below must not compile:
///
/// ```compile_fail
/// # use ruse_core::{ChangeMeta, Revision};
/// // INV-ORIGIN: no record without an origin.
/// let _ = ChangeMeta { cause: None, base_revision: Revision(0), result_revision: Revision(1), origin: None };
/// ```
///
/// ```compile_fail
/// # use ruse_core::{ChangeMeta, Revision};
/// // INV-ORIGIN: no defaulted origin either.
/// let _ = ChangeMeta { cause: None, base_revision: Revision(0), result_revision: Revision(1), ..Default::default() };
/// ```
///
/// ```
/// # use ruse_core::{ChangeMeta, Revision, TransactionOrigin};
/// // The same record with its origin compiles, so the two above fail on the origin alone.
/// let _ = ChangeMeta {
///     cause: None,
///     base_revision: Revision(0),
///     result_revision: Revision(1),
///     origin: TransactionOrigin::Reload,
/// };
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ChangeMeta {
    pub cause: Option<Cause>,
    pub base_revision: Revision,
    pub result_revision: Revision,
    pub origin: TransactionOrigin,
}

/// How many [`ChangeMeta`] a Document keeps between drains; later changes are only counted.
pub const CHANGE_META_CAP: usize = 1024;

/// The record itself, owned by the Document.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChangeMetaLog {
    on: bool,
    entries: Vec<ChangeMeta>,
    dropped: u64,
}

impl ChangeMetaLog {
    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    /// Turn the record on or off; off drops what it held.
    pub(crate) fn set(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.entries = Vec::new();
            self.dropped = 0;
        }
    }

    /// Record one change, when on.
    #[inline]
    pub(crate) fn push(&mut self, meta: ChangeMeta) {
        if !self.on {
            return;
        }
        if self.entries.len() < CHANGE_META_CAP {
            self.entries.push(meta);
        } else {
            self.dropped += 1;
        }
    }

    /// Move every entry, oldest first, onto `out`; return how many were dropped past the cap since the
    /// last drain.
    pub(crate) fn drain_into(&mut self, out: &mut Vec<ChangeMeta>) -> u64 {
        out.append(&mut self.entries);
        std::mem::take(&mut self.dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn causes_start_at_one_and_only_grow() {
        let mut seq = CauseSeq::new();
        let a = seq.next_cause();
        let b = seq.next_cause();
        assert_eq!(a.get(), 1);
        assert!(b > a);
        assert_eq!(b.get(), 2);
    }

    fn meta(n: u64) -> ChangeMeta {
        ChangeMeta {
            cause: None,
            base_revision: Revision(n),
            result_revision: Revision(n + 1),
            origin: TransactionOrigin::UserInput,
        }
    }

    #[test]
    fn the_record_is_off_by_default_and_keeps_nothing_then() {
        let mut log = ChangeMetaLog::default();
        assert!(!log.is_on());
        log.push(meta(0));
        let mut out = Vec::new();
        assert_eq!(log.drain_into(&mut out), 0);
        assert!(out.is_empty());
    }

    #[test]
    fn the_record_is_bounded_and_counts_what_it_drops() {
        let mut log = ChangeMetaLog::default();
        log.set(true);
        let extra = 5;
        for n in 0..(CHANGE_META_CAP as u64 + extra) {
            log.push(meta(n));
        }
        let mut out = Vec::new();
        assert_eq!(log.drain_into(&mut out), extra);
        assert_eq!(out.len(), CHANGE_META_CAP);
        assert_eq!(out[0], meta(0), "the oldest are kept");
        out.clear();
        assert_eq!(log.drain_into(&mut out), 0, "a drain resets the count");
        assert!(out.is_empty());
        log.push(meta(9));
        log.set(false);
        assert_eq!(log.drain_into(&mut out), 0);
        assert!(out.is_empty(), "turning it off drops what it held");
    }
}
