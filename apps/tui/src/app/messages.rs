//! The status line's message and the `:messages` history (#1235).
//!
//! Every message is given with its [`Kind`], decided where it is given (`status.error(..)`,
//! `status.info(..)`, …), never guessed from its text. The kind decides two things: an [`Kind::Error`]
//! fails the command that gave it (the rest of a `|` line, a macro, a `:normal` is dropped), and every kind
//! but [`Kind::Echo`] is kept in the history `:messages` shows. Whether a message is given in place
//! ([`Msg::in_place`], which `'shortmess'` `T` may cut, #2579) is decided where it is made too.
//!
//! What nvim v0.12.6 keeps (probed with `--clean` in a PTY, `execute('messages')` after each command):
//! errors (`E492`, `E486`, …, also under `:silent`, not under `:silent!`), warnings (`W10`), and reports:
//! `3 lines yanked`, `3 fewer lines`, `3 more lines`, `3 lines moved`, `3 lines >ed 1 time`, `2 matches on 2
//! lines`, the undo message, `Already at oldest change`, the `:=` number, `:pwd`, `CTRL-G`'s file info.
//! What it does not keep: `:echo`, `:set ts?`, the file messages of `:w` and `:e`, `ga`, the `search hit
//! BOTTOM` note, `--No lines in buffer--`, the output of `:ls`, `:p`, `:g`, `:reg`, `:!` and `:messages`,
//! and anything under `:silent`.

use crate::input::blank::Blanks;
use std::collections::VecDeque;

use ruse_core::ErrorCode;

/// What a message is: how it fails a command and whether `:messages` keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An error (nvim's `emsg`): kept, and it fails the command.
    Error,
    /// A warning (`W10`, `W11`): kept.
    Warning,
    /// A report a command gives (`3 lines yanked`, `:pwd`): kept.
    Info,
    /// Output or a reply that is shown and not kept: a listing, an option's value, a file message, a
    /// prompt, progress.
    Echo,
}

/// A message, its kind and its code, for a function that hands one back for its caller to give.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Msg {
    pub(crate) kind: Kind,
    pub(crate) text: String,
    /// The stable code of an error or warning (D-082), decided once, when the message is made
    /// ([`Msg::new`]); `None` for a report or an echo, and for an error that starts with no number.
    pub(crate) code: Option<ErrorCode>,
    /// `'shortmess'` `T` cuts it in its middle when it does not fit its rows ([`Msg::in_place`], #2579).
    pub(crate) in_place: bool,
}

impl Msg {
    /// A message of `kind`. An error or a warning takes the code its text starts with (`E486: …`), looked
    /// up in the code tables (`crate::ui::codes`); nothing else has one, whatever its text (nvim numbers no
    /// report).
    pub(crate) fn new(kind: Kind, text: impl Into<String>) -> Msg {
        let text = text.into();
        let code = match kind {
            Kind::Error | Kind::Warning => crate::ui::codes::of_message(&text),
            Kind::Info | Kind::Echo => None,
        };
        Msg {
            kind,
            text,
            code,
            in_place: false,
        }
    }
    /// An error or a warning with a ruse code (D-082), which its text never spells (`lsp.request_timeout`).
    pub(crate) fn coded(kind: Kind, text: impl Into<String>, code: ErrorCode) -> Msg {
        debug_assert!(
            matches!(kind, Kind::Error | Kind::Warning),
            "{kind:?} has no code"
        );
        Msg {
            kind,
            text: text.into(),
            code: Some(code),
            in_place: false,
        }
    }
    pub(crate) fn error(text: impl Into<String>) -> Msg {
        Msg::new(Kind::Error, text)
    }
    pub(crate) fn info(text: impl Into<String>) -> Msg {
        Msg::new(Kind::Info, text)
    }
    pub(crate) fn echo(text: impl Into<String>) -> Msg {
        Msg::new(Kind::Echo, text)
    }

    /// This message given in place of the last one, as nvim gives it with `msg_scroll` off: a Normal-mode
    /// command's message (its line-count report: typed, repeated, from a macro or `:normal`; `g&`'s, see
    /// [`Status::given_in_place_since`]) and the message for reading a file (`readfile`'s: `:e`, `:r`, the
    /// start file; `gf` once it lands, #640). `'shortmess'` `T` cuts such a message in its middle with `...` rather than grow it
    /// over the windows; a file message is cut at its start by `t` first, and `T` cuts what is left (nvim's
    /// `msg_trunc`). nvim 0.13.0 in a terminal: `10dd` at 14 columns shows `10 fe...lines`; `:r` of a long
    /// path at 46 columns `<te_long_directory_name_here/file.txt" 2L, 4B`, and under `shm-=t`
    /// `"a_quite_long_directo...here/file.txt" 2L, 4B`; without `t` and `T` both wait for `<CR>` (#2579).
    /// Never an error: nvim's `emsg` sets `msg_scroll`; nor an Ex command line's message (`:1,10d`), the write
    /// message, CTRL-G, `g CTRL-G` or `ga`.
    pub(crate) fn in_place(mut self) -> Msg {
        debug_assert!(!matches!(self.kind, Kind::Error | Kind::Warning));
        self.in_place = true;
        self
    }
}

