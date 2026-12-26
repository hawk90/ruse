//! The anchor namespaces this frontend allocates (RFC-0040 R5, #942), as `nvim_create_namespace` hands
//! each owner its own: the core counts the anchors in each and clears one in a call, without knowing what
//! a fold or a diagnostic is. An anchor made without one is in [`AnchorNs::UNOWNED`].

use ruse_core::AnchorNs;

/// The manual folds' line anchors ([`crate::ui::window::folds::Anchored`]), three per fold.
pub(crate) const FOLDS: AnchorNs = AnchorNs::new(1);
/// The two anchors per marked line a `:g` holds while it runs (`Session::run_global`), none after.
pub(crate) const GLOBAL: AnchorNs = AnchorNs::new(2);
/// The LSP diagnostics' anchors, two per diagnostic (#778): the diagnostic store's
/// (`lsp_coordinator/diag_store.rs`), which clears the namespace when a buffer's whole set goes (#942).
pub(crate) const DIAGNOSTICS: AnchorNs = AnchorNs::new(3);
/// The active snippet's range and tabstops (#1017), two anchors each, held by the session
/// (`app/snippet_session.rs`), which clears the namespace when it ends.
pub(crate) const SNIPPET: AnchorNs = AnchorNs::new(4);

/// Every namespace by the name `:checkhealth` shows it under.
pub(crate) const ALL: [(&str, AnchorNs); 5] = [
    ("unowned", AnchorNs::UNOWNED),
    ("folds", FOLDS),
    ("global", GLOBAL),
    ("diagnostics", DIAGNOSTICS),
    ("snippet", SNIPPET),
];
