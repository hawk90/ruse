//! The terminal input decoder (RFC-0030 R2): crossterm 0.29.0's parser, vendored ([`vendored`]) and patched.
//!
//! [`Decoder`] is pure and total: no clock, no IO, it never panics, and the partial sequence it holds is bounded
//! ([`MAX_HELD`], [`MAX_PASTE`]). It feeds the vendored parser one byte at a time, as crossterm's own loop does,
//! but never with crossterm's `more` flag: a partial (a lone `ESC`, `ESC [`, half a UTF-8 character) is held
//! however the bytes were split across reads, and only [`Decoder::expire`] resolves it. The session calls that
//! when its escape deadline passes (R3), so the deadline is a timer the scheduler's wait sees, never a clock
//! in here. Because every byte is decided by the bytes before it alone, any split of the input followed by
//! `expire()` gives the events of the whole input followed by `expire()` (the split-invariance proptest).

// The reply side (P3, P6: `Queries`, `pop_reply`) is staged for slice 2b, the probe through the decoder (R5):
// only the tests and the fuzz target call it until then (precedent: `config/migrate.rs`, `sched/tasks.rs`).
#![cfg_attr(not(test), allow(dead_code))]

pub(crate) mod vendored;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;

use crossterm::event::Event;
use vendored::InternalEvent;

/// The most bytes a partial sequence other than a paste may hold. Past it the sequence is dropped (it is no key
/// any terminal sends), so a stream that never completes one keeps the decoder's memory bounded.
pub(crate) const MAX_HELD: usize = 64 << 10;

/// The most bytes of text a bracketed paste may hold, as the probe's bound (`caps/probe.rs` `MAX_PASTE`, #1789):
/// a memory bound only, far above any paste a person makes. Past it the rest of the paste text is read and
/// dropped, the end code still closes it, and it is still one [`Event::Paste`], so none of it runs as keys.
pub(crate) const MAX_PASTE: usize = 64 << 20;

/// The bracketed-paste start and end codes.
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

pub(crate) const ESC: u8 = 0x1b;

/// The room a drained buffer keeps (`held` in bytes, the queues in entries): enough for any key or reply
/// without a reallocation, small beside the bounds.
const KEEP: usize = 256;

/// What the decoder holds: the kind of partial sequence waiting for more bytes (R1 `Pending`). The session arms
/// the escape deadline for `Escape` and `Reply` (R3); `Utf8` and `Paste` have no deadline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pending {
    /// Nothing: every byte fed so far has been decided.
    None,
    /// An escape sequence, or a lone `ESC`, that more bytes may complete.
    Escape,
    /// Part of a UTF-8 character.
    Utf8,
    /// A bracketed paste whose end code has not come.
    Paste,
    /// A terminal reply in flight (`CSI ? …`): no key starts this way.
    Reply,
}

/// Which reader takes the next key (R3, told by the session with the deadline). It decides P7, an `ESC`
/// followed by a key that is itself an escape.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Reader {
    /// Any reader but the Emacs editing keymap: Vim, Native, and every non-editing reader under Emacs.
    #[default]
    Other,
    /// The Emacs editing keymap (`feed_emacs` outside the minibuffer), where `ESC` is the meta prefix.
    EmacsEditing,
}

/// A terminal's reply to a query, routed to the query's sender (the probe's sink, R5) while a query is out and
/// dropped otherwise (P6). Never a key.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Reply {
    /// DA1, `CSI ? attrs c`: the probe's fence, with its attributes.
    PrimaryDeviceAttributes(Vec<u16>),
    /// The kitty keyboard flags, `CSI ? flags u`.
    KeyboardEnhancementFlags(crossterm::event::KeyboardEnhancementFlags),
    /// A DECRQM report, `CSI ? mode ; state $ y`.
    Mode { mode: u16, state: u16 },
    /// A cursor-position report, `CSI row ; col R`, 0-based as crossterm gives it.
    CursorPosition { col: u16, row: u16 },
    /// A control string: DCS (`ESC P`), OSC (`ESC ]`) or APC (`ESC _`), its body without the introducer and
    /// the terminator (ST, `ESC \`; or BEL after an OSC).
    String { kind: StringKind, body: Vec<u8> },
}