/// A failure told as one message of several rows (RFC-0041 `ErrorReport`, D-082): its links, cause first,
/// each a coded error or warning (or a report) of its own. [`Status::report`] shows the links as the rows
/// of one message, as nvim shows `E5806` for each of `:lsp stop x y`, keeps one `:messages` entry per
/// link, and the last link's code is the code of the message shown. Never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ErrorReport {
    links: Vec<Msg>,
}

impl ErrorReport {
    /// The report of `links`, cause first; `None` when there are none.
    pub(crate) fn of(links: Vec<Msg>) -> Option<ErrorReport> {
        let links: Vec<Msg> = links.into_iter().filter(|m| !m.text.is_empty()).collect();
        (!links.is_empty()).then_some(ErrorReport { links })
    }
}

/// nvim's default `'messagesopt'` `history:500`.
pub(crate) const HISTORY_DEFAULT: usize = 500;

/// The messages `:messages` shows, oldest first, at most `cap` of them (`'messagesopt'` `history:`), each
/// with its code.
#[derive(Debug)]
pub(crate) struct History {
    entries: VecDeque<(String, Option<ErrorCode>)>,
    cap: usize,
}

impl Default for History {
    fn default() -> History {
        History {
            entries: VecDeque::new(),
            cap: HISTORY_DEFAULT,
        }
    }
}

impl History {
    fn push(&mut self, text: &str, code: Option<ErrorCode>) {
        if self.cap == 0 {
            return;
        }
        while self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back((text.to_string(), code));
    }

    /// The last `count` messages (all of them for `None`), oldest first.
    pub(crate) fn last(&self, count: Option<usize>) -> impl Iterator<Item = &str> {
        let skip = count.map_or(0, |n| self.entries.len().saturating_sub(n));
        self.entries
            .iter()
            .skip(skip)
            .map(|(text, _)| text.as_str())
    }

    /// Drop all but the last `keep` messages (`:messages clear` is `keep` 0).
    pub(crate) fn keep_last(&mut self, keep: usize) {
        while self.entries.len() > keep {
            self.entries.pop_front();
        }
    }

    /// Keep at most `cap` messages from now on; 0 clears the history (nvim).
    pub(crate) fn set_cap(&mut self, cap: usize) {
        self.cap = cap;
        self.keep_last(cap);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// The codes of the messages kept, oldest first.
    #[cfg(test)]
    pub(crate) fn codes(&self) -> Vec<Option<ErrorCode>> {
        self.entries.iter().map(|(_, code)| *code).collect()
    }
}

/// Which messages a `:silent` keeps out of the history, as it keeps them off the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) enum Silence {
    #[default]
    Off,
    /// `:silent`: all but errors.
    Messages,
    /// `:silent!`: errors too.
    All,
}

/// The most rows one output keeps (the `:messages` cap); the rest is dropped with a `(N more lines)` row,
/// a guard against a runaway `:!` (RFC-0027 §Failure modes). nvim has no such cap.
pub(crate) const OUTPUT_CAP: usize = 10_000;

/// The status line's message, its kind, and the history it feeds.
#[derive(Debug)]
pub(crate) struct Status {
    text: String,
    kind: Option<Kind>,
    /// The code of the message shown ([`Msg::code`]).
    code: Option<ErrorCode>,
    /// Counts the messages given, so a caller can tell whether one was given since (a repeated message
    /// is a new one).
    serial: u64,
    silence: Silence,
    history: History,
    /// The command line being run (`:ls`, with its `:`), while it runs: the first row of its output, and
    /// of the last output a message it gives leaves (RFC-0027 §3).
    typed: Option<String>,
    /// The command line that ran and gave no message (`:set ts=4`, `/def`): nvim leaves it on the message
    /// row (E45). Shown only on `'cmdheight'` rows of their own, never a message, cleared by the next.
    residue: Option<String>,
    /// The message is shell output: it is shown from its end, as nvim shows `:!` output (E18).
    from_end: bool,
    /// The last output `g<` shows again (RFC-0027 §4.2): the rows of the last message, the typed command
    /// line first when one gave it. `last_hidden` of them (the typed row of a message that was not output)
    /// are not on the screen when the message is.
    last: Vec<String>,
    last_hidden: usize,
    /// `'more'`: when off, output is not kept for `g<` (nvim v0.12.6, E26).
    more: bool,
    /// The message shown was given in place ([`Msg::in_place`]): `'shortmess'` `T` cuts it in its middle
    /// rather than grow it over the windows (#2579). A message given otherwise, `amend` and `g<` clear it.
    normal: bool,
}

