//! Ex command words (`:help :abbreviate-commands`, #609): the table-driven resolver that turns a typed
//! command word — any abbreviation Neovim accepts — into the one spelling the ex parsers match, and the
//! command modifiers (`:silent`, `:verbose`, …) that may precede a command.
//!
//! Neovim resolves a word to the FIRST command in its table that it is a prefix of (`find_ex_command`), so
//! every command has a shortest accepted abbreviation and every longer prefix of its name resolves to it
//! too. The word is looked up in nvim's whole table ([`crate::input::ex::resolve`], RFC-0033, D-074); a word that
//! names a command ruse does not implement (`:s` is `:substitute`, `:ca` is `:cabbrev`) stays as typed, so
//! it ends unknown (E492) instead of reaching another command's parser.

use crate::input::blank::Blanks;
use std::borrow::Cow;

use crate::input::ex::resolve as ex_resolve;

#[cfg(test)]
mod resolver_tests;

/// The nvim commands ruse implements: each one's full name (a row of `EX_TABLE`) and the spelling the ex
/// parsers in `ex.rs` match. Lookup and the shortest abbreviation come from the table (RFC-0033 slice 1a);
/// this list only says which commands have a parser.
const IMPLEMENTED: &[(&str, &str)] = &[
    ("write", "w"),
    ("quit", "q"),
    ("wq", "wq"),
    ("xit", "x"),
    ("exit", "exit"),
    ("qall", "qa"),
    ("update", "update"),
    ("saveas", "saveas"),
    ("wall", "wall"),
    ("wqall", "wqall"),
    ("xall", "xall"),
    ("quitall", "qa"),
    ("hide", "hide"),
    ("split", "split"),
    ("vsplit", "vsplit"),
    ("close", "close"),
    ("only", "only"),
    ("terminal", "terminal"),
    ("registers", "registers"),
    ("display", "display"),
    ("digraphs", "digraphs"),
    ("marks", "marks"),
    ("jumps", "jumps"),
    ("changes", "changes"),
    ("ascii", "ascii"),
    ("nohlsearch", "nohlsearch"),
    ("checkhealth", "checkhealth"),
    ("checktime", "checktime"),
    ("edit", "edit"),
    ("enew", "enew"),
    ("ls", "ls"),
    ("lsp", "lsp"),
    ("buffers", "buffers"),
    ("files", "files"),
    ("bnext", "bnext"),
    ("bNext", "bprevious"),
    ("bprevious", "bprevious"),
    ("bdelete", "bdelete"),
    ("buffer", "buffer"),
    ("lmap", "lmap"),
    ("lunmap", "lunmap"),
    ("cquit", "cquit"),
    ("read", "read"),
    ("delete", "delete"),
    ("yank", "yank"),
    ("join", "join"),
    ("move", "move"),
    ("copy", "copy"),
    ("t", "t"),
    ("put", "put"),
    ("sort", "sort"),
    ("set", "set"),
    ("setlocal", "setlocal"),
    ("setglobal", "setglobal"),
    ("options", "options"),
    ("earlier", "earlier"),
    ("later", "later"),
    ("substitute", "s"),
    ("global", "g"),
    ("vglobal", "v"),
    ("normal", "normal"),
    ("trust", "trust"),
    // #609: the print family, `:retab` and the Insert starters.
    ("print", "print"),
    ("list", "list"),
    ("number", "number"),
    ("z", "z"),
    ("retab", "retab"),
    ("startinsert", "startinsert"),
    ("startreplace", "startreplace"),
    ("startgreplace", "startgreplace"),
    ("stopinsert", "stopinsert"),
    // #988: suspend to the shell.
    ("stop", "stop"),
    ("suspend", "suspend"),
    // #610: the working directory and the file name.
    ("pwd", "pwd"),
    ("cd", "cd"),
    ("chdir", "cd"),
    ("file", "file"),
    ("find", "find"),
    ("sfind", "sfind"),
    ("drop", "drop"),
    ("visual", "visual"),
    // #1141: the fold commands.
    ("fold", "fold"),
    ("foldopen", "foldopen"),
    ("foldclose", "foldclose"),
    ("folddoopen", "folddoopen"),
    ("folddoclosed", "folddoclosed"),
];

