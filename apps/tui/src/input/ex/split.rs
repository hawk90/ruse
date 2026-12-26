//! `|` command separation (`:help :bar`), one command at a time (RFC-0033 slice 1b, D-074).
//!
//! nvim finds a command first and only then looks for its end (`do_one_cmd`, `separate_nextcmd`), so where a
//! command ends is a property of the command: its `TRLBAR` flag in nvim's table ([`EX_TABLE`]). The session
//! takes the first command of a line with [`next_command`], runs it, and only then parses the rest, so each
//! nesting level (`:normal`, `:g`) keeps the rest of its own line. Split from `ex.rs` (#1385).
//!
//! [`EX_TABLE`]: crate::input::ex::table::EX_TABLE

use super::blank::{is_blank, Blanks};
use crate::input::ex::resolve::{self as ex_resolve, flag};

/// The first command of the `:`-line `line` and the text after the `|` that ends it, if one does:
/// - leading blanks and `:` are skipped: ASCII blanks only, as nvim's `skipwhite`, so a NO-BREAK SPACE or
///   U+0085 starts an unknown command (#2298, #2436);
/// - an unknown command owns the whole line, `|` included (nvim cannot know where its argument ends);
/// - `:g`/`:v`, `:normal`, the `!` and `:terminal` forms, `:w !`/`:r !`, `:folddo*`, `:append`/`:insert`/
///   `:change` and every other command without nvim's `TRLBAR` flag own the rest of the line;
/// - `:s` (and `:&`, `:~`, `:=`, `:sort`) end at the first unescaped `|` after their pattern, whose `\|`
///   keeps its backslash;
/// - any other command ends at an unescaped `|` or at a `"` that starts a comment (unless it takes `"` as an
///   argument, `NOTRLCOM`); a `\|` there is a literal `|` and loses its backslash, and `CTRL-V` quotes the
///   next char;
/// - a range with no command: `:3|` prints line 3 (the piece becomes `3 p`), `:|` the current line, and a
///   `"` after a range is a comment.
///
/// The piece has its comment removed; an empty piece (`:2d|`, `:"x`) does nothing. Walks chars, never
/// bytes: a raw byte on the command line is its Latin-1 char (#1642) and ends a command word.
#[must_use]
pub fn next_command(line: &str) -> (String, Option<String>) {
    let cmd = line.trim_start_matches(|c: char| is_blank(c) || c == ':');
    // Command modifiers (`:silent normal x|y`) come before the range; the command after them decides.
    let mut i = cmd.len() - super::ex_cmd::strip_modifiers(cmd).1.len();
    i += range_len(&cmd[i..]);
    let head = &cmd[..i];
    let after_range = &cmd[i..];
    match after_range.chars().next() {
        None => return (cmd.to_string(), None),
        // `:3|…` prints line 3, `:|` the current line (`ex_range_without_command`).
        Some('|') => {
            let head = head.trim_end_blanks();
            let piece = if head.is_empty() {
                "p".to_string()
            } else {
                format!("{head} p")
            };
            return (piece, Some(after_range[1..].to_string()));
        }
        // `:"…` is a comment; after a range the range still moves the cursor.
        Some('"') => return (head.trim_end_blanks().to_string(), None),
        _ => {}
    }
    // ruse's own commands (`:fmt`, `:trace save`, …) end at the first unescaped `|`, as they always did.
    if super::ex_cmd::is_ruse_command_at(after_range) {
        return split_at_bar(cmd, i);
    }
    let word_len = after_range
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(after_range.len());
    let (name, arg_at) = if word_len == 0 {
        // A one-character command (`:!`, `:&`, `:=`, `:<`, …).
        match after_range.chars().next() {
            Some(c) if "@!=><&~#".contains(c) => (c.to_string(), i + c.len_utf8()),
            _ => return (cmd.to_string(), None),
        }
    } else {
        match ex_resolve::resolve(&after_range[..word_len]) {
            Some((id, _)) => (id.def().name.to_string(), i + word_len),
            // Unknown: the whole line is its text (`E492: … foo|2d`).
            None => return (cmd.to_string(), None),
        }
    };
    let Some(id) = ex_resolve::CmdId::named(&name) else {
        return (cmd.to_string(), None);
    };
    let flags = id.def().flags;
    let arg = &cmd[arg_at..];
    match name.as_str() {
        // These scan their own syntax and then end at the first unescaped `|`.
        "substitute" | "smagic" | "snomagic" => split_substitute(cmd, arg_at),
        "&" | "~" | "=" => split_at_bar(cmd, arg_at),
        "sort" | "uniq" => split_sort(cmd, arg_at),
        // `:append`/`:change`/`:insert` never split (`separate_nextcmd`).
        "append" | "change" | "insert" => (cmd.to_string(), None),
        // `:w !cmd` / `:up !cmd` / `:r !cmd` / `:r!cmd` pipe through a shell command (`usefilter`).
        "write" | "update" if arg.starts_with(is_blank) && arg.skip_blanks().starts_with('!') => {
            (cmd.to_string(), None)
        }
        "read" if arg.skip_blanks().starts_with('!') => (cmd.to_string(), None),
        // `:@"` runs the unnamed register: that `"` is no comment.
        "@" if arg.starts_with('"') => separate_nextcmd(cmd, arg_at + 1, flags),
        _ if flags & flag::TRLBAR != 0 => separate_nextcmd(cmd, arg_at, flags),
        // Every other command takes the rest of the line (`:g`, `:normal`, `:!`, `:terminal`, …).
        _ => (cmd.to_string(), None),
    }
}