impl Default for Status {
    fn default() -> Status {
        Status {
            text: String::new(),
            kind: None,
            code: None,
            serial: 0,
            silence: Silence::Off,
            history: History::default(),
            typed: None,
            residue: None,
            from_end: false,
            last: Vec::new(),
            last_hidden: 0,
            more: true,
            normal: false,
        }
    }
}

impl Status {
    /// A status line showing `msg` (not kept: nothing has happened yet).
    pub(crate) fn showing(msg: Msg) -> Status {
        Status {
            text: msg.text,
            kind: Some(msg.kind),
            code: msg.code,
            ..Status::default()
        }
    }

    /// Give `text` as a message of `kind`: show it, and keep it in the history when its kind is kept and
    /// no `:silent` hides it. An empty text clears the line. An error or a warning carries the code its
    /// text starts with ([`Msg::new`]).
    pub(crate) fn set(&mut self, kind: Kind, text: impl Into<String>) {
        self.give_rows(Msg::new(kind, text), false, false);
    }

    /// [`Status::set`], `output` saying whether `text` already starts with the typed command line, and
    /// `logged` whether the failure's owner already logged it ([`Status::give_logged`]).
    fn give_rows(&mut self, msg: Msg, output: bool, logged: bool) {
        self.give_links(vec![msg], output, logged, false);
    }

    /// Give `links` as the rows of one message ([`ErrorReport`]; one link is a plain message): each is
    /// kept in the history as its own kind says, and the line shows them all, with the last one's kind
    /// and code; or, `cause_only`, the first one alone, with its kind and code.
    fn give_links(&mut self, mut links: Vec<Msg>, output: bool, logged: bool, cause_only: bool) {
        self.serial += 1;
        self.residue = None;
        self.from_end = false;
        self.normal = false;
        let shown = if cause_only {
            links.first()
        } else {
            links.last()
        };
        let Some(shown) = shown else {
            return;
        };
        let (kind, code, in_place) = (shown.kind, shown.code, shown.in_place && links.len() == 1);
        if links.iter().all(|m| m.text.is_empty()) {
            self.text.clear();
            self.kind = None;
            self.code = None;
            return;
        }
        let mut codes: Vec<&str> = Vec::new();
        let mut len = 0;
        for link in &links {
            let kept = match self.silence {
                Silence::Off => link.kind != Kind::Echo,
                Silence::Messages => link.kind == Kind::Error,
                Silence::All => false,
            };
            if kept {
                self.history.push(&link.text, link.code);
            }
            codes.push(link.code.map_or("-", ErrorCode::as_str));
            len += link.text.len();
        }
        // An error or warning is logged once, here where it is given (#966), unless its owner logged it
        // with a richer event; `:silent!` hid it on purpose. A report is one event with every link's code.
        if self.silence != Silence::All && !logged {
            crate::observe::log::message(kind, &codes.join(","), len);
        }
        if cause_only {
            links.truncate(1);
        }
        let text = links
            .into_iter()
            .map(|m| m.text)
            .collect::<Vec<_>>()
            .join("\n");
        // nvim keeps what it shows for `g<`, the command line that gave it first, but not under
        // `'nomore'` (E26) or `:silent`.
        if self.more && self.silence == Silence::Off {
            let typed = self.typed.as_ref().filter(|_| !output);
            self.last_hidden = usize::from(typed.is_some());
            self.last = typed
                .cloned()
                .into_iter()
                .chain(text.split('\n').map(str::to_string))
                .collect();
        }
        self.text = text;
        self.kind = Some(kind);
        self.code = code;
        self.normal = in_place;
    }

    /// Give `rows` as output (RFC-0027 §3): the typed command line, when one is running, as the first row,
    /// then the rows, paged from the top when they are taller than the screen. Not kept in `:messages`.
    pub(crate) fn output(&mut self, rows: Vec<String>) {
        let mut all: Vec<String> = self.typed.iter().cloned().collect();
        let room = OUTPUT_CAP.saturating_sub(all.len());
        let more = rows.len().saturating_sub(room);
        all.extend(rows.into_iter().take(room));
        if more > 0 {
            all.push(format!("({more} more lines)"));
        }
        self.give_rows(Msg::echo(all.join("\n")), true, false);
    }

    /// [`Status::output`] of a shell command (`:!`, `:w !`): shown from its end, as nvim v0.12.6 shows it
    /// (E18: not paged on the way out; the hit-enter prompt scrolls back into it).
    pub(crate) fn shell_output(&mut self, rows: Vec<String>) {
        self.output(rows);
        self.from_end = true;
    }

