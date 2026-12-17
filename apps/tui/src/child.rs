//! The sanctioned child-process path (INV-CHILD, RFC-0049, D-091). clippy bans spawning, signalling and
//! reaping a child anywhere else (`clippy.toml`); each sanctioned site outside this module carries
//! `#[expect(clippy::disallowed_methods, reason = "INV-CHILD: …")]` on its function until it moves here
//! (#2470, #2471). Today this module holds only the gate's canaries.

mod canary;
