//! Terminal lifecycle: the raw-mode/alt-screen guard and the F-010 capability ledger. The rest of
//! the frontend talks to the terminal only through [`guard::TermGuard`]; capability detection is a
//! private detail behind it.

// CTRL-C during a long command: the terminal side of `ruse_core::interrupt` (#682, #898).
pub(crate) mod breakcheck;
pub mod caps;
// RFC-0030 (D-071): ruse's own Unix input reader and decoder, read through `events`.
#[cfg(unix)]
pub(crate) mod deadline;
#[cfg(unix)]
pub(crate) mod decode;
pub(crate) mod events;
pub(crate) mod guard;
#[cfg(unix)]
pub(crate) mod reader;
pub(crate) mod tty;
