pub(super) mod resolver;

use super::*;

#[test]
fn abbreviations_resolve_like_nvim() {
    for (typed, want) in [
        ("wr", "w"),
        ("write", "w"),
        ("del", "delete"),
        ("d", "delete"),
        ("clos", "close"),
        ("ju", "jumps"),
        ("bu 2", "buffer 2"),
        ("b2", "buffer2"),
        ("su/a/b/", "s/a/b/"),
        ("2,3subs/a/b/g", "2,3s/a/b/g"),
        ("norm x", "normal x"),
        ("norma! x", "normal! x"),
        ("bN", "bprevious"),
        ("e!", "edit!"),
        ("q!", "q!"),
        ("quita!", "qa!"),
        ("glo/a/d", "g/a/d"),
        ("mo0", "move0"),
        ("co.", "copy."),
        ("'a,'bd", "'a,'bdelete"),
    ] {
        assert_eq!(resolve_command_word(typed), want, ":{typed}");
    }
}

#[test]
fn other_commands_words_stay_as_typed() {
    // Too short for an implemented command (nvim resolves them elsewhere), ruse's own commands, the
    // `:s{flags}` form, and non-letter commands.
    for typed in [
        "sig", "sil", "ca", "no", "nor", "cl", "mar", "sg", "sI", "sc", "sr", "fmt", "diag",
        "rn x", "!ls", "&&", ">>", "", "normalx",
    ] {
        assert_eq!(resolve_command_word(typed), typed, ":{typed}");
    }
}

#[test]
fn modifiers_strip_before_the_range() {
    assert_eq!(
        strip_modifiers("silent 2d"),
        (
            ExModifiers {
                silent: true,
                ..ExModifiers::default()
            },
            "2d"
        )
    );
    assert_eq!(
        strip_modifiers("sil! verb noa s/a/b/"),
        (
            ExModifiers {
                silent: true,
                silent_errors: true,
                verbose: true,
                ..ExModifiers::default()
            },
            "s/a/b/"
        )
    );
    assert_eq!(
        strip_modifiers("silent unsilent d"),
        (ExModifiers::default(), "d")
    );
    assert_eq!(strip_modifiers("si d").1, "si d");
    assert_eq!(strip_modifiers("silentx").1, "silentx");
    assert_eq!(strip_modifiers("d").1, "d");
    let (mods, rest) = strip_modifiers("keepj keepp keepa 2d");
    assert!(mods.keep_jumps && mods.keep_patterns && mods.keep_alt);
    assert_eq!(rest, "2d");
    // Too short for `:keepjumps`, so nvim reads `:keep` as `:keepmarks` (`fullcommand('keep')`).
    let (mods, rest) = strip_modifiers("keep d");
    assert!(!mods.keep_jumps);
    assert_eq!(rest, "d");
    let (mods, rest) = strip_modifiers("filter /a b/ %p");
    assert_eq!(mods.filter, Some(("a b".to_string(), false)));
    assert_eq!(rest, "%p");
    let (mods, rest) = strip_modifiers("filt! foo nu");
    assert_eq!(mods.filter, Some(("foo".to_string(), true)));
    assert_eq!(rest, "nu");
}
