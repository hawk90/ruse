//! Terminal lifecycle: the raw-mode/alt-screen guard and the F-010 capability ledger. The rest of
//! the frontend talks to the terminal only through [`guard::TermGuard`]; capability detection is a
//! private detail behind it.

pub(crate) mod capabilities;
pub(crate) mod events;
pub(crate) mod guard;
// RFC-0030 (D-071): ruse's own Unix input reader and decoder, read through `events`.
#[cfg(unix)]
pub(crate) mod input;
pub(crate) mod tty;
