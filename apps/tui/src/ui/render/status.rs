//! The status line: the mode, the buffer, its flags and the message, paged when it is taller than the
//! screen. Split from `render()` (#1399).

use super::{paint_row, screen, Mode, SelectKind, Workspace};

/// What the status line reads besides the workspace.
#[derive(Clone, Copy)]
pub(super) struct StatusInput<'a> {
    pub(super) status: &'a str,
    /// The `%r`-style flags after `[+]`.
    pub(super) flags: &'a str,
    pub(super) diagnostics: &'a [crate::lsp::Diag],
    pub(super) showmode: bool,
    /// The one-shot command in flight, if any: the mode word then names the mode it returns to (#1782).
    pub(super) one_shot: Option<OneShot>,
    /// The message is a question (it keeps its whole row).
    pub(super) question: bool,
    pub(super) status_serial: u64,
    /// Which messages too long are cut to fit (`'shortmess'` `t` and `T`).
    pub(super) shorten: crate::ui::message::Shorten,
}

/// A one-shot Normal command borrowed from another mode, which that mode resumes once it completes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OneShot {
    /// `i_CTRL-O`.
    Insert,
    /// `t_CTRL-\_CTRL-O`.
    Terminal,
}

/// The bar's prefix: the mode, then the focused buffer's name and flags, the window position and the
/// diagnostic counts. [`BarPrefix::fit`] cuts it to the screen as nvim's default `'statusline'` cuts at its
/// `%<` (#831).
pub(super) struct BarPrefix {
    /// The mode and the two blanks after it, or nothing under `'noshowmode'`: never cut.
    head: String,
    /// The name, the flags, the window position and the diagnostic counts: cut from the left.
    tail: String,
}

impl BarPrefix {
    /// The bar in `cols` cells. When it is wider, the part after the mode loses cells from its start and
    /// begins with `<`, as nvim's default `%<%f %h%w%m%r` does (v0.12.7, `nvim_eval_statusline` with a
    /// `maxwidth`: `</file_name.txt [+]`): the name goes first, so the flags, `[win n/m]` and the
    /// diagnostic counts stay in view. A wide char the cut would halve is dropped and a blank at the bar's
    /// end fills its cell, as nvim v0.13.0 fills it (`build_stl_str_hl`'s "fill up for half a double-wide
    /// character" goes after the text: `NORMAL  <字漢字.txt [+] ` at 24 cells, #2103). A screen no wider
    /// than the mode shows the bar's start.
    pub(super) fn fit(&self, cols: usize) -> String {
        use crate::ui::message::width;
        use unicode_segmentation::UnicodeSegmentation;
        let head = width(&self.head);
        if head + width(&self.tail) <= cols || head >= cols {
            return format!("{}{}", self.head, self.tail);
        }
        // The cells after the `<`.
        let room = cols - head - 1;
        let mut kept = 0;
        let start = self
            .tail
            .grapheme_indices(true)
            .rev()
            .take_while(|(_, g)| {
                kept += width(g);
                kept <= room
            })
            .last()
            .map_or(self.tail.len(), |(i, _)| i);
        let shown = &self.tail[start..];
        let pad = " ".repeat(room - width(shown));
        format!("{}<{shown}{pad}", self.head)
    }

    /// The bar at `'cmdheight'` 0: [`Self::fit`], then the two blanks the message follows.
    fn with_message_gap(&self, cols: usize) -> String {
        format!("{}  ", self.fit(cols))
    }
}

/// The bar's prefix for `ws` (see [`BarPrefix`]).
pub(super) fn bar_prefix(ws: &Workspace, s: &StatusInput<'_>) -> BarPrefix {
    let focus = ws.focused();
    let StatusInput {
        flags,
        diagnostics,
        showmode,
        one_shot,
        ..
    } = *s;
    let mode = mode_label(focus.view.mode(), one_shot);
    // Show the FOCUSED buffer's name (multi-buffer, F-007), not the session path — so switching to
    // a scratch buffer reads `[No Name]`, not the file that `path` still points at.
    let name = ws
        .buffer_name(ws.focused_buffer())
        .map_or_else(|| "[No Name]".to_string(), str::to_string);
    // nvim's `%m%r` after the name: `f.txt [+][RO]`; `flags` holds the ones after `[+]`.
    let modified = if focus.doc.is_modified() { "[+]" } else { "" };
    let dirty = if modified.is_empty() && flags.is_empty() {
        String::new()
    } else {
        format!(" {modified}{flags}")
    };
    // Show the window position only once split, so the single-window status line is unchanged.
    let win = if ws.window_count() > 1 {
        format!("  [win {}/{}]", ws.focus() + 1, ws.window_count())
    } else {
        String::new()
    };
    // F-014: a diagnostic summary for the focused buffer, when any (errors/warnings).
    let diag = match crate::lsp::counts(diagnostics) {
        (0, 0) => String::new(),
        (e, w) => format!("  [E:{e} W:{w}]"),
    };
    BarPrefix {
        // `'noshowmode'` leaves the mode out (#1151).
        head: if showmode {
            format!("{mode}  ")
        } else {
            String::new()
        },
        tail: format!("{name}{dirty}{win}{diag}"),
    }
}

