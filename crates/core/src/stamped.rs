//! Stamped async results and the one freshness rule (D-080, RFC-0039 R2, INV-ASYNC-ORDER).
//!
//! Every result computed away from the main loop's current text (a language server's reply, later an
//! off-loop parse) carries the document and the revision it was computed against: a [`Stamped`]. On the
//! main loop, one rule classifies it against the workspace ([`freshness`]), and the payload kind's
//! declared [`Lag`] turns that into a [`Verdict`] ([`Lag::verdict`]):
//!
//! 1. `Gone` (the document was retired) → drop. `Current` → apply.
//! 2. `Behind` → `Exact` drops (edits, jumps, locations); `Rebase` carries the value to the current text, if
//!    the consumer still holds the `base` snapshot (a value that re-derives the changed span, a syntax tree);
//!    `Show` applies as is (a payload with no positions into the text, hover's text).
//! 3. Per consumer, a result older than the one already applied is dropped ([`Latest`]): the highest `base`
//!    wins, ties go to the later request.
//! 4. Every outcome is counted ([`FreshnessCounts`]); the frontend logs each drop at its boundary.
//!
//! Plain data: no threads, no IO (D-039). The rule reads only a document's revision, which only grows,
//! also across a reload (#687), so a `base` above the current revision is an invariant violation.

use crate::text::document::DocumentId;
use crate::text::pos::Revision;
use crate::workspace::Workspace;

/// An async result and the document state it was computed against: the buffer, its revision, and the
/// request it answers. Its fields are private: the payload is reached only through [`Stamped::admit`],
/// which applies the whole rule (INV-ASYNC-ORDER, RFC-0049 slice 6), so the rule runs and is counted for
/// every result a consumer takes. Honouring the verdict rests on the consumer: a dropped result's payload
/// comes back in [`Admitted::Drop`] to be freed, and the type does not stop a consumer using it (an opaque
/// discard is #2591). [`Stamped::freshness`] stays as a probe that gives no payload.
///
/// ```
/// use ruse_core::{Admitted, FreshnessCounts, Lag, Latest, Stamped, Workspace};
/// let ws = Workspace::new(&b"x"[..]);
/// let r = Stamped::new(ws.focused_buffer(), ws.focused().doc.revision(), 1, 7u8);
/// let (mut latest, mut counts) = (Latest::default(), FreshnessCounts::default());
/// assert_eq!(r.admit(&ws, Lag::Exact, &mut latest, &mut counts), Admitted::Apply(7));
/// ```
///
/// The payload is not a field a consumer can read past the rule:
///
/// ```compile_fail,E0616
/// use ruse_core::{Stamped, Workspace};
/// let ws = Workspace::new(&b"x"[..]);
/// let r = Stamped::new(ws.focused_buffer(), ws.focused().doc.revision(), 1, 7u8);
/// let _ = r.payload;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamped<T> {
    /// The buffer the result is about.
    doc: DocumentId,
    /// The revision of `doc` the result was computed against.
    base: Revision,
    /// The request it answers: a number the consumer gives its requests in the order it sends them (step 3).
    seq: u64,
    /// The result itself.
    payload: T,
}

impl<T> Stamped<T> {
    /// Stamp `payload` as computed against `doc` at `base`, for request `seq`.
    #[must_use]
    pub fn new(doc: DocumentId, base: Revision, seq: u64, payload: T) -> Stamped<T> {
        Stamped {
            doc,
            base,
            seq,
            payload,
        }
    }

    /// The buffer the result is about.
    #[must_use]
    pub fn doc(&self) -> DocumentId {
        self.doc
    }

    /// [`freshness`] of this result in `ws`: a probe, which gives no payload.
    #[must_use]
    pub fn freshness(&self, ws: &Workspace) -> Freshness {
        freshness(ws, self.doc, self.base)
    }

    /// Whether this result orders after `other` by step 3 of the rule (within one document the higher
    /// `base`, then the later request; across documents the later request): which of two results waiting
    /// for one consumer to take them is kept.
    #[must_use]
    pub fn is_newer_than<U>(&self, other: &Stamped<U>) -> bool {
        newer(
            (self.doc, self.base, self.seq),
            (other.doc, other.base, other.seq),
        )
    }

