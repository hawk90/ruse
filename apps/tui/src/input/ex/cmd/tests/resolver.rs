//! DT-1 of RFC-0033 (§ 7.1, slice 1a): the resolver over nvim's whole table ([`crate::input::ex::resolve`])
//! changes no behavior. Every word and every line gives what the legacy hand-maintained table
//! ([`legacy`], at the end of this file) gave: the same rewritten spelling, the same `Ex`, the same
//! completion names. Also the `RUSE_COMMANDS` collision check and the `STUB` texts.

use proptest::prelude::*;

use crate::input::ex::cmd::{command_names, full_command_name, is_bare_stub, resolve_command_word};
use crate::input::ex::cmd::{IMPLEMENTED, RUSE_COMMANDS, STUB};
use crate::input::ex::table::EX_TABLE;
use crate::input::{parse_ex, Ex};

/// Every word the differential walks: each prefix of each nvim command name and of each of ruse's own
/// commands, the `one_letter_cmd` forms (`s` and `k` with letters glued on), `:delete` with its flag
/// letters, and uppercase words.
fn words() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let names = EX_TABLE
        .iter()
        .map(|d| d.name)
        .chain(RUSE_COMMANDS.iter().copied());
    for name in names {
        let letters: String = name.chars().take_while(char::is_ascii_alphabetic).collect();
        for k in 1..=letters.len() {
            out.push(letters[..k].to_string());
        }
        out.push(format!("{letters}x"));
    }
    let alpha: Vec<char> = ('a'..='z').chain('A'..='Z').collect();
    for &a in &alpha {
        out.push(format!("s{a}"));
        out.push(format!("k{a}"));
        out.push(a.to_string());
        for &b in &alpha {
            out.push(format!("s{a}{b}"));
        }
    }
    for d in ["d", "de", "del", "dele", "delet", "delete"] {
        for f in ["l", "p", "ll", "lp", "x"] {
            out.push(format!("{d}{f}"));
        }
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn every_word_resolves_as_the_legacy_table_did() {
    let words = words();
    assert!(words.len() > 5000, "{} words", words.len());
    for w in &words {
        assert_eq!(
            resolve_command_word(w),
            legacy::resolve_command_word(w),
            ":{w}"
        );
        assert_eq!(full_command_name(w), legacy::full_command_name(w), ":{w}");
    }
}

#[test]
fn completion_offers_the_same_names() {
    assert!(command_names()
        .take(IMPLEMENTED.len())
        .eq(legacy::command_names()));
}

/// The ranges and arguments each word is tried with at line level.
const RANGES: &[&str] = &["", "2", "%", "1,2"];
const ARGS: &[&str] = &["", "!", " x", " a 2", "/a/b/g", " list", "|d", "!ls", " 0"];

#[test]
fn every_line_parses_as_the_legacy_pipeline_did() {
    let words = words();
    let mut lines = 0;
    for w in words.iter().filter(|w| w.len() <= 6) {
        for r in RANGES {
            for a in ARGS {
                let line = format!("{r}{w}{a}");
                assert_eq!(parse_ex(&line), legacy::parse_ex(&line), ":{line}");
                lines += 1;
            }
        }
    }
    assert!(lines > 50_000, "{lines} lines");
}

/// The Ex lines the repo's own tests and oracle fixtures type: `parse_ex("…")` literals in the crate's
/// sources and the `:…<CR>` runs of the nvim fixture inputs.
fn corpus() -> Vec<String> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = Vec::new();
    let mut dirs = vec![root.join("src"), root.join("tests")];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let src = std::fs::read_to_string(&p).unwrap_or_default();
                for part in src.split("parse_ex(\"").skip(1) {
                    out.push(rust_literal(part));
                }
            }
        }
    }
    let fixtures = root.join("../../tools/parity/fixtures/nvim");
    for e in std::fs::read_dir(fixtures).into_iter().flatten().flatten() {
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        for keys in text.split("\"keys\": \"").skip(1) {
            let keys = &keys[..keys.find('"').unwrap_or(keys.len())];
            for cmd in keys.split(':').skip(1) {
                if let Some(end) = cmd.find("<CR>") {
                    out.push(cmd[..end].to_string());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The text of a Rust string literal whose opening quote has been consumed, up to its closing quote.
fn rust_literal(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => break,
            },
            c => out.push(c),
        }
    }
    out
}

#[test]
fn every_corpus_line_parses_as_the_legacy_pipeline_did() {
    let lines = corpus();
    assert!(lines.len() > 500, "{} corpus lines", lines.len());
    for line in &lines {
        for piece in crate::input::split_bar(line) {
            assert_eq!(parse_ex(&piece), legacy::parse_ex(&piece), ":{piece}");
        }
    }
}

#[test]
fn stub_texts_equal_the_legacy_ones() {
    // Byte for byte, as the status line shows them (RFC-0033 slice 1a).
    for (keys, want) in [
        (":sig<CR>", "E471: Argument required"),
        (":sign<CR>", "E471: Argument required"),
        (":sig list<CR>", "E492: Not an editor command: sig list"),
        (":sign list<CR>", "E492: Not an editor command: sign list"),
    ] {
        let mut h = crate::headless::Headless::vim("a");
        h.keys(keys);
        assert_eq!(h.status(), want, "{keys}");
    }
    assert_eq!(parse_ex("sig"), Ex::Fail("E471: Argument required".into()));
    assert_eq!(parse_ex("sign list"), Ex::Unknown("sign list".into()));
    assert!(!is_bare_stub("si") && !is_bare_stub("2sig") && !is_bare_stub("sig!"));
    // A stub is never implemented: the census (slice 5) and completion must not count it.
    for s in STUB {
        assert!(!IMPLEMENTED.iter().any(|c| c.0 == *s), ":{s}");
        assert!(!command_names().any(|c| c == *s), ":{s}");
    }
}

#[test]
fn ruse_commands_resolve_to_no_nvim_command() {
    // RFC-0033 R1: ruse's own commands live outside nvim's namespace. If a new nvim pin adds a command one of
    // them abbreviates, this fails at the pin bump instead of silently shadowing it.
    for &c in RUSE_COMMANDS {
        let word: String = c.chars().take_while(char::is_ascii_alphabetic).collect();
        assert_eq!(
            crate::input::ex::cmd::ex_resolve::resolve(&word),
            None,
            ":{c}"
        );
    }
}

#[test]
fn implemented_rows_are_nvim_commands() {
    for (name, _) in IMPLEMENTED
        .iter()
        .copied()
        .chain(STUB.iter().map(|s| (*s, *s)))
    {
        assert!(
            crate::input::ex::cmd::ex_resolve::CmdId::named(name).is_some(),
            ":{name} is not in nvim's table"
        );
    }
}

/// A token of a generated ex line: ranges, command words, arguments, separators and Latin-1 chars (the
/// command line holds a raw byte as its Latin-1 char, #1642).
fn token() -> impl Strategy<Value = String> {
    let names: Vec<&'static str> = EX_TABLE.iter().map(|d| d.name).collect();
    prop_oneof![
        (0..names.len(), 1usize..8).prop_map(move |(i, k)| {
            let n = names[i];
            n.chars().take(k).collect()
        }),
        "[a-zA-Z]{1,4}",
        "[0-9,.$%;+'<>-]{1,3}",
        "[ !|\"\\\\/&~#=@]{1,2}",
        "[\u{80}-\u{ff}]{1,2}",
    ]
}

proptest! {
    #[test]
    fn any_line_resolves_and_parses_as_the_legacy_pipeline_did(
        parts in prop::collection::vec(token(), 1..6)
    ) {
        let line: String = parts.concat();
        prop_assert_eq!(resolve_command_word(&line), legacy::resolve_command_word(&line));
        prop_assert_eq!(parse_ex(&line), legacy::parse_ex(&line));
    }
}

mod legacy {
    //! The Ex command-word resolver as it was before RFC-0033 slice 1a (#1099's hand-maintained table), kept
    //! verbatim as the oracle of the differential tests (`resolver_tests.rs`): the new resolver over nvim's whole
    //! table must give the same spelling for every word and the same `Ex` for every line. Deleted with the rest
    //! of `mod legacy` after slice 3b (RFC-0033 § 7.1).

    use std::borrow::Cow;

    use crate::input::ex::cmd::{range_len, RUSE_COMMANDS};

    /// One implemented command: its full Vim name, the shortest abbreviation nvim accepts for it, and the
    /// spelling the ex parsers in `ex.rs` match.
    struct ExCommand {
        name: &'static str,
        min: usize,
        canonical: &'static str,
    }

    const fn cmd(name: &'static str, min: usize, canonical: &'static str) -> ExCommand {
        ExCommand {
            name,
            min,
            canonical,
        }
    }

    /// The implemented Vim commands with nvim v0.12.6's minimal abbreviations (`fullcommand()` probe).
    const COMMANDS: &[ExCommand] = &[
        cmd("write", 1, "w"),
        cmd("quit", 1, "q"),
        cmd("wq", 2, "wq"),
        cmd("xit", 1, "x"),
        cmd("exit", 3, "exit"),
        cmd("qall", 2, "qa"),
        cmd("update", 2, "update"),
        cmd("saveas", 3, "saveas"),
        cmd("wall", 2, "wall"),
        cmd("wqall", 3, "wqall"),
        cmd("xall", 2, "xall"),
        cmd("quitall", 5, "qa"),
        cmd("hide", 3, "hide"),
        cmd("split", 2, "split"),
        cmd("vsplit", 2, "vsplit"),
        cmd("close", 3, "close"),
        cmd("only", 2, "only"),
        cmd("terminal", 2, "terminal"),
        cmd("registers", 3, "registers"),
        cmd("display", 2, "display"),
        cmd("digraphs", 3, "digraphs"),
        cmd("marks", 5, "marks"),
        cmd("jumps", 2, "jumps"),
        cmd("changes", 7, "changes"),
        cmd("ascii", 2, "ascii"),
        cmd("nohlsearch", 3, "nohlsearch"),
        cmd("checkhealth", 3, "checkhealth"),
        cmd("checktime", 6, "checktime"),
        cmd("edit", 1, "edit"),
        cmd("enew", 3, "enew"),
        cmd("ls", 2, "ls"),
        cmd("lsp", 3, "lsp"),
        cmd("buffers", 7, "buffers"),
        cmd("files", 5, "files"),
        cmd("bnext", 2, "bnext"),
        cmd("bNext", 2, "bprevious"),
        cmd("bprevious", 2, "bprevious"),
        cmd("bdelete", 2, "bdelete"),
        cmd("buffer", 1, "buffer"),
        cmd("lmap", 2, "lmap"),
        cmd("lunmap", 2, "lunmap"),
        cmd("cquit", 2, "cquit"),
        cmd("read", 1, "read"),
        cmd("delete", 1, "delete"),
        cmd("yank", 1, "yank"),
        cmd("join", 1, "join"),
        cmd("move", 1, "move"),
        cmd("copy", 2, "copy"),
        cmd("t", 1, "t"),
        cmd("put", 2, "put"),
        cmd("sort", 3, "sort"),
        cmd("set", 2, "set"),
        cmd("setlocal", 4, "setlocal"),
        cmd("setglobal", 4, "setglobal"),
        cmd("options", 2, "options"),
        cmd("earlier", 2, "earlier"),
        cmd("later", 3, "later"),
        cmd("substitute", 1, "s"),
        cmd("global", 1, "g"),
        cmd("vglobal", 1, "v"),
        cmd("normal", 4, "normal"),
        cmd("trust", 3, "trust"),
        // #609: the print family, `:retab` and the Insert starters.
        cmd("print", 1, "print"),
        cmd("list", 1, "list"),
        cmd("number", 2, "number"),
        cmd("z", 1, "z"),
        cmd("retab", 3, "retab"),
        cmd("startinsert", 4, "startinsert"),
        cmd("startreplace", 6, "startreplace"),
        cmd("startgreplace", 6, "startgreplace"),
        cmd("stopinsert", 5, "stopinsert"),
        // #988: suspend to the shell.
        cmd("stop", 2, "stop"),
        cmd("suspend", 3, "suspend"),
        // #610: the working directory and the file name.
        cmd("pwd", 2, "pwd"),
        cmd("cd", 2, "cd"),
        cmd("chdir", 3, "cd"),
        cmd("file", 1, "file"),
        cmd("find", 3, "find"),
        cmd("sfind", 2, "sfind"),
        cmd("drop", 2, "drop"),
        cmd("visual", 2, "visual"),
        // #1141: the fold commands.
        cmd("fold", 2, "fold"),
        cmd("foldopen", 5, "foldopen"),
        cmd("foldclose", 5, "foldclose"),
        cmd("folddoopen", 5, "folddoopen"),
        cmd("folddoclosed", 7, "folddoclosed"),
    ];

    /// Vim's `:s` exception (`find_ex_command`), as the legacy resolver spelled it.
    fn is_substitute_with_flags(word: &[u8]) -> bool {
        let at = |i: usize| word.get(i).copied().unwrap_or(0);
        at(0) == b's'
            && match at(1) {
                b'c' => {
                    at(2) == 0
                        || (at(2) != b's'
                            && at(2) != b'r'
                            && (at(3) == 0 || (at(3) != b'i' && at(4) != b'p')))
                }
                b'g' | b'I' => true,
                b'i' => !matches!(at(2), b'm' | b'l' | b'g'),
                b'r' => at(2) != b'e',
                _ => false,
            }
    }

    /// The full name of the command `word` abbreviates, among the implemented ones, with its canonical
    /// spelling.
    fn lookup(word: &str) -> Option<&'static ExCommand> {
        COMMANDS
            .iter()
            .find(|c| word.len() >= c.min && c.name.starts_with(word))
    }

    /// The command word of `line` after its range.
    fn command_word(line: &str) -> Option<(usize, usize)> {
        let start = range_len(line);
        let len = line[start..]
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(line.len() - start);
        (len > 0).then_some((start, start + len))
    }

    /// The legacy `resolve_command_word`.
    pub(super) fn resolve_command_word(line: &str) -> Cow<'_, str> {
        let Some((start, end)) = command_word(line) else {
            return Cow::Borrowed(line);
        };
        let word = &line[start..end];
        if RUSE_COMMANDS.contains(&word) || is_substitute_with_flags(word.as_bytes()) {
            return Cow::Borrowed(line);
        }
        match lookup(word) {
            Some(c) if c.canonical != word => {
                Cow::Owned(format!("{}{}{}", &line[..start], c.canonical, &line[end..]))
            }
            _ => Cow::Borrowed(line),
        }
    }

    /// The legacy `full_command_name` (`:` completion's argument lookup).
    pub(super) fn full_command_name(word: &str) -> Option<&'static str> {
        RUSE_COMMANDS
            .iter()
            .copied()
            .find(|&c| c == word)
            .or_else(|| lookup(word).map(|c| c.name))
    }

    /// The legacy command names offered by `:` completion (before ruse's own commands and the modifiers).
    pub(super) fn command_names() -> impl Iterator<Item = &'static str> {
        COMMANDS.iter().map(|c| c.name)
    }

    /// The legacy `parse_ex`: the legacy resolver, then the `"sig" | "sign"` arm that preceded the `STUB` set,
    /// then the parsers (unchanged by slice 1a).
    pub(super) fn parse_ex(line: &str) -> crate::input::Ex {
        let resolved = resolve_command_word(line);
        if matches!(resolved.trim(), "sig" | "sign") {
            return crate::input::Ex::Fail("E471: Argument required".into());
        }
        crate::input::ex::parse_resolved(&resolved)
    }
}
