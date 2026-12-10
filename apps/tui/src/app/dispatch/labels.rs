//! Status-line message text: buffer labels, the `:ls` line, substitute tallies and regex errors.

use ruse_core::Workspace;

use crate::app::messages::Msg;

/// The message for entering the focused buffer when it is already loaded (`:b`, `:bn`, `:e #`, CTRL-^):
/// none under `'shortmess'` `F` (the default), else CTRL-G's file info, as nvim v0.12.6 gives them.
pub(crate) fn enter_message(ws: &Workspace, files: &super::Files) -> Msg {
    if files.shortmess.has('F') {
        return Msg::echo("");
    }
    let id = ws.focused_buffer();
    let pane = ws.focused();
    Msg::echo(files.shortmess.file_info(
        ws.buffer_name(id),
        pane.doc.is_modified(),
        files.get(&id).is_some_and(|bf| bf.read_only),
        pane.doc.bytes(),
        pane.view.cursor(),
    ))
}

/// The `:ls` rows, one per buffer in nvim v0.12.6's columns (`buflist_list`, RFC-0027 §3):
/// `  1 %a   "f.txt"                        line 2`. The number right-aligned in 3 cells; ` ` (ruse lists
/// every buffer); `%` current, `#` alternate; `a` shown in a window, `h` hidden (every ruse buffer is
/// loaded); `R`/`F` a running / finished terminal, `-` `'nomodifiable'`, `=` `'readonly'`; `+` modified;
/// the quoted name (home as `~`); then blanks to column 40 (one at least) and the cursor's line.
/// `running` says whether a buffer is a terminal and whether it still runs.
pub(crate) fn buffer_list_rows(
    ws: &Workspace,
    files: &super::Files,
    running: impl Fn(ruse_core::DocumentId) -> Option<bool>,
) -> Vec<String> {
    let shown = ws.window_buffers();
    ws.buffers()
        .iter()
        .map(|b| {
            let which = match (b.current, b.alt) {
                (true, _) => '%',
                (false, true) => '#',
                _ => ' ',
            };
            let active = if shown.contains(&b.id) { 'a' } else { 'h' };
            let modifiable = ws.document(b.id).is_none_or(|d| d.is_modifiable());
            let state = match running(b.id) {
                Some(true) => 'R',
                Some(false) => 'F',
                None if !modifiable => '-',
                None if files.get(&b.id).is_some_and(|bf| bf.read_only) => '=',
                None => ' ',
            };
            let changed = if b.modified { '+' } else { ' ' };
            let name = crate::input::home_relative(&b.name).unwrap_or_else(|| b.name.clone());
            let head = format!(
                "{:3} {which}{active}{state}{changed} \"{name}\"",
                b.id.number()
            );
            let pad = 40usize
                .saturating_sub(crate::ui::message::width(&head))
                .max(1);
            format!("{head}{:pad$}line {}", "", ws.buffer_cursor_line(b.id))
        })
        .collect()
}

/// The `:s///n` report-only status line. Wording + per-noun pluralization verified vs nvim v0.12.4:
/// `6 matches on 3 lines`, `2 matches on 1 line`, `1 match on 1 line` (each noun pluralizes on its own
/// count). The no-match case is reported separately (E486) by the caller, never here.
pub(crate) fn match_count_message(matches: usize, lines: usize) -> String {
    let m = if matches == 1 { "match" } else { "matches" };
    let l = if lines == 1 { "line" } else { "lines" };
    format!("{matches} {m} on {lines} {l}")
}

/// The status line after a substitute replaced text: `N substitutions on M lines` (one wording for `:s`,
/// `&`, `g&`, `:&&` and the `:s///c` loop), when there were more substitutions than `report`; else nothing.
pub(crate) fn substituted_message(out: &ruse_core::SubOutcome, report: i64) -> Msg {
    crate::app::report::substituted(out.replacements, out.lines, report)
        .map_or_else(|| Msg::echo(""), Msg::info)
}

/// Status for a regex compile error (F-009): the pattern reader's own `E…:` message when it has one (nvim's
/// number and wording, #1087), else a plain note. When nvim gives a second error after the first (the NFA
/// engine's `E870` after a bad `\{…}`), that one leads, since it is the last error nvim reports.
pub(crate) fn regex_error_msg(e: &ruse_core::RegexError) -> String {
    match e {
        ruse_core::RegexError::Unsupported(m) => format!("E: unsupported pattern: {m}"),
        ruse_core::RegexError::Syntax(m) if m.starts_with("E554:") => {
            format!("E870: (NFA regexp) Error while reading repetition limits: {m}")
        }
        ruse_core::RegexError::Syntax(m) if has_error_number(m) => m.clone(),
        ruse_core::RegexError::Syntax(m) => format!("E: bad pattern: {m}"),
    }
}

/// The status for an `:s` whose pattern cannot be used: nvim follows the pattern's own error with `E476`
/// (`do_sub`), and so does `:g` (`ex_global`).
pub(crate) fn invalid_command_msg(e: &ruse_core::RegexError) -> String {
    format!("E476: Invalid command: {}", regex_error_msg(e))
}

/// Whether `msg` opens with a Vim error number (`E54: …`).
fn has_error_number(msg: &str) -> bool {
    let digits = msg
        .strip_prefix('E')
        .map_or(0, |r| r.bytes().take_while(u8::is_ascii_digit).count());
    digits > 0 && msg[1 + digits..].starts_with(':')
}
