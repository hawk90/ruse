//! The command-line namespace's owned state (F-026) and its line editor (`:help cmdline-editing`). The
//! `InputEngine` methods that route keys here (`open_cmdline`, `open_minibuffer`, `cmdline`,
//! `feed_cmdline`, `submit_search`) live in [`crate::input::feed::cmdline`]; the editing primitives — caret motion,
//! deletion, overstrike, the `c_CTRL-V` literal and `c_CTRL-K` digraph collectors — live on [`CmdLine`],
//! which owns no history ring and knows nothing about registers or documents.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The command-line namespace's owned state (F-026 acceptance #2): a prefix, a line buffer, and a
/// cursor. `ex_mode` distinguishes the `gQ` Ex namespace (stays open, re-prompting after each `<CR>`)
/// from a one-shot `:`/`/` line.
pub(crate) struct CmdLine {
    /// `:` (ex) or `/` (search) — also the glyph the status line shows.
    pub(crate) prefix: char,
    /// The text typed so far. Owned HERE, never on the frontend.
    pub(crate) buffer: String,
    /// The caret as a CHAR index into `buffer` (`0..=len`): typing inserts here, `<BS>` deletes before it.
    pub(crate) cursor: usize,
    /// `gQ` Ex mode: `<CR>` executes AND re-opens the line; `:visual`/`:vi`/empty exits.
    pub(crate) ex_mode: bool,
    /// Emacs `M-x` minibuffer (F-012): the buffer holds a COMMAND NAME (not an ex line), resolved on `<CR>`
    /// against the command registry into a [`ruse_core::Command`]. `false` for the Vim `:`/`/` line.
    pub(crate) mx: bool,
    /// Expression-register prompt (`:help quote=` / `:help i_CTRL-R`): when `Some`, the buffer holds an
    /// EXPRESSION (not an ex line or search pattern), and `<CR>` hands it to the evaluator. The target says
    /// what to do with the result — arm the `"=` register for the next paste, or insert it at the caret.
    /// `None` for the ordinary `:`/`/` line and the `M-x` minibuffer.
    pub(crate) expr: Option<ExprTarget>,
    /// The line an expression prompt was opened FROM (`c_CTRL-R_=`, #1593): set aside while the prompt
    /// reads the expression and put back when it closes, by `<CR>` (the result then goes in at its caret)
    /// or by `<Esc>` (nothing is inserted and the line stays open). `None` for every other line.
    pub(crate) outer: Option<Box<CmdLine>>,
    /// An `input()` prompt (nvim's `@` command line, `vim.ui.input`, #1019): the buffer holds the answer
    /// and `<CR>` hands it to the frontend for the target ([`super::Feed::InputDone`]). `None` for every
    /// other line.
    pub(crate) input: Option<InputPrompt>,
    /// `c_CTRL-R` prefix armed: the NEXT key names the register (or `CTRL-W`/`CTRL-A`/`CTRL-L` the text
    /// under the cursor) to splice at the caret. The frontend resolves the text (the engine has no
    /// registers or document). Reset per key.
    pub(crate) ctrl_r: bool,
    /// The transient history-recall cursor + saved draft for THIS open prompt (`:help cmdline-history`).
    /// Fresh per open; the persistent rings live on the engine (`ex_history`/`search_history`). Dropped
    /// with the prompt — KL-OBL-4 (a layer owns its state and dies with it).
    pub(crate) walk: super::history::HistWalk,
    /// `c_<Insert>` toggled overstrike: typed chars replace the char under the caret instead of inserting.
    pub(crate) overstrike: bool,
    /// `c_CTRL-V` / `c_CTRL-Q` literal entry in flight (`:help c_CTRL-V`).
    pub(crate) literal: Option<Literal>,
    /// `c_CTRL-K` digraph entry in flight: `Some(None)` awaits the first char, `Some(Some(c1))` the second.
    pub(crate) digraph: Option<Option<char>>,
    /// The kept matches (`:help wildmenu`, #613; nvim's `xpc` with `xp_numfiles` > 0): `Some` while the
    /// wildchar and `CTRL-N`/`CTRL-P` step through several matches, with or without the menu shown.
    pub(crate) wild: Option<Wild>,
    /// The `'wildmode'` part the next wildchar uses (nvim's `wim_index`): 0 when the line opens or a key
    /// other than a completion key is typed, one more after each wildchar, at most 3.
    pub(crate) wim_index: usize,
    /// What the wildchar that asked for completion types when there is nothing to complete there (a
    /// `<Tab>` its `^I`, a printable wildchar itself); `None` for a key that types nothing.
    pub(crate) wild_literal: Option<char>,
    /// The matches `c_CTRL-D` listed, shown above the line until it closes or completes again.
    pub(crate) listing: Option<Vec<super::complete::Item>>,
    /// Whether the language map (`:lmap`) rewrites what is typed on THIS line (nvim `State & MODE_LANGMAP`
    /// in `getcmdline`, #810): a `/`/`?` line starts with the Insert state (`'imsearch'` -1 uses
    /// `'iminsert'`), any other line without it; `c_CTRL-^` flips it for the line.
    pub(crate) lang: bool,
}

