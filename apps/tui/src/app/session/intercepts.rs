//! The key intercepts: the session's owners offered a key before the input engine (INV-KEY-ROUTE, RFC-0049
//! slice 5a, #2479). Each returns a [`Decision`]: [`Decision::Pass`] hands the key on, [`Decision::Own`]
//! takes it with the commands it resolved to. No owner runs a command itself: [`Session::route_key`] runs
//! them, through the command path (INV-CMD-PATH), in [`Session::finish_owned`]. Whether the engine waits for
//! the key as its own argument is read once per key ([`KeyCtx::waits`]); the owners a waiting engine
//! outranks (the boundary owners: Emacs View mode, the completion popup, the snippet `<Tab>`, the Normal and
//! Insert chords, `H`/`M`/`L`) are not offered it. The modal owners (a prompt, a picker, a terminal buffer)
//! and the session's own prefixes (`z`, `zf`, `C-w`) take their keys whatever the engine holds.
//!
//! The declarative scan `intercepts_run_no_command` in `spec/architecture.yaml` (slice 5b) forbids a call
//! of the command path or the executor in this module, so an owner can only hand its commands back.

use crossterm::event::KeyEvent;
use ruse_core::Command;

use crate::app::session::{FrameCtx, Mode, Pending, ScrollKey, Session, Via};

mod normal_keys;
mod overlays;
#[cfg(unix)]
mod terminal;

pub(super) use normal_keys::focused_folds;

/// What an owner decided about a key.
#[must_use]
pub(in crate::app::session) enum Decision {
    /// Not this owner's key: the next owner, and the engine last, is offered it.
    Pass,
    /// The owner took the key; the finishing point runs what it resolved to, in order.
    Own(Vec<Act>),
}

/// One step an owner's key resolved to, run by [`Session::finish_owned`].
#[derive(Clone)]
pub(in crate::app::session) enum Act {
    /// A command, through the command path with the steps `via` names.
    Run(Command, Via),
    /// A command picked by its id (the palette), resolved as a typed key's command is: the commands the
    /// session answers itself, a search, then the command path.
    Resolve(Command),
    /// A scroll key the session runs on the focused window: `i_<PageDown>` after its undo break.
    Scroll(ScrollKey),
}

impl Decision {
    /// The owner took the key and has nothing to run.
    pub(in crate::app::session) const fn done() -> Self {
        Self::Own(Vec::new())
    }

    /// The owner took the key, which stands for the typed command `cmd`: every step of the command path.
    pub(in crate::app::session) fn typed(cmd: Command) -> Self {
        Self::Own(vec![Act::Run(cmd, Via::Typed)])
    }

    /// The owner took the key, which the engine answered with `cmd`, a command typed as a chord in Insert
    /// or a View mode key: the special registers, then the command without its report.
    pub(in crate::app::session) fn plain(cmd: Option<Command>) -> Self {
        Self::Own(cmd.map(|c| Act::Run(c, Via::Plain)).into_iter().collect())
    }

    const fn passes(&self) -> bool {
        matches!(self, Self::Pass)
    }
}

/// The focused view's state the intercepts read, taken once per key after the macro layer.
#[derive(Clone, Copy)]
pub(in crate::app::session) struct KeyCtx {
    /// The engine waits for this key as its own argument ([`crate::input::InputEngine::waits_for_argument`]):
    /// the boundary owners are not offered it.
    pub(in crate::app::session) waits: bool,
    /// Vim Normal mode, no command line or command-line window open.
    pub(in crate::app::session) normal: bool,
    /// Visual mode (not Select).
    pub(in crate::app::session) visual: bool,
    /// What the engine is waiting for.
    pub(in crate::app::session) pending: Pending,
    /// Normal at a command boundary: the session's own keys fire.
    pub(in crate::app::session) chord: bool,
    /// Normal under an armed operator: a session key cancels it.
    pub(in crate::app::session) cancels_op: bool,
}

impl Session {
    /// The owners, in the order they claim a key; the first that does not pass decides. `Pass` from every
    /// one sends the key to the engine.
    pub(in crate::app::session) fn intercept(
        &mut self,
        key: KeyEvent,
        frame: &FrameCtx,
        focused_h: usize,
    ) -> Decision {
        let at = self.key_ctx();
        // Emacs View mode (`view-read-only`) takes its keys between commands (#619), before the popup.
        if self.emacs_profile && !at.waits && !self.overlay_open() {
            let d = self.view_key(key, frame);
            if !d.passes() {
                return d;
            }
        }
        // An accept waiting for its item's resolve is finished before any key, waiting engine or not.
        self.finish_held_accept_on_key();
        let d = self.popup_owns(key, at, frame);
        if !d.passes() {
            return d;
        }
        let d = self.prompt_owns(key);
        if !d.passes() {
            return d;
        }
        let d = self.picker_owns(key);
        if !d.passes() {
            return d;
        }
        if !at.waits && self.snippet_owns(key) {
            return Decision::done();
        }
        #[cfg(unix)]
        {
            let d = self.terminal_owns(key);
            if !d.passes() {
                return d;
            }
        }
        if self.zf_owns(key) {
            return Decision::done();
        }
        let d = self.z_prefix_owns(key, frame, focused_h);
        if !d.passes() {
            return d;
        }
        if self.window_prefix_owns(key, frame) {
            return Decision::done();
        }
        if at.waits {
            return Decision::Pass;
        }
        if self.normal_chord_owns(key, at, frame, focused_h) {
            return Decision::done();
        }
        let d = self.insert_chord_owns(key);
        if !d.passes() {
            return d;
        }
        self.screen_line_owns(key, at, frame, focused_h)
    }

