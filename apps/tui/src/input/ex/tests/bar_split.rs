//! DT-2 and DT-3 of RFC-0033 (§ 7.1, slice 1b): the lazy, table-driven `|` separation
//! ([`next_command`]) against the eager one it replaces ([`legacy::split_bar`], kept verbatim below). Every
//! line of the committed corpus (`dt2_lines.txt`, written by `tools/parity/collect_ex_lines.py`) must
//! split into commands that parse the same, except the lines listed in [`INTENDED`], each one a divergence
//! from nvim that slice 1b fixes. The property test adds generated lines, Latin-1 chars included (#1642).

use proptest::prelude::*;

use crate::input::ex::*;
use crate::input::{strip_modifiers, ExModifiers};

/// The corpus: the Ex lines the repo's tests and oracle fixtures type.
const CORPUS: &str = include_str!("../dt2_lines.txt");

/// The lines whose commands now parse differently, with the RFC-0033 § 1.2 row each change fixes.
/// "same at runtime" marks a comment that `app::ex_range` already dropped before the parse; it now goes at
/// the split.
const INTENDED: &[(&str, &str)] = &[
    ("\"x", "N3: a comment line"),
    ("\"x|2d", "N3: the comment owns the `|`"),
    ("2d|\"x", "N3: a comment after `|`"),
    ("3\"x", "N3: a range, then a comment"),
    ("2d \"x", "N3: same at runtime"),
    ("d \" c", "N3: same at runtime"),
    ("d\"2", "N3: same at runtime"),
    ("j \" c", "N3: same at runtime"),
    (
        "set ts=8 sw=2 et \"sw=6",
        "N3: `:set` ended its arguments at `\"` already",
    ),
    (
        "put \"a",
        "N3: `\"` starts a comment, so the unnamed register is put",
    ),
    ("2y \"|put", "N3b: the comment owns `|put`"),
    ("2d|", "N4: an empty command does nothing"),
    ("s/b/x/|", "N4: an empty command does nothing"),
    ("2|", "N4: `:2|` prints line 2"),
    ("2|d", "N4: `:2|` prints line 2"),
    ("|", "N4: `:|` prints the current line"),
    ("|d", "N4: `:|` prints the current line"),
    ("foo|2d", "N5: an unknown command owns the rest"),
    ("nosuch|d", "N5: an unknown command owns the rest"),
    ("1t0|bogus|2t0", "N5: an unknown command owns the rest"),
    ("silent! foo|2d", "N5: an unknown command owns the rest"),
    ("sort /a|b/", "N2: the `|` is in the sort pattern"),
    ("terminal echo a|cat", "N1: `:terminal` owns the rest"),
    ("te echo  a | echo b", "N1: `:terminal` owns the rest"),
    ("keepj", "N8: a modifier alone does nothing"),
    ("keepj|d", "N8: a modifier, then `|`, prints"),
    (
        "d\\|d",
        "N9: `\\|` is part of `:d`'s argument, which it ignores",
    ),
    (
        "\u{85}d",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{85}sil ",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{a0}\"x",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{a0}d",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{a0}sil ",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{a0}sil d",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{a0}|d",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "\u{3000}d",
        "#2436: a leading Unicode blank starts an unknown command",
    ),
    (
        "2d|\u{85}sil d",
        "#2436: a Unicode blank after `|` starts an unknown command",
    ),
    (
        "2d|\u{a0}sil d",
        "#2436: a Unicode blank after `|` starts an unknown command",
    ),
    (
        "2d|\u{3000}sil d",
        "#2436: a Unicode blank after `|` starts an unknown command",
    ),
    (
        "d|\u{85}d",
        "#2436: a Unicode blank after `|` starts an unknown command",
    ),
    (
        "d|\u{a0}d",
        "#2436: a Unicode blank after `|` starts an unknown command",
    ),
    (
        "d|\u{3000}d",
        "#2436: a Unicode blank after `|` starts an unknown command",
    ),
    (
        "$iput ='a\\|b'",
        "N9: `\\|` is a `|` in the `=` expression (`:iput` is still unknown)",
    ),
];

/// The parsed commands of `pieces`, as the session runs them: modifiers stripped, empty commands
/// skipped.
fn parsed(pieces: Vec<String>) -> Vec<(ExModifiers, Ex)> {
    pieces
        .iter()
        .map(|p| strip_modifiers(p))
        .filter(|(m, c)| {
            !c.trim_matches(|c: char| c.is_ascii_whitespace()).is_empty() || m.filter.is_some()
        })
        .map(|(m, c)| (m, parse_ex(c)))
        .collect()
}

