//! The child-process policy's one owner (INV-CHILD, RFC-0049, D-091). A child starts only here: from a
//! [`Spec`] through [`Spec::spawn`] or [`Spec::spawn_workspace`], or forked on a PTY through
//! [`pty::spawn`]. Each applies its class's whole policy: the signal reset ([`signals`]), its own session
//! or process group, and its environment ([`env`]). Every operation on the running child goes through the
//! [`ChildHandle`] it returns, and the teardown ([`reap`]: wait, signal, kill and reap by pid) is private
//! to this module, so no other code can signal or reap a child by its pid. clippy bans spawning, signalling
//! and reaping anywhere (`clippy.toml`); the sanctioned calls here, and five named sites outside that signal
//! no child, carry `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]`.

mod canary;
// The environment every spawned child starts with, by child class, built in one place (#1934).
pub(crate) mod env;
// The live process groups suspend and the watchdog signal as a whole (#2472).
#[cfg(unix)]
pub(crate) mod groups;
// A `:terminal` job's fork and exec on its PTY (#2471).
#[cfg(unix)]
pub(crate) mod pty;
// Ending a child process: wait, signal, kill and reap, on the caller's thread or the reaper's (#1774). Its
// pid functions are private to `child/`; tests (exempt from the ban) reach them directly.
#[cfg(all(unix, not(test)))]
mod reap;
#[cfg(all(unix, test))]
pub(crate) mod reap;
// Every spawned child starts with default signal dispositions and an empty mask (#1796, #1819).
pub(crate) mod signals;
// `Spec`, `ChildClass` and `ChildHandle` (#2471).
mod spec;

#[cfg(unix)]
pub(crate) use reap::{
    finish_background, hurry_background, Escalation, ServerJob, Step, KILL_GRACE, SHELL, TRANSPORT,
};
#[cfg(unix)]
pub(crate) use spec::ExitWatch;
pub(crate) use spec::{ChildClass, ChildHandle};
pub use spec::{Io, Sink, Source, Spec};
