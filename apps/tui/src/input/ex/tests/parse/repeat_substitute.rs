use crate::input::ex::*;

/// The repeat spec `line` parses to, or a panic naming what it parsed to instead.
fn repeat(line: &str) -> SubSpec {
    match parse_ex(line) {
        Ex::RepeatSubstitute(spec) => spec,
        other => panic!("`:{line}` is not a repeat-substitute: {other:?}"),
    }
}

#[test]
fn bare_s_and_ampersand_drop_flags_on_the_current_line() {
    // Bare `:s` and `:&` both repeat the last `:s` on the current line WITHOUT its flags.
    for line in ["s", "&"] {
        let spec = repeat(line);
        assert_eq!(spec.range, SubRange::CurrentLine, "`:{line}`");
        assert!(
            !spec.keep_flags && !spec.global && spec.count.is_none(),
            "`:{line}`"
        );
    }
}

#[test]
fn double_ampersand_keeps_flags() {
    // `:&&` KEEPS the stored flags: the second `&` is the `&` flag.
    let spec = repeat("&&");
    assert!(spec.keep_flags && !spec.global);
    // A third `&` is no flag (nvim: E488).
    assert!(matches!(parse_ex("&&&"), Ex::Fail(m) if m.starts_with("E488")));
}

#[test]
fn s_with_only_flags_uses_the_given_flags() {
    // `:s g` and `:sg` (space optional) both mean "repeat with the given flag(s)".
    for line in ["s g", "sg"] {
        let spec = repeat(line);
        assert!(
            spec.global && !spec.keep_flags,
            "`:{line}` = repeat with `g`"
        );
    }
    assert_eq!(repeat("s i").ignore_case, Some(true));
    assert_eq!(repeat("sI").ignore_case, Some(false));
}

/// #1941: every `:s///` flag, `&` first, and a count, for `:&`, `:&&` and `:s` (nvim v0.12.7 `i1941_*`).
#[test]
fn repeat_forms_take_every_flag_and_a_count() {
    let spec = repeat("&&g");
    assert!(
        spec.keep_flags && spec.global,
        "`:&&g` toggles the kept `g`"
    );
    let spec = repeat("&g");
    assert!(!spec.keep_flags && spec.global);
    let spec = repeat("&&c");
    assert!(spec.keep_flags && spec.confirm);
    let spec = repeat("sgn");
    assert!(spec.global && spec.count_only);
    assert_eq!(repeat("s gn"), spec);
    let spec = repeat("sce");
    assert!(spec.confirm && spec.quiet);
    assert!(repeat("s e").quiet);
    assert!(repeat("s p").print.is_some());
    assert!(repeat("sr").last_search);
    assert!(repeat("&&n").count_only);
    assert_eq!(repeat("&& 2").count, Some(2));
    let spec = repeat("s g 2");
    assert!(spec.global && spec.count == Some(2));
    assert_eq!(repeat("s 3").count, Some(3));
    assert_eq!(repeat("s2").count, Some(2));
    assert!(matches!(parse_ex("&&0"), Ex::Fail(m) if m.starts_with("E939")));
    assert!(matches!(parse_ex("&&gx"), Ex::Fail(m) if m.starts_with("E488")));
}

/// Which `:s…` words are `:s`: nvim's `find_ex_command` exceptions, and `E146` for a letter after a blank.
#[test]
fn only_the_s_words_nvim_reads_as_s_repeat() {
    for line in ["sc", "sgc", "sce", "si", "sI", "sr", "sri", "substitute g"] {
        repeat(line);
    }
    // Other commands' abbreviations, or nothing ruse runs as `:s`.
    for line in ["sig", "sil", "sim", "scs", "scr", "sre", "sx"] {
        assert!(
            !matches!(parse_ex(line), Ex::RepeatSubstitute(_)),
            "`:{line}` is not `:s`"
        );
    }
    for line in ["s n", "s l", "s x"] {
        assert!(
            matches!(parse_ex(line), Ex::Fail(m) if m.starts_with("E146")),
            "`:{line}`"
        );
    }
}

#[test]
fn ranges_resolve_for_every_form() {
    let spec = repeat("2,3&&");
    assert_eq!(spec.range, SubRange::Lines(2, 3));
    assert!(spec.keep_flags);
    assert_eq!(repeat("%s").range, SubRange::WholeFile);
    assert_eq!(repeat("5&").range, SubRange::Lines(5, 5));
}

#[test]
fn real_substitute_and_other_verbs_are_not_repeat_forms() {
    // A real `:s/pat/rep/` stays a `Substitute`, not a repeat.
    assert!(matches!(parse_ex("s/a/b/"), Ex::Substitute(_)));
    // Other `s`-verbs fall through.
    assert!(matches!(parse_ex("sort"), Ex::Sort(..)));
    assert!(matches!(parse_ex("split"), Ex::Split));
    assert!(matches!(parse_ex("sx"), Ex::Unknown(_))); // `x` is not a repeat flag
}
