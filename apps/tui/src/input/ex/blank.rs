//! The blanks of an Ex line: a space and a tab, nothing else (#2298, #2436).
//!
//! nvim skips blanks on an Ex line with `skipwhite()`, whose test is `ascii_iswhite()`: `' '` or `'\t'`
//! (`src/nvim/charset.c`, `src/nvim/ascii_defs.h`). A NO-BREAK SPACE, NEXT LINE (U+0085), IDEOGRAPHIC SPACE
//! or any other Unicode white space is an ordinary char there: before a command it is an unknown command
//! (E492), inside a range it ends the range (E492), and after a command it is a trailing char (E488). Rust's
//! `str::trim` and `char::is_whitespace` treat all of them as blanks, so the Ex parse path uses these
//! instead. `the_ex_parse_path_trims_only_blanks` fails on a Unicode trim there.

/// Whether `c` is an Ex blank: a space or a tab (nvim's `ascii_iswhite`).
#[must_use]
pub(crate) fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// The Ex-blank forms of `str`'s whitespace methods.
pub(crate) trait Blanks {
    /// `self` after its leading blanks (nvim's `skipwhite`).
    fn skip_blanks(&self) -> &str;
    /// `self` without its trailing blanks.
    fn trim_end_blanks(&self) -> &str;
    /// `self` without its leading and trailing blanks.
    fn trim_blanks(&self) -> &str;
    /// The words of `self` between runs of blanks.
    fn split_blanks(&self) -> impl Iterator<Item = &str>;
}

impl Blanks for str {
    fn skip_blanks(&self) -> &str {
        self.trim_start_matches(is_blank)
    }

    fn trim_end_blanks(&self) -> &str {
        self.trim_end_matches(is_blank)
    }

    fn trim_blanks(&self) -> &str {
        self.trim_matches(is_blank)
    }

    fn split_blanks(&self) -> impl Iterator<Item = &str> {
        self.split(is_blank).filter(|w| !w.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_space_and_a_tab_are_blanks() {
        assert_eq!(" \t a b\t ".trim_blanks(), "a b");
        assert_eq!("\u{a0}d ".trim_blanks(), "\u{a0}d");
        assert_eq!("\u{85}x".skip_blanks(), "\u{85}x");
        assert_eq!("x\u{3000}".trim_end_blanks(), "x\u{3000}");
        assert_eq!(
            " a\u{a0}b \t c ".split_blanks().collect::<Vec<_>>(),
            ["a\u{a0}b", "c"]
        );
        assert!(!is_blank('\u{a0}') && !is_blank('\n') && is_blank('\t'));
    }

    /// The sources of the Ex parse path: every file and directory under `src/input` and `src/app` (and
    /// `src/app/session`) whose name starts with `ex`, so a new one is scanned without being listed, and
    /// these others that read an Ex line: `:messages`, `:set` and the command-line completion and editing.
    /// Test files and inline test modules are left out.
    const EX_DIRS: &[&str] = &["src/input", "src/app", "src/app/session"];
    const EXTRA: &[&str] = &[
        "src/app/messages.rs",
        "src/input/options/set",
        "src/input/complete.rs",
        "src/input/cmdline.rs",
    ];

    /// The calls that take Unicode (or ASCII control) white space for a blank.
    const UNICODE_TRIMS: &[&str] = &[
        ".trim()",
        ".trim_start()",
        ".trim_end()",
        "str::trim",
        "trim_ascii",
        "split_whitespace",
        "split_ascii_whitespace",
        "is_whitespace",
        "is_ascii_whitespace",
    ];

    /// `(file, line text, reason)`: the places on the scanned paths where another rule than nvim's
    /// `skipwhite` is right. No Unicode trim is among them: text that is content, not Ex syntax (a `:s`
    /// pattern or replacement, `:normal` keys, a shell command), is taken verbatim and never trimmed.
    const ALLOWED: &[(&str, &str, &str)] = &[
        (
            "src/input/cmdline.rs",
            "!= ' '",
            "`<S-Left>`/`<S-Right>` stop at a space only, as nvim's `ex_getln.c` does",
        ),
        (
            "src/input/complete.rs",
            ".split(' ')",
            "splits ruse's own space-separated option-name tables",
        ),
        (
            "src/input/options/set/mod.rs",
            ".split(' ')",
            "splits ruse's own space-separated option-name tables",
        ),
        (
            "src/app/session/ex_line/print.rs",
            "repeat_n(' '",
            "output padding",
        ),
        (
            "src/input/options/set/show.rs",
            "push(' ')",
            "output padding",
        ),
    ];

    fn sources(dir: &std::path::Path, rel: &str, out: &mut Vec<(String, String)>) {
        let path = dir.join(rel);
        assert!(
            path.exists(),
            "{rel} is gone: the Ex parse path list names a moved file"
        );
        if path.is_dir() {
            let mut names: Vec<_> = std::fs::read_dir(&path)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            for n in names {
                sources(dir, &format!("{rel}/{n}"), out);
            }
        } else if rel.ends_with(".rs")
            && !rel.ends_with("_tests.rs")
            && !rel.ends_with("/tests.rs")
            && !rel.contains("/tests/")
            && !rel.ends_with("/blank.rs")
        {
            let text = std::fs::read_to_string(&path).unwrap();
            // An inline test module ends the code (the T1 layout puts it last).
            let code = match text.find("#[cfg(test)]\nmod tests {") {
                Some(at) => text[..at].to_string(),
                None => text,
            };
            out.push((rel.to_string(), code));
        }
    }

    fn parse_path() -> Vec<(String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for d in EX_DIRS {
            let mut names: Vec<_> = std::fs::read_dir(dir.join(d))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| n.starts_with("ex"))
                .collect();
            names.sort();
            for n in names {
                sources(dir, &format!("{d}/{n}"), &mut files);
            }
        }
        for rel in EXTRA {
            sources(dir, rel, &mut files);
        }
        files
    }

    /// nvim's `skipwhite` rule holds on the whole Ex parse path, not only where a reproducer found it broken.
    /// A `str::trim` or `char::is_whitespace` would take a NO-BREAK SPACE for a blank; a space tested with no
    /// tab beside it (on its line or the next, where rustfmt puts the next arm) would refuse a tab.
    #[test]
    fn the_ex_parse_path_trims_only_blanks() {
        let files = parse_path();
        for must in [
            "src/app/session/ex_line/exec/mod.rs",
            "src/input/ex/table.rs",
            "src/app/session/ex_line/dirs.rs",
        ] {
            assert!(
                files.iter().any(|(f, _)| f == must),
                "{must} is not scanned"
            );
        }
        let mut found = Vec::new();
        for (rel, text) in &files {
            let lines: Vec<&str> = text.lines().collect();
            for (n, line) in lines.iter().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                let unicode = UNICODE_TRIMS.iter().any(|t| code.contains(t));
                let next = lines.get(n + 1).copied().unwrap_or("");
                let space_only = (code.contains("' '") || code.contains("b' '"))
                    && !code.contains("'\\t'")
                    && !next.contains("'\\t'");
                if (unicode || space_only)
                    && !ALLOWED
                        .iter()
                        .any(|(f, l, _)| rel.ends_with(f) && line.contains(l))
                {
                    found.push(format!("{rel}:{}: {}", n + 1, line.trim()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "use `blank::{{is_blank, Blanks}}` (nvim's `skipwhite`: a space or a tab) on the Ex parse path, \
             or list the place in ALLOWED with its reason:\n{}",
            found.join("\n")
        );
    }
}
