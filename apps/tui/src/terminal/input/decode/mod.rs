//! The terminal input decoder (RFC-0030 R2): crossterm 0.29.0's parser, vendored ([`vendored`]) and patched.
//! Pure: no clock, no IO.

// Staged code (RFC-0030 slice 1, #2667): only the tests and the fuzz target call it until slice 2a wires the
// reader (precedent: `config/migrate.rs`, `sched/tasks.rs`).
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod vendored;

#[cfg(test)]
mod tests;
