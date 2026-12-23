//! The owners that take a key while an overlay or a prompt is up (#1354, RFC-0049 slice 5a): the completion
//! popup, the `:s///c` confirm loop and the prompts, an open picker. Moved from `keys.rs`.

use super::{Act, Decision, KeyCtx};
use crate::app::dispatch::{open_file_into_buffer, place_cursor, run_ex};
use crate::app::lsp_coordinator::Warns;
use crate::app::session::{
    confirm_key, sync_journals, Accepted, BytePos, Editing, FrameCtx, KeyEvent, PickOutcome,
    Session,
};

impl Session {
    /// An accept waiting for its item's resolve (#1018) holds the keys typed meanwhile; one that gets here
    /// anyway (a headless run feeds keys without the hold) finishes it first, whatever the engine waits for.
    pub(super) fn finish_held_accept_on_key(&mut self) {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            lsp,
            readonly,
            ..
        } = self;
        let warns = Warns {
            files,
            read_only: readonly,
        };
        let now = std::time::Instant::now();
        if lsp.finish_held_accept(now, true, ws, warns, status, &mut |ws, ex| {
            run_ex(ex, ws, recorded)
        }) {
            if let Some(accepted) = lsp.take_accepted_snippet() {
                self.start_snippet(accepted);
            }
        }
    }

    /// The completion popup, the omni-completion key and the server's trigger characters (F-014). A boundary
    /// owner: a key the engine waits for as its argument (`CTRL-V`'s char, `CTRL-R`'s register, an Emacs
    /// `C-u` argument or `C-x` prefix's key) is not offered to it ([`KeyCtx::waits`]); `CTRL-X`'s source key
    /// is, as the omni key.
    pub(super) fn popup_owns(&mut self, key: KeyEvent, at: KeyCtx, frame: &FrameCtx) -> Decision {
        if at.waits {
            return Decision::Pass;
        }
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            emacs_profile,
            engine,
            lsp,
            ui_opts,
            readonly,
            ..
        } = self;
        let revision = frame.doc.revision();
        let snapshot = frame.doc.bytes();
        // F-014 #5: the completion pum owns the keystream while open (nav / accept / dismiss); `<C-x><C-o>`
        // in Vim/Native Insert opens it. Each returns whether it consumed the key (so the loop `continue`s).
        let warns = Warns {
            files,
            read_only: readonly,
        };
        if lsp.on_completion_key(key, ws, warns, status, &mut |ws, ex| {
            run_ex(ex, ws, recorded)
        }) {
            // An accepted snippet item starts its tabstop session (#1017).
            if let Some(accepted) = lsp.take_accepted_snippet() {
                self.start_snippet(accepted);
            }
            return Decision::done();
        }
        // The engine owns `CTRL-X`; the coordinator claims only the `<C-o>` after it, with a server (#602).
        let armed = engine.insert_ctrl_x_pending();
        if lsp.on_omni_key(
            key,
            armed,
            ws,
            files,
            snapshot,
            revision,
            *emacs_profile,
            status,
        ) {
            engine.end_insert_ctrl_x();
            return Decision::done();
        }
        // A server trigger character typed in Insert mode requests completion once it is in (#1018). An
        // `i_CTRL-O` command's key is not typed in Insert mode, though the core mode still reads Insert.
        let insert = !*emacs_profile
            && matches!(ws.focused().view.mode(), ruse_core::Mode::Insert)
            && !engine.in_one_shot();
        lsp.note_typed_key(key, ws, files, ui_opts.autotrigger, insert);
        Decision::Pass
    }

    /// The `:s///c` confirm loop and the pending prompts: whether one took `key`.
    pub(super) fn prompt_owns(&mut self, key: KeyEvent) -> Decision {
        let report = self.ui_opts.report;
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            confirm,
            swap,
            changed_prompt,
            emacs_prompt,
            swap_answer,
            confirm_rests,
            ..
        } = self;
        // A `:s///c` confirm loop owns the keystream while active: y/n/a/l/q per match (F-009 #2). The
        // `:`-line rests it held run once routing is done.
        if confirm.is_some() {
            if let Some(rests) = confirm_key(confirm, key, ws, recorded, status, report) {
                *confirm_rests = Some(rests);
            }
            return Decision::done();
        }
        // A backwards-range prompt owns the next key; [`Session::on_key`] answers it once routing is done.
        if swap.is_some() || changed_prompt.is_some() || emacs_prompt.is_some() {
            *swap_answer = Some(key);
            return Decision::done();
        }
        Decision::Pass
    }

    /// An open picker: whether it took `key`, and the action an accepted item runs.
    pub(super) fn picker_owns(&mut self, key: KeyEvent) -> Decision {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            highlighters,
            overlay,
            lsp,
            journal_writers,
            journal_failed,
            sched,
            readonly,
            ..
        } = self;
        // A picker owns the keystream while open (F-004 / F-013 NAT-3): its transient keymap filters/moves,
        // Enter accepts (the session runs the payload-specific action below), Esc closes.
        if let Some(open) = overlay.as_mut() {
            let (outcome, accepted) = open.on_key(key);
            if !matches!(outcome, PickOutcome::Continue) {
                *overlay = None;
            }
            match accepted {
                None => {}
                // The line, diagnostics, marks and position pickers jump the cursor to a byte offset.
                Some(Accepted::Jump(offset)) => place_cursor(ws, recorded, offset),
                // The buffer picker switches the focused window to the selected buffer.
                Some(Accepted::Buffer(id)) => {
                    ws.focus_buffer(id);
                }
                // The file picker opens the selected path into a buffer (the interactive form of `:e`).
                Some(Accepted::File(p)) => {
                    status.give(
                        open_file_into_buffer(&p.display().to_string(), ws, files, highlighters)
                            .status,
                    );
                }
                // F-014: the references picker jumps to the selected location. The `spans` borrow is
                // released by now (render is done), so opening a cross-file buffer here is free — no defer
                // needed (unlike the response-loop goto). The open helper focuses the buffer already
                // holding this file (#848), so the current file and another open file both move without a
                // second Document.
                Some(Accepted::Location(uri, l, c)) => 'jump: {
                    // A location that is not a local file (#1936) is reported and not opened.
                    let Some(path) = crate::lsp::uri_to_path(&uri) else {
                        status.error(crate::app::lsp_coordinator::not_local_file(&uri));
                        break 'jump;
                    };
                    let target = std::fs::canonicalize(&path).unwrap_or(path);
                    let before = ws.focused_buffer();
                    let opened = open_file_into_buffer(
                        &target.display().to_string(),
                        ws,
                        files,
                        highlighters,
                    );
                    if opened.id.is_some() {
                        let bytes = ws.focused().doc.bytes();
                        let at = crate::lsp::model::lsp_pos_to_byte(bytes, l, c);
                        // A move in the same buffer is recorded (#1134); a trace does not follow a switch
                        // to another buffer, so a placement there is not.
                        if ws.focused_buffer() == before {
                            place_cursor(ws, recorded, at);
                        } else {
                            ws.place_focused_cursor(BytePos(at));
                        }
                    } else {
                        status.give(opened.status);
                    }
                }
                // F-014: the code-action picker applies the selected action's WorkspaceEdit (inline, as
                // the `spans` borrow is released post-render — like the references jump).
                Some(Accepted::Action(action)) => {
                    if !action.edit.is_empty() {
                        // An LSP edit batch syncs the journal first (RFC-0023 §4, #1202).
                        sync_journals(ws, files, journal_writers, journal_failed, status, sched);
                    }
                    lsp.apply_code_action(
                        &action,
                        ws,
                        files,
                        highlighters,
                        readonly,
                        status,
                        &mut |ws, ex| run_ex(ex, ws, recorded),
                    );
                }
                // The command palette dispatches the selected command by its stable id, through the same
                // path as a typed key's command (so it is resolved, undone and recorded like any other,
                // #689): the finishing point runs it.
                Some(Accepted::Command(cmd)) => return Decision::Own(vec![Act::Resolve(cmd)]),
            }
            return Decision::done();
        }
        Decision::Pass
    }
}
