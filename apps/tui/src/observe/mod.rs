// Public surface: the binary entry (`run`) plus the modules the integration tests and benches import
// directly. Everything else is crate-internal.
// RFC-0039 R3: what each cache reports (`highlight`, `line_index` and the session's caches use it).
pub mod cache;
// The debug build's `RUSE_DEBUG_*_MS` duration overrides (#2405).
pub(crate) mod debug_env;
pub(crate) mod log;