/// Which control string a [`Reply::String`] was.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StringKind {
    Dcs,
    Osc,
    Apc,
}

/// The terminal queries outstanding (decoder input, not IO): set by whoever sent them, cleared when their
/// replies are in. A reply's shape can also be a key's (`CSI 1 ; 5 R` is a cursor report at row 1 and Ctrl-F3,
/// `ESC ] 1` is Alt-`]` and `1`), so it is read as a reply only while its query is out.
///
/// Contract for the sender (slice 2b): it sets what each query it sends needs (`caps::probe::Query::window`)
/// and clears a query when the query's reply is in **or its deadline passes**, whichever comes first, so a
/// terminal that never answers leaves no window in which keys read as a reply.
///
/// P6, a control string is a reply only while a query whose reply is that kind of string is out (#2680): with
/// `dcs`, `osc` or `apc` set, `ESC P`, `ESC ]` or `ESC _` followed by a reply's first byte ([`opens_reply`])
/// opens that string; otherwise it is Alt-P, Alt-] or Alt-_ at once. That is the one shape a user's Alt key can
/// share with a reply, and only within that kind's window: a user's `Alt-]`, a digit, text and `C-g` typed
/// while an OSC query is out is an OSC reply (BEL ends an OSC) and those keys are lost (nvim's termkey takes it
/// as an OSC at any time, `driver-csi.c:848-904`); while only CSI queries are out (the probe's batch) it is keys.
///
/// Every query ruse sends is in `caps::probe::queries`, with its window and a reply it draws; the test
/// `p6_every_query_ruse_sends_draws_a_reply` feeds each reply, cut anywhere, under that window, so a query
/// whose reply [`opens_reply`] refuses (XTVERSION's `DCS > |`, DA3's `DCS ! |`) fails until the arm widens.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Queries {
    /// Some query is out (the probe's batch, a later XTGETTCAP or OSC query): `CSI ?` reports are replies.
    pub(crate) any: bool,
    /// A cursor-position report (`CSI 6 n`) is out.
    pub(crate) cursor_position: bool,
    /// A query whose reply is a DCS string is out (XTGETTCAP `DCS + q`, DECRQSS `DCS $ q`).
    pub(crate) dcs: bool,
    /// A query whose reply is an OSC string is out (OSC 11 `?`).
    pub(crate) osc: bool,
    /// A query whose reply is an APC string is out (a kitty graphics command without `q=2`).
    pub(crate) apc: bool,
}

impl Queries {
    /// P6: a query whose reply is a `kind` control string is out.
    pub(crate) fn string(self, kind: StringKind) -> bool {
        match kind {
            StringKind::Dcs => self.dcs,
            StringKind::Osc => self.osc,
            StringKind::Apc => self.apc,
        }
    }
}

/// The decoder: bytes in by [`Decoder::feed`], events out by [`Decoder::pop`].
#[derive(Debug)]
pub(crate) struct Decoder {
    /// The partial sequence held: never more than [`MAX_HELD`] bytes, or a paste's start code and at most
    /// [`MAX_PASTE`] bytes of its text.
    held: Vec<u8>,
    events: VecDeque<Event>,
    replies: VecDeque<Reply>,
    reader: Reader,
    queries: Queries,
    /// P4: the CSI sequence in progress is already invalid; its bytes are dropped through its final byte.
    skip_csi: bool,
    /// P7, the Emacs editing keymap: the held `ESC` follows an `ESC` released as a plain Esc.
    after_esc: bool,
    /// P6: the held bytes are a control string opened while a query was out.
    string: Option<Str>,
    /// P6: the held bytes end with `ESC` and a string introducer (`P`, `]`, `_`) while a query is out; the next
    /// byte decides: a reply's first byte ([`opens_reply`]) opens the string, anything else makes them keys.
    opener: Option<StringKind>,
    /// A paste past [`MAX_PASTE`]: the text bytes dropped since, and the last bytes seen (for the end code).
    overflow: Option<Overflow>,
    max_held: usize,
    max_paste: usize,
}

