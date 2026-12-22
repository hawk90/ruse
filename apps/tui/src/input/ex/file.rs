//! The file commands (`:w`, `:sav`, `:e`, `:r`) and their `++opt` options. Split from `ex.rs` (#1385).

use super::blank::{is_blank, Blanks};
use super::{
    parse_line_addr, parse_sub_range, BadOpt, EditSpec, EncName, Ex, FileFormatOpt, FileOpts,
    LineAddr, ReadSource, WriteSpec, WriteTarget, ARGUMENT_REQUIRED,
};

/// The file commands [`parse_file_command`] reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileVerb {
    Write,
    WriteQuit,
    Exit,
    Update,
    SaveAs,
    WriteAll {
        quit: bool,
    },
    Edit,
    /// `:fin[d]` / `:sf[ind]` (`split`).
    Find {
        split: bool,
    },
    Drop,
    /// `:sp[lit]` / `:vs[plit]` (`vertical`) with a file or a `+cmd` (#2098).
    Split {
        vertical: bool,
    },
}

/// The file command `verb` names, with every abbreviation Vim accepts (`:w`…`:write`, `:x`/`:exi`, `:up`,
/// `:sav`, `:wa`, `:wqa`/`:xa`, `:e`…`:edit`, `:ex` and `:vi`, `:fin`, `:sf`, `:dr`, `:sp`, `:vs`).
fn file_verb(verb: &str) -> Option<FileVerb> {
    let abbrev = |full: &str, min: usize| verb.len() >= min && full.starts_with(verb);
    Some(if abbrev("write", 1) {
        FileVerb::Write
    } else if verb == "wq" {
        FileVerb::WriteQuit
    } else if abbrev("xit", 1) || abbrev("exit", 3) {
        FileVerb::Exit
    } else if abbrev("update", 2) {
        FileVerb::Update
    } else if abbrev("saveas", 3) {
        FileVerb::SaveAs
    } else if abbrev("wall", 2) {
        FileVerb::WriteAll { quit: false }
    } else if abbrev("wqall", 3) || abbrev("xall", 2) {
        FileVerb::WriteAll { quit: true }
    } else if abbrev("edit", 1) || verb == "ex" || abbrev("visual", 2) {
        // `:vi[sual]` outside Ex mode is `:edit` (`:help :visual`).
        FileVerb::Edit
    } else if abbrev("find", 3) {
        FileVerb::Find { split: false }
    } else if abbrev("sfind", 2) {
        FileVerb::Find { split: true }
    } else if abbrev("drop", 2) {
        FileVerb::Drop
    } else if abbrev("split", 2) {
        FileVerb::Split { vertical: false }
    } else if abbrev("vsplit", 2) {
        FileVerb::Split { vertical: true }
    } else {
        return None;
    })
}

/// nvim's error for an argument it cannot use (an unknown `++opt`).
const INVALID_ARGUMENT: &str = "E474: Invalid argument";

/// Read the leading `++opt` arguments of a file command (`:help ++opt`): `++ff=unix|dos|mac` (or
/// `++fileformat=`), `++bin` / `++binary` / `++nobin` / `++nobinary`, `++enc=` (or `++encoding=`; the
/// command looks the name up, RFC-0025 §2.2) and `++bad=keep|drop|{c}` are honoured; any other `++opt` is an
/// [`Ex::Fail`]. Returns the options and the text after them.
fn parse_file_opts(mut rest: &str) -> Result<(FileOpts, &str), Ex> {
    let mut opts = FileOpts::default();
    while let Some(opt) = rest.strip_prefix("++") {
        let end = opt.find(is_blank).unwrap_or(opt.len());
        let word = &opt[..end];
        if let Some(name) = word
            .strip_prefix("enc=")
            .or_else(|| word.strip_prefix("encoding="))
        {
            let enc = EncName::new(name)
                .ok_or_else(|| Ex::Fail(format!("{INVALID_ARGUMENT}: fenc={name}")))?;
            opts.enc = Some(enc);
            rest = opt[end..].skip_blanks();
            continue;
        }
        if let Some(arg) = word.strip_prefix("bad=") {
            let bad = match arg.as_bytes() {
                b"keep" => BadOpt::Keep,
                b"drop" => BadOpt::Drop,
                &[c] if c.is_ascii() => BadOpt::Char(c),
                _ => return Err(Ex::Fail(format!("{INVALID_ARGUMENT}: ++{word}"))),
            };
            opts.bad = Some(bad);
            rest = opt[end..].skip_blanks();
            continue;
        }
        match word {
            "bin" | "binary" => {
                opts.bin = Some(true);
                rest = opt[end..].skip_blanks();
                continue;
            }
            "nobin" | "nobinary" => {
                opts.bin = Some(false);
                rest = opt[end..].skip_blanks();
                continue;
            }
            _ => {}
        }
        let ff = opt[..end]
            .strip_prefix("ff=")
            .or_else(|| opt[..end].strip_prefix("fileformat="));
        opts.ff = Some(match ff {
            Some("unix") => FileFormatOpt::Unix,
            Some("dos") => FileFormatOpt::Dos,
            Some("mac") => FileFormatOpt::Mac,
            _ => return Err(Ex::Fail(INVALID_ARGUMENT.into())),
        });
        rest = opt[end..].skip_blanks();
    }
    Ok((opts, rest))
}

