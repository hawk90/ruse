//! Incremental `textDocument/didChange` (RFC-0044, D-085): what a server announced, the span between the
//! text it holds and the buffer's, and the one-change ranges sent for it.
//!
//! The server holds `from_utf8_lossy(view)`, where the *view* is the buffer's bytes without the final `\n`
//! when `'endofline'` is off ([`view`]). A change is the span `[a, old_end)` of the old view replaced by
//! `[a, new_end)` of the new one ([`span`]), widened until the text outside it decodes the same in both
//! views (Decision 4b): its ends are unit boundaries (a valid character, or a maximal invalid subpart, as
//! `utf8_chunks` yields them), no end splits a `\r\n`, and a touched line holding an ill-formed subpart is
//! sent whole. Positions are UTF-16, from the old snapshot's line index ([`lsp_pos`]).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use ruse_core::{BytePos, DocumentSnapshot};
use serde_json::Value;

/// How a server takes `didChange` (`textDocumentSync`: its number form, or the object form's `change`).
/// `None` stands for both an announced `None` and nothing announced: both keep full text (RFC-0044 Q1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncKind {
    #[default]
    None,
    Full,
    Incremental,
}

impl SyncKind {
    /// The kind the `initialize` result's `capabilities` announce.
    pub(in crate::lsp) fn from_capabilities(caps: &Value) -> SyncKind {
        let sync = caps.get("textDocumentSync");
        let kind = sync.and_then(|s| {
            s.as_i64()
                .or_else(|| s.get("change").and_then(Value::as_i64))
        });
        match kind {
            Some(1) => SyncKind::Full,
            Some(2) => SyncKind::Incremental,
            _ => SyncKind::None,
        }
    }

    /// The word `:checkhealth` shows.
    pub fn name(self) -> &'static str {
        match self {
            SyncKind::None => "none",
            SyncKind::Full => "full",
            SyncKind::Incremental => "incremental",
        }
    }
}

const CR_UNKNOWN: u8 = 0;
const CR_CLEAR: u8 = 1;
const CR_SET: u8 = 2;

/// Whether a sent text holds a lone `\r` (a `\r` not followed by `\n`, a line break to LSP but not to ruse's
/// mapping): unknown, clear or set. One flag is shared by the coordinator's last-sent record and the writer's
/// deferred item, which publishes it when it serializes the text at pop (RFC-0044 R1, R3). While it is
/// unknown the coordinator sends full text, which only replaces the still-queued item.
///
/// The writer also reads whether the flag is still held by anyone else: a deferred item whose flag nobody
/// else holds no longer backs the last-sent record, and counts its pinned bytes against the lane (§ 2c).
#[derive(Debug)]
pub struct CrFlag(Arc<AtomicU8>);

impl CrFlag {
    /// A flag not known yet: its text is scanned when the writer serializes it.
    pub fn unknown() -> CrFlag {
        CrFlag(Arc::new(AtomicU8::new(CR_UNKNOWN)))
    }

    /// A flag already known (`lone`: the text holds a lone `\r`).
    pub fn known(lone: bool) -> CrFlag {
        CrFlag(Arc::new(AtomicU8::new(if lone {
            CR_SET
        } else {
            CR_CLEAR
        })))
    }

    /// `Some(lone)` once known.
    pub fn lone(&self) -> Option<bool> {
        match self.0.load(Ordering::Acquire) {
            CR_CLEAR => Some(false),
            CR_SET => Some(true),
            _ => None,
        }
    }

    /// Publish what the scan found.
    pub(crate) fn publish(&self, lone: bool) {
        self.0
            .store(if lone { CR_SET } else { CR_CLEAR }, Ordering::Release);
    }

    /// Back to unknown: the item now carries another text.
    pub(crate) fn reset(&self) {
        self.0.store(CR_UNKNOWN, Ordering::Release);
    }

    /// A second holder of the same flag.
    pub(crate) fn share(&self) -> CrFlag {
        CrFlag(Arc::clone(&self.0))
    }

    /// Whether another holder (the last-sent record) still has this flag.
    pub(crate) fn held_elsewhere(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }
}

/// One `didChange` handed to the client. A `Range` replaces `start..end` (UTF-16 positions in the text the
/// server holds) by `text`; both kinds carry the new snapshot and `'endofline'`, so the writer can collapse a
/// range past its cap or replace a queued full text with them (RFC-0044 R3).
pub enum Change {
    Full {
        snap: DocumentSnapshot,
        eol: bool,
    },
    Range {
        start: (u32, u32),
        end: (u32, u32),
        text: String,
        snap: DocumentSnapshot,
        eol: bool,
    },
}

