//! The sanctioned child-process path (INV-CHILD, RFC-0049, D-091). clippy bans spawning, signalling and
//! reaping a child anywhere else (`clippy.toml`); each sanctioned site outside this module carries
//! `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]` on its function until it moves here
//! (#2471). The spawn policy ([`env`], [`signals`]) and the teardown ([`reap`]) live here (#2470), beside
//! the gate's canaries.

mod canary;
// The environment every spawned child starts with, by child class, built in one place (#1934).
pub(crate) mod env;
// Ending a child process: wait, signal, kill and reap, on the caller's thread or the reaper's (#1774).
#[cfg(unix)]
pub(crate) mod reap;
// Every spawned child starts with default signal dispositions and an empty mask (#1796, #1819).
pub(crate) mod signals;
