//! Terminal capability detection (F-010): a DA1-fenced active probe feeding a confidence ledger,
//! with a safe fallback and user override, and matching enter/exit sequences.
//!
//! Layers, all pure and terminal-free so they unit-test without a tty:
//!   * [`ledger`]    — the `{value, source, confidence}` model; user override always wins.
//!   * [`probe`]     — the outbound query batch + the inbound DA1-fenced reply parser.
//!   * [`sequences`] — what to push on enter and pop (in reverse) on exit.
//!   * [`seed_env`]  — a low-confidence pre-probe guess from the environment.
//!
//! The only impure part — writing the batch and draining replies from the real terminal — lives in
//! `main.rs`, which owns all IO (see `lib.rs`).

pub(crate) mod detect;
pub mod ledger;
pub mod probe;
pub mod sequences;
pub mod typeahead;

use ledger::{
    CapValue, Capability, Confidence, Entry, GraphicsProtocol, KeyEncoding, Ledger, Source,
};

/// Seed the ledger from the environment BEFORE probing — a hint, never the verdict (architecture
/// §6.1/§6.3: "do not identify a terminal by `TERM` alone"). Everything here is `Source::EnvHint`,
/// so a DA1-fenced probe reply overrides it and a user override overrides both. Pure in its inputs
/// (the caller reads the actual env), so it is testable without a process environment.
///
/// * `term`         — `$TERM` (e.g. `xterm-kitty` implies the kitty keyboard protocol).
/// * `colorterm`    — `$COLORTERM` (`truecolor`/`24bit`); recorded as a hint only.
/// * `term_program` — `$TERM_PROGRAM` (e.g. `WezTerm`, `kitty`).
pub fn seed_env(ledger: &mut Ledger, term: &str, _colorterm: &str, term_program: &str) {
    let hint = |value| Entry {
        value,
        source: Source::EnvHint,
        confidence: Confidence::Assumed,
    };

    // No hint for xterm modifyOtherKeys (#772): a terminal in that mode (xterm, or tmux with `extended-keys
    // on`) sends Ctrl chords as `CSI 27 ; mods ; code ~`, which crossterm cannot decode, so every Ctrl key
    // would be dropped. nvim decodes that form and asks for it; ruse stays on the legacy encoding until its
    // input parser can. The `CSI code ; mods u` form needs no request: crossterm decodes it.
    let looks_kitty = term.contains("kitty") || term_program.eq_ignore_ascii_case("kitty");
    if looks_kitty {
        ledger.record(
            Capability::KeyEncoding,
            hint(CapValue::Encoding(KeyEncoding::Kitty)),
        );
    }

    // Most modern emulators (anything advertising xterm/kitty/tmux/screen) do bracketed paste; a
    // dumb/linux console does not. This is a guess — the DECRQM probe confirms or denies it.
    let modern = looks_kitty
        || term.starts_with("xterm")
        || term.starts_with("tmux")
        || term.starts_with("screen")
        || term.contains("256color");
    if modern {
        ledger.record(Capability::BracketedPaste, hint(CapValue::Bool(true)));
    }

    // Focus reporting (mode 1004, #1220): the same emulators, plus rxvt, which reports focus but answers no
    // DECRQM. nvim sets 1004 on every terminal unasked; ruse leaves a dumb/linux/vt100 console alone unless
    // the probe confirms it, and a fenced "not recognised" turns the hint off. A terminal that ignores the
    // mode ignores the set (an unknown DEC private mode is a no-op); tmux passes the reports on only with
    // `set -g focus-events on`.
    if modern || term.starts_with("rxvt") {
        ledger.record(Capability::FocusEvents, hint(CapValue::Bool(true)));
    }

    // Inline graphics (F-031 slice 3b / D-053): env HINTS. The Kitty graphics protocol is spoken by more
    // than kitty — Ghostty and WezTerm implement it too, and none put "kitty" in `$TERM` — so hint Kitty for
    // those known emulators. iTerm2 from `$TERM_PROGRAM`. (The proper terminal-agnostic Kitty-APC detection
    // probe is a follow-up; until then a Kitty-capable terminal we don't name is reachable via RUSE_GRAPHICS.)
    let kitty_graphics = looks_kitty
        || term.contains("ghostty")
        || term_program.eq_ignore_ascii_case("ghostty")
        || term.contains("wezterm")
        || term_program.eq_ignore_ascii_case("wezterm");
    let graphics = if kitty_graphics {
        Some(GraphicsProtocol::Kitty)
    } else if term_program.eq_ignore_ascii_case("iTerm.app")
        || term_program.eq_ignore_ascii_case("iterm2")
    {
        Some(GraphicsProtocol::ITerm2)
    } else {
        None
    };
    if let Some(g) = graphics {
        ledger.record(Capability::InlineGraphics, hint(CapValue::Graphics(g)));
    }
}