fn legacy_parsed(line: &str) -> Vec<(ExModifiers, Ex)> {
    legacy::split_bar(line)
        .iter()
        .map(|p| strip_modifiers(p))
        .map(|(m, c)| (m, parse_ex(c)))
        .collect()
}

#[test]
fn corpus_lines_parse_as_before_except_the_intended_fixes() {
    let mut changed = Vec::new();
    let mut lines = 0;
    for line in CORPUS.lines().filter(|l| !l.trim().is_empty()) {
        lines += 1;
        if parsed(split_bar(line)) != legacy_parsed(line) {
            changed.push(line);
        }
    }
    assert!(lines > 1000, "{lines} corpus lines");
    let intended: Vec<&str> = INTENDED.iter().map(|i| i.0).collect();
    let unexpected: Vec<&&str> = changed.iter().filter(|l| !intended.contains(l)).collect();
    assert!(
        unexpected.is_empty(),
        "changed without a reason: {unexpected:#?}"
    );
    let stale: Vec<&&str> = intended.iter().filter(|l| !changed.contains(l)).collect();
    assert!(stale.is_empty(), "listed but unchanged: {stale:#?}");
}

#[test]
fn the_data_changing_rows_are_fixed() {
    // N5: an unknown command owns the rest of its line, so `2d` never runs (and `:silent!` hides only the
    // E492). N3b: `"` starts a comment, so `:put` never runs.
    assert_eq!(
        next_command("silent! foo|2d"),
        ("silent! foo|2d".into(), None)
    );
    assert_eq!(next_command("foo|2d"), ("foo|2d".into(), None));
    assert_eq!(next_command("2y \"|put"), ("2y ".into(), None));
    for (text, keys, want) in [
        ("a\nb\nc", ":silent! foo|2d<CR>", "a\nb\nc"),
        ("a\nb\nc", ":2y \"|put<CR>", "a\nb\nc"),
        ("a\nb\nc", ":$pu ='a\\|b'|1d<CR>", "b\nc\na|b"),
        // A `:s///c` loop a `:g` started ends the `:g` with no rest run, as before slice 1b (#1978 is
        // the resume): never the rest once, outside the `:g`.
        ("ax\nb\nax\nz", ":g/a/s/a/b/c|$d<CR>yy", "bx\nb\nax\nz"),
    ] {
        let mut h = crate::headless::Headless::vim(text);
        h.keys(keys);
        assert_eq!(h.text().trim_end_matches('\n'), want, "{keys}");
    }
}

/// nvim skips only ASCII blanks and `:` before a command (`skipwhite`), so a leading NO-BREAK SPACE, U+0085
/// or IDEOGRAPHIC SPACE starts an unknown command: E492, the line unchanged, and the rest of the line is the
/// unknown command's (#2298, #2436; nvim 0.13 in `tools/parity/fixtures/nvim/i2436.jsonl`).
#[test]
fn a_leading_unicode_blank_is_no_blank() {
    for lead in ["\u{a0}", "\u{85}", "\u{3000}"] {
        assert_eq!(
            next_command(&format!("{lead}sil |d")),
            (format!("{lead}sil |d"), None)
        );
        for cmd in ["sil ", "d", "sil d", "", "|d", "\"x"] {
            let keys = format!("{}{lead}{cmd}<CR>", ":");
            let mut h = crate::headless::Headless::vim("a\nb");
            h.keys(&keys);
            assert_eq!(h.text().trim_end_matches('\n'), "a\nb", "{keys:?}");
            assert!(h.status().starts_with("E492"), "{keys:?}: {:?}", h.status());
        }
    }
    // ASCII blanks and `:` are still skipped.
    for keys in [": d<CR>", ":<C-v><Tab>d<CR>", ":  :d<CR>"] {
        let mut h = crate::headless::Headless::vim("a\nb");
        h.keys(keys);
        assert_eq!(h.text().trim_end_matches('\n'), "b", "{keys:?}");
    }
}