/// Read one file-name argument: an unescaped blank before more text is `E172`, as in Vim (`skiptowhite_esc`:
/// a `\` takes the char after it). Every backslash stays for the one halving in
/// [`crate::input::expand_file_arg`] (`\ `, `\%`, `\~`, round 2 G2). `None` for no argument.
fn file_arg(rest: &str) -> Result<Option<String>, Ex> {
    let rest = rest.trim_blanks();
    if rest.is_empty() {
        return Ok(None);
    }
    let mut name = String::with_capacity(rest.len());
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.extend(std::iter::once(c).chain(chars.next())),
            c if is_blank(c) => return Err(Ex::Fail("E172: Only one file name allowed".into())),
            c => name.push(c),
        }
    }
    Ok(Some(name))
}

/// Parse the file commands (#610): `:[range]w[rite][!] [++opt] [{file} | >> [{file}] | !{cmd}]`,
/// `:[range]up[date][!]` (the same, written only when modified), `:[range]wq[!]` and `:[range]x[it][!]`
/// (then close the window), `:sav[eas][!] [++opt] {file}`, `:wa[ll][!]`, `:wqa[ll][!]`/`:xa[ll][!]`,
/// `:e[dit][!] [++opt] [+cmd] [{file}]`, and `:sp[lit]`/`:vs[plit]` with the same arguments. `None` when
/// the line is none of them.
pub(super) fn parse_file_command(line: &str) -> Option<Ex> {
    let split = line
        .find(|c: char| !matches!(c, '0'..='9' | ',' | '%' | '.' | '$'))
        .unwrap_or(line.len());
    let (range_str, rest) = line.split_at(split);
    let verb_len = rest
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(rest.len());
    let verb = file_verb(&rest[..verb_len])?;
    let rest = &rest[verb_len..];
    // The verb ends at a `!`, a blank, `>>`/`+` (`:w>>f`, `:e+5 f`), or the line's end.
    if !(rest.is_empty() || rest.starts_with(|c: char| is_blank(c) || "!>+".contains(c))) {
        return None;
    }
    let (bang, rest) = match rest.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let range = if range_str.is_empty() {
        None
    } else {
        Some(parse_sub_range(range_str)?)
    };
    // Only the `:w` family takes a range (`E481` otherwise, as in nvim).
    let ranged = matches!(
        verb,
        FileVerb::Write | FileVerb::WriteQuit | FileVerb::Exit | FileVerb::Update
    );
    if range.is_some() && matches!(verb, FileVerb::Split { .. }) {
        return None; // `:N split` sets the new window's height in nvim; ruse has no such count
    }
    if range.is_some() && !ranged {
        return Some(Ex::Fail("E481: No range allowed".into()));
    }
    let (opts, rest) = match parse_file_opts(rest.skip_blanks()) {
        Ok(r) => r,
        Err(fail) => return Some(fail),
    };
    Some(match verb {
        FileVerb::Write | FileVerb::WriteQuit | FileVerb::Exit | FileVerb::Update => {
            let target = if let Some(after) = rest.strip_prefix(">>") {
                match file_arg(after) {
                    Ok(f) => WriteTarget::Append(f),
                    Err(fail) => return Some(fail),
                }
            } else if let Some(cmd) = rest.strip_prefix('!') {
                WriteTarget::Command(cmd.skip_blanks().to_string())
            } else {
                match file_arg(rest) {
                    Ok(f) => WriteTarget::File(f),
                    Err(fail) => return Some(fail),
                }
            };
            Ex::Write(WriteSpec {
                range,
                bang,
                target,
                opts,
                if_modified: matches!(verb, FileVerb::Exit | FileVerb::Update),
                quit: matches!(verb, FileVerb::WriteQuit | FileVerb::Exit),
            })
        }
        FileVerb::SaveAs => match file_arg(rest) {
            Ok(Some(file)) => Ex::SaveAs { bang, file, opts },
            Ok(None) => Ex::Fail(ARGUMENT_REQUIRED.into()),
            Err(fail) => fail,
        },
        FileVerb::WriteAll { quit } => {
            if !rest.trim_blanks().is_empty() {
                return Some(Ex::Fail(format!(
                    "E488: Trailing characters: {}",
                    rest.trim_blanks()
                )));
            }
            Ex::WriteAll { quit }
        }
        FileVerb::Edit | FileVerb::Find { .. } | FileVerb::Drop | FileVerb::Split { .. } => {
            // `+cmd` runs to the next unescaped blank; `\ ` is a space inside it.
            let (cmd, rest) = match rest.strip_prefix('+') {
                Some(after) => {
                    let mut cmd = String::new();
                    let mut chars = after.char_indices().peekable();
                    let mut end = after.len();
                    while let Some((i, c)) = chars.next() {
                        match c {
                            '\\' if chars.peek().is_some_and(|(_, c)| is_blank(*c)) => {
                                cmd.extend(chars.next().map(|(_, c)| c));
                            }
                            c if is_blank(c) => {
                                end = i;
                                break;
                            }
                            c => cmd.push(c),
                        }
                    }
                    (Some(cmd), &after[end..])
                }
                None => (None, rest),
            };
            let (more, rest) = match parse_file_opts(rest.skip_blanks()) {
                Ok(r) => r,
                Err(fail) => return Some(fail),
            };
            let file = match file_arg(rest) {
                Ok(file) => file,
                Err(fail) => return Some(fail),
            };
            let spec = EditSpec {
                bang,
                file,
                cmd,
                opts: FileOpts {
                    ff: more.ff.or(opts.ff),
                    bin: more.bin.or(opts.bin),
                    enc: more.enc.or(opts.enc),
                    bad: more.bad.or(opts.bad),
                },
            };
            match verb {
                FileVerb::Find { .. } | FileVerb::Drop if spec.file.is_none() => {
                    Ex::Fail(ARGUMENT_REQUIRED.into())
                }
                FileVerb::Find { split } => Ex::Find { split, spec },
                FileVerb::Drop => Ex::Drop(spec),
                // A bare `:split` (a bang changes nothing) splits onto the same buffer.
                FileVerb::Split { vertical: false }
                    if spec.file.is_none() && spec.cmd.is_none() =>
                {
                    Ex::Split
                }
                FileVerb::Split { vertical: true } if spec.file.is_none() && spec.cmd.is_none() => {
                    Ex::VSplit
                }
                FileVerb::Split { vertical } => Ex::SplitEdit { vertical, spec },
                _ => Ex::Edit(spec),
            }
        }
    })
}

