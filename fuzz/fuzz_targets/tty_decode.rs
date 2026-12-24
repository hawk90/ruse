//! Raw terminal input bytes through ruse's own decoder (RFC-0030 R2, #2667): nothing panics, the held bytes stay
//! bounded, and a split never changes the events, as the decoder's proptests state.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    ruse_tui::fuzz_entry::tty_decode(data);
});