    /// The message is shown from its end ([`Status::shell_output`], `g<`).
    pub(crate) fn shown_from_end(&self) -> bool {
        self.from_end
    }

    /// Set the typed command line ([`Status::output`]'s first row) while a command line runs, `None` once
    /// it has run; gives back the one before, for a command line run inside another (`:normal :ls`).
    pub(crate) fn set_typed(&mut self, line: Option<String>) -> Option<String> {
        std::mem::replace(&mut self.typed, line)
    }

    /// Leave the command line that ran and gave no message on the message row (E45).
    pub(crate) fn leave_typed(&mut self, line: String) {
        self.clear();
        self.residue = Some(line);
    }

    /// The text the message rows show: the message, else the typed command line left there when it fits
    /// the `room` cells the message rows have (none at `'cmdheight'` 0, where nvim's bar shows nothing;
    /// a longer line is not worth a hit-enter prompt).
    pub(crate) fn row_text(&self, room: usize) -> &str {
        match &self.residue {
            Some(line) if self.text.is_empty() && crate::ui::message::width(line) < room => line,
            _ => &self.text,
        }
    }

    /// `'more'` as set.
    pub(crate) fn set_more(&mut self, on: bool) {
        self.more = on;
    }

    /// The output was left at `-- More --` (`q`) after `seen` rows of it, wrapped at `cols`: the rows
    /// never shown are not kept for `g<` (E21).
    pub(crate) fn keep_seen(&mut self, seen: usize, cols: usize) {
        let mut kept: Vec<String> = self
            .last
            .drain(..self.last_hidden.min(self.last.len()))
            .collect();
        let shown = crate::ui::message::wrap(&self.last.join("\n"), cols);
        kept.extend(shown.into_iter().take(seen));
        self.last = kept;
    }

    /// `g<` (RFC-0027 §4.2): show the last output again, from its end, once. Nothing when it is one row
    /// or less (nvim: "typing a command without output results in one line") or `'nomore'` kept none.
    /// Whether it showed it.
    pub(crate) fn show_last(&mut self) -> bool {
        if self.last.len() < 2 {
            return false;
        }
        let rows = std::mem::take(&mut self.last);
        self.serial += 1;
        self.residue = None;
        self.normal = false;
        self.text = rows.join("\n");
        self.kind = Some(Kind::Echo);
        self.code = None;
        self.from_end = true;
        self.last_hidden = 0;
        true
    }

    pub(crate) fn error(&mut self, text: impl Into<String>) {
        self.set(Kind::Error, text);
    }
    pub(crate) fn warn(&mut self, text: impl Into<String>) {
        self.set(Kind::Warning, text);
    }
    pub(crate) fn info(&mut self, text: impl Into<String>) {
        self.set(Kind::Info, text);
    }
    pub(crate) fn echo(&mut self, text: impl Into<String>) {
        self.set(Kind::Echo, text);
    }
    pub(crate) fn give(&mut self, msg: Msg) {
        self.give_rows(msg, false, false);
    }

    /// The message shown was given in place ([`Msg::in_place`]): `'shortmess'` `T` may cut it.
    pub(crate) fn in_place(&self) -> bool {
        self.normal
    }

    /// The message given since `serial` ([`Status::serial`]) was given in place: a Normal-mode key ran an
    /// Ex command through nvim's `do_cmdline_cmd`, which leaves `msg_scroll` off (`g&` is `:%s//~/&`).
    /// Its report is the Ex command's; this marks it as the key gives it. Nothing for no message, an error
    /// or a warning, or one of several rows.
    pub(crate) fn given_in_place_since(&mut self, serial: u64) {
        let plain = matches!(self.kind, Some(Kind::Info | Kind::Echo)) && !self.text.contains('\n');
        if self.serial != serial && plain && !self.text.is_empty() {
            self.normal = true;
        }
    }
    /// [`Status::give`] for a failure whose owner already logged it with a richer event that carries the
    /// message's code (`lsp.exited`, `lsp.request_failed`): shown and kept, with no `message` event, so the
    /// failure is logged once. The one-link form of [`Status::report_logged`].
    pub(crate) fn give_logged(&mut self, msg: Msg) {
        self.give_rows(msg, false, true);
    }

    /// Give `report` (RFC-0041): its links shown as the rows of one message, cause first, one `:messages`
    /// entry per link, and one `message` event whose code is every link's, joined by `,`.
    pub(crate) fn report(&mut self, report: ErrorReport) {
        self.give_links(report.links, false, false, false);
    }

