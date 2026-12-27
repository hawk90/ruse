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

    // No env hint for xterm modifyOtherKeys: it follows the probe ([`fall_back_to_modify_other_keys`]).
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

/// The keyboard ladder's middle rung (RFC-0030 R6, #1118; INV-CAP-DEGRADE): a probe fenced with no kitty reply
/// asks for xterm's modifyOtherKeys, as nvim does (`tui.c:2585-2595`; the request goes out on the DA1 reply,
/// `tui.c:313-330`). Not when the fence never came, nor on an `xterm-kitty` family `$TERM` (nvim), nor VTE below 5400
/// (`$VTE_VERSION`, nvim), nor on `TERM=dumb` (ruse's own: a dumb terminal prints the bytes), nor when the loop
/// reads with crossterm (`ruse_reader` false: `RUSE_INPUT=crossterm`), whose parser drops `CSI 27 ; m ; c ~`.
/// No confirmation is asked (tmux 3.8 answers no XTQMODKEYS): a terminal that ignores the request sends the
/// legacy bytes, which decode as before. `$RUSE_NO_KITTY` forces the legacy rung afterwards.
pub fn fall_back_to_modify_other_keys(
    ledger: &mut Ledger,
    fenced: bool,
    term: &str,
    vte_version: &str,
    ruse_reader: bool,
) {
    let old_vte = matches!(vte_version.trim().parse::<u32>(), Ok(v) if v != 0 && v < 5400);
    if !fenced
        || !ruse_reader
        || ledger.key_encoding() != KeyEncoding::Legacy
        || term_family(term, "xterm-kitty")
        || term == "dumb"
        || old_vte
    {
        return;
    }
    ledger.record(
        Capability::KeyEncoding,
        Entry {
            value: CapValue::Encoding(KeyEncoding::Xterm),
            source: Source::Probed,
            confidence: Confidence::Assumed,
        },
    );
}

/// nvim's `terminfo_is_term_family` (`tui/terminfo.c:31-45`): `term` is `family`, or `family` then `-` or `.`.
fn term_family(term: &str, family: &str) -> bool {
    term.strip_prefix(family)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.']))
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
/// * `no_kitty` — `$RUSE_NO_KITTY`: force the legacy keyboard encoding (no kitty push, no modifyOtherKeys).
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
mod tests;
