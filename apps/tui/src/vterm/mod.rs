#[cfg(unix)]
pub(crate) mod buffer;
// Public for the PTY harness, which reads the editor's own screen through it (#1222).
#[cfg(unix)]
pub mod grid;