/// P6: a control string being read.
#[derive(Clone, Copy, Debug)]
struct Str {
    kind: StringKind,
    /// Its body is kept: false once it passed [`MAX_HELD`], when the rest is read and dropped.
    kept: bool,
    /// The last byte was an `ESC`, held back: `\\` after it ends the string (ST).
    esc: bool,
}

/// A paste that went past [`MAX_PASTE`]: its further text is dropped while the end code is watched for.
#[derive(Debug, Default)]
struct Overflow {
    /// The last (at most `PASTE_END.len()`) bytes seen, for the end code.
    tail: Vec<u8>,
    /// How many bytes have been dropped.
    dropped: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder::with_limits(MAX_HELD, MAX_PASTE)
    }
}

impl Decoder {
    pub(crate) fn new() -> Self {
        Decoder::default()
    }

    /// A decoder with other bounds, so the tests reach them with small inputs.
    pub(crate) fn with_limits(max_held: usize, max_paste: usize) -> Self {
        Decoder {
            held: Vec::new(),
            events: VecDeque::new(),
            replies: VecDeque::new(),
            reader: Reader::default(),
            queries: Queries::default(),
            skip_csi: false,
            after_esc: false,
            string: None,
            opener: None,
            overflow: None,
            max_held,
            max_paste,
        }
    }

    /// The reader that takes the next key (R3): set by the session before each wait.
    pub(crate) fn set_reader(&mut self, reader: Reader) {
        self.reader = reader;
    }

    /// The queries outstanding (P3, P6).
    pub(crate) fn set_queries(&mut self, queries: Queries) {
        self.queries = queries;
    }

