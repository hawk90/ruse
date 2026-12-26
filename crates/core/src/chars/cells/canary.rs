//! One canary per INV-WIDTH path banned in `clippy.toml` (RFC-0049 slice 8, #2503). A banned path that stops
//! resolving (a method renamed or moved in `unicode-width`) is only a warning to clippy, and the ban would
//! silently stop. Each canary names exactly its banned path under an `#[expect]`: once the path no longer
//! resolves, the expectation is unfulfilled and the build fails. Each one is also the gate's planted
//! violation: without its `#[expect]`, clippy rejects it. The canaries only name the methods; nothing here is
//! ever called.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WIDTH: canary for `unicode_width::UnicodeWidthChar::width`"
)]
const _: () = {
    let _: fn(char) -> Option<usize> = UnicodeWidthChar::width;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WIDTH: canary for `unicode_width::UnicodeWidthChar::width_cjk`"
)]
const _: () = {
    let _: fn(char) -> Option<usize> = UnicodeWidthChar::width_cjk;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WIDTH: canary for `unicode_width::UnicodeWidthStr::width`"
)]
const _: () = {
    let _: fn(&str) -> usize = UnicodeWidthStr::width;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-WIDTH: canary for `unicode_width::UnicodeWidthStr::width_cjk`"
)]
const _: () = {
    let _: fn(&str) -> usize = UnicodeWidthStr::width_cjk;
};