/// The status line's text at `'cmdheight'` 0, when no command line is open: the bar's `prefix`, then the
/// message. A message taller than the screen is paged into `cur` above it with `-- More --` (#1235).
fn status_text(
    cur: &mut screen::Screen,
    prefix: &BarPrefix,
    s: &StatusInput<'_>,
    pager: &mut crate::ui::message::Pager,
    cols: u16,
    text_rows: u16,
) -> String {
    let prefix = prefix.with_message_gap(usize::from(cols));
    let StatusInput {
        status,
        question,
        status_serial,
        ..
    } = *s;
    // A message too long for the rest of the row is shown whole above a hit-enter prompt, or cut: a
    // file message at its start (#1222), one given in place in its middle (#2579). One taller than the screen is paged from its top
    // with `-- More --` (#1235).
    use crate::ui::message::{fit, fit_question, Shown};
    let shown = if question {
        fit_question(status, usize::from(cols))
    } else {
        fit(
            crate::ui::message::width(&prefix),
            status,
            usize::from(cols),
            s.shorten,
        )
    };
    match shown {
        Shown::Fits => format!("{prefix}{status}"),
        Shown::Cut(tail) => format!("{prefix}{tail}"),
        Shown::CutRow(tail) => tail,
        Shown::More(lines) => {
            paint_paged(cur, &lines, status_serial, pager, cols, text_rows, false)
        }
    }
}

/// Paint `lines` over the `page` rows above the prompt on the last row, paged from the pager's top, and
/// give the prompt's text. With `gap`, a message shorter than the page has a blank row above it, as nvim
/// shows a message that grows from its message rows (v0.12.6, `:echo "a\nb\nc"` in a PTY at 80x24).
fn paint_paged(
    cur: &mut screen::Screen,
    lines: &[String],
    serial: u64,
    pager: &mut crate::ui::message::Pager,
    cols: u16,
    page: u16,
    gap: bool,
) -> String {
    pager.cols = usize::from(cols);
    // Under `'messagesopt'` `wait:`, output that will not page takes the prompt's row too (RFC-0027 §5,
    // E27: `:%p` of three lines on rows 22–24, `:!seq 1 30` on all 24).
    let no_prompt =
        pager.wait && (lines.len() <= usize::from(page) + 1 || pager.from_end || pager.nomore);
    let page = page + u16::from(no_prompt);
    let (first, prompt) = pager.layout(serial, lines.len(), usize::from(page));
    let shown = &lines[first..lines.len().min(first + usize::from(page))];
    let top = page - shown.len() as u16;
    if gap && top > 0 {
        paint_row(cur, top - 1, cols, 0, "", false);
    }
    for (i, line) in shown.iter().enumerate() {
        paint_row(cur, top + i as u16, cols, 0, line, false);
    }
    // No hit-enter prompt: the message shows until its time is up.
    if pager.wait && prompt == crate::ui::message::Prompt::HitEnter {
        pager.prompt = crate::ui::message::Prompt::None;
        pager.waiting = Some(serial);
        return String::new();
    }
    pager.prompt_text(prompt)
}

/// At `'cmdheight'` N ≥ 1, paint the bar alone on its own row (the menus then go over it).
pub(super) fn paint_bar(
    cur: &mut screen::Screen,
    prefix: &BarPrefix,
    bottom: crate::ui::layout::BottomLayout,
) {
    if bottom.msg_rows > 0 {
        let bar = prefix.fit(usize::from(cur.cols()));
        cur.put_str(
            bottom.bar_row,
            0,
            &bar,
            crossterm::style::Color::Reset,
            false,
        );
    }
}