/// nvim commands ruse answers with only a fixed error, kept apart from [`IMPLEMENTED`] so that the census
/// and `:` completion do not count them as implemented: `:sig[n]` alone is `E471` (its `NEEDARG` flag),
/// anything else on its line falls through to `E492` as before. Slice 3a's generic `NEEDARG` check replaces it.
const STUB: &[&str] = &["sign"];

/// ruse's own commands (no Vim counterpart). Matched by exact spelling and never abbreviated, so they
/// cannot shadow a Vim abbreviation: none of these is a word nvim resolves (`:ca` is `:cabbrev` in nvim,
/// so it is not an alias of `:codeaction`).
const RUSE_COMMANDS: &[&str] = &[
    "fmt",
    "format",
    "references",
    "refs",
    "ref",
    "codeaction",
    "codeactions",
    "diagnostics",
    "diags",
    "diag",
    "rename",
    "rn",
    "trace",
    "untrust",
    "inspect",
    "config-reload",
];

/// A command modifier (`:help :command-modifiers`) ruse honours.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Modifier {
    Silent,
    Unsilent,
    /// `:verbose`: `:set opt?` also says which config file set the value (#614).
    Verbose,
    /// Accepted with no effect: ruse has no autocommands.
    NoAutocmd,
    KeepJumps,
    KeepPatterns,
    KeepAlt,
    /// Accepted with no effect (#1234): in Vim `:keepmarks` only changes how a filter (`:{range}!`)
    /// adjusts marks; ruse does not honour it there yet.
    KeepMarks,
    Filter,
    /// `:conf[irm]`: ask instead of failing on unsaved changes (#619).
    Confirm,
}

/// The modifiers with nvim v0.12.6's minimal abbreviations.
const MODIFIERS: &[(&str, usize, Modifier)] = &[
    ("silent", 3, Modifier::Silent),
    ("unsilent", 3, Modifier::Unsilent),
    ("verbose", 4, Modifier::Verbose),
    ("noautocmd", 3, Modifier::NoAutocmd),
    ("keepjumps", 5, Modifier::KeepJumps),
    ("keeppatterns", 5, Modifier::KeepPatterns),
    ("keepalt", 5, Modifier::KeepAlt),
    ("keepmarks", 3, Modifier::KeepMarks),
    ("filter", 4, Modifier::Filter),
    ("confirm", 4, Modifier::Confirm),
];

/// What the modifiers before a command asked for.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ExModifiers {
    /// `:silent` — the command's normal messages are not shown.
    pub silent: bool,
    /// `:silent!` — its error messages are not shown either, and an error does not end the `|` chain.
    pub silent_errors: bool,
    /// `:verb[ose]` — `:set opt?` adds the `Last set from` line (`:help :set-verbose`).
    pub verbose: bool,
    /// `:keepj[umps]` — the command adds nothing to the jumplist or the change list.
    pub keep_jumps: bool,
    /// `:keepp[atterns]` — the command leaves the last search and substitute patterns as they were.
    pub keep_patterns: bool,
    /// `:keepa[lt]` — the command leaves the alternate file as it was.
    pub keep_alt: bool,
    /// `:filt[er][!] {pat}` — the command lists only the lines that match `pat` (`!`: that do not).
    pub filter: Option<(String, bool)>,
    /// `:conf[irm]` — unsaved changes ask (the `'confirm'` dialog) instead of failing.
    pub confirm: bool,
}