/// Every command of `line`, in order: [`next_command`] applied until no `|` is left. The session runs a line
/// one command at a time instead; this is for callers that only inspect a line (`:g`'s payload).
#[must_use]
pub fn split_bar(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line.to_string();
    loop {
        let (piece, next) = next_command(&rest);
        out.push(piece);
        match next {
            Some(n) => rest = n,
            None => return out,
        }
    }
}

/// The length of the range at the start of `s`: line numbers, `.`/`$`/`%`/`*`, `,`/`;`, `+`/`-` offsets,
/// `'x` marks, `\/`-style addresses, `/pat/` and `?pat?` searches (whose `|` is part of the pattern), and
/// the blanks between them.
fn range_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' | b',' | b';' | b'%' | b'*' | b'.' | b'$' | b'+' | b'-' | b' ' | b'\t' => {
                i += 1
            }
            b'\'' | b'\\' if i + 1 < bytes.len() => {
                i += 1;
                i += s[i..].chars().next().map_or(0, char::len_utf8);
            }
            delim @ (b'/' | b'?') => {
                i = skip_unescaped(s, i + 1, delim as char, 1).unwrap_or(bytes.len());
            }
            _ => break,
        }
    }
    i
}

/// `cmd` split at the first unescaped `|` at or after byte `from`; a `\` keeps the char after it (the
/// backslash stays).
fn split_at_bar(cmd: &str, from: usize) -> (String, Option<String>) {
    let mut chars = cmd[from..].char_indices();
    while let Some((j, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '|' => {
                let at = from + j;
                return (cmd[..at].to_string(), Some(cmd[at + 1..].to_string()));
            }
            _ => {}
        }
    }
    (cmd.to_string(), None)
}

/// `:s/pat/rep/flags`: the `|` that ends it comes after the pattern and the replacement (a `|` inside them
/// is literal); an unterminated pattern or replacement owns the rest of the line.
fn split_substitute(cmd: &str, arg_at: usize) -> (String, Option<String>) {
    // The blanks before the delimiter are skipped, as `parse_substitute` does (#2157).
    let arg_at = cmd.len() - cmd[arg_at..].trim_start_matches([' ', '\t']).len();
    let arg = &cmd[arg_at..];
    match arg.chars().next() {
        Some(delim) if delim.is_ascii_punctuation() && !matches!(delim, '\\' | '"' | '|') => {
            let body = arg_at + delim.len_utf8();
            let pend = body + ruse_core::pattern::skip_regexp(&cmd[body..], delim, true);
            let rep = cmd[pend..]
                .starts_with(delim)
                .then(|| pend + delim.len_utf8());
            match rep.and_then(|r| skip_unescaped(cmd, r, delim, 1)) {
                Some(end) => split_at_bar(cmd, end),
                None => (cmd.to_string(), None),
            }
        }
        _ => split_at_bar(cmd, arg_at),
    }
}