    /// Decode `bytes`, one at a time. A sequence they leave incomplete is held for the next call or for
    /// [`Decoder::expire`].
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.byte(b);
        }
        self.trim();
    }

    /// The next decoded event, oldest first. The queue drained, its room past [`KEEP`] is given back.
    pub(crate) fn pop(&mut self) -> Option<Event> {
        let e = self.events.pop_front();
        if e.is_none() {
            self.events.shrink_to(KEEP);
        }
        e
    }

    /// The next reply to a query, oldest first (P6). The queue drained, its room past [`KEEP`] is given back.
    pub(crate) fn pop_reply(&mut self) -> Option<Reply> {
        let r = self.replies.pop_front();
        if r.is_none() {
            self.replies.shrink_to(KEEP);
        }
        r
    }

    /// The capacity rule (#2703), after each read and each [`Decoder::expire`]: `held`'s room is at most twice
    /// what it holds, or [`KEEP`], so a long sequence or a paste, once decided, leaves no buffer of its size
    /// behind.
    fn trim(&mut self) {
        let room = KEEP.max(2 * self.held.len());
        if self.held.capacity() > room {
            self.held.shrink_to(room);
        }
    }

    /// Hold `b`. Growth stops at the bound ([`Decoder::bound`]), so the room reserved never passes the most a
    /// partial may hold (a doubling `Vec` would reserve twice [`MAX_PASTE`] for one full paste).
    fn hold(&mut self, b: u8) {
        if self.held.len() == self.held.capacity() {
            let most = (self.max_held + 1).max(PASTE_START.len() + self.max_paste);
            let more = self
                .held
                .len()
                .max(8)
                .min(most.saturating_sub(self.held.len()));
            self.held.reserve_exact(more.max(1));
        }
        self.held.push(b);
    }

    /// What the decoder holds.
    pub(crate) fn pending(&self) -> Pending {
        if self.string.is_some() {
            Pending::Reply
        } else if self.skip_csi || self.opener.is_some() {
            Pending::Escape
        } else if self.overflow.is_some() || self.held.starts_with(PASTE_START) {
            Pending::Paste
        } else if self.held.is_empty() {
            Pending::None
        } else if seq_start(&self.held).starts_with(b"\x1b[?") {
            Pending::Reply
        } else if self.held[0] == ESC {
            Pending::Escape
        } else {
            Pending::Utf8
        }
    }

    /// Resolve whatever is held, as the deadline passed (P5, nvim's `termkey_getkey_force`,
    /// `tui/input.c:436-439`): afterwards [`Decoder::pending`] is `None`.
    /// - a lone `ESC` is Esc;
    /// - `ESC` and more bytes are Alt plus the first of them, and the rest is fed again as fresh input: a CSI or
    ///   SS3 prefix gives Alt-`[` or Alt-`O` and then its bytes as typed, so a cut sequence costs no key (D2);
    /// - a paste whose end code never came is a paste of the rest, never keys (#1789, as `typeahead.rs`);
    /// - half a UTF-8 character is dropped, as is the rest of a bad CSI.
    ///
    /// Every pass of the loop consumes one piece of what is held (#2703): the bytes it feeds again are a strict
    /// suffix of what it took, and they may hold a new partial of any kind, a string opener included, so each
    /// kind has its arm and none is resolved only once before the loop.
    ///
    /// `after_esc` is left as it is until the loop ends: a held opener is refused with the flag it was held
    /// with, so its bytes decode as with no string query out (Emacs `ESC ESC ]` is Esc, Esc, `]`).
    pub(crate) fn expire(&mut self) {
        loop {
            if std::mem::take(&mut self.skip_csi) {
                continue;
            }
            if self.opener.is_some() {
                self.resolve_opener();
                continue;
            }
            if let Some(st) = self.string.take() {
                // P6 then P5: a string cut short is keys, as nvim forces it (`driver-csi.c:931-947`).
                let mut held = std::mem::take(&mut self.held);
                if st.esc {
                    held.push(ESC);
                }
                if st.kept {
                    self.resolve_escape(&held);
                }
                continue;
            }
            match self.pending() {
                Pending::None => {
                    self.after_esc = false;
                    self.trim();
                    return;
                }
                Pending::Paste => {
                    let held = std::mem::take(&mut self.held);
                    self.overflow = None;
                    let text = String::from_utf8_lossy(&held[PASTE_START.len()..]).into_owned();
                    self.events.push_back(Event::Paste(text));
                }
                Pending::Utf8 => self.held.clear(),
                Pending::Escape | Pending::Reply => {
                    let held = std::mem::take(&mut self.held);
                    // Only the flags handled above report a partial with no bytes held; should another ever
                    // do so, the loop still ends here rather than resolving nothing forever.
                    debug_assert!(!held.is_empty(), "expire resolved an empty partial");
                    if held.is_empty() {
                        self.after_esc = false;
                        self.trim();
                        return;
                    }
                    self.resolve_escape(&held);
                }
            }
        }
    }

    /// P5: `held`, which starts with `ESC`, as keys: Esc alone, or Alt plus its next byte's key and the rest fed
    /// again.
    fn resolve_escape(&mut self, held: &[u8]) {
        let next = held.get(1).map(|&b| vendored::parse_event(&[b], false));
        let rest = match next {
            Some(Ok(Some(InternalEvent::Event(Event::Key(mut k))))) => {
                k.modifiers |= crossterm::event::KeyModifiers::ALT;
                self.events.push_back(Event::Key(k));
                &held[2..]
            }
            _ => {
                self.events
                    .push_back(Event::Key(crossterm::event::KeyCode::Esc.into()));
                held.get(1..).unwrap_or_default()
            }
        };
        self.feed(rest);
    }

    /// The number of bytes held, for the bound's tests.
    pub(crate) fn held_len(&self) -> usize {
        self.held.len()
    }

    pub(crate) fn held(&self) -> &[u8] {
        &self.held
    }

    pub(crate) fn has_event(&self) -> bool {
        !self.events.is_empty()
    }

    fn byte(&mut self, b: u8) {
        self.step(b, true);
    }

    /// P6: a held string opener that is not followed by a reply's first byte: its bytes are what they would have
    /// been with no string query out.
    fn resolve_opener(&mut self) {
        if self.opener.take().is_some() {
            // An opener holds its introducer; the decoder never panics, so none is simply nothing to resolve.
            if let Some(intro) = self.held.pop() {
                self.step(intro, false);
            }
        }
    }

    /// `b`, the next byte. `may_open`: `b` may open a control string (false when it is fed again after the
    /// opener was refused).
    fn step(&mut self, b: u8, may_open: bool) {
        if self.skip_csi {
            // P4: an invalid CSI ends at its final byte, or at a byte no CSI holds, which starts what follows.
            self.skip_csi = false;
            if !(0x20..=0x7e).contains(&b) {
                self.byte(b);
            } else if !(0x40..=0x7e).contains(&b) {
                self.skip_csi = true;
            }
            return;
        }
        if let Some(st) = self.string {
            self.string_byte(st, b);
            return;
        }
        if self.overflowing(b) {
            return;
        }
        if let Some(kind) = self.opener {
            if opens_reply(kind, b) {
                // P6 and P7: a reply behind a held `ESC` costs that `ESC` nothing: it is a plain Esc (termkey's
                // rule: a DCS/OSC/APC is no key, so the `ESC` before it is no Alt, `termkey.c:930-939`).
                self.opener = None;
                if self.held.len() == 3 {
                    self.events.push_back(esc_key());
                    self.held.remove(0);
                }
                self.after_esc = false;
                self.hold(b);
                self.string = Some(Str {
                    kind,
                    kept: true,
                    esc: false,
                });
            } else {
                self.resolve_opener();
                self.byte(b);
            }
            return;
        }
        // P6: while a query of its kind is out, `ESC P`, `ESC ]` and `ESC _`, alone or after a held `ESC` (either
        // reader), wait one byte for a reply's first byte; otherwise they are Alt-P, Alt-] and Alt-_ at once, as
        // crossterm reads them (the author's decision in R2, narrowed to the kind by #2680).
        if may_open && matches!(self.held.as_slice(), [ESC] | [ESC, ESC]) {
            let kind = match b {
                b'P' => Some(StringKind::Dcs),
                b']' => Some(StringKind::Osc),
                b'_' => Some(StringKind::Apc),
                _ => None,
            };
            if let Some(kind) = kind.filter(|&k| self.queries.string(k)) {
                self.hold(b);
                self.opener = Some(kind);
                return;
            }
        }
        if self.held == [ESC] && self.escape_after_escape(b) {
            return;
        }
        self.after_esc = false;
        if self.third_escape(b) {
            return;
        }
        // P4: a byte that cannot continue the held sequence starts a new one: the held bytes alone are dropped.
        if interrupts(&self.held, b) {
            self.held.clear();
        }
        self.hold(b);
        // P7 and #1789: a paste behind `ESC ESC` is no key, so the first `ESC` is no Alt: it is a plain Esc, and
        // the paste is held as a paste (bounded as one, never resolved as keys).
        if self.held.len() == 1 + PASTE_START.len()
            && self.held[0] == ESC
            && self.held[1..] == *PASTE_START
        {
            self.events.push_back(esc_key());
            self.held.remove(0);
        }
        match vendored::parse_event(&self.held, true) {
            Ok(Some(ie)) => {
                self.route(ie);
                self.held.clear();
            }
            Ok(None) => self.bound(),
            Err(_) => {
                // P4: crossterm gives up on some CSI sequences before their final byte (`CSI >`, `CSI ;`);
                // their remaining bytes are dropped with them, never read as keys.
                self.skip_csi = is_csi(&self.held) && !(0x40..=0x7e).contains(&b);
                self.held.clear();
            }
        }
    }

    /// P7: `b` after a held lone `ESC`, where the reader decides. True when `b` was taken.
    /// - The Emacs editing keymap: `ESC ESC` releases the first as a plain Esc and holds the second; an `ESC`
    ///   that follows a released one is released plain too unless a sequence (`[`, `O`) follows, so
    ///   `feed_emacs`'s meta prefix builds the keys as Emacs reads the bytes: `ESC ESC :` is meta, `M-ESC`, `:`
    ///   (`M-ESC :`), `ESC ESC [ A` is meta and Up (`M-Up`), and `ESC ESC ESC x` is three Escs then `x` (Emacs
    ///   31.1 reads `[27 27 27]`, `keyboard-escape-quit`, then a plain `x`: what slice 2a's `feed_emacs` test
    ///   expects). While a query is out, an `ESC` then `P`, `]` or `_` is first held as a string opener (P6).
    /// - Any other reader: the vendored parser merges `ESC` and an escaped key into Alt plus that key
    ///   (termkey), and [`Decoder::third_escape`] bounds the run.
    fn escape_after_escape(&mut self, b: u8) -> bool {
        let esc = || Event::Key(crossterm::event::KeyCode::Esc.into());
        match self.reader {
            Reader::EmacsEditing if b == ESC => {
                self.events.push_back(esc());
                self.after_esc = true;
                true
            }
            Reader::EmacsEditing if self.after_esc && b != b'[' && b != b'O' => {
                self.events.push_back(esc());
                self.held.clear();
                self.after_esc = false;
                self.byte(b);
                true
            }
            _ => false,
        }
    }

    /// P7, any reader but the Emacs editing keymap: `ESC ESC` then a third `ESC` releases the first two as
    /// Alt-Esc and holds the third, so the held run is at most two bytes (Alt does not stack). True when `b`
    /// was taken.
    fn third_escape(&mut self, b: u8) -> bool {
        if self.reader == Reader::Other && b == ESC && self.held == [ESC, ESC] {
            self.events
                .push_back(Event::Key(crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Esc,
                    crossterm::event::KeyModifiers::ALT,
                )));
            self.held.truncate(1);
            return true;
        }
        false
    }

    /// A decoded event: an `Event` is queued; the replies crossterm keeps internal are dropped, as its
    /// `event::read` drops them.
    fn route(&mut self, ie: InternalEvent) {
        let any = self.queries.any;
        // P7: behind `ESC ESC` (any reader but the Emacs editing keymap). The vendored parser put Alt on a pressed
        // key; a mouse event takes Alt too (termkey: `<M-LeftMouse>`); anything else (a paste, focus, a resize,
        // a key release or repeat, a reply) is no key the `ESC` can modify, so the `ESC` is a plain Esc before it
        // (termkey, `termkey.c:930-939`), never lost.
        if self.held.starts_with(&[ESC, ESC]) {
            match &ie {
                InternalEvent::Event(Event::Key(k))
                    if k.kind == crossterm::event::KeyEventKind::Press => {}
                InternalEvent::CursorPosition(..)
                    if !self.queries.cursor_position && is_modified_f3(seq_start(&self.held)) => {}
                InternalEvent::Event(Event::Mouse(_)) => {}
                _ => self.events.push_back(esc_key()),
            }
        }
        match ie {
            InternalEvent::Event(Event::Mouse(mut m)) if self.held.starts_with(&[ESC, ESC]) => {
                m.modifiers |= crossterm::event::KeyModifiers::ALT;
                self.events.push_back(Event::Mouse(m));
            }
            InternalEvent::Event(e) => self.events.push_back(e),
            // P6: replies go to the sink while a query is out, and are dropped otherwise.
            InternalEvent::CursorPosition(col, row) if self.queries.cursor_position => {
                self.replies.push_back(Reply::CursorPosition { col, row });
            }
            // P3: with no cursor-position query out, `CSI 1 ; m R` is modified F3, the key crossterm reads as a
            // cursor report (`parse.rs:205`) and so never returns (D6).
            InternalEvent::CursorPosition(..)
                if !self.queries.cursor_position && is_modified_f3(seq_start(&self.held)) =>
            {
                let escaped = self.held.starts_with(&[ESC, ESC]);
                if let Ok(Some(InternalEvent::Event(Event::Key(mut k)))) =
                    vendored::parse_csi_modifier_key_code(seq_start(&self.held))
                {
                    if escaped {
                        k.modifiers |= crossterm::event::KeyModifiers::ALT;
                    }
                    self.events.push_back(Event::Key(k));
                }
            }
            InternalEvent::CursorPosition(..) => {}
            InternalEvent::PrimaryDeviceAttributes(attrs) if any => {
                self.replies
                    .push_back(Reply::PrimaryDeviceAttributes(attrs));
            }
            InternalEvent::KeyboardEnhancementFlags(flags) if any => {
                self.replies
                    .push_back(Reply::KeyboardEnhancementFlags(flags));
            }
            InternalEvent::ModeReport { mode, state } if any => {
                self.replies.push_back(Reply::Mode { mode, state });
            }
            InternalEvent::PrimaryDeviceAttributes(_)
            | InternalEvent::KeyboardEnhancementFlags(_)
            | InternalEvent::ModeReport { .. } => {}
        }
    }

    /// P6: `b` inside a control string. ST (`ESC \\`), or BEL after an OSC, ends it; an `ESC` followed by
    /// anything else starts a new sequence: the string was no reply, so its bytes are keys as [`Decoder::expire`]
    /// makes them (Alt plus the introducer, then the body), never dropped, and both bytes are fed again.
    fn string_byte(&mut self, mut st: Str, b: u8) {
        if st.esc {
            self.string = None;
            if b == b'\\' {
                self.end_string(st);
            } else {
                let held = std::mem::take(&mut self.held);
                if st.kept {
                    self.resolve_escape(&held);
                }
                self.byte(ESC);
                self.byte(b);
            }
            return;
        }
        if b == ESC {
            st.esc = true;
        } else if b == 0x07 && st.kind == StringKind::Osc {
            self.string = None;
            self.end_string(st);
            return;
        } else if st.kept {
            self.hold(b);
            if self.held.len() > self.max_held {
                self.held.clear();
                st.kept = false;
            }
        }
        self.string = Some(st);
    }

    /// P6: a whole control string: a reply while a query of its kind is out, else dropped.
    fn end_string(&mut self, st: Str) {
        let held = std::mem::take(&mut self.held);
        if st.kept && self.queries.string(st.kind) {
            self.replies.push_back(Reply::String {
                kind: st.kind,
                body: held[2..].to_vec(),
            });
        }
    }

    /// Keep the held bytes within their bound: a paste past [`MAX_PASTE`] goes on without its text; any other
    /// sequence past [`MAX_HELD`] is dropped.
    fn bound(&mut self) {
        if self.held.starts_with(PASTE_START) {
            if self.held.len() >= PASTE_START.len() + self.max_paste {
                let keep = PASTE_END.len().min(self.held.len());
                self.overflow = Some(Overflow {
                    tail: self.held[self.held.len() - keep..].to_vec(),
                    dropped: 0,
                });
            }
        } else if self.held.len() > self.max_held {
            self.skip_csi = is_csi(&self.held);
            self.held.clear();
        }
    }

    /// Take `b` while a paste is past its bound: it is dropped unless it ends the paste's end code, which
    /// emits the paste. True when `b` was taken.
    fn overflowing(&mut self, b: u8) -> bool {
        let Some(over) = self.overflow.as_mut() else {
            return false;
        };
        over.tail.push(b);
        if over.tail.len() > PASTE_END.len() {
            over.tail.remove(0);
        }
        over.dropped += 1;
        if over.tail == PASTE_END {
            // The end code may have begun in the kept text: those bytes are not text.
            let in_text = PASTE_END.len().saturating_sub(over.dropped);
            let end = self.held.len() - in_text;
            let text = String::from_utf8_lossy(&self.held[PASTE_START.len()..end]).into_owned();
            self.events.push_back(Event::Paste(text));
            self.held.clear();
            self.overflow = None;
        }
        true
    }
}