/// Paint the rows below the windows (RFC-0027 §1.1) but the bar of N ≥ 1, which goes under the menus: at
/// `'cmdheight'` 0 the bar and its message, or the command line `cmd` over them; at N ≥ 1 the command line
/// on the first message row, or the message. Gives the text of the last row, where a prompt waits.
pub(super) fn paint_bottom(
    cur: &mut screen::Screen,
    cmd: Option<&str>,
    prefix: &BarPrefix,
    s: &StatusInput<'_>,
    pager: &mut crate::ui::message::Pager,
    bottom: crate::ui::layout::BottomLayout,
    (cols, rows): (u16, u16),
) -> String {
    use crossterm::style::Color;
    pager.prompt = crate::ui::message::Prompt::None;
    pager.waiting = None;
    if bottom.msg_rows == 0 {
        let bar = match cmd {
            Some(shown) => shown.to_string(),
            None => status_text(cur, prefix, s, pager, cols, bottom.text_rows),
        };
        // put_str truncates at the right edge.
        cur.put_str(bottom.bar_row, 0, &bar, Color::Reset, false);
        return bar;
    }
    if let Some(shown) = cmd {
        cur.put_str(bottom.cmd_row(), 0, shown, Color::Reset, false);
        return String::new();
    }
    match message_rows(cur, s, pager, bottom, cols, rows) {
        Some(prompt) => {
            cur.put_str(rows.saturating_sub(1), 0, &prompt, Color::Reset, false);
            prompt
        }
        None => String::new(),
    }
}

/// The message rows at `'cmdheight'` N ≥ 1 (RFC-0027 §1.2), when no command line is open. A message that
/// takes at most N rows is painted on them from the first; a question keeps the first row whole (#619). Any
/// other grows up over the bar and the windows to the hit-enter prompt (or `-- More --`) on the last row,
/// whose text this gives.
fn message_rows(
    cur: &mut screen::Screen,
    s: &StatusInput<'_>,
    pager: &mut crate::ui::message::Pager,
    layout: crate::ui::layout::BottomLayout,
    cols: u16,
    rows: u16,
) -> Option<String> {
    use crate::ui::message::{fit_question, fit_rows, Rows, Shown};
    if s.status.is_empty() {
        return None;
    }
    let first = layout.cmd_row();
    let shown = if s.question {
        match fit_question(s.status, usize::from(cols)) {
            Shown::CutRow(row) => Rows::Fit(vec![row]),
            _ => unreachable!("a question is cut to its row"),
        }
    } else {
        fit_rows(
            s.status,
            usize::from(cols),
            usize::from(layout.msg_rows),
            s.shorten,
        )
    };
    match shown {
        Rows::Fit(lines) => {
            for (i, line) in lines.iter().take(usize::from(layout.msg_rows)).enumerate() {
                paint_row(cur, first + i as u16, cols, 0, line, false);
            }
            None
        }
        Rows::More(lines) => {
            let page = rows.saturating_sub(1);
            Some(paint_paged(
                cur,
                &lines,
                s.status_serial,
                pager,
                cols,
                page,
                true,
            ))
        }
    }
}

/// The mode word the bar shows: [`mode_name`], or during a one-shot the mode it returns to in parentheses,
/// as nvim's `'showmode'` reads (v0.12.7): `-- (insert) --` for `i_CTRL-O` (`mode()` `niI`),
/// `-- (terminal) --` for `t_CTRL-\_CTRL-O` (`ntT`), and `-- (insert) VISUAL --` / `-- (terminal) VISUAL --`
/// once the borrowed command starts a Visual selection (#1782).
fn mode_label(mode: Mode, one_shot: Option<OneShot>) -> String {
    let resume = match one_shot {
        Some(OneShot::Insert) => "(insert)",
        Some(OneShot::Terminal) => "(terminal)",
        None => return mode_name(mode).to_string(),
    };
    match (one_shot, mode) {
        (Some(OneShot::Insert), Mode::Insert) | (Some(OneShot::Terminal), Mode::TerminalNormal) => {
            resume.to_string()
        }
        (_, Mode::Visual { .. } | Mode::Select { .. }) => format!("{resume} {}", mode_name(mode)),
        _ => mode_name(mode).to_string(),
    }
}