/// The same rule inside a line (nvim 0.13, `i2436.jsonl`): a Unicode blank in a range or after `|` is an
/// unknown command (E492), after a command name or between its arguments a trailing char (E488), and
/// `:normal` takes it as its first key, which fails and ends the keys.
#[test]
fn a_unicode_blank_inside_a_line_is_no_blank() {
    let cases = [
        ("1@,2d", "E492", "a\nb\nc\nd"),
        ("1,@2d", "E492", "a\nb\nc\nd"),
        ("2@d", "E492", "a\nb\nc\nd"),
        ("d@", "E488", "a\nb\nc\nd"),
        ("d@x", "E488", "a\nb\nc\nd"),
        ("d x@2", "E488", "a\nb\nc\nd"),
        ("j@", "E488", "a\nb\nc\nd"),
        (">@", "E488", "a\nb\nc\nd"),
        ("pu@", "E488", "a\nb\nc\nd"),
        ("m@0", "E488", "a\nb\nc\nd"),
        ("m0@", "E488", "a\nb\nc\nd"),
        ("2t@0", "E488", "a\nb\nc\nd"),
        ("y@a", "E488", "a\nb\nc\nd"),
        ("s/a/x/g@", "E488", "a\nb\nc\nd"),
        ("norm@x", "", "a\nb\nc\nd"),
        ("d|@d", "E492", "b\nc\nd"),
        ("2d|@sil d", "E492", "a\nc\nd"),
    ];
    for (pat, emsg, text) in cases {
        for blank in ["\u{a0}", "\u{85}", "\u{3000}"] {
            let keys = format!("{}{}<CR>", ":", pat.replace('@', blank));
            let mut h = crate::headless::Headless::vim("a\nb\nc\nd");
            h.keys(&keys);
            assert_eq!(h.text().trim_end_matches('\n'), text, "{keys:?}");
            assert_eq!(h.emsg(), emsg, "{keys:?}");
        }
    }
}

#[test]
fn commands_end_where_nvim_ends_them() {
    let split = |l: &str| split_bar(l);
    // N1: `:terminal` has no TRLBAR. N2: the `|` in a `:sort` pattern is part of it.
    assert_eq!(split("terminal echo a|cat"), ["terminal echo a|cat"]);
    assert_eq!(split("sort /a|b/"), ["sort /a|b/"]);
    assert_eq!(split("sort /a|b/ |d"), ["sort /a|b/ ", "d"]);
    assert_eq!(split("sort|d"), ["sort", "d"]);
    // N3: `"` is a comment after a command that takes no `"`, and on a line of its own.
    assert_eq!(split("2d|\"x"), ["2d", ""]);
    assert_eq!(split("\"x|2d"), [""]);
    assert_eq!(split("3\"x"), ["3"]);
    assert_eq!(split("2d \"x"), ["2d "]);
    // A command that takes a `"` keeps it: `:normal`, `:g`, `:s`, `:reg`.
    assert_eq!(split("normal \"ayy"), ["normal \"ayy"]);
    assert_eq!(split("s/a/\"/|d"), ["s/a/\"/", "d"]);
    // N4: an address with no command prints its line; an empty command does nothing.
    assert_eq!(split("2|d"), ["2 p", "d"]);
    assert_eq!(split("|d"), ["p", "d"]);
    assert_eq!(split("2d|"), ["2d", ""]);
    // N8: a modifier alone is an empty command, and before a `|` prints.
    assert_eq!(split("keepj"), ["keepj"]);
    assert_eq!(split("keepj|d"), ["keepj p", "d"]);
    // N9: `\|` is a literal `|`; a command without free text ignores it and what follows.
    assert_eq!(split("d\\|d"), ["d"]);
    assert_eq!(split("set ts=8 \\| set"), ["set ts=8 | set"]);
    // Unchanged: `:g`, `:normal` and the shell forms own the rest; `:s` ends after its flags.
    assert_eq!(split("g/a/d|d"), ["g/a/d|d"]);
    assert_eq!(split("normal x|3d"), ["normal x|3d"]);
    assert_eq!(split("2d|normal x|3d"), ["2d", "normal x|3d"]);
    assert_eq!(split("r !ls|wc"), ["r !ls|wc"]);
    assert_eq!(split("w !cat|x"), ["w !cat|x"]);
    assert_eq!(split("s/a|b/X/|d"), ["s/a|b/X/", "d"]);
    assert_eq!(split("s/a\\|b/X/|d"), ["s/a\\|b/X/", "d"]);
    // #2157: also after the blanks before the delimiter.
    assert_eq!(split("s /a|b/X/|d"), ["s /a|b/X/", "d"]);
    assert_eq!(split("sil normal x|y"), ["sil normal x|y"]);
    assert_eq!(
        split("set ts=8|set sw=4|:set noet"),
        ["set ts=8", "set sw=4", "set noet"]
    );
    // `:@"` runs a register; ruse's own commands split at `|` as before.
    assert_eq!(split("@\"|d"), ["@\"", "d"]);
    assert_eq!(split("fmt|d"), ["fmt", "d"]);
    // The `=` register takes the rest of `:put`'s argument as its expression: `\|` is a `|` in it, not the
    // end of what `:put` reads (nvim v0.12.6: `:$pu ='a\|b'` appends `a|b`).
    assert_eq!(split("$pu ='a\\|b'"), ["$pu ='a|b'"]);
    assert_eq!(split("$pu ='a\\|b'|1d"), ["$pu ='a|b'", "1d"]);
    assert_eq!(split("$iput ='a\\|b'"), ["$iput ='a|b'"]);
    assert_eq!(split("pu! ='x'|1d"), ["pu! ='x'", "1d"]);
    // Latin-1 chars (a raw byte, #1642) end a command word and are never a separator.
    assert_eq!(split("d\u{e9}|d"), ["d\u{e9}", "d"]);
    assert_eq!(split("s/\u{ff}/x/|d"), ["s/\u{ff}/x/", "d"]);
}