    /// The one rule, whole, and the only way to the payload: steps 1 and 2 ([`freshness`], then `lag`'s
    /// [`Lag::verdict`]), step 3 for a result not dropped by them (`latest`, the consumer's: one older than
    /// a result already admitted is dropped as superseded), and step 4 (`counts`, the consumer's). The
    /// consumer applies an [`Admitted::Apply`], carries an [`Admitted::Rebase`] to the current text, and
    /// logs and frees an [`Admitted::Drop`].
    pub fn admit(
        self,
        ws: &Workspace,
        lag: Lag,
        latest: &mut Latest,
        counts: &mut FreshnessCounts,
    ) -> Admitted<T> {
        let fresh = self.freshness(ws);
        let mut verdict = lag.verdict(fresh);
        let mut why = if fresh == Freshness::Gone {
            Dropped::Gone
        } else {
            Dropped::Behind
        };
        if verdict != Verdict::Drop && !latest.admit(&self) {
            verdict = Verdict::Drop;
            why = Dropped::Superseded;
        }
        counts.record(fresh, verdict);
        match verdict {
            Verdict::Apply => Admitted::Apply(self.payload),
            Verdict::Rebase => Admitted::Rebase(self.payload),
            Verdict::Drop => Admitted::Drop(self.payload, why),
        }
    }
}

/// What [`Stamped::admit`] made of a result: its payload, with what the consumer does with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admitted<T> {
    /// Apply it as it is (`Current`, or a `Show` payload while `Behind`).
    Apply(T),
    /// Carry its positions from the `base` snapshot to the current text first (a `Rebase` payload while
    /// `Behind`), or drop it without that snapshot.
    Rebase(T),
    /// Drop it, for this reason; the payload is handed back so the consumer can free it where it likes.
    /// Not using it is the consumer's part: the rule ran and counted the drop, but the type still lets
    /// the payload out (#2591).
    Drop(T, Dropped),
}

/// Why [`Stamped::admit`] dropped a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dropped {
    /// Its document was retired.
    Gone,
    /// An `Exact` payload whose document moved past its `base`.
    Behind,
    /// Older than a result the consumer already admitted (step 3).
    Superseded,
}

impl Dropped {
    /// The reason as the `query.stale_dropped` event names it.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Dropped::Gone => "gone",
            Dropped::Behind => "behind",
            Dropped::Superseded => "superseded",
        }
    }
}

/// Where a result's `base` stands against its document now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Freshness {
    /// The document is still at `base`.
    Current,
    /// The document has moved past `base`.
    Behind,
    /// The document was retired (or `base` is from the future, an invariant violation).
    Gone,
}

/// The one rule (D-080): where a result computed against `doc` at `base` stands in `ws` now. A `base`
/// above the current revision cannot happen (revisions only grow): a debug assertion, then `Gone`.
#[must_use]
pub fn freshness(ws: &Workspace, doc: DocumentId, base: Revision) -> Freshness {
    let Some(current) = ws.document(doc).map(crate::Document::revision) else {
        return Freshness::Gone;
    };
    match base.cmp(&current) {
        std::cmp::Ordering::Equal => Freshness::Current,
        std::cmp::Ordering::Less => Freshness::Behind,
        std::cmp::Ordering::Greater => {
            debug_assert!(
                false,
                "a result stamped {base:?} is ahead of {doc:?} at {current:?}"
            );
            Freshness::Gone
        }
    }
}

/// What a payload kind does when it is `Behind`; declared once per kind, never per call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lag {
    /// Edits, jumps, locations: applied only when `Current`, else dropped.
    Exact,
    /// A value the consumer re-derives over the changed span (a syntax tree): carried to the current text
    /// when the consumer still holds the `base` snapshot, else dropped.
    Rebase,
    /// No positions into the text (hover's text): applied as is.
    Show,
}