/// Whether an override flag such as `$RUSE_NO_PASTE` is set (`1`/`true`/`yes`/`on`): see
/// [`apply_overrides`].
#[must_use]
pub fn override_set(v: &str) -> bool {
    matches!(v.trim(), "1" | "true" | "yes" | "on")
}

/// Apply user overrides — the highest authority, applied AFTER probing so they always win
/// (acceptance #2; architecture §6.3 "always allow user override"). These are the escape hatch for
/// a terminal that misreports its capabilities: each flag, when truthy (`1`/`true`/`yes`), forces a
/// capability OFF regardless of what the probe found. Pure in its inputs so it is testable without a
/// process environment.
///
/// * `no_kitty` — `$RUSE_NO_KITTY`: force the legacy keyboard encoding (disable kitty/xterm).
/// * `no_mouse` — `$RUSE_NO_MOUSE`: force SGR mouse off.
/// * `no_paste` — `$RUSE_NO_PASTE`: force bracketed paste off.
/// * `no_focus` — `$RUSE_NO_FOCUS`: force focus reporting (mode 1004) off.
pub fn apply_overrides(
    ledger: &mut Ledger,
    no_kitty: &str,
    no_mouse: &str,
    no_paste: &str,
    no_focus: &str,
    graphics: &str,
) {
    let truthy = override_set;
    if truthy(no_kitty) {
        ledger.set_override(
            Capability::KeyEncoding,
            CapValue::Encoding(KeyEncoding::Legacy),
        );
    }
    if truthy(no_mouse) {
        ledger.set_override(Capability::SgrMouse, CapValue::Bool(false));
    }
    if truthy(no_paste) {
        ledger.set_override(Capability::BracketedPaste, CapValue::Bool(false));
    }
    if truthy(no_focus) {
        ledger.set_override(Capability::FocusEvents, CapValue::Bool(false));
    }
    // `$RUSE_GRAPHICS` forces the inline-graphics protocol (F-031 / D-053) — the escape hatch to test real
    // images on a Kitty-capable terminal we don't auto-detect, or to disable them: off|kitty|sixel|iterm2.
    let g = match graphics.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => Some(GraphicsProtocol::None),
        "kitty" => Some(GraphicsProtocol::Kitty),
        "sixel" => Some(GraphicsProtocol::Sixel),
        "iterm2" | "iterm" => Some(GraphicsProtocol::ITerm2),
        _ => None,
    };
    if let Some(g) = g {
        ledger.set_override(Capability::InlineGraphics, CapValue::Graphics(g));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_env_hints_inline_graphics() {
        // Kitty terminal -> Kitty graphics hint.
        let mut k = Ledger::with_defaults();
        seed_env(&mut k, "xterm-kitty", "", "");
        assert_eq!(k.graphics(), GraphicsProtocol::Kitty);
        // iTerm2 -> iTerm2 graphics hint.
        let mut i = Ledger::with_defaults();
        seed_env(&mut i, "xterm-256color", "", "iTerm.app");
        assert_eq!(i.graphics(), GraphicsProtocol::ITerm2);
        // A plain xterm advertises no inline graphics from env alone.
        let mut x = Ledger::with_defaults();
        seed_env(&mut x, "xterm-256color", "", "");
        assert_eq!(x.graphics(), GraphicsProtocol::None);
        // Ghostty and WezTerm speak the Kitty graphics protocol (not named "kitty" in $TERM).
        let mut g = Ledger::with_defaults();
        seed_env(&mut g, "xterm-ghostty", "", "");
        assert_eq!(g.graphics(), GraphicsProtocol::Kitty);
        let mut w = Ledger::with_defaults();
        seed_env(&mut w, "xterm-256color", "", "WezTerm");
        assert_eq!(w.graphics(), GraphicsProtocol::Kitty);
    }

    #[test]
    fn ruse_graphics_override_forces_the_protocol() {
        // Force Kitty on a terminal env gave nothing — the test-anywhere escape hatch.
        let mut l = Ledger::with_defaults();
        apply_overrides(&mut l, "", "", "", "", "kitty");
        assert_eq!(l.graphics(), GraphicsProtocol::Kitty);
        assert_eq!(
            l.get(Capability::InlineGraphics).unwrap().source,
            Source::UserOverride
        );
        // …and force it off over a hint.
        let mut o = Ledger::with_defaults();
        seed_env(&mut o, "xterm-ghostty", "", "");
        apply_overrides(&mut o, "", "", "", "", "off");
        assert_eq!(o.graphics(), GraphicsProtocol::None);
    }

    #[test]
    fn override_forces_legacy_over_a_kitty_probe() {
        let mut l = Ledger::with_defaults();
        // Pretend the probe confirmed kitty…
        l.record(
            Capability::KeyEncoding,
            Entry {
                value: CapValue::Encoding(KeyEncoding::Kitty),
                source: Source::Probed,
                confidence: Confidence::Confirmed,
            },
        );
        // …the user forces it off, and wins.
        apply_overrides(&mut l, "1", "", "", "", "");
        assert_eq!(l.key_encoding(), KeyEncoding::Legacy);
        assert_eq!(
            l.get(Capability::KeyEncoding).unwrap().source,
            Source::UserOverride
        );
    }

    #[test]
    fn empty_override_flags_change_nothing() {
        let mut l = Ledger::with_defaults();
        l.record(
            Capability::BracketedPaste,
            Entry {
                value: CapValue::Bool(true),
                source: Source::Probed,
                confidence: Confidence::Confirmed,
            },
        );
        apply_overrides(&mut l, "", "0", "no", "off", ""); // none truthy
        assert!(l.enabled(Capability::BracketedPaste));
    }

    #[test]
    fn kitty_term_hints_kitty_encoding() {
        let mut l = Ledger::with_defaults();
        seed_env(&mut l, "xterm-kitty", "truecolor", "");
        assert_eq!(l.key_encoding(), KeyEncoding::Kitty);
        assert_eq!(
            l.get(Capability::KeyEncoding).unwrap().source,
            Source::EnvHint
        );
    }

    #[test]
    fn plain_xterm_stays_on_the_legacy_encoding() {
        // Not modifyOtherKeys: its `CSI 27 ; mods ; code ~` replies cannot be decoded (#772).
        let mut l = Ledger::with_defaults();
        seed_env(&mut l, "xterm-256color", "", "");
        assert_eq!(l.key_encoding(), KeyEncoding::Legacy);
        assert!(l.enabled(Capability::BracketedPaste)); // hinted on
    }

    #[test]
    fn dumb_terminal_stays_at_safe_fallback() {
        let mut l = Ledger::with_defaults();
        seed_env(&mut l, "dumb", "", "");
        assert_eq!(l.key_encoding(), KeyEncoding::Legacy);
        assert!(!l.enabled(Capability::BracketedPaste));
    }

    #[test]
    fn env_hint_never_beats_a_user_override() {
        let mut l = Ledger::with_defaults();
        l.set_override(
            Capability::KeyEncoding,
            CapValue::Encoding(KeyEncoding::Legacy),
        );
        seed_env(&mut l, "xterm-kitty", "", "kitty");
        assert_eq!(l.key_encoding(), KeyEncoding::Legacy); // override held
    }
}
