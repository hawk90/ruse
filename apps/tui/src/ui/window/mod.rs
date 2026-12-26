// The anchor namespaces this frontend allocates (RFC-0040 R5, #942).
pub(crate) mod anchor_ns;
pub mod folds;
pub mod line_index;
// nvim's scroll commands over screen rows (#615).
pub(crate) mod scroll;
pub(crate) mod view;
pub(crate) mod viewport;
