//! The command palette overlay (F-004 #2): a context-filtered, query-narrowed list of commands that
//! Enter dispatches by stable id through the normal command path. A [`Picker`]`<Command>` — the accept
//! action (run the command) lives at the call site in `app::session`.

use ruse_core::Workspace;

use crate::input::InputEngine;
use crate::ui::picker::{PickItem, Picker};

/// Open the command palette for `ctx`: a [`Picker`] over the commands available in that context, each row
/// searchable by title+id and displayed with the key that runs it in `ctx`'s mode under the active profile
/// (resolved once here via `engine`, since bindings don't change while the overlay is open) and category.
/// Enter's payload is the [`Command`] the caller dispatches.
pub(crate) fn open(ctx: &ruse_core::Context, engine: &InputEngine) -> Picker<ruse_core::Command> {
    let specs = ruse_core::available(ctx);
    let commands: Vec<_> = specs.iter().map(|s| s.command.clone()).collect();
    let labels = engine.binding_labels(&commands, ctx.mode);
    let items = specs
        .into_iter()
        .zip(labels)
        .map(|(s, binding)| {
            let binding = binding.unwrap_or_else(|| "—".into());
            PickItem {
                search: format!("{} {}", s.title, s.id),
                display: row(s.title, &binding, s.category),
                payload: s.command,
            }
        })
        .collect();
    Picker::new(items)
}

/// One palette row: the title in 28 cells, the binding right-aligned in 7, then the category. The columns are
/// screen cells ([`ruse_core::chars::cells::str_cells`], INV-WIDTH), not chars as `format!`'s width counts them, so a
/// wide or zero-width char in a title or a key does not shift the columns after it (#2503).
fn row(title: &str, binding: &str, category: ruse_core::Category) -> String {
    let pad = |s: &str, w: usize| {
        " ".repeat(w.saturating_sub(ruse_core::chars::cells::str_cells(s, false)))
    };
    format!(
        "{title}{} {}{binding}   {category:?}",
        pad(title, 28),
        pad(binding, 7)
    )
}

/// The command-availability context of the focused view (F-004 #2 C-CONTEXT).
pub(crate) fn focused_context(ws: &Workspace) -> ruse_core::Context {
    let f = ws.focused();
    let bytes = f.doc.bytes();
    let has_selection =
        f.view.selection_span(bytes).is_some() || f.view.block_spans(bytes).is_some();
    ruse_core::Context {
        mode: f.view.mode(),
        has_selection,
    }
}

#[cfg(test)]
mod palette_tests {
    use super::*;
    use ruse_core::{Command, Context, Mode};

    fn normal_ctx() -> Context {
        Context {
            mode: Mode::Normal,
            has_selection: false,
        }
    }

    /// F-004 #2 (C-CONTEXT): the palette's source is context-filtered — a Normal-family command is
    /// offered, an Insert-only command is hidden. (Context filtering lives in `ruse_core::available`.)
    #[test]
    fn palette_source_is_context_filtered() {
        let ids: Vec<_> = ruse_core::available(&normal_ctx())
            .iter()
            .map(|s| s.id)
            .collect();
        assert!(
            ids.contains(&"core.editor.undo"),
            "Normal-family command offered"
        );
        assert!(
            !ids.contains(&"core.editor.delete_back"),
            "Insert-only command hidden in Normal"
        );
    }

    /// The row's columns are screen cells: a two-cell char takes two of the title's 28 and the binding's 7, a
    /// combining mark none (#2503).
    #[test]
    fn a_palette_row_pads_in_cells() {
        assert_eq!(
            row("Save \u{5b57}", "w", ruse_core::Category::File),
            format!("Save \u{5b57}{} {}w   File", " ".repeat(21), " ".repeat(6))
        );
        assert_eq!(
            row("Save", "\u{e9}\u{301}", ruse_core::Category::File),
            format!(
                "Save{} {}\u{e9}\u{301}   File",
                " ".repeat(24),
                " ".repeat(6)
            )
        );
        assert_eq!(
            row(
                "Undo \u{2014} Older State",
                "g-",
                ruse_core::Category::History
            ),
            format!(
                "Undo \u{2014} Older State{}{}g-   History",
                " ".repeat(10),
                " ".repeat(6)
            )
        );
    }

    /// F-004 #2: the query narrows the picker; Enter's payload is the selected command (by id, decoupled
    /// from any key). An empty query keeps the full available set.
    #[test]
    fn palette_query_narrows_to_command() {
        let engine = InputEngine::new();
        let full = open(&normal_ctx(), &engine);
        assert_eq!(
            full.rows().len(),
            ruse_core::available(&normal_ctx()).len(),
            "empty query keeps all available"
        );
        assert!(!full.rows().is_empty());

        let mut q = open(&normal_ctx(), &engine);
        for c in "save".chars() {
            q.on_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(c),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        assert_eq!(
            q.rows().len(),
            1,
            "query narrows to the single 'Save File' match"
        );
        assert_eq!(q.selected(), Some(&Command::Save));
    }
}