/// What became of a [`Change`] (or a `didOpen`) handed to the client.
#[derive(Debug)]
pub enum Offer {
    /// Queued as a ranged frame.
    Ranged,
    /// The text goes whole, serialized by the writer thread: a new deferred item, a replacement of a
    /// queued one, or held until `initialize` is answered. `collapsed`: a range became full text because the
    /// document's ranged frames reached their cap or a full text was already queued. `cr` is the item's
    /// lone-`\r` flag, which the last-sent record keeps.
    Full { cr: CrFlag, collapsed: bool },
    /// Not sent: the client is degraded or ended, or the queue refused it. The last-sent text is unchanged.
    Refused,
}

/// Why a change went as full text (`:checkhealth` counts them; `lsp.sync_full` logs each once per
/// document).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The server did not announce incremental sync.
    Kind,
    /// `RUSE_LSP_SYNC=full`.
    KillSwitch,
    /// No last-sent text (a refocus after the unfocused drop).
    NoSent,
    /// The inserted bytes are at least half the new text.
    WideSpan,
    /// The text holds a lone `\r`.
    LoneCr,
    /// The ranged frames queued for the document reached their cap, or a full text of it was still queued.
    QueuedCap,
    /// The full text last sent is still queued, not yet scanned for a lone `\r` (the writer scans it at
    /// pop); this one replaces it in place. A queued `didOpen` is scanned on the loop instead, once.
    PendingScan,
    /// The in-session heal (a save, or 500 ranged changes; R7).
    Heal,
    /// One unfocused sync (#783) already built its budget of ranged bytes, or the writer's queue is half
    /// full: the remaining documents go as deferred full text, built off the loop.
    Burst,
    /// The document's folder was removed, absorbed by an ancestor folder (#2434): its text is sent again
    /// so a server that moved it to the ancestor (pyright) publishes its diagnostics again.
    Folders,
}

impl Reason {
    pub const ALL: [Reason; 10] = [
        Reason::Kind,
        Reason::KillSwitch,
        Reason::NoSent,
        Reason::WideSpan,
        Reason::LoneCr,
        Reason::QueuedCap,
        Reason::PendingScan,
        Reason::Heal,
        Reason::Burst,
        Reason::Folders,
    ];

    /// The fixed word logged and shown.
    pub fn name(self) -> &'static str {
        match self {
            Reason::Kind => "kind",
            Reason::KillSwitch => "kill_switch",
            Reason::NoSent => "no_sent",
            Reason::WideSpan => "wide_span",
            Reason::LoneCr => "lone_cr",
            Reason::QueuedCap => "queued_cap",
            Reason::PendingScan => "pending_scan",
            Reason::Heal => "heal",
            Reason::Burst => "burst",
            Reason::Folders => "folders",
        }
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// One client's sync counters (RFC-0044 § Observability).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncStats {
    /// Ranged changes queued.
    pub ranged: u64,
    /// Full sends by [`Reason`] (indexed by [`Reason::index`]).
    pub full: [u64; 10],
    /// The bytes of the ranged frames (the full texts' bytes are the writer's).
    pub ranged_bytes: u64,
}

impl SyncStats {
    pub fn full_total(&self) -> u64 {
        self.full.iter().sum()
    }
}

/// The text a server holds for a buffer of `bytes`: without the final `\n` when `'endofline'` (`eol`) is
/// off (nvim's `_buf_get_full_text`, RFC-0024 §3).
pub fn view(bytes: &[u8], eol: bool) -> &[u8] {
    match bytes.strip_suffix(b"\n") {
        Some(body) if !eol => body,
        _ => bytes,
    }
}

/// The ranged changes since the last full text after which the next change, or the next request, heals
/// the server's copy with full text (R7).
pub const HEAL_EVERY: u32 = 500;

/// A change: `old[a..old_end]` became `new[a..new_end]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub a: usize,
    pub old_end: usize,
    pub new_end: usize,
}

impl Span {
    /// The bytes the change inserts.
    pub fn inserted(&self) -> usize {
        self.new_end - self.a
    }
}

const CHUNK: usize = 4096;

/// The span between two views, snapped (Decision 4b); `None` when they are equal.
pub fn span(old: &[u8], new: &[u8]) -> Option<Span> {
    bare_span(old, new).map(|s| snap(old, new, s))
}