/// An active wildmenu: the line as it was before completion, the completed word's span in it, and the
/// matches with the one selected (`None` = the original text, reached by cycling past either end).
pub(crate) struct Wild {
    orig: String,
    orig_cursor: usize,
    /// Byte span of the completed word in `orig` (it ends at the caret).
    start: usize,
    end: usize,
    pub(crate) items: Vec<super::complete::Item>,
    pub(crate) selected: Option<usize>,
    /// Byte offset into the word where the popup menu's text column starts.
    pub(crate) pum_at: usize,
    /// The matches are file names (`<Up>`/`<Down>` walk directories).
    pub(crate) files: bool,
    /// The popup menu is shown (nvim's `cmdline_pum_active`). `'wildmode'` can keep the matches with no
    /// menu (`longest`, `list`, `nowildmenu`); a step through them then opens it under `'wildmenu'`.
    pub(crate) menu: bool,
    /// `'wildmode'` `list` has listed the matches (nvim's `did_wild_list`).
    pub(crate) did_list: bool,
    /// The first entry the popup menu showed (nvim's `pum_first`): the frontend reads it to keep the
    /// window while the selection moves inside it, and writes back the one it shows (#2059). New matches
    /// start at the top.
    pub(crate) pum_top: std::cell::Cell<usize>,
}

impl Wild {
    /// The char column of the popup menu's text in the line (the completed word's start plus the
    /// directory typed before a file's tail).
    pub(crate) fn pum_char_col(&self) -> usize {
        self.orig[..self.start + self.pum_at].chars().count()
    }
}

/// What a completed expression-register prompt does with the evaluated result (`:help quote=`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ExprTarget {
    /// Normal-mode `"=<expr><CR>`: arm the `"=` register so the FOLLOWING `p`/`P` pastes the result
    /// ([`ruse_core::Command::SetExprRegister`]).
    Paste,
    /// Insert-mode `<C-r>=<expr><CR>`: splice the result at the caret right now
    /// ([`ruse_core::Command::InsertEval`]).
    Insert,
    /// Command-line `<C-r>=<expr><CR>` (#1593): splice the result at the caret of the line the prompt was
    /// opened from ([`super::Feed::CmdlineInsertExpr`]).
    Cmdline,
}

/// An open `input()` prompt: the text shown before the answer, and what the answer is for.
pub(crate) struct InputPrompt {
    pub(crate) prompt: String,
    pub(crate) target: InputTarget,
}

/// What a completed `input()` prompt's answer is for (#1019).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputTarget {
    /// `:rename` with no name: the new name for the symbol under the cursor (`vim.lsp.buf.rename()`), in
    /// buffer `doc` with the cursor at byte `cursor` when the prompt opened. nvim captures the buffer and
    /// window up front; the frontend refuses the answer if focus or cursor moved meanwhile.
    LspRename {
        doc: ruse_core::DocumentId,
        cursor: usize,
    },
}

/// The `c_CTRL-V` collector's position, the same grammar as `i_CTRL-V` (`:help i_CTRL-V_digit`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Literal {
    /// `CTRL-V` seen: a decimal digit or `o`/`O`/`x`/`X`/`u`/`U` starts a numeric code; any other key is
    /// inserted as itself.
    AwaitFirst,
    /// Collecting a numeric code in `radix`; `remaining` digits are still allowed, `count` were typed.
    Collecting {
        radix: u32,
        value: u32,
        remaining: u8,
        count: u8,
    },
}

