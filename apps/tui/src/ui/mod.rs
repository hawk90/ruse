//! The frontend view layer: pure renderers over `screen::Screen` (`render`), window layout geometry
//! (`layout`), and the modal overlays — command palette, line picker, buffer picker, and prompts.

pub(crate) mod chrome_policy;
// Stable error codes: the TUI table (D-082).
pub(crate) mod codes;
pub mod image;
pub(crate) mod keyword_lines;
pub(crate) mod layout;
pub(crate) mod line_layout;
pub(crate) mod message;
pub(crate) mod overlay;
pub(crate) mod palette;
pub(crate) mod picker;
pub(crate) mod prompts;
pub(crate) mod recovery;
pub(crate) mod render;
pub mod window;