    /// Give `report`, a failure that happened on its own (a language server's end and the request it
    /// failed), whose owner already logged each link with a richer event (`lsp.exited`,
    /// `lsp.frame_error`, `lsp.request_failed`): the line shows its cause alone, one row, so no hit-enter
    /// prompt takes the keys the user is typing, as nvim 0.13 shows one message there; every link is kept
    /// in `:messages`; no `message` event (RFC-0041 `report_logged`, #2326).
    pub(crate) fn report_cause_logged(&mut self, report: ErrorReport) {
        self.give_links(report.links, false, true, true);
    }

    /// Clear the line. The history keeps what it had.
    pub(crate) fn clear(&mut self) {
        self.set(Kind::Echo, String::new());
    }

    /// Change the text on the line without giving a new message: a note added to the one shown, kept or
    /// not as that one was, with its code. The history keeps the message as it was given.
    pub(crate) fn amend(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.normal = false;
        if self.text.is_empty() {
            self.kind = None;
            self.code = None;
        } else if self.kind.is_none() {
            self.kind = Some(Kind::Echo);
        }
    }

    /// Clear the line and hand back what it showed.
    pub(crate) fn take(&mut self) -> Msg {
        let msg = self.shown();
        self.clear();
        msg
    }

    /// What the line shows.
    pub(crate) fn shown(&self) -> Msg {
        Msg {
            kind: self.kind.unwrap_or(Kind::Echo),
            text: self.text.clone(),
            code: self.code,
            in_place: self.normal,
        }
    }

    /// Show `msg` again (one [`Status::take`] took off the line) without keeping it a second time.
    pub(crate) fn restore(&mut self, msg: Msg) {
        self.serial += 1;
        self.residue = None;
        self.from_end = false;
        self.normal = msg.in_place && !msg.text.is_empty();
        self.kind = (!msg.text.is_empty()).then_some(msg.kind);
        self.code = msg.code.filter(|_| !msg.text.is_empty());
        self.text = msg.text;
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The code of the message shown: an error's or a warning's (D-082), never a report's.
    pub(crate) fn code(&self) -> Option<ErrorCode> {
        self.code
    }

    /// The line shows an error.
    pub(crate) fn is_error(&self) -> bool {
        self.kind == Some(Kind::Error)
    }

    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }

    /// Keep messages out of the history as `silence` says (or as an enclosing `:silent` already does, when
    /// that hides more), until [`Status::unhush`] puts back the setting this returns.
    pub(crate) fn hush(&mut self, silence: Silence) -> Silence {
        let old = self.silence;
        self.silence = old.max(silence);
        old
    }

    pub(crate) fn unhush(&mut self, old: Silence) {
        self.silence = old;
    }

    pub(crate) fn history(&self) -> &History {
        &self.history
    }

    pub(crate) fn history_mut(&mut self) -> &mut History {
        &mut self.history
    }
}

impl std::ops::Deref for Status {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialEq<str> for Status {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for Status {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<String> for Status {
    fn eq(&self, other: &String) -> bool {
        &self.text == other
    }
}

/// `:[count]mes[sages] [clear]` (`:help :messages`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MessagesCmd {
    /// The count; nvim reads `0` as 1 (`correct_range`), and of a range the last number counts.
    pub(crate) count: Option<usize>,
    pub(crate) clear: bool,
}

/// Why a `:messages` line is refused. `Display` is nvim's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MessagesError {
    /// An argument other than `clear` (`E474`).
    InvalidArgument,
    /// `:messages!` (`E477`); the line as typed.
    NoBang(String),
}

impl std::fmt::Display for MessagesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MessagesError::InvalidArgument => f.write_str("E474: Invalid argument"),
            MessagesError::NoBang(line) => write!(f, "E477: No ! allowed: {line}"),
        }
    }
}