/// The result of feeding one key to the `c_CTRL-V` collector.
#[derive(PartialEq, Eq, Debug)]
pub(crate) enum LiteralStep {
    /// The key was a code digit or form selector: keep collecting.
    Pending,
    /// The entry finished; this key was consumed by it.
    Done,
    /// A code finished on a key that is NOT part of it: process that key normally next (nvim
    /// `:a<C-v>x4<Left>b` gives `ab^D`).
    Reprocess(KeyEvent),
}

impl CmdLine {
    /// A fresh, empty line with `prefix` (every other field at its default).
    pub(crate) fn new(prefix: char) -> CmdLine {
        CmdLine {
            prefix,
            buffer: String::new(),
            cursor: 0,
            ex_mode: false,
            mx: false,
            expr: None,
            outer: None,
            input: None,
            ctrl_r: false,
            walk: super::history::HistWalk::default(),
            overstrike: false,
            literal: None,
            digraph: None,
            wild: None,
            wim_index: 0,
            wild_literal: None,
            listing: None,
            lang: false,
        }
    }

    /// What the line shows before its text: an `input()` prompt's own text, else the prefix glyph.
    pub(crate) fn prompt_text(&self) -> &str {
        match (&self.input, self.prefix) {
            (Some(p), _) => &p.prompt,
            (None, '/') => "/",
            (None, '?') => "?",
            (None, '=') => "=",
            (None, _) => ":",
        }
    }

    /// Replace the text from byte `start` to the caret with `text`, the caret after it (a completion).
    pub(crate) fn replace_word(&mut self, start: usize, text: &str) {
        let end = self.byte(self.cursor);
        self.buffer.replace_range(start..end, text);
        self.cursor = self.buffer[..start + text.len()].chars().count();
        self.edited();
    }

    /// Keep `items` for the word at byte `start`, showing match `first` in the line (`None`: the word as
    /// typed). No menu is shown yet.
    pub(crate) fn start_wild(
        &mut self,
        start: usize,
        items: Vec<super::complete::Item>,
        pum_at: usize,
        files: bool,
        first: Option<usize>,
    ) {
        self.wild = Some(Wild {
            orig: self.buffer.clone(),
            orig_cursor: self.cursor,
            start,
            end: self.byte(self.cursor),
            items,
            selected: None,
            pum_at,
            files,
            menu: false,
            did_list: false,
            pum_top: std::cell::Cell::new(0),
        });
        self.wild_select(first);
    }

    /// Show match `sel` (or the original word for `None`) in the line.
    fn wild_select(&mut self, sel: Option<usize>) {
        let Some(w) = self.wild.as_mut() else {
            return;
        };
        w.selected = sel;
        let word = sel.map_or(&w.orig[w.start..w.end], |i| w.items[i].text.as_str());
        let mut line = String::with_capacity(w.orig.len() + word.len());
        line.push_str(&w.orig[..w.start]);
        line.push_str(word);
        let cursor = line.chars().count();
        line.push_str(&w.orig[w.end..]);
        let restore = sel.is_none().then_some(w.orig_cursor);
        self.buffer = line;
        self.cursor = restore.unwrap_or(cursor);
    }

    /// `<Tab>`/`CTRL-N` (`forward`) or `<S-Tab>`/`CTRL-P`: the next or previous match, passing through
    /// the original text between the last match and the first (nvim `wildmode=full`).
    pub(crate) fn wild_step(&mut self, forward: bool) {
        let Some(w) = self.wild.as_ref() else {
            return;
        };
        let n = w.items.len();
        let sel = match (w.selected, forward) {
            (None, true) => Some(0),
            (None, false) => Some(n - 1),
            (Some(i), true) => (i + 1 < n).then_some(i + 1),
            (Some(i), false) => i.checked_sub(1),
        };
        self.wild_select(sel);
    }

