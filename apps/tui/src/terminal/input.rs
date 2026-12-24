//! ruse's own Unix terminal input (D-071, RFC-0030 R1-R4): [`decode`], the pure decoder (slice 1);
//! [`deadline`], how long a held partial waits (R3); and [`reader`], the tty reader the event loop reads
//! through (slice 2a), default-on, with `RUSE_INPUT=crossterm` as the rollback switch (`terminal::events`).
//! The startup probe still reads the fd on its own and replays its typeahead (`caps::typeahead`) until slice
//! 2b moves it onto the decoder (R5).

pub(crate) mod deadline;
pub(crate) mod decode;
pub(crate) mod reader;
