//! One canary per INV-TXN path banned in `clippy.toml` (RFC-0049 R3, slice 0c #2475). A banned path that
//! stops resolving (a method renamed or moved) is only a warning to clippy, even under `-D warnings`, and the
//! ban would silently stop. Each canary names exactly its banned path under an `#[expect]`: once the path no
//! longer resolves, the expectation is unfulfilled and the build fails. Each one is also the gate's planted
//! violation: without its `#[expect]`, clippy rejects it. The canaries only name the methods; nothing here is
//! ever called.

use super::Document;
use super::DocumentId;
use super::DocumentMut;
use crate::text::edit::EditList;
use crate::text::pos::Revision;
use crate::text::transaction::{Transaction, TransactionOrigin};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::apply`"
)]
const _: () = {
    let _ = Document::apply;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::apply_tracked`"
)]
const _: () = {
    let _ = Document::apply_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::undo`"
)]
const _: () = {
    let _ = Document::undo;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::redo`"
)]
const _: () = {
    let _ = Document::redo;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::undo_tracked`"
)]
const _: () = {
    let _ = Document::undo_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::redo_tracked`"
)]
const _: () = {
    let _ = Document::redo_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::chronological_tracked`"
)]
const _: () = {
    let _ = Document::chronological_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::undo_chronological`"
)]
const _: () = {
    let _ = Document::undo_chronological;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::undo_from`"
)]
const _: () = {
    let _ = Document::undo_from;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::redo_from`"
)]
const _: () = {
    let _ = Document::redo_from;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::chronological_from`"
)]
const _: () = {
    let _ = Document::chronological_from;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::line_undo_tracked`"
)]
const _: () = {
    let _ = Document::line_undo_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::retract_tracked`"
)]
const _: () = {
    let _ = Document::retract_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::reload_tracked`"
)]
const _: () = {
    let _ = Document::reload_tracked;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::reread_undoable`"
)]
const _: () = {
    let _ = Document::reread_undoable;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::replacing`"
)]
const _: () = {
    let _: fn(Document, Vec<u8>, TransactionOrigin) -> Document = Document::replacing;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::Document::new`"
)]
const _: () = {
    let _: fn(DocumentId, Vec<u8>) -> Document = Document::new;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::transaction::Transaction::new`"
)]
const _: () = {
    let _: fn(Revision, EditList, TransactionOrigin) -> Transaction = Transaction::new;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TXN: canary for `ruse_core::document::DocumentMut::unguarded`"
)]
const _: () = {
    let _ = DocumentMut::unguarded;
};