    /// Put `text` (`'wildmode'` `longest`: the matches' common part) in place of the completed word, with
    /// no match selected; the kept matches stay.
    pub(crate) fn wild_longest(&mut self, text: &str) {
        let Some(w) = self.wild.as_mut() else {
            return;
        };
        w.selected = None;
        let start = w.start;
        self.replace_word(start, text);
    }

    /// `c_CTRL-E` in the wildmenu: back to the text before completion.
    pub(crate) fn wild_cancel(&mut self) {
        self.wild_select(None);
        self.wild = None;
    }

    /// The completed word in the line: from where completion started to the caret.
    pub(crate) fn wild_word(&self) -> Option<(usize, &str)> {
        let w = self.wild.as_ref()?;
        let end = self.byte(self.cursor);
        Some((w.start, self.buffer.get(w.start..end)?))
    }

    fn len(&self) -> usize {
        self.buffer.chars().count()
    }

    /// The byte offset of char index `i` (the buffer length past the end).
    fn byte(&self, i: usize) -> usize {
        self.buffer
            .char_indices()
            .nth(i)
            .map_or(self.buffer.len(), |(b, _)| b)
    }

    /// The text before the caret — the prefix `<Up>`/`<Down>` filter history by (nvim `lookfor` is the
    /// line up to `cmdpos`).
    pub(crate) fn before_cursor(&self) -> &str {
        &self.buffer[..self.byte(self.cursor)]
    }

    /// Replace the whole line and put the caret at its end (history recall, a fresh seed).
    pub(crate) fn set_text(&mut self, text: String) {
        self.buffer = text;
        self.cursor = self.len();
    }

    /// An edit ends the history walk: the next `<Up>` re-captures the edited line as its prefix.
    fn edited(&mut self) {
        self.walk = super::history::HistWalk::default();
    }

    /// Type `text` at the caret — inserting, or under `c_<Insert>` overstrike replacing the chars under
    /// it (extending the line past its end). The caret ends after the text.
    pub(crate) fn insert(&mut self, text: &str) {
        for c in text.chars() {
            let at = self.byte(self.cursor);
            if self.overstrike && self.cursor < self.len() {
                let next = self.byte(self.cursor + 1);
                self.buffer
                    .replace_range(at..next, c.encode_utf8(&mut [0; 4]));
            } else {
                self.buffer.insert(at, c);
            }
            self.cursor += 1;
        }
        self.edited();
    }

