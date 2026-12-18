//! How the process ends, decided once (#2421): when the session's loop ends, or, for a run that never got
//! that far (the recovery prompt quit, the terminal could not be entered), when `cli::run` takes over.
//!
//! A fatal signal that comes after the decision (a late SIGTERM, a second one, a SIGHUP) is recorded and
//! not acted on: the process exits as decided once the teardown ends. That wait is bounded: the servers' stop by its
//! graces (#1016) and the reap of the terminals' children by its cut (#1910), about 5 s at most. nvim does
//! not wait for its servers at quit; ruse ends each server's group before it exits (#1923), so it waits.

use std::sync::MutexGuard;

/// The exit kind, decided once: by the fatal signal pending at that moment, or normal. Holding it keeps
/// the signal watchdog stood down (`signals::begin_exit`), so it cannot rescue and re-raise in the middle
/// of the teardown. A signal that arrives later (a CTRL-C typed while the language servers stop, the
/// terminal already restored and cooked) changes nothing: its handler only records it, nothing reads it
/// after this, and `CTRL-\` is ignored from here (`signals::ignore_late_quit`). So a `:q!` stays a
/// normal exit that writes no journal, and `:cq N` keeps its status.
pub(crate) struct Exit {
    _exiting: MutexGuard<'static, ()>,
    signal: Option<i32>,
    rescued: bool,
}

impl Exit {
    /// Decide now. The watchdog stands down first, then the pending signal is read: a signal it already
    /// acted on ended the process before this returns.
    pub(crate) fn decide() -> Exit {
        let exiting = crate::signals::begin_exit();
        crate::signals::ignore_late_quit();
        Exit {
            _exiting: exiting,
            signal: crate::signals::pending(),
            rescued: false,
        }
    }

    /// The fatal signal that ended the session, to re-raise once the teardown is done.
    pub(crate) fn signal(&self) -> Option<i32> {
        self.signal
    }

    /// A fatal signal or an I/O error ended the session (#857): journal every modified buffer, so the next
    /// start offers it back. A normal quit (`:q!` included, which discards on purpose) leaves nothing to
    /// rescue. Done once: the session's teardown does it before the servers' bounded stop, and `cli::run`
    /// for a run that ended before a session.
    pub(crate) fn rescue(&mut self, io_error: bool) {
        if std::mem::replace(&mut self.rescued, true) {
            return;
        }
        if let Some(reason) = rescue_reason(self.signal, io_error) {
            crate::recover::rescue_on_exit(reason);
        }
    }
}

/// Why an exit journals every modified buffer: the decided signal, else an I/O error (the loop's `Err`,
/// or a run that failed before its loop); `None` for a normal exit.
fn rescue_reason(signal: Option<i32>, io_error: bool) -> Option<&'static str> {
    match (signal, io_error) {
        (Some(_), _) => Some("signal"),
        (None, true) => Some("io_error"),
        (None, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::rescue_reason;

    /// #2421: the loop's I/O error (`run_frames` returning `Err`, which the PTY tests cannot cause) takes
    /// the same teardown as a quit and is rescued as `io_error`; a decided signal wins over it; a normal
    /// exit (`:q!` included) rescues nothing.
    #[test]
    fn the_rescue_reason_is_the_decided_signal_then_an_io_error() {
        assert_eq!(rescue_reason(None, false), None);
        assert_eq!(rescue_reason(None, true), Some("io_error"));
        assert_eq!(rescue_reason(Some(15), false), Some("signal"));
        assert_eq!(rescue_reason(Some(1), true), Some("signal"));
    }
}