/// Parse a `:messages` line, before any range is resolved (its count is no line number). `None` when the
/// line is not `:messages`; `Err` when its argument is wrong.
pub(crate) fn parse_messages(line: &str) -> Option<Result<MessagesCmd, MessagesError>> {
    let line = line.trim_start_matches([' ', '\t', ':']);
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let mut count = None;
    let mut rest = line;
    let n = digits(rest);
    if n > 0 {
        let mut last = &rest[..n];
        rest = rest[n..].skip_blanks();
        if let Some(r) = rest.strip_prefix(',') {
            let r = r.skip_blanks();
            let m = digits(r);
            if m == 0 {
                return None;
            }
            last = &r[..m];
            rest = r[m..].skip_blanks();
        }
        count = Some(last.parse::<usize>().unwrap_or(usize::MAX).max(1));
    }
    let word = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    let name = &rest[..word];
    if name.len() < 3 || !"messages".starts_with(name) {
        return None;
    }
    let rest = &rest[word..];
    if rest.starts_with('!') {
        return Some(Err(MessagesError::NoBang(
            line.trim_end_blanks().to_string(),
        )));
    }
    if !rest.is_empty() && !rest.starts_with([' ', '\t', '|', '"']) {
        return None;
    }
    let arg = rest.trim_blanks();
    Some(match arg {
        "" => Ok(MessagesCmd {
            count,
            clear: false,
        }),
        "clear" => Ok(MessagesCmd { count, clear: true }),
        _ => Err(MessagesError::InvalidArgument),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::options::set::messagesopt_history;

    fn kept(s: &Status) -> Vec<&str> {
        s.history().last(None).collect()
    }

    /// Each error and warning given is logged once, by its code, never its text (#966); a report, an
    /// echo, and an error under `:silent!` are not.
    #[test]
    fn errors_and_warnings_are_logged_once_without_their_text() {
        let lines = crate::observe::log::tests::Capture::run(|| {
            let mut s = Status::default();
            s.error("E486: Pattern not found: secret-text");
            s.warn("W10: Warning: Changing a readonly file");
            s.info("3 lines yanked");
            s.echo("secret-text");
            s.silence = Silence::All;
            s.error("E492: Not an editor command: x");
        });
        let msgs: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("event=\"message\""))
            .collect();
        assert_eq!(msgs.len(), 2, "{lines:#?}");
        assert!(msgs[0].contains("kind=\"error\"") && msgs[0].contains("code=\"E486\""));
        assert!(msgs[1].contains("kind=\"warning\"") && msgs[1].contains("code=\"W10\""));
        assert!(!lines.join("\n").contains("secret-text"));
    }

    /// D-082: an error or a warning carries the code its text starts with, a report or an echo none even
    /// when its text starts with one; the history keeps the code beside the text and `:messages clear`
    /// drops both.
    #[test]
    fn errors_and_warnings_carry_their_code() {
        use crate::ui::codes::{E486, E492, W10};
        let mut s = Status::default();
        s.error("E486: Pattern not found: x");
        assert_eq!(s.code(), Some(E486));
        assert_eq!(s.shown().code, Some(E486));
        s.warn("W10: Warning: Changing a readonly file");
        assert_eq!(s.code(), Some(W10));
        s.info("E486: Pattern not found: x");
        assert_eq!(s.code(), None);
        s.echo("E486: Pattern not found: x");
        assert_eq!(s.code(), None);
        s.error("Interrupted");
        assert_eq!(s.code(), None);
        s.give(Msg::error("E492: Not an editor command: x"));
        assert_eq!(s.code(), Some(E492));
        // A note added to the line keeps the message's code; a taken and restored message keeps it.
        s.amend("E492: Not an editor command: x · note");
        assert_eq!(s.code(), Some(E492));
        let taken = s.take();
        assert_eq!((taken.code, s.code()), (Some(E492), None));
        s.restore(taken);
        assert_eq!(s.code(), Some(E492));
        s.clear();
        assert_eq!(s.code(), None);
        assert_eq!(
            s.history().codes(),
            [Some(E486), Some(W10), None, None, Some(E492)]
        );
        s.history_mut().keep_last(0);
        assert!(s.history().codes().is_empty());
    }

    /// RFC-0041 `ErrorReport` (#2326), for a failure that happened on its own: the line shows the cause
    /// alone, one row, with its kind and code; each link is its own `:messages` entry; a report its owner
    /// logged gives no `message` event. An empty list is no report.
    #[test]
    fn a_report_on_its_own_shows_its_cause_and_keeps_each_link() {
        use crate::ui::codes::{LSP_FRAME_ERROR, LSP_REQUEST_FAILED};
        assert_eq!(ErrorReport::of(vec![Msg::echo("")]), None);
        let report = ErrorReport::of(vec![
            Msg::coded(
                Kind::Warning,
                "language server x sent a malformed message",
                LSP_FRAME_ERROR,
            ),
            Msg::coded(
                Kind::Error,
                "hover failed: language server sent a malformed message",
                LSP_REQUEST_FAILED,
            ),
        ])
        .expect("two links");
        let mut s = Status::default();
        let lines = crate::observe::log::tests::Capture::run(|| s.report_cause_logged(report));
        assert!(
            !lines.iter().any(|l| l.contains("event=\"message\"")),
            "{lines:#?}"
        );
        // One row, the cause: no hit-enter prompt for a failure the user did not just type.
        assert_eq!(s.text(), "language server x sent a malformed message");
        assert!(!s.is_error());
        assert_eq!(s.code(), Some(LSP_FRAME_ERROR));
        assert_eq!(
            s.history().codes(),
            [Some(LSP_FRAME_ERROR), Some(LSP_REQUEST_FAILED)]
        );
        assert_eq!(kept(&s).len(), 2);
    }

    /// A report no owner logged shows every link as a row and is one `message` event whose code is every
    /// link's, never its text.
    #[test]
    fn a_report_is_one_message_event_with_every_code() {
        let report = ErrorReport::of(vec![
            Msg::error("E5806: No active clients matching name: secret-a"),
            Msg::error("E5806: No active clients matching name: secret-b"),
        ])
        .expect("two links");
        let mut s = Status::default();
        let lines = crate::observe::log::tests::Capture::run(|| s.report(report));
        let msgs: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("event=\"message\""))
            .collect();
        assert_eq!(msgs.len(), 1, "{lines:#?}");
        assert!(msgs[0].contains("code=\"E5806,E5806\""), "{msgs:#?}");
        // The rows of one message, as nvim echoes one per name.
        assert_eq!(s.text().lines().count(), 2);
        assert!(!lines.join("\n").contains("secret"));
        assert_eq!(kept(&s).len(), 2);
        assert!(s.is_error());
    }

    #[test]
    fn errors_warnings_and_reports_are_kept_echoes_are_not() {
        let mut s = Status::default();
        s.error("E492: Not an editor command: x");
        s.warn("W10: Warning: Changing a readonly file");
        s.info("3 lines yanked");
        s.echo("  tabstop=8");
        s.echo("\"f.txt\" 1L, 2B written");
        assert_eq!(
            kept(&s),
            [
                "E492: Not an editor command: x",
                "W10: Warning: Changing a readonly file",
                "3 lines yanked"
            ]
        );
        assert_eq!(s.text(), "\"f.txt\" 1L, 2B written");
        assert!(!s.is_error());
    }

    #[test]
    fn an_empty_message_clears_the_line_and_is_not_kept() {
        let mut s = Status::default();
        s.error("E486: x");
        assert!(s.is_error());
        s.info(String::new());
        assert_eq!(s.text(), "");
        assert!(!s.is_error());
        assert_eq!(kept(&s), ["E486: x"]);
    }

    #[test]
    fn silent_keeps_errors_and_silent_bang_keeps_nothing() {
        let mut s = Status::default();
        let outer = s.hush(Silence::Messages);
        s.info("3 fewer lines");
        s.error("E492: Not an editor command: a");
        let inner = s.hush(Silence::All);
        s.error("E492: Not an editor command: b");
        s.unhush(inner);
        // A plain command inside a `:silent` is still silent.
        let plain = s.hush(Silence::Off);
        s.info("1 line yanked");
        s.unhush(plain);
        s.unhush(outer);
        s.info("2 lines yanked");
        assert_eq!(
            kept(&s),
            ["E492: Not an editor command: a", "2 lines yanked"]
        );
    }

    #[test]
    fn a_repeated_message_is_a_new_one() {
        let mut s = Status::default();
        s.error("E486: Pattern not found: x");
        let before = s.serial();
        s.error("E486: Pattern not found: x");
        assert_ne!(s.serial(), before);
        assert_eq!(s.history().len(), 2);
    }

    #[test]
    fn amend_changes_the_line_not_the_history() {
        let mut s = Status::default();
        s.info("1 line yanked");
        s.amend("1 line yanked · note");
        assert_eq!(s.text(), "1 line yanked · note");
        assert_eq!(kept(&s), ["1 line yanked"]);
    }

    #[test]
    fn the_history_is_bounded_and_counted() {
        let mut s = Status::default();
        s.history_mut().set_cap(3);
        for i in 1..=6 {
            s.info(format!("m{i}"));
        }
        assert_eq!(kept(&s), ["m4", "m5", "m6"]);
        assert_eq!(s.history().last(Some(2)).collect::<Vec<_>>(), ["m5", "m6"]);
        assert_eq!(s.history().last(Some(99)).count(), 3);
        s.history_mut().keep_last(1);
        assert_eq!(kept(&s), ["m6"]);
        s.history_mut().set_cap(0);
        s.info("z");
        assert_eq!(s.history().len(), 0);
    }

    /// RFC-0027 §3: output starts with the typed command line, is not kept in `:messages`, and is capped.
    #[test]
    fn output_starts_with_the_typed_line() {
        let mut s = Status::default();
        let outer = s.set_typed(Some(":ls".into()));
        s.output(vec!["  1 %a   \"f.txt\"".into()]);
        assert_eq!(s.text(), ":ls\n  1 %a   \"f.txt\"");
        assert!(!s.shown_from_end());
        s.shell_output(vec!["a".into(), String::new()]);
        assert_eq!(s.text(), ":ls\na\n");
        assert!(s.shown_from_end());
        s.set_typed(outer);
        assert_eq!(s.history().len(), 0);
        s.output((0..OUTPUT_CAP + 5).map(|n| n.to_string()).collect());
        assert_eq!(s.text().lines().count(), OUTPUT_CAP + 1);
        assert!(s.text().ends_with("(5 more lines)"));
    }

    /// RFC-0027 §4.2: `g<` shows the last output once, the typed line of a message first (E22); a one-row
    /// message shows nothing; `q` keeps only the rows seen (E21); `'nomore'` keeps nothing (E26).
    #[test]
    fn g_less_shows_the_last_output_once() {
        let mut s = Status::default();
        s.set_typed(Some(":2,3p".into()));
        s.echo("b\nc");
        s.set_typed(None);
        s.clear();
        assert!(s.show_last());
        assert_eq!(s.text(), ":2,3p\nb\nc");
        assert!(s.shown_from_end());
        assert!(!s.show_last(), "shown once");
        s.info("Already at oldest change");
        assert!(!s.show_last(), "one row");
        s.set_typed(Some(":%p".into()));
        s.echo(
            (1..=60)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        s.set_typed(None);
        s.keep_seen(23, 80);
        assert!(s.show_last());
        assert_eq!(s.text().lines().count(), 24);
        assert!(s.text().ends_with("\n23"));
        s.set_more(false);
        s.echo("x\ny");
        assert!(!s.show_last());
    }

    /// E45, E53: a command line that ran with no message stays on the message rows that fit it, not at
    /// `'cmdheight'` 0, and the next message replaces it.
    #[test]
    fn the_typed_line_stays_until_the_next_message() {
        let mut s = Status::default();
        s.error("E486: x");
        s.leave_typed(":set ts=4".into());
        assert_eq!(s.text(), "");
        assert_eq!(s.row_text(80), ":set ts=4");
        assert_eq!(s.row_text(0), "");
        assert_eq!(s.row_text(5), "", "too long for its rows");
        s.echo("hi");
        assert_eq!(s.row_text(80), "hi");
        s.clear();
        assert_eq!(s.row_text(80), "");
    }

    #[test]
    fn the_default_history_holds_500() {
        let mut s = Status::default();
        for i in 0..600 {
            s.info(format!("m{i}"));
        }
        assert_eq!(s.history().len(), HISTORY_DEFAULT);
        assert_eq!(s.history().last(Some(1)).next(), Some("m599"));
    }

    #[test]
    fn messages_command_forms() {
        let ok = |count, clear| Some(Ok(MessagesCmd { count, clear }));
        assert_eq!(parse_messages("messages"), ok(None, false));
        assert_eq!(parse_messages("mes"), ok(None, false));
        assert_eq!(parse_messages("3mes"), ok(Some(3), false));
        assert_eq!(parse_messages("0messages"), ok(Some(1), false));
        assert_eq!(parse_messages("1,2messages"), ok(Some(2), false));
        assert_eq!(parse_messages("messages clear"), ok(None, true));
        assert_eq!(parse_messages("2mes clear"), ok(Some(2), true));
        // Only a space or a tab is a blank (#2436): nvim 0.13 refuses `clear<NBSP>` (E474).
        assert_eq!(parse_messages("messages\tclear\t"), ok(None, true));
        assert_eq!(
            parse_messages("messages clear\u{a0}"),
            Some(Err(MessagesError::InvalidArgument))
        );
        assert_eq!(
            parse_messages("messages foo"),
            Some(Err(MessagesError::InvalidArgument))
        );
        assert_eq!(
            parse_messages("messages cl"),
            Some(Err(MessagesError::InvalidArgument))
        );
        assert_eq!(
            parse_messages("messages!"),
            Some(Err(MessagesError::NoBang("messages!".into())))
        );
        assert_eq!(parse_messages("me"), None);
        assert_eq!(parse_messages("mesx"), None);
        assert_eq!(parse_messages("move"), None);
    }

    #[test]
    fn messagesopt_values_follow_nvim() {
        assert_eq!(
            messagesopt_history("hit-enter,history:500,progress:c"),
            Some(500)
        );
        assert_eq!(messagesopt_history("wait:5,history:1"), Some(1));
        // `wait:` counts only without `hit-enter` (RFC-0027 §5).
        use crate::input::options::set::messagesopt_wait;
        assert_eq!(messagesopt_wait("wait:2000,history:500"), Some(2000));
        assert_eq!(messagesopt_wait("wait:0,history:1"), Some(0));
        assert_eq!(messagesopt_wait("hit-enter,wait:5,history:1"), None);
        assert_eq!(messagesopt_wait("hit-enter,history:500,progress:c"), None);
        assert_eq!(messagesopt_history("hit-enter,,history:01"), Some(1));
        assert_eq!(messagesopt_history("hit-enter,history:0"), Some(0));
        for bad in [
            "hit-enter",
            "history:3",
            "hit-enter,history:10001",
            "hit-enter,history:-1",
            "hit-enter,history:x",
            "hit-enter,history:",
            "history:2,hit-enter,foo",
            " hit-enter,history:1",
            "progress:x,hit-enter,history:1",
        ] {
            assert_eq!(messagesopt_history(bad), None, "{bad}");
        }
    }
}