/// A token of a generated line: ranges, command-word prefixes, separators, quotes, escapes, `CTRL-V` and
/// Latin-1 chars.
fn token() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "d",
            "s/a/b/",
            "sort",
            "g/a/",
            "normal ",
            "set ts=8",
            "p",
            "put",
            "y",
            "j",
            "k",
            "sil ",
            "keepj ",
            "!",
            "&&",
            "=",
            "foo",
            "terminal ",
            "r !",
            "w !",
            "fmt",
        ])
        .prop_map(str::to_string),
        "[0-9,.$%;+'<>-]{1,3}",
        "[ |\"\\\\/a]{1,2}",
        Just("\u{16}".to_string()),
        "[\u{80}-\u{ff}]{1,2}",
    ]
}

proptest! {
    #[test]
    fn generated_lines_split_at_char_boundaries_and_as_before_without_separators(
        parts in prop::collection::vec(token(), 1..7)
    ) {
        let line: String = parts.concat();
        let (piece, rest) = next_command(&line);
        if let Some(rest) = &rest {
            prop_assert!(line.ends_with(rest.as_str()), "rest {rest:?} of {line:?}");
        }
        prop_assert!(piece.len() <= line.len() + 2);
        // The legacy split skips any Unicode blank before a command, nvim only ASCII ones (#2298, #2436):
        // a line that starts with a NO-BREAK SPACE or U+0085 is not plain.
        let lead = |unicode: bool| {
            line.trim_start_matches(|c: char| c == ':' || if unicode { c.is_whitespace() } else { c.is_ascii_whitespace() })
                .len()
        };
        let plain = !line.trim().is_empty() && !line.contains(['|', '"', '\\', '\u{16}'])
            && lead(true) == lead(false)
            && strip_modifiers(&line).1.len() == line.trim_start_matches([' ', '\t', ':']).len();
        if plain {
            prop_assert_eq!(parsed(split_bar(&line)), legacy_parsed(&line));
        }
    }
}