/// Every command name `:` completion offers (`:help cmdline-completion`, #613): the implemented Vim
/// commands' full names, ruse's own commands and the modifiers, unsorted.
pub(crate) fn command_names() -> impl Iterator<Item = &'static str> {
    IMPLEMENTED
        .iter()
        .map(|c| c.0)
        .chain(RUSE_COMMANDS.iter().copied())
        .chain(MODIFIERS.iter().map(|m| m.0))
}

/// The full name of the command `word` abbreviates (an implemented Vim command or one of ruse's own),
/// for completing its argument.
pub(crate) fn full_command_name(word: &str) -> Option<&'static str> {
    RUSE_COMMANDS
        .iter()
        .copied()
        .find(|&c| c == word)
        .or_else(|| lookup(word).map(|c| c.0))
}

/// Whether `s` (an ex line after its range) starts with one of ruse's own commands, as a whole word.
pub(crate) fn is_ruse_command_at(s: &str) -> bool {
    RUSE_COMMANDS.iter().any(|w| {
        s.strip_prefix(w)
            .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphabetic() || c == '-'))
    })
}

/// Whether `word` is a command modifier (`:sil`, `:verbose`, …).
pub(crate) fn is_modifier(word: &str) -> bool {
    MODIFIERS
        .iter()
        .any(|(name, min, _)| word.len() >= *min && name.starts_with(word))
}

/// The length of the leading range (`:help :range`) of an ex line: numbers, `.`, `$`, `%`, `,`, `;`,
/// `+`/`-` offsets, `'x` marks, `/pat/` and `?pat?` searches, and the blanks between them.
pub(crate) fn range_len(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'0'..=b'9' | b',' | b';' | b'%' | b'.' | b'$' | b'+' | b'-' | b' ' | b'\t' => i += 1,
            b'\'' if i + 1 < b.len() => {
                i += 1 + s[i + 1..].chars().next().map_or(1, char::len_utf8)
            }
            d @ (b'/' | b'?') => {
                // A search address runs to the next unescaped delimiter.
                let mut j = i + 1;
                while j < b.len() && b[j] != d {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                i = (j + 1).min(b.len());
            }
            _ => break,
        }
    }
    i
}

/// Whether the command word `word` is `:s` with its flags glued on (`:sg`, `:sI`): Vim's `:s` exception in
/// `find_ex_command` ([`ex_resolve::is_one_letter_substitute`]).
pub(crate) fn is_substitute_word(word: &str) -> bool {
    ex_resolve::is_one_letter_substitute(word.as_bytes())
}

/// The nvim command the whole of `word` names (not `:k{x}`, `:s{flags}` or `:d{l,p}`, whose name is only
/// part of the word), as its full name.
fn whole_word_command(word: &str) -> Option<&'static str> {
    match ex_resolve::resolve(word) {
        Some((id, len)) if len == word.len() => Some(id.def().name),
        _ => None,
    }
}

/// The implemented command `word` abbreviates: its full name and the spelling the ex parsers match.
fn lookup(word: &str) -> Option<&'static (&'static str, &'static str)> {
    let name = whole_word_command(word)?;
    IMPLEMENTED.iter().find(|c| c.0 == name)
}

/// Whether the trimmed ex line `line` is a [`STUB`] command's word alone (`:sig`, `:sign`) and that command
/// needs an argument, so the line is `E471: Argument required`.
pub(crate) fn is_bare_stub(line: &str) -> bool {
    if line.is_empty() || !line.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    whole_word_command(line).is_some_and(|name| {
        STUB.contains(&name)
            && ex_resolve::CmdId::named(name)
                .is_some_and(|id| id.def().flags & ex_resolve::flag::NEEDARG != 0)
    })
}

/// The command word of `line` after its range: the run of letters, or `None` for a non-letter command
/// (`:!`, `:&`, `:<`, `:>`, `:=`, …) or an empty line. Returns the byte span of the word.
fn command_word(line: &str) -> Option<(usize, usize)> {
    let start = range_len(line);
    let len = line[start..]
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(line.len() - start);
    (len > 0).then_some((start, start + len))
}

