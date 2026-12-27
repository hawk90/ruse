//! The input engine's unit test suites, one child module per topic (#1398). The key-event
//! helpers every topic shares live here, so no topic depends on another.

use crate::input::*;

mod binding_label;
pub(super) mod chord;
mod cmdline;
mod dot_repeat;
mod ex_parse;
mod insert;
pub(super) mod keymap_check;
mod lang_arg;
mod layer_state;
mod namespace;
mod normal;
mod profile;
mod search;
mod state_machine_props;
mod textobj;
mod visual;

pub(super) fn k(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}
/// A Meta (Alt) key event — the shared helper for the Emacs-tier tests (`M-f`, `M-d`, …).
pub(super) fn meta(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}
pub(super) fn feed(seq: &str) -> Feed {
    let mut e = InputEngine::new();
    let mut last = Feed::Ignored;
    for c in seq.chars() {
        last = e.feed(k(c), Mode::Normal);
    }
    last
}

pub(super) fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

pub(super) fn esc() -> KeyEvent {
    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
}

pub(super) fn fc(ch: char, forward: bool, till: bool) -> Motion {
    Motion::FindChar {
        ch,
        forward,
        till,
        repeat: false,
    }
}
