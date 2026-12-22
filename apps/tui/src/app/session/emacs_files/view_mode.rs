//! `read-only-mode` (`C-x C-q`) and the View mode `view-read-only` enters (#619, #1503): the keys
//! `view-mode-map` binds.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ruse_core::Command;

use super::plain;
use crate::app::session::intercepts::{Act, Decision};
use crate::app::session::{FrameCtx, Session, Via};

impl Session {
    /// `read-only-mode` (`C-x C-q`): toggle `buffer-read-only`; with `view-read-only`, turning it on enters
    /// View mode and turning it off leaves it.
    pub(super) fn read_only_mode(&mut self) {
        let id = self.ed.ws.focused_buffer();
        let on = self.ed.ws.focused().doc.is_modifiable();
        self.ed.ws.focused_doc_mut().set_modifiable(!on);
        if on {
            self.ed
                .status
                .echo("Read-Only mode enabled in current buffer");
            if self.emacs_vars().view_read_only {
                self.view_mode.insert(id, true);
            }
        } else {
            self.ed
                .status
                .echo("Read-Only mode disabled in current buffer");
            self.view_mode.remove(&id);
        }
    }

    /// A key in View mode (`view-mode-map`), a boundary owner (INV-KEY-ROUTE): what View mode binds it to,
    /// handed back to run as an Emacs command (the special registers, no report); [`Decision::Pass`] when
    /// the buffer is not in View mode or View mode does not bind `key`.
    pub(in crate::app::session) fn view_key(
        &mut self,
        key: KeyEvent,
        frame: &FrameCtx,
    ) -> Decision {
        let id = self.ed.ws.focused_buffer();
        let Some(&from_read_only) = self.view_mode.get(&id) else {
            return Decision::Pass;
        };
        let rows = usize::from(frame.text_rows.max(3));
        let page = rows.saturating_sub(2).max(1);
        let half = (rows / 2).max(1);
        let shift_space = key.code == KeyCode::Char(' ') && key.modifiers == KeyModifiers::SHIFT;
        let mv = |down: bool, n: usize| {
            let cmd = if down {
                Command::MoveDown
            } else {
                Command::MoveUp
            };
            Decision::Own(vec![Act::Run(cmd, Via::Plain); n])
        };
        if shift_space || key.code == KeyCode::Backspace && key.modifiers.is_empty() {
            return mv(false, page);
        } else if plain(key, ' ') {
            return mv(true, page);
        } else if plain(key, 'd') {
            return mv(true, half);
        } else if plain(key, 'u') {
            return mv(false, half);
        } else if key.code == KeyCode::Enter && key.modifiers.is_empty() {
            return mv(true, 1);
        } else if plain(key, '<') || plain(key, '>') {
            let cmd = Command::EmacsBufferEdge {
                start: plain(key, '<'),
            };
            return Decision::Own(vec![Act::Run(cmd, Via::Plain)]);
        } else if plain(key, 'q') || plain(key, 'e') || plain(key, 'E') {
            // `q` (`View-quit`) gives a buffer View mode made read-only its writability back; `e`
            // (`View-exit`) keeps it read-only; `E` (`View-exit-and-edit`) makes it writable.
            self.view_mode.remove(&id);
            if plain(key, 'E') || (plain(key, 'q') && from_read_only) {
                self.ed.ws.focused_doc_mut().set_modifiable(true);
            }
            self.ed.status.clear();
        } else {
            return Decision::Pass;
        }
        Decision::done()
    }
}