/// Rewrite the command word of `line` to the spelling the ex parsers match: `:wr` → `:w`, `:del` →
/// `:delete`, `:su/a/b/` → `:s/a/b/`, `:norm x` → `:normal x`. A word that is no implemented command's
/// abbreviation, one of ruse's own commands, or the `:s{flags}` form is left as typed.
#[must_use]
pub fn resolve_command_word(line: &str) -> Cow<'_, str> {
    let Some((start, end)) = command_word(line) else {
        return Cow::Borrowed(line);
    };
    let word = &line[start..end];
    if RUSE_COMMANDS.contains(&word) || is_substitute_word(word) {
        return Cow::Borrowed(line);
    }
    match lookup(word) {
        Some(&(_, canonical)) if canonical != word => {
            Cow::Owned(format!("{}{}{}", &line[..start], canonical, &line[end..]))
        }
        _ => Cow::Borrowed(line),
    }
}

/// Strip the command modifiers before an ex command (`:help :command-modifiers`): `:sil[ent][!]`,
/// `:uns[ilent]`, `:verb[ose]`, `:noa[utocmd]`, each followed by blanks (or `:`), in any order. As in
/// Vim, the modifiers come before the range (`:silent 2d`). Returns what they ask for and the rest.
#[must_use]
pub fn strip_modifiers(line: &str) -> (ExModifiers, &str) {
    let mut mods = ExModifiers::default();
    let mut rest = line.trim_start_matches([' ', '\t', ':']);
    loop {
        let len = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let word = &rest[..len];
        let Some(&(_, _, m)) = MODIFIERS
            .iter()
            .find(|(name, min, _)| word.len() >= *min && name.starts_with(word))
        else {
            return (mods, rest);
        };
        let mut after = &rest[len..];
        let bang = matches!(m, Modifier::Silent | Modifier::Filter) && after.starts_with('!');
        if bang {
            after = &after[1..];
        }
        // A modifier is a separate word: `:silentx` is not `:silent x`.
        if !after.is_empty() && !after.starts_with([' ', '\t', ':', '|', '"']) {
            return (mods, rest);
        }
        match m {
            Modifier::Silent => {
                mods.silent = true;
                mods.silent_errors |= bang;
            }
            Modifier::Unsilent => {
                mods.silent = false;
                mods.silent_errors = false;
            }
            Modifier::Verbose => mods.verbose = true,
            Modifier::NoAutocmd | Modifier::KeepMarks => {}
            Modifier::KeepJumps => mods.keep_jumps = true,
            Modifier::KeepPatterns => mods.keep_patterns = true,
            Modifier::KeepAlt => mods.keep_alt = true,
            Modifier::Confirm => mods.confirm = true,
            Modifier::Filter => {
                let (pattern, next) = filter_pattern(after.skip_blanks());
                mods.filter = Some((pattern, bang));
                after = next;
            }
        }
        rest = after.trim_start_matches([' ', '\t', ':']);
    }
}

/// The pattern of a `:filter` (`:help :filter`): `/pat/` delimited by any character that is not a letter,
/// digit, `"` or `|` (it ends where an Ex pattern ends), or else the word up to the next blank. Returns it
/// and the text after it.
fn filter_pattern(s: &str) -> (String, &str) {
    match s.chars().next() {
        Some(d) if !d.is_ascii_alphanumeric() && !matches!(d, '"' | '|' | ' ' | '\t') => {
            let body = &s[d.len_utf8()..];
            let end = ruse_core::pattern::skip_regexp(body, d, true);
            let rest = body[end..].strip_prefix(d).unwrap_or(&body[end..]);
            (body[..end].to_string(), rest)
        }
        _ => {
            let end = s.find([' ', '\t']).unwrap_or(s.len());
            (s[..end].to_string(), &s[end..])
        }
    }
}

#[cfg(test)]
mod tests {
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
}
