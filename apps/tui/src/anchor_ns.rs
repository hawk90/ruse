//! The anchor namespaces this frontend allocates (RFC-0040 R5, #942), as `nvim_create_namespace` hands
//! each owner its own: the core counts the anchors in each and clears one in a call, without knowing what
//! a fold or a diagnostic is. An anchor made without one is in [`AnchorNs::UNOWNED`].

use ruse_core::AnchorNs;

/// The manual folds' line anchors ([`crate::folds::Anchored`]), three per fold.
pub(crate) const FOLDS: AnchorNs = AnchorNs::new(1);
/// The two anchors per marked line a `:g` holds while it runs (`Session::run_global`), none after.
pub(crate) const GLOBAL: AnchorNs = AnchorNs::new(2);
/// The LSP diagnostics' anchors, two per diagnostic (#778). Allocated here; the diagnostic store is
/// moved into it by the #963 work (#942 stays open until then), so until then its anchors count as
/// unowned.
pub(crate) const DIAGNOSTICS: AnchorNs = AnchorNs::new(3);

/// Every namespace by the name `:checkhealth` shows it under.
pub(crate) const ALL: [(&str, AnchorNs); 4] = [
    ("unowned", AnchorNs::UNOWNED),
    ("folds", FOLDS),
    ("global", GLOBAL),
    ("diagnostics", DIAGNOSTICS),
];