    /// Move the caret one char left (`<Left>`); no-op at the start.
    pub(crate) fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Move the caret one char right (`<Right>`); no-op at the end.
    pub(crate) fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }

    /// The caret to the start (`<Home>`, `c_CTRL-B`).
    pub(crate) fn home(&mut self) {
        self.cursor = 0;
    }

    /// The caret to the end (`<End>`, `c_CTRL-E`).
    pub(crate) fn end(&mut self) {
        self.cursor = self.len();
    }

    /// `<S-Left>`/`<C-Left>`: one char left, then on to just after the previous SPACE (`ex_getln.c` checks
    /// only `' '`, not tabs): `:ab cd ef<S-Left>` puts the caret before `ef`.
    pub(crate) fn word_left(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        if self.cursor == 0 {
            return;
        }
        self.cursor -= 1;
        while self.cursor > 0 && chars[self.cursor - 1] != ' ' {
            self.cursor -= 1;
        }
    }

    /// `<S-Right>`/`<C-Right>`: one char right, then on to the next SPACE (the caret lands ON it):
    /// `:ab cd<Home><S-Right>` puts the caret after `ab`.
    pub(crate) fn word_right(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        if self.cursor >= chars.len() {
            return;
        }
        self.cursor += 1;
        while self.cursor < chars.len() && chars[self.cursor] != ' ' {
            self.cursor += 1;
        }
    }

    /// `<BS>` / `c_CTRL-H`: delete the char before the caret. Returns `true` when the line is EMPTY, which
    /// abandons the command line (`:help c_<BS>`, #811); at the start of a non-empty line it does nothing.
    pub(crate) fn backspace(&mut self) -> bool {
        if self.buffer.is_empty() {
            return true;
        }
        if self.cursor > 0 {
            let (s, e) = (self.byte(self.cursor - 1), self.byte(self.cursor));
            self.buffer.replace_range(s..e, "");
            self.cursor -= 1;
            self.edited();
        }
        false
    }

    /// `<Del>`: delete the char under the caret, or at the end of the line the one before it. Returns
    /// `true` on an EMPTY line, which abandons it like `<BS>` (nvim v0.12.6).
    pub(crate) fn delete(&mut self) -> bool {
        if self.buffer.is_empty() {
            return true;
        }
        if self.cursor >= self.len() {
            return self.backspace();
        }
        let (s, e) = (self.byte(self.cursor), self.byte(self.cursor + 1));
        self.buffer.replace_range(s..e, "");
        self.edited();
        false
    }

    /// `c_CTRL-U`: delete everything before the caret; the text after it stays.
    pub(crate) fn kill_before(&mut self) {
        let at = self.byte(self.cursor);
        self.buffer.replace_range(..at, "");
        self.cursor = 0;
        self.edited();
    }

    /// Emacs `C-k` in the `M-x` minibuffer: delete from the caret to the end.
    pub(crate) fn kill_after(&mut self) {
        let at = self.byte(self.cursor);
        self.buffer.truncate(at);
        self.edited();
    }

    /// `c_CTRL-W`: delete the word before the caret, as nvim's `ex_getln.c` does: step back over the cells
    /// (grapheme clusters, `mb_prevptr`) that start with an ASCII space (`ascii_isspace`), then over one run
    /// of cells of the class of the cell reached (`mb_get_class` of its base char; core's
    /// [`ruse_core::char_class`], #2494). A space counts in that run when the class is 0: `:a 　<C-w>`
    /// leaves `a`. `:ab cd<C-w>` leaves `ab `, `:a.b<C-w>` `a.`, `:API를<C-w>` `API`, `:a.́<C-w>` `a`
    /// (nvim 0.13.0).
    pub(crate) fn kill_word_before(&mut self) {
        use unicode_segmentation::UnicodeSegmentation;
        let end = self.byte(self.cursor);
        let head = &self.buffer[..end];
        let cells: Vec<(usize, &str)> = head.grapheme_indices(true).collect();
        let class = |k: usize| cells[k].1.chars().next().map_or(0, ruse_core::char_class);
        let start = match cells.len().checked_sub(1) {
            None => end,
            Some(mut p) => {
                while p > 0 && matches!(cells[p].1.as_bytes()[0], b'\t'..=b'\r' | b' ') {
                    p -= 1;
                }
                let run = class(p);
                while p > 0 && class(p) == run {
                    p -= 1;
                }
                if class(p) != run {
                    p += 1;
                }
                cells.get(p).map_or(end, |&(i, _)| i)
            }
        };
        let removed = self.buffer[start..end].chars().count();
        self.buffer.replace_range(start..end, "");
        self.cursor -= removed;
        self.edited();
    }

    /// Feed one key to the armed `c_CTRL-V` collector (the caller checked `literal.is_some()`). The forms
    /// are `i_CTRL-V`'s: up to three decimal digits, `o`/`O` + three octal, `x`/`X` + two hex, `u` + four,
    /// `U` + eight. Any other first key is inserted as itself — a control chord as its control char, `<CR>`
    /// as `^M`, a special key as its `<Name>` (nvim `:<C-v><Left>` types `<Left>`).
    pub(crate) fn feed_literal(&mut self, key: KeyEvent) -> LiteralStep {
        let Some(state) = self.literal.take() else {
            return LiteralStep::Done;
        };
        let plain_char = match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => Some(c),
            _ => None,
        };
        match state {
            Literal::AwaitFirst => {
                let form = match plain_char {
                    Some(c @ '0'..='9') => Some((10, c.to_digit(10).unwrap_or(0), 2, 1)),
                    Some('o' | 'O') => Some((8, 0, 3, 0)),
                    Some('x' | 'X') => Some((16, 0, 2, 0)),
                    Some('u') => Some((16, 0, 4, 0)),
                    Some('U') => Some((16, 0, 8, 0)),
                    _ => None,
                };
                if let Some((radix, value, remaining, count)) = form {
                    self.literal = Some(Literal::Collecting {
                        radix,
                        value,
                        remaining,
                        count,
                    });
                    return LiteralStep::Pending;
                }
                self.insert(&literal_text(key));
                LiteralStep::Done
            }
            Literal::Collecting {
                radix,
                value,
                remaining,
                count,
            } => {
                if let Some(d) = plain_char.and_then(|c| c.to_digit(radix)) {
                    let value = value.saturating_mul(radix).saturating_add(d);
                    if remaining <= 1 {
                        self.insert_code(radix, value);
                        return LiteralStep::Done;
                    }
                    self.literal = Some(Literal::Collecting {
                        radix,
                        value,
                        remaining: remaining - 1,
                        count: count + 1,
                    });
                    return LiteralStep::Pending;
                }
                if count == 0 {
                    // A form selector with no digit (`<C-v>xz`): the key itself is inserted (nvim `z`).
                    self.insert(&literal_text(key));
                    return LiteralStep::Done;
                }
                self.insert_code(radix, value);
                LiteralStep::Reprocess(key)
            }
        }
    }

    /// Insert the char a finished numeric code names; decimal and octal codes are one byte (clamped to
    /// 255, as `i_CTRL-V`). An invalid code point inserts nothing.
    fn insert_code(&mut self, radix: u32, value: u32) {
        let value = if radix == 16 { value } else { value.min(255) };
        if let Some(c) = char::from_u32(value) {
            self.insert(c.encode_utf8(&mut [0; 4]));
        }
    }

    /// Feed one key to the armed `c_CTRL-K` digraph (the caller checked `digraph.is_some()`): two plain
    /// chars look up the pair; an unknown pair inserts the second char (Vim). Any other key aborts.
    pub(crate) fn feed_digraph(&mut self, key: KeyEvent) {
        let pending = self.digraph.take();
        let KeyCode::Char(c) = key.code else {
            return;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return;
        }
        match pending {
            Some(None) => self.digraph = Some(Some(c)),
            Some(Some(c1)) => {
                let ch = super::digraph::digraph(c1, c).unwrap_or(c);
                self.insert(ch.encode_utf8(&mut [0; 4]));
            }
            None => {}
        }
    }
}

