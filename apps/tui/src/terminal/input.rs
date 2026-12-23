//! ruse's own Unix terminal input (D-071, RFC-0030 R1/R2). Slice 1 (#2667) delivers [`decode`], the pure
//! decoder, and nothing reads through it yet: the reader (`reader.rs`) and the session's escape timer are slice
//! 2a, the probe through the decoder slice 2b. Until then crossterm's reader serves the event loop
//! (`terminal::events`), and this module is exercised by its tests only (its fuzz target lands in its own PR,
//! with the fuzz workflow's matrix).

pub(crate) mod decode;