/// What the consumer does with a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// Apply it as it is.
    Apply,
    /// Carry its positions from the `base` snapshot to the current text first (or drop it, without that
    /// snapshot).
    Rebase,
    /// Drop it.
    Drop,
}

impl Lag {
    /// Steps 1 and 2 of the rule: what a result of this kind at `freshness` comes to.
    #[must_use]
    pub fn verdict(self, freshness: Freshness) -> Verdict {
        match (freshness, self) {
            (Freshness::Gone, _) | (Freshness::Behind, Lag::Exact) => Verdict::Drop,
            (Freshness::Current, _) | (Freshness::Behind, Lag::Show) => Verdict::Apply,
            (Freshness::Behind, Lag::Rebase) => Verdict::Rebase,
        }
    }
}

/// Step 3 of the rule for one consumer key: the last result admitted, so an older one arriving later is
/// dropped. Within one document the highest `base` wins and ties go to the later request (`seq`, a number
/// the consumer gives its requests in the order it sends them). Revisions of two documents do not compare,
/// so across documents the later request wins. Read only by [`Stamped::admit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Latest {
    last: Option<(DocumentId, Revision, u64)>,
}

/// Whether a result stamped `a` orders after one stamped `b` (step 3).
fn newer(a: (DocumentId, Revision, u64), b: (DocumentId, Revision, u64)) -> bool {
    if a.0 == b.0 {
        (a.1, a.2) > (b.1, b.2)
    } else {
        a.2 > b.2
    }
}

impl Latest {
    /// Whether `result` is newer than the last one admitted; if so it becomes the last.
    fn admit<T>(&mut self, result: &Stamped<T>) -> bool {
        let stamp = (result.doc, result.base, result.seq);
        let newer = self.last.is_none_or(|last| newer(stamp, last));
        if newer {
            self.last = Some(stamp);
        }
        newer
    }
}

/// Step 4 of the rule: how a consumer's results came out (query-and-snapshot.md "Observability":
/// `query.current`, `query.rebased`, `query.stale_dropped`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreshnessCounts {
    /// Applied at `Current`.
    pub current: u64,
    /// Applied while `Behind` (a `Show` payload).
    pub shown_behind: u64,
    /// Carried to the current text (a `Rebase` payload).
    pub rebased: u64,
    /// Dropped: `Gone`, `Exact` while `Behind`, or older than one already applied.
    pub stale_dropped: u64,
}