/// Render `text` for the command-line row and the DISPLAY column of char index `caret`: a control char is
/// shown as `^X` (two cells, nvim's `^M` for a literal `<CR>`), a char nvim does not print at the width of
/// its `<xx>` (the screen draws it so), and any other grapheme cluster at the cells the buffer gives it
/// ([`ruse_core::chars::cells::text_cells`]: `❤️` and `🇰🇷` are two cells, #830). A caret inside a cluster sits on
/// the cluster. Under `'display'` `uhex` (`uhex`) a control char is `<xx>`, four cells, as nvim draws it there
/// (#1640).
#[must_use]
pub fn display_with_caret(text: &str, caret: usize, uhex: bool) -> (String, usize) {
    use unicode_segmentation::UnicodeSegmentation;
    let mut out = String::with_capacity(text.len());
    let mut col = 0;
    let mut caret_col = None;
    let mut i = 0;
    for g in text.graphemes(true) {
        let n = g.chars().count();
        if caret_col.is_none() && caret < i + n {
            caret_col = Some(col);
        }
        i += n;
        if g.starts_with(|c: char| (c as u32) < 0x20 || c == '\u{7f}') {
            // A control is a cluster of its own (`\r\n` one of two): each shows as `^X`, or `<xx>`.
            for c in g.chars() {
                if uhex {
                    let shown = ruse_core::chars::cells::unprintable(c, true).unwrap_or_default();
                    col += shown.len();
                    out.push_str(&shown);
                    continue;
                }
                out.push('^');
                out.push(if c == '\u{7f}' {
                    '?'
                } else {
                    char::from(c as u8 + b'@')
                });
                col += 2;
            }
        } else {
            // A char nvim does not print (a C1 control, U+200B) is drawn as its `<85>`/`<200b>` (#1269).
            col += ruse_core::chars::cells::text_cells(g, false, uhex);
            out.push_str(g);
        }
    }
    (out, caret_col.unwrap_or(col))
}