/// The mode name the status line shows.
fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Normal => "NORMAL",
        Mode::Insert => "INSERT",
        Mode::Replace => "REPLACE",
        Mode::VirtualReplace => "V-REPLACE",
        Mode::Visual {
            kind: SelectKind::Charwise,
        } => "VISUAL",
        Mode::Visual {
            kind: SelectKind::Linewise,
        } => "V-LINE",
        Mode::Visual {
            kind: SelectKind::Blockwise,
        } => "V-BLOCK",
        Mode::Select {
            kind: SelectKind::Charwise,
        } => "SELECT",
        Mode::Select {
            kind: SelectKind::Linewise,
        } => "S-LINE",
        Mode::Select {
            kind: SelectKind::Blockwise,
        } => "S-BLOCK",
        Mode::Terminal => "TERMINAL",
        Mode::TerminalNormal => "T-NORMAL",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(head: &str, tail: &str) -> BarPrefix {
        BarPrefix {
            head: head.to_string(),
            tail: tail.to_string(),
        }
    }

    const LONG: &str = "/very/long/directory/path/that/goes/on/and/on/file_name.txt [+]";
    const KO: &str = "/디렉터리/아주긴이름의파일/한국어파일이름입니다.txt [+]";

    /// #831: nvim v0.12.7's default statusline (`%<%f %h%w%m%r `, ruler off), read with
    /// `nvim_eval_statusline(..., {maxwidth = w})`, gives `</file_name.txt [+] ` at 20 cells; ruse's bar has
    /// no trailing blank, so the same cut shows at one cell less.
    #[test]
    fn a_long_name_is_cut_from_the_left_like_nvims_statusline() {
        let b = bar("", LONG);
        assert_eq!(b.fit(80), LONG);
        assert_eq!(b.fit(19), "</file_name.txt [+]");
        assert_eq!(b.fit(20), "<n/file_name.txt [+]");
        // Past the name the cut goes on into the flags, as nvim's does (`<[+] ` at 5, `<+] ` at 4).
        assert_eq!(b.fit(4), "<[+]");
        assert_eq!(b.fit(3), "<+]");
        assert_eq!(b.fit(1), "<");
    }

    /// The cut counts cells: a wide char the cut would halve leaves a blank at the end (nvim:
    /// `<일이름입니다.txt [+] ` at 22, `<이름입니다.txt [+] ` at 20; v0.13.0 on screen, #2103:
    /// `NORMAL  <字漢字.txt [+] ` at 24, the blank after `[+]`).
    #[test]
    fn the_cut_counts_cells_of_wide_chars() {
        let b = bar("", KO);
        assert_eq!(b.fit(21), "<일이름입니다.txt [+]");
        assert_eq!(b.fit(19), "<이름입니다.txt [+]");
        assert_eq!(b.fit(20), "<이름입니다.txt [+] ");
        for cols in 1..40 {
            assert_eq!(crate::ui::message::width(&b.fit(cols)), cols);
        }
        let emoji = bar("", "/a/😀😀😀😀😀😀/b.txt");
        assert_eq!(emoji.fit(10), "<😀/b.txt ");
    }

    /// The mode stays and the right-hand fields stay in view; only the name gives way.
    #[test]
    fn the_mode_and_the_right_hand_fields_stay() {
        let tail = "/very/long/path/name.rs [+]  [win 1/2]  [E:1 W:0]";
        let b = bar("NORMAL  ", tail);
        assert_eq!(b.fit(80), format!("NORMAL  {tail}"));
        assert_eq!(b.fit(42), "NORMAL  <name.rs [+]  [win 1/2]  [E:1 W:0]");
        // A screen no wider than the mode shows the bar's start (put_str cuts it at the edge).
        assert!(b.fit(8).starts_with("NORMAL  /very"));
        assert_eq!(
            b.with_message_gap(42),
            "NORMAL  <name.rs [+]  [win 1/2]  [E:1 W:0]  "
        );
    }

    /// The bar painted at `'cmdheight'` 1 keeps `[+]` on screen.
    #[test]
    fn the_painted_bar_keeps_the_flags() {
        let (cols, rows) = (30, 6);
        let mut scr = screen::Screen::new(cols, rows);
        let bottom = crate::ui::layout::BottomLayout::new(rows, 1);
        paint_bar(&mut scr, &bar("NORMAL  ", LONG), bottom);
        let row: String = (0..cols)
            .map(|c| match scr.cell(bottom.bar_row, c).content {
                screen::Content::Cluster(g) => g.to_string(),
                _ => " ".to_string(),
            })
            .collect();
        assert_eq!(row, "NORMAL  </on/file_name.txt [+]");
    }

    /// #1782: during a one-shot the mode word names the mode it returns to, as nvim v0.12.7's
    /// `'showmode'` does: `(insert)` (`niI`), `(terminal)` (`ntT`), `(terminal) VISUAL`.
    #[test]
    fn a_one_shot_names_the_mode_it_returns_to() {
        let visual = Mode::Visual {
            kind: SelectKind::Charwise,
        };
        let line = Mode::Visual {
            kind: SelectKind::Linewise,
        };
        assert_eq!(mode_label(Mode::Insert, None), "INSERT");
        assert_eq!(mode_label(Mode::Insert, Some(OneShot::Insert)), "(insert)");
        assert_eq!(mode_label(visual, Some(OneShot::Insert)), "(insert) VISUAL");
        assert_eq!(mode_label(Mode::TerminalNormal, None), "T-NORMAL");
        assert_eq!(
            mode_label(Mode::TerminalNormal, Some(OneShot::Terminal)),
            "(terminal)"
        );
        assert_eq!(
            mode_label(line, Some(OneShot::Terminal)),
            "(terminal) V-LINE"
        );
        // Once Terminal resumed, the one-shot no longer shows.
        assert_eq!(
            mode_label(Mode::Terminal, Some(OneShot::Terminal)),
            "TERMINAL"
        );
    }
}