impl FreshnessCounts {
    /// Count one result that came to `verdict` at `freshness`.
    pub fn record(&mut self, freshness: Freshness, verdict: Verdict) {
        let n = match (verdict, freshness) {
            (Verdict::Drop, _) => &mut self.stale_dropped,
            (Verdict::Rebase, _) => &mut self.rebased,
            (Verdict::Apply, Freshness::Current) => &mut self.current,
            (Verdict::Apply, _) => &mut self.shown_behind,
        };
        *n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Command;
    use proptest::prelude::*;

    #[test]
    fn freshness_is_current_behind_or_gone() {
        let mut ws = Workspace::new(&b"abc"[..]);
        let doc = ws.focused_buffer();
        let base = ws.focused().doc.revision();
        assert_eq!(freshness(&ws, doc, base), Freshness::Current);
        ws.apply(&Command::EnterInsert);
        ws.apply(&Command::InsertChar('e'));
        assert_eq!(freshness(&ws, doc, base), Freshness::Behind);
        let other = ws.add_buffer(&b"x"[..], None);
        assert!(ws.focus_buffer(other));
        assert!(ws.remove_buffer(doc));
        assert_eq!(freshness(&ws, doc, base), Freshness::Gone);
    }

    #[test]
    fn verdicts_follow_the_lag() {
        use Freshness::{Behind, Current, Gone};
        for lag in [Lag::Exact, Lag::Rebase, Lag::Show] {
            assert_eq!(lag.verdict(Current), Verdict::Apply);
            assert_eq!(lag.verdict(Gone), Verdict::Drop);
        }
        assert_eq!(Lag::Exact.verdict(Behind), Verdict::Drop);
        assert_eq!(Lag::Rebase.verdict(Behind), Verdict::Rebase);
        assert_eq!(Lag::Show.verdict(Behind), Verdict::Apply);
    }

    #[test]
    fn latest_orders_by_base_then_request_and_across_documents_by_request() {
        let (a, b) = (DocumentId::numbered(1), DocumentId::numbered(2));
        let mut l = Latest::default();
        assert!(l.admit(&Stamped::new(a, Revision(3), 5, ())));
        assert!(!l.admit(&Stamped::new(a, Revision(2), 9, ())), "lower base");
        assert!(
            !l.admit(&Stamped::new(a, Revision(3), 4, ())),
            "tie, earlier"
        );
        assert!(l.admit(&Stamped::new(a, Revision(3), 6, ())), "tie, later");
        assert!(
            !l.admit(&Stamped::new(b, Revision(9), 1, ())),
            "other doc, earlier"
        );
        assert!(
            l.admit(&Stamped::new(b, Revision(0), 7, ())),
            "other doc, later"
        );
        let newer = Stamped::new(a, Revision(3), 6, ());
        assert!(newer.is_newer_than(&Stamped::new(a, Revision(3), 5, 'x')));
        assert!(!newer.is_newer_than(&Stamped::new(a, Revision(4), 1, 'x')));
        assert!(!newer.is_newer_than(&Stamped::new(b, Revision(0), 7, 'x')));
    }

    /// RFC-0049 slice 6: `admit` is the whole rule. A current result applies; one behind applies as `Show`,
    /// is carried as `Rebase`, is dropped as `Exact`; one for a retired document is dropped as gone; one
    /// older than a result already admitted is dropped as superseded, and does not move `Latest`; each is
    /// counted once, in the bucket its outcome names.
    #[test]
    fn admit_applies_the_whole_rule_and_counts_each_result_once() {
        let mut ws = Workspace::new(&b"abc"[..]);
        let doc = ws.focused_buffer();
        let r0 = ws.focused().doc.revision();
        let (mut latest, mut counts) = (Latest::default(), FreshnessCounts::default());
        let mut admit = |ws: &Workspace, lag, seq, base| {
            Stamped::new(doc, base, seq, seq).admit(ws, lag, &mut latest, &mut counts)
        };
        assert_eq!(admit(&ws, Lag::Exact, 2, r0), Admitted::Apply(2));
        assert_eq!(
            admit(&ws, Lag::Exact, 1, r0),
            Admitted::Drop(1, Dropped::Superseded),
            "an earlier request at the same base"
        );
        ws.apply(&Command::EnterInsert);
        ws.apply(&Command::InsertChar('e'));
        assert_eq!(
            admit(&ws, Lag::Exact, 3, r0),
            Admitted::Drop(3, Dropped::Behind)
        );
        assert_eq!(admit(&ws, Lag::Show, 4, r0), Admitted::Apply(4));
        assert_eq!(admit(&ws, Lag::Rebase, 5, r0), Admitted::Rebase(5));
        let r1 = ws.focused().doc.revision();
        assert_eq!(admit(&ws, Lag::Exact, 6, r1), Admitted::Apply(6));
        let other = ws.add_buffer(&b"x"[..], None);
        assert!(ws.focus_buffer(other));
        assert!(ws.remove_buffer(doc));
        assert_eq!(
            admit(&ws, Lag::Show, 7, r1),
            Admitted::Drop(7, Dropped::Gone)
        );
        assert_eq!(
            counts,
            FreshnessCounts {
                current: 2,
                shown_behind: 1,
                rebased: 1,
                stale_dropped: 3,
            }
        );
        assert_eq!(Dropped::Superseded.reason(), "superseded");
    }

    /// One step of the out-of-order run: edit the document, send a request at the current revision, or
    /// deliver one in-flight reply (by index, modulo how many are in flight).
    #[derive(Clone, Debug)]
    enum Step {
        Edit,
        Send,
        Deliver(usize),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            1 => Just(Step::Edit),
            2 => Just(Step::Send),
            3 => (0usize..8).prop_map(Step::Deliver),
        ]
    }

