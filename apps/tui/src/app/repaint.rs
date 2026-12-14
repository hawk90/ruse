//! INV-REPAINT (RFC-0049 slice 2, #2469): what a step that runs after the paint tells the event loop.
//!
//! A pass paints, then runs [`crate::app::session::Session::post_render`]: it applies the LSP results left
//! for after render and opens their pickers. Anything such a step changes on screen would wait for the
//! next key, wake or timer unless the loop runs another pass first (#2446). So every post-paint step
//! returns a [`Repaint`] rather than nothing or a `bool`, and every caller `match`es it: dropping an arm
//! does not compile, and `let _ =` is denied (`clippy::let_underscore_must_use`) in the modules that call
//! it (`session/event_loop.rs`, `session/frame.rs`, `headless.rs`).

/// Whether the screen is behind the session after a post-paint step.
#[must_use = "INV-REPAINT: a post-paint step's change is painted only if the caller runs another pass"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repaint {
    /// The step changed what the screen shows after it was painted: run another pass before waiting for a
    /// key, a wake or a timer.
    Now,
    /// What the screen shows changed, but input that is already waiting may go first: the loop reads it
    /// without blocking, and runs another pass either way. The gather's ingest reports a stale layout so,
    /// as a flood of output that changes it every pass must not starve the keys (#2220).
    Soon,
    /// Nothing the screen shows changed: the last paint stands.
    Settled,
}

impl Repaint {
    /// The more urgent of the two: `Now` over `Soon` over `Settled`.
    pub(crate) fn or(self, other: Repaint) -> Repaint {
        match (self, other) {
            (Repaint::Now, _) | (_, Repaint::Now) => Repaint::Now,
            (Repaint::Soon, _) | (_, Repaint::Soon) => Repaint::Soon,
            (Repaint::Settled, Repaint::Settled) => Repaint::Settled,
        }
    }

    /// `Now` when `changed`: for a step whose own result says whether it changed anything.
    pub(crate) fn when(changed: bool) -> Repaint {
        if changed {
            Repaint::Now
        } else {
            Repaint::Settled
        }
    }
}