/// The span between two texts: their common prefix and suffix, in bytes, widened only to the unit
/// boundaries of both texts' lossy decoding (a character the change replaced is inside it whole, never
/// cut, even where the old and new characters share their leading bytes); `None` when they are equal.
/// Reads at most the shorter text's length (`O(min(old, new))`, compared in 4 KiB slices), plus a few
/// bytes at each end (a unit is at most 4): unlike [`span`], no scan of the lines it touches. For a
/// caller that maps byte positions through the change (a diagnostics carry, #2355), which needs its
/// positions on character boundaries but not the line rules a ranged `didChange` keeps.
pub fn raw_span(old: &[u8], new: &[u8]) -> Option<Span> {
    let mut span = bare_span(old, new)?;
    while span.a > 0 && !(boundary(old, span.a) && boundary(new, span.a)) {
        span.a -= 1;
    }
    // The suffix after the ends is shared: they move right together.
    while span.old_end < old.len() && !(boundary(old, span.old_end) && boundary(new, span.new_end))
    {
        span.old_end += 1;
        span.new_end += 1;
    }
    Some(span)
}

/// The bare span between two texts, before any widening: their common prefix and suffix, in bytes (the
/// suffix never overlaps the prefix); `None` when they are equal. Both [`span`] and [`raw_span`] start here.
fn bare_span(old: &[u8], new: &[u8]) -> Option<Span> {
    let p = common_prefix(old, new);
    if p == old.len() && p == new.len() {
        return None;
    }
    let room = old.len().min(new.len()) - p;
    let s = common_suffix(&old[old.len() - room..], &new[new.len() - room..]);
    Some(Span {
        a: p,
        old_end: old.len() - s,
        new_end: new.len() - s,
    })
}

/// The common prefix's length: 4 KiB slices compared first, then bytes.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + CHUNK <= n && a[i..i + CHUNK] == b[i..i + CHUNK] {
        i += CHUNK;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// The common suffix's length of two equally long slices, chunked as [`common_prefix`].
fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len();
    let mut i = 0;
    while i + CHUNK <= n && a[n - i - CHUNK..n - i] == b[n - i - CHUNK..n - i] {
        i += CHUNK;
    }
    while i < n && a[n - i - 1] == b[n - i - 1] {
        i += 1;
    }
    i
}

/// A UTF-8 continuation byte: never the first byte of a unit.
fn continuation(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// Whether `p` is a unit boundary of `v`'s lossy decoding: no valid character and no maximal invalid
/// subpart spans it. A unit is at most 4 bytes, and every byte that is not a continuation byte starts one,
/// so only the bytes back to the nearest such byte matter.
fn boundary(v: &[u8], p: usize) -> bool {
    if p == 0 || p >= v.len() || !continuation(v[p]) {
        return true;
    }
    let Some(q) = (p.saturating_sub(3)..p)
        .rev()
        .find(|&q| !continuation(v[q]))
    else {
        return true; // only stray continuation bytes before `p`: each is a unit of its own
    };
    let chunk = v[q..v.len().min(q + 4)].utf8_chunks().next();
    let len = chunk.map_or(1, |c| match c.valid().chars().next() {
        Some(ch) => ch.len_utf8(),
        None => c.invalid().len().max(1),
    });
    p >= q + len
}

/// Whether `p` splits a `\r\n` of `v`.
fn splits_crlf(v: &[u8], p: usize) -> bool {
    p > 0 && p < v.len() && v[p - 1] == b'\r' && v[p] == b'\n'
}

/// Widen `s` until both views agree outside it (Decision 4b). The prefix before `a` and the suffix after
/// the ends are shared, so `a` moves left in both views and the ends move right together.
fn snap(old: &[u8], new: &[u8], mut s: Span) -> Span {
    loop {
        let before = s;
        while s.a > 0
            && (!boundary(old, s.a)
                || !boundary(new, s.a)
                || splits_crlf(old, s.a)
                || splits_crlf(new, s.a))
        {
            s.a -= 1;
        }
        while s.old_end < old.len()
            && (!boundary(old, s.old_end)
                || !boundary(new, s.new_end)
                || splits_crlf(old, s.old_end)
                || splits_crlf(new, s.new_end))
        {
            s.old_end += 1;
            s.new_end += 1;
        }
        if ill_formed_lines(old, s.a, s.old_end) || ill_formed_lines(new, s.a, s.new_end) {
            let start = old[..s.a]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1);
            let tail = old[s.old_end..]
                .iter()
                .position(|&b| b == b'\n')
                .unwrap_or(old.len() - s.old_end);
            s = Span {
                a: start,
                old_end: s.old_end + tail,
                new_end: s.new_end + tail,
            };
        }
        if s == before {
            return s;
        }
    }
}