    /// Run what an owner resolved its key to, in order, through the command path (INV-CMD-PATH). A
    /// command whose fold step fails (`E490`-like refusals of the command path) ends the run.
    pub(in crate::app::session) fn finish_owned(
        &mut self,
        acts: Vec<Act>,
        frame: &FrameCtx,
        focused_h: usize,
    ) {
        for act in acts {
            match act {
                Act::Run(cmd, via) => {
                    if !self.dispatch_resolved(cmd, via) {
                        return;
                    }
                }
                Act::Resolve(cmd) => self.run_resolved_cmd(cmd, frame),
                Act::Scroll(key) => self.scroll_key(key, frame, focused_h),
            }
        }
    }

    /// Where the focused view stands for the intercepts.
    ///
    /// The command-line window (`q:`/`q/`/`q?`) owns the keystream while open, like the `:` line: suppress
    /// every Normal-mode intercept so its keys (`j`/`k`/`<CR>`/`<Esc>`/`<C-c>`) reach `engine.feed` →
    /// `feed_cmdwin` untouched.
    ///
    /// The Emacs profile is modeless: its view starts in `Mode::Normal` but none of the Vim Normal
    /// intercepts are Emacs keys, so they never fire there (`C-u 3 x`, `C-f`, `C-e` as the first keys of
    /// an Emacs session reach `feed_emacs`, #1156).
    ///
    /// Visual only: in Select a typed `z` replaces the selection (#792).
    ///
    /// What the engine is waiting for decides who owns this key (#679, #850). The session's own Normal
    /// keys (`z`, `C-w`, `&`, the scroll chords, the pickers, `K`) fire only at a command boundary; while
    /// the engine waits for an argument (`fz`, `rz`, `mz`, `"z`, `gM`, `]M`, a leader key) the key is that
    /// argument and goes to the engine. None of them is a motion, so under an armed operator they cancel it
    /// and do nothing (Vim's `checkclearop`), and the count typed before them is theirs, never the next
    /// command's.
    pub(in crate::app::session) fn key_ctx(&self) -> KeyCtx {
        let (ws, engine) = (&self.ed.ws, &self.engine);
        let normal = !self.emacs_profile
            && matches!(ws.focused().view.mode(), Mode::Normal)
            && engine.cmdline().is_none()
            && engine.cmdwin().is_none();
        let visual = matches!(ws.focused().view.mode(), Mode::Visual { .. });
        let pending = engine.pending();
        let chord = normal && pending == Pending::Base;
        let cancels_op = normal && pending == Pending::Operator;
        KeyCtx {
            waits: engine.waits_for_argument(),
            normal,
            visual,
            pending,
            chord,
            cancels_op,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::headless::Headless;

    /// A completion menu that opens while the engine waits for an argument (a server's reply landing after
    /// `CTRL-V`) does not take the key the engine waits for: `CTRL-V CTRL-N` inserts a literal `^N`, as with
    /// no menu, and the menu's keys work again after it.
    #[test]
    fn the_popup_does_not_take_the_key_a_vim_insert_prefix_waits_for() {
        let mut h = Headless::vim("x\n");
        h.keys("i<C-v>");
        h.offer_snippet("wrap", "wrap");
        h.keys("<C-n><Esc>");
        assert_eq!(h.text(), "\u{e}x\n");
    }

    /// The Emacs `C-u` argument is the engine's: `C-u C-n` with a menu open is `next-line` four times, and
    /// the argument does not outlive it.
    #[test]
    fn the_popup_does_not_take_the_key_after_an_emacs_argument() {
        let mut h = Headless::emacs("a\nb\nc\nd\ne\nf\ng\n");
        h.keys("<C-u>");
        h.offer_snippet("wrap", "wrap");
        h.keys("<C-n>");
        assert_eq!(h.cursor(), "a\nb\nc\nd\n".len());
        h.keys("<C-f>");
        assert_eq!(h.cursor(), "a\nb\nc\nd\n".len() + 1);
    }
}