/// The text `c_CTRL-V {key}` inserts for a non-code first key: a control chord as its control char,
/// `<CR>`/`<Tab>`/`<Esc>` as theirs, a printable char as itself, anything else as its `<Name>`.
fn literal_text(key: KeyEvent) -> String {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char(c) if ctrl && c.is_ascii() => {
            char::from((c.to_ascii_uppercase() as u8) & 0x1f).to_string()
        }
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "\r".into(),
        KeyCode::Tab => "\t".into(),
        KeyCode::Esc => "\u{1b}".into(),
        KeyCode::Backspace => "<BS>".into(),
        KeyCode::Delete => "<Del>".into(),
        KeyCode::Insert => "<Insert>".into(),
        KeyCode::Left => "<Left>".into(),
        KeyCode::Right => "<Right>".into(),
        KeyCode::Up => "<Up>".into(),
        KeyCode::Down => "<Down>".into(),
        KeyCode::Home => "<Home>".into(),
        KeyCode::End => "<End>".into(),
        KeyCode::PageUp => "<PageUp>".into(),
        KeyCode::PageDown => "<PageDown>".into(),
        KeyCode::BackTab => "<S-Tab>".into(),
        KeyCode::F(n) => format!("<F{n}>"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, cursor: usize) -> CmdLine {
        let mut cl = CmdLine::new(':');
        cl.buffer = text.into();
        cl.cursor = cursor;
        cl
    }

    fn k(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn word_motions_stop_at_spaces_like_nvim() {
        // nvim v0.12.6: `ab cd ef<S-Left>x` = `ab cd xef`; twice = `ab xcd ef`; `ab  cd<C-Left>` before `cd`.
        let mut cl = line("ab cd ef", 8);
        cl.word_left();
        assert_eq!(cl.cursor, 6);
        cl.word_left();
        assert_eq!(cl.cursor, 3);
        let mut cl = line("ab  cd", 6);
        cl.word_left();
        assert_eq!(cl.cursor, 4);
        // `<Home><S-Right>x` = `abx cd ef`; `<C-Right><C-Right>x` = `ab cdx ef`.
        let mut cl = line("ab cd ef", 0);
        cl.word_right();
        assert_eq!(cl.cursor, 2);
        cl.word_right();
        assert_eq!(cl.cursor, 5);
    }

    /// #2494: `c_CTRL-W` deletes one run of one Vim class (nvim 0.13.0, `getcmdline()` after the keys):
    /// `s/API를` leaves `s/API`, `s/漢字abc` `s/漢字`, `a😀b` `a😀` and `a😀` `a`; `a..` `a`; `foo  ` nothing.
    #[test]
    fn ctrl_w_deletes_one_vim_class() {
        for (text, want) in [
            ("s/API를", "s/API"),
            ("s/API", "s/"),
            ("s/漢字abc", "s/漢字"),
            ("s/漢字", "s/"),
            ("a😀b", "a😀"),
            ("a😀", "a"),
            ("a..", "a"),
            ("x 를..", "x 를"),
            ("é.", "é"),
            ("foo  ", ""),
            // Cells, of their base char's class; a space joins a class-0 run (nvim 0.13.0).
            ("a.\u{301}", "a"),
            ("a.\u{301}.", "a"),
            ("ab\u{301}", ""),
            ("a \u{3000}", "a"),
            // A space inside the blank run does not end it (round 2 G4).
            ("a \u{3000} \u{3000}", "a"),
            ("a\u{3000} ", "a"),
            ("a \u{3000}b", "a \u{3000}"),
            ("x\u{3000}\u{3000}", "x"),
            ("a. ", "a"),
        ] {
            let mut cl = line(text, text.chars().count());
            cl.kill_word_before();
            assert_eq!(cl.buffer, want, "{text:?}");
        }
    }

    #[test]
    fn deletes_respect_the_caret() {
        let mut cl = line("ab cd", 3);
        cl.kill_before();
        assert_eq!((cl.buffer.as_str(), cl.cursor), ("cd", 0));
        let mut cl = line("ab cd", 4);
        cl.kill_word_before();
        assert_eq!((cl.buffer.as_str(), cl.cursor), ("ab d", 3));
        let mut cl = line("abc", 0);
        assert!(!cl.backspace());
        assert_eq!(cl.buffer, "abc");
        assert!(!cl.delete());
        assert_eq!((cl.buffer.as_str(), cl.cursor), ("bc", 0));
        let mut cl = line("abc", 3);
        assert!(!cl.delete());
        assert_eq!((cl.buffer.as_str(), cl.cursor), ("ab", 2));
        assert!(line("", 0).backspace());
        assert!(line("", 0).delete());
    }

    #[test]
    fn overstrike_replaces_then_extends() {
        // nvim: `abc<Left><Left><Insert>XYZW` = `aXYZW`.
        let mut cl = line("abc", 1);
        cl.overstrike = true;
        cl.insert("XYZW");
        assert_eq!((cl.buffer.as_str(), cl.cursor), ("aXYZW", 5));
    }

    #[test]
    fn literal_forms_match_nvim() {
        let run = |keys: &[KeyEvent]| {
            let mut cl = line("a", 1);
            let mut last = LiteralStep::Done;
            for &key in keys {
                if cl.literal.is_none() {
                    cl.literal = Some(Literal::AwaitFirst);
                }
                last = cl.feed_literal(key);
            }
            (cl.buffer, last)
        };
        let ch = |c| k(KeyCode::Char(c));
        assert_eq!(run(&[k(KeyCode::Enter)]).0, "a\r");
        assert_eq!(
            run(&[KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)]).0,
            "a\u{1}"
        );
        assert_eq!(run(&[ch('0'), ch('6'), ch('5')]).0, "aA");
        assert_eq!(run(&[ch('u'), ch('0'), ch('0'), ch('e'), ch('9')]).0, "aé");
        assert_eq!(run(&[ch('x'), ch('z')]).0, "az");
        assert_eq!(run(&[k(KeyCode::Left)]).0, "a<Left>");
        let (text, step) = run(&[ch('x'), ch('4'), k(KeyCode::Left)]);
        assert_eq!(text, "a\u{4}");
        assert_eq!(step, LiteralStep::Reprocess(k(KeyCode::Left)));
    }

    #[test]
    fn display_shows_control_chars_as_caret_pairs() {
        assert_eq!(display_with_caret("a\rb", 2, false), ("a^Mb".into(), 3));
        assert_eq!(display_with_caret("ab", 2, false), ("ab".into(), 2));
        // #1269, nvim v0.12.6 `getcmdscreenpos()`: `<85>` is 4 cells, `<200b>` 6, `é` (e + U+0301) 1.
        assert_eq!(display_with_caret("a\u{85}", 2, false).1, 5);
        assert_eq!(display_with_caret("a\u{200b}", 2, false).1, 7);
        assert_eq!(display_with_caret("ae\u{301}", 3, false).1, 2);
        assert_eq!(display_with_caret("a中", 2, false).1, 3);
        // #830: the buffer's emoji widths (nvim v0.12.7 `strdisplaywidth()`).
        assert_eq!(
            display_with_caret("a\u{2764}\u{fe0f}", 3, false).1,
            3,
            "❤️ is 2"
        );
        assert_eq!(display_with_caret("a\u{2764}", 2, false).1, 2, "❤ is 1");
        assert_eq!(
            display_with_caret("a\u{1f1f0}", 2, false).1,
            3,
            "a lone 🇰 is 2"
        );
        assert_eq!(
            display_with_caret("a\u{1f1f0}\u{1f1f7}", 3, false).1,
            3,
            "🇰🇷 is 2"
        );
        assert_eq!(
            display_with_caret("a1\u{fe0f}\u{20e3}", 4, false).1,
            2,
            "1️⃣ is 1"
        );
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        assert_eq!(
            display_with_caret(&format!("{family}b"), 5, false).1,
            2,
            "a ZWJ family is 2"
        );
        // A caret inside a cluster sits on it.
        assert_eq!(display_with_caret("a\u{2764}\u{fe0f}b", 2, false).1, 1);
        // #1640: under 'display' uhex a control is `<xx>`, four cells (nvim draws `<01>` there).
        assert_eq!(display_with_caret("a\u{1}b", 2, true), ("a<01>b".into(), 5));
        assert_eq!(display_with_caret("a\u{7f}", 2, true).1, 5);
        assert_eq!(
            display_with_caret("a\u{85}", 2, true).1,
            5,
            "C1 is <85> either way"
        );
    }
}