/// `:sort [flags] [/pat/]`: a `|` inside the pattern is part of it (`ex_sort` reads the pattern with
/// `skip_regexp`), and a `"` starts a comment that runs to the end of the line.
fn split_sort(cmd: &str, arg_at: usize) -> (String, Option<String>) {
    let mut at = arg_at;
    while let Some(c) = cmd[at..].chars().next() {
        match c {
            '|' => return (cmd[..at].to_string(), Some(cmd[at + 1..].to_string())),
            '"' => return (cmd.to_string(), None),
            c if c.is_ascii_alphanumeric() || c == ' ' || c == '\t' || c == '!' => {
                at += c.len_utf8()
            }
            delim => {
                let body = at + delim.len_utf8();
                let end = body + ruse_core::pattern::skip_regexp(&cmd[body..], delim, true);
                at = if cmd[end..].starts_with(delim) {
                    end + delim.len_utf8()
                } else {
                    end
                };
            }
        }
    }
    (cmd.to_string(), None)
}

/// nvim's `separate_nextcmd` for a `TRLBAR` command whose argument starts at byte `arg_at`: the command
/// ends at an unescaped `|`, a newline, or a `"` (a comment, unless `NOTRLCOM`). A `\` before a `|` is
/// removed and the `|` stays in the argument; a command that takes no free text (no `EXTRA`) ignores the
/// argument from that `|` on, as nvim's trailing-text check does — except a `REGSTR` command given the `=`
/// register (`:put ='a\|b'`), whose expression is the rest of the argument, `|` included. `CTRL-V` quotes
/// the next char (and stays for a `CTRLV`/`XFILE` command; otherwise it is removed).
fn separate_nextcmd(cmd: &str, arg_at: usize, flags: u32) -> (String, Option<String>) {
    let keep_ctrl_v = flags & (flag::CTRLV | flag::XFILE) != 0;
    let comments = flags & flag::NOTRLCOM == 0;
    let expr_register = flags & flag::REGSTR != 0
        && cmd[arg_at..]
            .trim_start_matches('!')
            .skip_blanks()
            .starts_with('=');
    let takes_text = flags & flag::EXTRA != 0 || expr_register;
    let mut piece = cmd[..arg_at].to_string();
    let mut ignored = false;
    let mut chars = cmd[arg_at..].char_indices().peekable();
    while let Some((j, c)) = chars.next() {
        let at = arg_at + j;
        match c {
            '\u{16}' => {
                if keep_ctrl_v && !ignored {
                    piece.push(c);
                }
                if let Some((_, n)) = chars.next() {
                    if !ignored {
                        piece.push(n);
                    }
                }
            }
            '\\' if matches!(chars.peek(), Some((_, '|'))) => {
                chars.next();
                if !takes_text {
                    ignored = true;
                } else if !ignored {
                    piece.push('|');
                }
            }
            // `\"` is a literal `"` where `"` would start a comment. Unlike nvim the backslash is kept: the
            // parsers that take a `"` (`:put ="…"`) read `\"` themselves, as they always did.
            '\\' if comments && matches!(chars.peek(), Some((_, '"'))) => {
                chars.next();
                if !ignored {
                    piece.push_str("\\\"");
                }
            }
            '|' | '\n' => return (piece, Some(cmd[at + 1..].to_string())),
            '"' if comments => return (piece, None),
            c => {
                if !ignored {
                    piece.push(c);
                }
            }
        }
    }
    (piece, None)
}

/// The byte offset just past the `n`-th unescaped `delim` in `s` from `from` (a `\` escapes the next char),
/// or `None` when fewer than `n` delimiters follow.
pub(super) fn skip_unescaped(s: &str, from: usize, delim: char, n: usize) -> Option<usize> {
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