/// Whether the lines of `v` that `a..end` touches hold an ill-formed subpart.
fn ill_formed_lines(v: &[u8], a: usize, end: usize) -> bool {
    let start = v[..a]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let stop = v[end..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(v.len(), |i| end + i);
    std::str::from_utf8(&v[start..stop]).is_err()
}

/// The LSP position of byte `at` of `snap`'s view: its line from the snapshot's line index and its UTF-16
/// column over that one line, each ill-formed subpart one unit (its U+FFFD). `at` is a unit boundary.
pub fn lsp_pos(snap: &DocumentSnapshot, at: usize) -> (u32, u32) {
    let line = snap.line_of(BytePos(at));
    let start = snap.nth_line_start(line).0;
    let column: usize = snap.bytes()[start..at]
        .utf8_chunks()
        .map(|c| {
            c.valid().chars().map(char::len_utf16).sum::<usize>()
                + usize::from(!c.invalid().is_empty())
        })
        .sum();
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(column).unwrap_or(u32::MAX),
    )
}

/// A lone `\r` at `i` of `v`.
fn lone_cr_at(v: &[u8], i: usize) -> bool {
    v[i] == b'\r' && v.get(i + 1) != Some(&b'\n')
}

/// Whether `v` holds a lone `\r` anywhere: the scan of a full text (at pop for a deferred item).
pub fn has_lone_cr(v: &[u8]) -> bool {
    v.iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && v.get(i + 1) != Some(&b'\n'))
}

/// Whether a ranged change can leave or meet a lone `\r`: the inserted bytes and one byte on each side of
/// the span, in both views (Decision 4b).
pub fn span_lone_cr(old: &[u8], new: &[u8], s: Span) -> bool {
    let near = |v: &[u8], from: usize, to: usize| {
        (from.saturating_sub(1)..=to.min(v.len().saturating_sub(1)))
            .filter(|&i| i < v.len())
            .any(|i| lone_cr_at(v, i))
    };
    near(new, s.a, s.new_end)
        || (s.a > 0 && lone_cr_at(old, s.a - 1))
        || (s.old_end < old.len() && lone_cr_at(old, s.old_end))
}

/// The views up to which the debug self-check runs: past it a debug run is not slowed per key (R7).
#[cfg(debug_assertions)]
const SELF_CHECK_MAX: usize = 8 * 1024 * 1024;

/// The debug self-check (R7): `start..end` replaced by `text` in `lossy(old)`, decoded the way a server
/// reads it (`\n`, `\r\n` and `\r` each a break, UTF-16 columns), equals `lossy(new)`. `true` when it does
/// or the views are past the bound.
#[cfg(debug_assertions)]
pub fn self_check(old: &[u8], new: &[u8], start: (u32, u32), end: (u32, u32), text: &str) -> bool {
    if old.len() > SELF_CHECK_MAX || new.len() > SELF_CHECK_MAX {
        return true;
    }
    let mut held = String::from_utf8_lossy(old).into_owned();
    let (Some(i), Some(j)) = (server_offset(&held, start), server_offset(&held, end)) else {
        return false;
    };
    if i > j {
        return false;
    }
    held.replace_range(i..j, text);
    held == String::from_utf8_lossy(new)
}

/// The byte offset in `s` of an LSP position, read as a server does; `None` past the end.
#[cfg(debug_assertions)]
fn server_offset(s: &str, (line, character): (u32, u32)) -> Option<usize> {
    let mut at = 0;
    let bytes = s.as_bytes();
    for _ in 0..line {
        let rest = &bytes[at..];
        let i = rest.iter().position(|&b| b == b'\n' || b == b'\r')?;
        at += i + if rest[i] == b'\r' && rest.get(i + 1) == Some(&b'\n') {
            2
        } else {
            1
        };
    }
    let mut units = 0;
    for (off, ch) in s[at..].char_indices() {
        if units >= character || ch == '\n' || ch == '\r' {
            return (units == character).then_some(at + off);
        }
        units += ch.len_utf16() as u32;
    }
    (units == character).then_some(s.len())
}

#[cfg(test)]
pub(crate) mod tests;