/// P6: `b`, after `ESC` and the introducer of `kind`, starts a reply's body: a digit, as the DCS and OSC replies
/// a query would bring do (`ESC P 1 + r` to XTGETTCAP, `ESC ] 11 ;` to OSC 11; termkey's
/// `termkey_response_pending`, `termkey.c:627-633`), or `G` after `ESC _` (a kitty graphics reply,
/// `ESC _ G i = …`). Any other first byte is keys even while a query of its kind is out, so it is the rule a
/// new string query must meet, enforced by `p6_every_query_ruse_sends_draws_a_reply` ([`Queries`]).
fn opens_reply(kind: StringKind, b: u8) -> bool {
    b.is_ascii_digit() || (kind == StringKind::Apc && b == b'G')
}

/// A plain Esc key press.
fn esc_key() -> Event {
    Event::Key(crossterm::event::KeyCode::Esc.into())
}

/// P3: `seq` is `ESC [ 1 ; <modifiers> R`, the shape of modified F3 (`<modifiers>` may carry `:<event type>`).
fn is_modified_f3(seq: &[u8]) -> bool {
    let Some(body) = seq
        .strip_prefix(b"\x1b[1;".as_slice())
        .and_then(|b| b.strip_suffix(b"R".as_slice()))
    else {
        return false;
    };
    !body.is_empty() && body.iter().all(|b| b.is_ascii_digit() || *b == b':')
}

