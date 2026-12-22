//! A terminal buffer's keys (F-011, RFC-0049 slice 5a): Terminal mode sends them to the child, `CTRL-\`
//! `CTRL-N` and `CTRL-\` `CTRL-O` leave it, and `i`/`a`/`A` resume it from Terminal-Normal. Moved from
//! `keys.rs`.

use super::Decision;
use crate::app::dispatch::is_ctrl;
use crate::app::session::{pty, Editing, KeyCode, KeyEvent, Mode, Pending, Prefix, Session, Step};

impl Session {
    /// A terminal buffer: whether it took `key`. In Terminal mode it owns every key.
    pub(super) fn terminal_owns(&mut self, key: KeyEvent) -> Decision {
        let Session {
            ed: Editing { ws, .. },
            prefix,
            terminals,
            ..
        } = self;
        // F-011 terminal routing: a terminal buffer owns the keystream. In Terminal mode keys forward to the
        // PTY child, except `CTRL-\ CTRL-N` which drops to Terminal-Normal and `CTRL-\ CTRL-O` which drops
        // there for one command; both fill the terminal's read-only document with its scrollback and screen
        // (#1007). In Terminal-Normal, `i`/`a`/`A` resume Terminal; every other key falls through to the
        // normal grammar over those lines (motions, yanks, `/`, `:q`, `C-w`).
        {
            let tid = ws.focused_buffer();
            if terminals.contains_key(&tid) {
                match ws.focused().view.mode() {
                    Mode::Terminal => {
                        if matches!(prefix, Prefix::TermEscape) {
                            *prefix = Prefix::None;
                            if is_ctrl(key, 'n') {
                                self.ed.step(Step::TerminalNormal);
                                self.enter_terminal_lines();
                                return Decision::done();
                            }
                            // `t_CTRL-\_CTRL-O` (#1733): Terminal-Normal for one command, with Terminal
                            // as the return address; `settle_terminal_one_shot` resumes it.
                            if is_ctrl(key, 'o') {
                                self.ed.step(Step::TerminalNormal);
                                self.enter_terminal_lines();
                                self.engine.begin_terminal_one_shot();
                                return Decision::done();
                            }
                            // Not the escape: the swallowed `CTRL-\` is dropped; fall through to send `key`.
                        }
                        if is_ctrl(key, '\\') {
                            *prefix = Prefix::TermEscape;
                            return Decision::done();
                        }
                        // The child exited (`[Process exited N]` is drawn): any other key closes the
                        // terminal buffer and is used up, as nvim 0.12.6 does in Terminal mode (#1816).
                        if terminals.get(&tid).is_some_and(|t| !t.is_running()) {
                            self.close_exited_terminal(tid);
                            return Decision::done();
                        }
                        if let Some(t) = terminals.get_mut(&tid) {
                            // The child's key modes (DECCKM, modifyOtherKeys) shape the bytes (#1743).
                            if let Some(bytes) = pty::encode_key(key, t.grid().key_modes()) {
                                t.send(&bytes);
                            }
                        }
                        return Decision::done();
                    }
                    // Only the plain keys resume: `<C-a>` / `<C-i>` are not `a` / `i` (#1069). Anything else
                    // falls through to the normal editor grammar (read-only over the terminal's lines).
                    Mode::TerminalNormal
                        if matches!(key.code, KeyCode::Char('i' | 'a' | 'A'))
                            && !crate::input::is_chord(key)
                            // Not the argument of a pending command: `"a`, `fa`, `ma`, `ya` (#1733).
                            && self.engine.pending() == Pending::Base =>
                    {
                        // Inside a one-shot, `i` is its command and resumes Terminal itself.
                        self.engine.finish_terminal_one_shot();
                        // A count or `"x` typed before it (`2i`, `"ai`) does not wait for the next
                        // Terminal-Normal command (#1781).
                        let _ = self.engine.take_count();
                        self.ed.step(Step::Terminal);
                        return Decision::done();
                    }
                    _ => {}
                }
            }
        }
        Decision::Pass
    }

    /// Close the terminal buffer `id` whose child has exited (#1816): nvim wipes it on the next key in
    /// Terminal mode, without a message. Every window showing it moves to the alternate buffer, or the next
    /// listed one, or a new empty buffer when it was the last, in Normal mode.
    fn close_exited_terminal(&mut self, id: ruse_core::DocumentId) {
        // The terminal and its highlighter go with the lifecycle drain (RFC-0040 R3).
        self.ed.ws.remove_buffer(id);
    }
}