/// Parse `:[addr]r[ead] {file}` / `:[addr]r[ead] !{cmd}`. After an optional `[0-9.$]` single-line address
/// prefix (default = the current line; `0` = the top, Vim's `:0r`) the verb is `read`/`re`/`r` (longest
/// first), then WHITESPACE, then the argument: a leading `!` makes it a command read, otherwise a file path.
/// Returns `None` (→ falls through) when the line is not a `:read` or has no argument. `:rename`/`:registers`
/// are consumed earlier in the dispatch chain, so they never reach here.
pub(super) fn parse_read(line: &str) -> Option<Ex> {
    let split = line
        .find(|c: char| !matches!(c, '0'..='9' | '.' | '$'))
        .unwrap_or(line.len());
    let (addr_str, rest) = line.split_at(split);
    // Longest verb first so `read` wins over `re`/`r`.
    let rest = ["read", "re", "r"]
        .into_iter()
        .find_map(|v| rest.strip_prefix(v))?;
    // A verb must be followed by whitespace + an argument, or directly by the `!` of a command read
    // (#809). A bare `:r` (re-read the current file) is a documented non-goal and falls through.
    if !rest.starts_with(|c: char| is_blank(c) || c == '!') {
        return None;
    }
    let arg = rest.trim_blanks();
    if arg.is_empty() {
        return None;
    }
    let source = match arg.strip_prefix('!') {
        Some(cmd) => {
            let cmd = cmd.skip_blanks();
            if cmd.is_empty() {
                return None; // `:r !` with no command is not a valid read
            }
            ReadSource::Command(cmd.to_string())
        }
        None => ReadSource::File(arg.to_string()),
    };
    let addr = if addr_str.is_empty() {
        LineAddr::Current
    } else {
        parse_line_addr(addr_str.trim_blanks())?
    };
    Some(Ex::Read { addr, source })
}