/// The held sequence with the `ESC`s that only add Alt to it (P7) taken off: what decides its grammar.
pub(crate) fn seq_start(held: &[u8]) -> &[u8] {
    let escs = held.iter().take_while(|&&b| b == ESC).count();
    &held[escs.saturating_sub(1)..]
}

/// `held` is a CSI sequence in progress (not a paste, not an X10 mouse report's raw bytes).
fn is_csi(held: &[u8]) -> bool {
    let s = seq_start(held);
    s.starts_with(b"\x1b[") && !s.starts_with(PASTE_START) && s.get(2) != Some(&b'M')
}

/// P4: `b` cannot continue the sequence `held`, so it starts a new one (and `held` is bad). A CSI or SS3
/// sequence takes only bytes 0x20-0x7E (ECMA-48: parameters, intermediates, a final byte), so an `ESC`, a C0
/// control (a key: `\r`, Ctrl-letters) or a UTF-8 byte ends it; a UTF-8 character takes only continuation bytes.
/// crossterm instead waits on (`ESC [ 1` then `ESC [ A` loses the Up) or clears the byte with the bad
/// sequence (`\xc3 x` loses the `x`, D2).
fn interrupts(held: &[u8], b: u8) -> bool {
    let continues_escape = (0x20..=0x7e).contains(&b);
    let s = seq_start(held);
    match s {
        [] | [ESC] => false,
        [ESC, b'[', ..] => is_csi(s) && !continues_escape,
        [ESC, b'O', ..] => !continues_escape,
        // Part of a UTF-8 character, alone or after an `ESC` (Alt).
        _ => b & 0xc0 != 0x80,
    }
}
