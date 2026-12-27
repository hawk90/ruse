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
    // modifyOtherKeys is never an env hint: it waits for the probe's fence (RFC-0030 R6).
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

/// RFC-0030 R6: the kitty `$TERM` exclusion is nvim's `terminfo_is_term_family(term, "xterm-kitty")`.
#[test]
fn modify_other_keys_skips_the_xterm_kitty_family_only() {
    for (term, asked) in [
        ("xterm-kitty", false),
        ("xterm-kitty-direct", false),
        ("xterm-kitty.tmux", false),
        ("xterm-kittyish", true),
        ("xterm", true),
    ] {
        let mut l = Ledger::with_defaults();
        fall_back_to_modify_other_keys(&mut l, true, term, "", true);
        assert_eq!(l.key_encoding() == KeyEncoding::Xterm, asked, "{term}");
    }
}
