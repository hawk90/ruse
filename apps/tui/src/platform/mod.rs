// INV-CHILD's sanctioned child path (RFC-0049): the spawn policy (environment, signals), the teardown
// (`reap`) and the clippy gate's canaries (#2468, #2470).
pub mod child;
pub mod clipboard;
// F-011 PTY-backed terminal buffer (slice 1) — unix-only (a PTY via `libc`); other targets stub `:terminal`.
#[cfg(unix)]
pub(crate) mod pty;
pub mod shell;
// SIGTERM / SIGHUP: journal unsaved work, restore the terminal, exit with the signal's status (#857).
pub(crate) mod signals;
pub mod terminal;