    /// One consumer of the rule: what it applied (`(base, seq)`), in order, and its counts.
    #[derive(Default)]
    struct Consumer {
        latest: Latest,
        applied: Vec<(Revision, u64)>,
        counts: FreshnessCounts,
    }

    impl Consumer {
        fn ingest(&mut self, ws: &Workspace, lag: Lag, r: Stamped<u64>) -> Verdict {
            let (base, seq) = (r.base, r.seq);
            let v = match r.admit(ws, lag, &mut self.latest, &mut self.counts) {
                Admitted::Apply(p) => {
                    assert_eq!(p, seq, "the payload of the result admitted");
                    Verdict::Apply
                }
                Admitted::Rebase(_) => Verdict::Rebase,
                Admitted::Drop(..) => Verdict::Drop,
            };
            if v != Verdict::Drop {
                self.applied.push((base, seq));
            }
            v
        }
    }

    proptest! {
        #![proptest_config(crate::test_cases(64))]
        /// INV-ASYNC-ORDER (RFC-0039 slice 2): replies delivered in any order under random edits. Per
        /// consumer what is applied only ever moves forward (highest `base`, then the later request);
        /// an `Exact` consumer applies only a reply at the current revision and drops every stale one; a
        /// `Show` consumer keeps a reply that is behind; nothing applies once the document is gone; and
        /// every reply is counted once.
        #[test]
        fn out_of_order_replies_keep_the_highest_base(
            steps in proptest::collection::vec(step(), 1..60),
            retire_at in proptest::option::of(0usize..60),
        ) {
            let mut ws = Workspace::new(&b"abcdefghijklmnopqrstuvwxyz"[..]);
            let doc = ws.focused_buffer();
            let other = ws.add_buffer(&b"x"[..], None);
            ws.apply(&Command::EnterInsert);
            let mut in_flight: Vec<Stamped<u64>> = Vec::new();
            let (mut exact, mut show) = (Consumer::default(), Consumer::default());
            let mut seq = 0u64;
            let mut delivered = 0u64;
            let mut gone = false;
            for (i, s) in steps.into_iter().enumerate() {
                if retire_at == Some(i) && !gone {
                    prop_assert!(ws.focus_buffer(other));
                    prop_assert!(ws.remove_buffer(doc));
                    gone = true;
                }
                match s {
                    Step::Edit if !gone => {
                        ws.apply(&Command::InsertChar('e'));
                    }
                    Step::Send if !gone => {
                        seq += 1;
                        in_flight.push(Stamped::new(doc, ws.focused().doc.revision(), seq, seq));
                    }
                    Step::Deliver(k) if !in_flight.is_empty() => {
                        let r = in_flight.remove(k % in_flight.len());
                        let f = r.freshness(&ws);
                        let ve = exact.ingest(&ws, Lag::Exact, r.clone());
                        let vs = show.ingest(&ws, Lag::Show, r.clone());
                        delivered += 1;
                        if gone {
                            prop_assert_eq!(f, Freshness::Gone);
                            prop_assert_eq!((ve, vs), (Verdict::Drop, Verdict::Drop));
                        }
                        if f == Freshness::Behind {
                            prop_assert_eq!(ve, Verdict::Drop, "Exact: a stale reply is dropped");
                        }
                        if ve == Verdict::Apply {
                            prop_assert_eq!(f, Freshness::Current, "Exact applies only Current");
                        }
                        if f == Freshness::Behind && show.applied.last().is_none_or(|&l| (r.base, r.payload) > l) {
                            prop_assert_eq!(vs, Verdict::Apply, "Show keeps a newer reply that is behind");
                        }
                    }
                    _ => {}
                }
            }
            for c in [&exact, &show] {
                prop_assert!(c.applied.windows(2).all(|w| w[0] < w[1]), "only forward: {:?}", c.applied);
                let n = c.counts;
                prop_assert_eq!(n.current + n.shown_behind + n.rebased + n.stale_dropped, delivered);
                prop_assert_eq!(n.rebased, 0);
            }
            prop_assert_eq!(exact.counts.shown_behind, 0);
        }
    }
}