/// The eager `|` separation before RFC-0033 slice 1b, verbatim: the oracle of DT-2. Deleted with the
/// rest of the legacy pipeline after slice 3b.
mod legacy {
    /// Split a typed `:`-line into the commands its `|` separators chain (`:help :bar`), in order. Each piece
    /// has its leading whitespace and `:` stripped. As in Vim:
    /// - `:g`/`:v`, `:normal`, and the `!` shell forms (`:!`, `:{range}!`, `:r !`) see the `|` as part of their
    ///   argument, so the rest of the line is theirs;
    /// - `:s/pat/rep/` splits only after its flags: a `|` inside the pattern or replacement is literal;
    /// - `\|` never splits. Unlike Vim the backslash is KEPT, so a regex alternation in a `:sort /a\|b/`
    ///   pattern survives (Vim drops it for commands that do not parse their own `|`).
    ///
    /// A line without a separator comes back as one piece, unchanged.
    pub(super) fn split_bar(line: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = line;
        loop {
            let cmd = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ':');
            let (piece, next) = split_first_command(cmd);
            out.push(piece.to_string());
            match next {
                Some(n) => rest = n,
                None => return out,
            }
        }
    }

    /// One step of [`split_bar`]: the first command of `cmd` and the text after its separating `|`, if any.
    fn split_first_command(cmd: &str) -> (&str, Option<&str>) {
        // Skip the range prefix (line numbers, `.`/`$`/`%`, `,`/`;`, relative `+`/`-` offsets, `'x` marks).
        let bytes = cmd.as_bytes();
        // Command modifiers (`:silent normal x|y`) come before the range; the command after them decides.
        let mut i = cmd.len() - crate::input::strip_modifiers(cmd).1.len();
        while i < bytes.len() {
            match bytes[i] {
                b'0'..=b'9'
                | b','
                | b';'
                | b'%'
                | b'*'
                | b'.'
                | b'$'
                | b'+'
                | b'-'
                | b' '
                | b'\t' => i += 1,
                b'\'' | b'\\' if i + 1 < bytes.len() => {
                    i += 1;
                    i += cmd[i..].chars().next().map_or(0, char::len_utf8);
                }
                // A pattern address (`:/a|b/d`): its `|` is part of the pattern.
                delim @ (b'/' | b'?') => {
                    i = skip_unescaped(cmd, i + 1, delim as char, 1).unwrap_or(bytes.len());
                }
                _ => break,
            }
        }
        let after_range = &cmd[i..];
        let verb_len = after_range
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after_range.len());
        let verb = &after_range[..verb_len];
        let arg = &after_range[verb_len..];
        let whole = || (cmd, None);
        // Commands whose argument runs to the end of the line, `|` included.
        let is_prefix = |full: &str, min: usize| verb.len() >= min && full.starts_with(verb);
        if verb.is_empty() && arg.starts_with('!')
            || is_prefix("global", 1)
            || is_prefix("vglobal", 1)
            || is_prefix("normal", 4)
            || is_prefix("folddoopen", 5)
            || is_prefix("folddoclosed", 7)
            || (is_prefix("read", 1) && arg.trim_start().starts_with('!'))
            // `:w !cmd` / `:up !cmd` pipe to a shell command (the `!` after a blank; `:w!` is the bang).
            || ((is_prefix("write", 1) || is_prefix("update", 2))
                && arg.starts_with(char::is_whitespace)
                && arg.trim_start().starts_with('!'))
        {
            return whole();
        }
        // `:s/pat/rep/flags` — scan past the pattern and the replacement first.
        let mut scan_from = i;
        if is_prefix("substitute", 1) {
            if let Some(delim) = arg.chars().next() {
                if delim.is_ascii_punctuation() && !matches!(delim, '\\' | '"' | '|') {
                    let body_start = i + verb_len + delim.len_utf8();
                    let pend = body_start
                        + ruse_core::pattern::skip_regexp(&cmd[body_start..], delim, true);
                    let rep_start = cmd[pend..]
                        .starts_with(delim)
                        .then(|| pend + delim.len_utf8());
                    match rep_start.and_then(|r| skip_unescaped(cmd, r, delim, 1)) {
                        Some(end) => scan_from = end,
                        None => return whole(), // an unterminated pattern/replacement owns the `|`
                    }
                }
            }
        }
        let mut chars = cmd[scan_from..].char_indices();
        while let Some((j, c)) = chars.next() {
            match c {
                '\\' => {
                    chars.next(); // an escaped char (`\|` included) never separates
                }
                '|' => {
                    let at = scan_from + j;
                    return (&cmd[..at], Some(&cmd[at + 1..]));
                }
                _ => {}
            }
        }
        (cmd, None)
    }

    /// The byte offset just past the `n`-th unescaped `delim` in `s` from `from` (a `\` escapes the next char),
    /// or `None` when fewer than `n` delimiters follow.
    fn skip_unescaped(s: &str, from: usize, delim: char, n: usize) -> Option<usize> {
        let mut seen = 0;
        let mut chars = s[from..].char_indices();
        while let Some((j, c)) = chars.next() {
            if c == '\\' {
                chars.next();
            } else if c == delim {
                seen += 1;
                if seen == n {
                    return Some(from + j + c.len_utf8());
                }
            }
        }
        None
    }
}
