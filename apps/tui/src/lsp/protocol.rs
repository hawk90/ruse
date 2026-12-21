//! The minimal LSP wire types we consume/produce (F-014 slice 1), via serde. Only the fields we use are
//! modelled; unknown fields are ignored. Raw protocol stays inside `lsp/` — [`Converted`] converts an incoming
//! `publishDiagnostics` into the normalized [`Diag`] model the UI reads. What must cross `lsp/` unread (a
//! request's params, a reply's result, a completion item to resolve) crosses as an [`Opaque`] (#1015).

use ruse_core::{Bias, BytePos, EditsSince};
use serde::Deserialize;
use serde_json::{json, Value};

use super::model::{Diag, LineStarts, Severity};

/// A raw protocol value that crosses `lsp/` unread (#1015, docs/design/lsp.md § The layers): a request's
/// params built here, a reply's result the coordinator holds until it parses it with this module's
/// functions, a server request's id it answers, a completion item's original JSON it sends back to resolve,
/// a code action's command arguments. Only `lsp/` builds or reads one; the code outside carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opaque(pub(in crate::lsp) Value);

/// Tests outside `lsp/` script a server's replies as JSON.
#[cfg(test)]
impl From<Value> for Opaque {
    fn from(v: Value) -> Opaque {
        Opaque(v)
    }
}

/// Tests outside `lsp/` read what was built as JSON.
#[cfg(test)]
impl std::ops::Deref for Opaque {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.0
    }
}

#[cfg(test)]
impl PartialEq<Value> for Opaque {
    fn eq(&self, other: &Value) -> bool {
        self.0 == *other
    }
}

/// A JSON-RPC error reply, read (#773): its `code` (`None` when absent, or for a request its server can no
/// longer answer) and its `message` (empty when absent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcError {
    pub code: Option<i64>,
    pub message: String,
}

impl RpcError {
    /// Read a JSON-RPC `error` object.
    pub(in crate::lsp) fn read(error: &Value) -> RpcError {
        RpcError {
            code: error.get("code").and_then(Value::as_i64),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        }
    }
}

/// Tests outside `lsp/` script a server's error replies as JSON.
#[cfg(test)]
impl From<Value> for RpcError {
    fn from(v: Value) -> RpcError {
        RpcError::read(&v)
    }
}

#[derive(Deserialize)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Deserialize)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

#[derive(Deserialize)]
pub struct LspDiagnostic {
    pub range: LspRange,
    #[serde(default)]
    pub severity: Option<u8>,
    #[serde(default)]
    pub message: String,
}

/// A `publishDiagnostics`'s params, as far as they are read (its `uri` is matched on the loop, from the raw
/// message: `lsp::client::Published`).
#[derive(Deserialize)]
pub struct PublishDiagnosticsParams {
    pub diagnostics: Vec<LspDiagnostic>,
}

/// A position's fixed cost in [`Converted::remap_cost`], in scanned bytes it takes as long as: the
/// `lsp_dispatch` bench read ~5 ns per position (`remap/100k_diags_on_short_lines`, the sort included) and
/// ~0.59 ns per line byte (`remap/16_diags_on_1mib_line`), 2026-12-14 at load average 25-37 (#2354;
/// PROVISIONAL, #2346).
pub const POSITION_COST: usize = 8;

/// One `publishDiagnostics` converted against one snapshot: the worker pool's job (#2246, RFC-0038 § The
/// latency bound). It keeps the LSP range each diagnostic came from, so the set can be mapped again against
/// a later text when the buffer moved on while it was converted ([`Converted::remap`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Converted {
    diags: Vec<Diag>,
    /// `diags[i]`'s range as the server sent it: start line, start character, end line, end character.
    ranges: Vec<[u32; 4]>,
}

/// Map `ranges` against `lines` in one sorted walk (#2354): each range's start and end, the end never
/// before the start.
fn map_ranges<'r>(
    lines: &LineStarts<'_>,
    ranges: impl Iterator<Item = &'r [u32; 4]>,
) -> Vec<(usize, usize)> {
    let positions: Vec<(u32, u32)> = ranges
        .flat_map(|&[sl, sc, el, ec]| [(sl, sc), (el, ec)])
        .collect();
    let at = lines.map_all(&positions);
    at.as_chunks::<2>()
        .0
        .iter()
        .map(|&[start, end]| (start, end.max(start)))
        .collect()
}

/// The cost of mapping `ranges` against `snap` in one walk: each line a position is on, once, plus
/// [`POSITION_COST`] per position ([`Converted::remap_cost`]).
fn ranges_cost<'r>(
    snap: &ruse_core::DocumentSnapshot,
    ranges: impl Iterator<Item = &'r [u32; 4]>,
) -> usize {
    let mut positions = 0;
    let mut lines: Vec<u32> = ranges
        .flat_map(|&[sl, _, el, _]| {
            positions += 2;
            [sl, el]
        })
        .collect();
    lines.sort_unstable();
    lines.dedup();
    lines.into_iter().map(|l| line_len(snap, l)).sum::<usize>() + POSITION_COST * positions
}

/// The bytes of text [`Converted::carry_within`] charges one byte of [`Converted::remap_cost`] for, to
/// find the change between two texts: their common prefix and suffix, compared in 4 KiB slices
/// (`sync::raw_span`), which reads at most the shorter text. `carry/16_diags_on_16mib` read ~0.04 ns per
/// byte against `remap/16_diags_on_1mib_line`'s ~0.57 ns per line byte in the same run (2026-12-14 at load
/// average 60-100; PROVISIONAL, #2346). It is charged on the longer text's length, an upper bound by about
/// twice.
pub const DIFF_BYTES_PER_COST: usize = 8;

/// Where one diagnostic goes through a change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Carried {
    /// Carried to these bytes of the new text.
    At(usize, usize),
    /// An end strictly inside the change: replayed through the edits since (RFC-0051), or with none
    /// kept, mapped again from its published range.
    Inside,
    /// Its text went with the change: a non-empty range replaced whole, or the character a point is
    /// anchored over deleted (`point_span`), as the store drops them.
    Gone,
}

/// Carry the diagnostic `start..end` of `old` through the change `s` by the store's anchor rules
/// (`diag_store.rs`): a range by its two ends; a point (an empty range) over the span
/// [`super::model::point_span`] gives it, shown at that span's start (or end, at a line's end).
fn carry_diag(
    old: &ruse_core::DocumentSnapshot,
    start: usize,
    end: usize,
    s: super::sync::Span,
) -> Carried {
    if start < end {
        return match (carry_pos(start, s, true), carry_pos(end, s, false)) {
            (Some(a), Some(b)) if b <= a => Carried::Gone,
            (Some(a), Some(b)) => Carried::At(a, b),
            _ => Carried::Inside,
        };
    }
    let (a, b, at_end) = super::model::point_span(old.bytes(), old.line_starts(), start);
    let Some(at_end) = at_end else {
        // Nothing to cover (the end of the text after a line break): it moves with the text.
        return carry_pos(start, s, true).map_or(Carried::Inside, |p| Carried::At(p, p));
    };
    match (carry_pos(a, s, true), carry_pos(b, s, false)) {
        (Some(a), Some(b)) if b <= a => Carried::Gone,
        (Some(a), Some(b)) => {
            let p = if at_end { b } else { a };
            Carried::At(p, p)
        }
        _ => Carried::Inside,
    }
}

/// Replay the diagnostic `start..end` of `old` through the edits `es` made since (RFC-0051), by the
/// store's anchor rules (`diag_store.rs`), edit after edit, as its anchors would have followed them: a
/// range by its start ([`Bias::After`]) and end ([`Bias::Before`]), dropped when it comes out empty; a point
/// over the span [`super::model::point_span`] gives it, dropped when that character went; a point with
/// nothing to cover (`AnchorPolicy::Invalidate`), dropped when deleted text surrounded it.
fn replay_diag(
    old: &ruse_core::DocumentSnapshot,
    start: usize,
    end: usize,
    es: &EditsSince,
) -> Carried {
    let map = |p: usize, bias: Bias| {
        let (at, inside) = es.map(BytePos(p), bias);
        (at.0, inside)
    };
    let (a, b, at_end) = if start < end {
        (start, end, None)
    } else {
        match super::model::point_span(old.bytes(), old.line_starts(), start) {
            (a, b, Some(at_end)) => (a, b, Some(at_end)),
            (_, _, None) => {
                let ((a, gone_a), (_, gone_b)) =
                    (map(start, Bias::After), map(start, Bias::Before));
                return if gone_a || gone_b {
                    Carried::Gone
                } else {
                    Carried::At(a, a)
                };
            }
        }
    };
    let ((a, _), (b, _)) = (map(a, Bias::After), map(b, Bias::Before));
    match at_end {
        _ if b <= a => Carried::Gone,
        None => Carried::At(a, b),
        Some(true) => Carried::At(b, b),
        Some(false) => Carried::At(a, a),
    }
}

/// The edits `es`, when they are the ones that took `from` to `to` (RFC-0051's target rule: they are read
/// with the carry's target). Others are a bug at the site that read them: a debug assertion, and in a
/// release build the carry falls back to the span, as with none kept.
fn edits_between<'e>(
    es: Option<&'e EditsSince>,
    from: &ruse_core::DocumentSnapshot,
    to: &ruse_core::DocumentSnapshot,
) -> Option<&'e EditsSince> {
    let es = es?;
    let between = es.base() == from.revision() && es.result() == to.revision();
    debug_assert!(
        between,
        "edits {:?}..{:?} read for a carry {:?}..{:?}",
        es.base(),
        es.result(),
        from.revision(),
        to.revision()
    );
    between.then_some(es)
}

/// What replaying one diagnostic through `es` costs, in [`Converted::remap_cost`] bytes:
/// [`POSITION_COST`] per list (an empty transaction's included), at least one (RFC-0051: 2.3-3.1 ns per
/// position per list, measured).
fn replay_cost_each(es: &EditsSince) -> usize {
    POSITION_COST * es.lists().len().max(1)
}

/// `line`'s length in `snap`, its line break included; 0 past the last line.
fn line_len(snap: &ruse_core::DocumentSnapshot, line: u32) -> usize {
    let line = line as usize;
    if line < snap.line_count() {
        snap.nth_line_start(line + 1).0 - snap.nth_line_start(line).0
    } else {
        0
    }
}

/// Where a byte `p` of the old text goes through the change `s` (the anchor rule, `ruse_core::Bias`:
/// `after` for a start, which text typed at it goes before; a position at either end of a deleted span
/// collapses to its start, then the insertion is placed by bias); `None` strictly inside the deleted span.
fn carry_pos(p: usize, s: super::sync::Span, after: bool) -> Option<usize> {
    if p < s.a {
        Some(p)
    } else if p > s.old_end {
        Some(p - s.old_end + s.new_end)
    } else if p == s.a || p == s.old_end {
        Some(if after { s.new_end } else { s.a })
    } else {
        None
    }
}

impl Converted {
    /// Read the raw `params` of a `publishDiagnostics` (consumed, so no message is copied) and map its
    /// ranges against `snap`; `None` when they are not a `PublishDiagnosticsParams`.
    pub fn from_value(params: Opaque, snap: &ruse_core::DocumentSnapshot) -> Option<Converted> {
        let params: PublishDiagnosticsParams = serde_json::from_value(params.0).ok()?;
        let ranges: Vec<[u32; 4]> = params
            .diagnostics
            .iter()
            .map(|d| {
                let r = &d.range;
                [r.start.line, r.start.character, r.end.line, r.end.character]
            })
            .collect();
        let at = map_ranges(&LineStarts::new(snap), ranges.iter());
        let diags = params
            .diagnostics
            .into_iter()
            .zip(at)
            .map(|(d, (start, end))| Diag {
                start,
                end,
                severity: Severity::from_lsp(d.severity),
                message: d.message.into(),
            })
            .collect();
        Some(Converted { diags, ranges })
    }

    /// Map every range again, against `snap`.
    pub fn remap(&mut self, snap: &ruse_core::DocumentSnapshot) {
        let at = map_ranges(&LineStarts::new(snap), self.ranges.iter());
        for (d, (start, end)) in self.diags.iter_mut().zip(at) {
            (d.start, d.end) = (start, end);
        }
    }

    /// The cost of [`Converted::remap`] against `snap`, in bytes read (#2253): each line a position is
    /// on, whole and once (the sorted walk decodes a line at most to its end, #2354), plus
    /// [`POSITION_COST`] per position. `O(N log N)` from its line starts. The `lsp_dispatch` bench's
    /// `remap/*` cases measure both terms.
    pub fn remap_cost(&self, snap: &ruse_core::DocumentSnapshot) -> usize {
        ranges_cost(snap, self.ranges.iter())
    }

    /// Carry the set, mapped against `from`, to `to`, a later text of the same buffer (#2355): each
    /// diagnostic's bytes go through the edit that took `from` to `to`, as its anchors would have (start
    /// [`ruse_core::Bias::After`], end [`ruse_core::Bias::Before`]: `diag_store.rs`), so a line typed
    /// above while the set was converted moves it with its text, as nvim's extmarks follow the edits made
    /// after its handler ran.
    ///
    /// The change is read from the two texts: their common prefix and suffix, one span, widened only to
    /// character boundaries (`sync::raw_span`; not to the line rules the ranged `didChange` keeps, which
    /// scan the lines it touches), so no position is carried into a character. A diagnostic outside the
    /// span is carried through it, so text equal in both texts counts as unchanged (a deletion undone
    /// during the conversion keeps its diagnostic). One with an end strictly inside the span (text between
    /// two edits far apart, or text a change replaced) is replayed through `edits`, the edits since `from`
    /// read with `to` (RFC-0051, `Document::edits_since`), edit after edit as its anchors would be, and
    /// dropped when they drop it; with none kept (`None`), it is mapped again from its published range
    /// against `to`, as before. One whose non-empty range the change replaced whole is dropped, and so is
    /// a point whose character went (the span `model::point_span` gives it), as the store drops them.
    pub fn carry(
        &mut self,
        from: &ruse_core::DocumentSnapshot,
        to: &ruse_core::DocumentSnapshot,
        edits: Option<&EditsSince>,
    ) {
        self.carry_inner(from, to, edits, None);
    }

    /// [`Converted::carry`] on the loop, within `budget` (in [`Converted::remap_cost`] bytes): the diff,
    /// [`POSITION_COST`] per diagnostic carried, [`POSITION_COST`] per list per diagnostic replayed and the
    /// remap of the rest are charged against it (a point's span comes from the line index: no line is
    /// scanned for it). Over it, the set is left as it is and `false` returned. The diff is checked against
    /// the budget first, from the longer text's length; when it ran and the rest is over, it is charged all
    /// the same.
    pub fn carry_within(
        &mut self,
        from: &ruse_core::DocumentSnapshot,
        to: &ruse_core::DocumentSnapshot,
        edits: Option<&EditsSince>,
        budget: &mut usize,
    ) -> bool {
        self.carry_inner(from, to, edits, Some(budget))
    }

    /// Replay the whole set, mapped against `from`, through `edits` to `to` (RFC-0051 Q7), within `budget`:
    /// [`POSITION_COST`] per diagnostic per list, no text read. It is the loop's carry for a text too large
    /// to diff within the budget, where mapping again by published position would put a diagnostic between
    /// two edits a line off. A deletion undone during the conversion drops its diagnostic here, as the
    /// store would, where the span keeps it. `false`, the set left as it is: over the budget, or `edits`
    /// are not the ones between `from` and `to` (a debug assertion).
    pub fn replay_within(
        &mut self,
        from: &ruse_core::DocumentSnapshot,
        to: &ruse_core::DocumentSnapshot,
        edits: &EditsSince,
        budget: &mut usize,
    ) -> bool {
        let Some(es) = edits_between(Some(edits), from, to) else {
            return false;
        };
        let cost = replay_cost_each(es) * self.diags.len();
        if cost > *budget {
            return false;
        }
        *budget -= cost;
        let carried = self
            .diags
            .iter()
            .map(|d| replay_diag(from, d.start, d.end, es))
            .collect();
        self.settle(carried, Vec::new());
        true
    }

    fn carry_inner(
        &mut self,
        from: &ruse_core::DocumentSnapshot,
        to: &ruse_core::DocumentSnapshot,
        edits: Option<&EditsSince>,
        budget: Option<&mut usize>,
    ) -> bool {
        let edits = edits_between(edits, from, to);
        let (old, new) = (from.bytes(), to.bytes());
        let diff = old.len().max(new.len()) / DIFF_BYTES_PER_COST;
        if budget.as_ref().is_some_and(|b| diff > **b) {
            return false;
        }
        let Some(span) = super::sync::raw_span(old, new) else {
            if let Some(b) = budget {
                *b -= diff;
            }
            return true; // the same text
        };
        let mut carried: Vec<Carried> = self
            .diags
            .iter()
            .map(|d| carry_diag(from, d.start, d.end, span))
            .collect();
        let inside_of = |carried: &[Carried]| {
            carried
                .iter()
                .zip(&self.ranges)
                .filter_map(|(c, r)| (*c == Carried::Inside).then_some(r))
                .collect::<Vec<_>>()
        };
        if let Some(b) = budget {
            let inside = carried.iter().filter(|c| **c == Carried::Inside).count();
            let moved = carried.len() - inside;
            let inside_cost = match edits {
                Some(es) => replay_cost_each(es) * inside,
                None => ranges_cost(to, inside_of(&carried).into_iter()),
            };
            // A point's span comes from the line index (`point_span`): no line is scanned for it.
            let cost = diff + inside_cost + POSITION_COST * moved;
            if cost > *b {
                *b -= diff; // spent
                return false;
            }
            *b -= cost;
        }
        if let Some(es) = edits {
            // RFC-0051: inside the span, edit after edit, as the anchors would have followed them.
            for (c, d) in carried.iter_mut().zip(&self.diags) {
                if *c == Carried::Inside {
                    *c = replay_diag(from, d.start, d.end, es);
                }
            }
        }
        let remapped = map_ranges(&LineStarts::new(to), inside_of(&carried).into_iter());
        self.settle(carried, remapped);
        true
    }

    /// Move each diagnostic where `carried` puts it (`Inside`: the next of `remapped`, its published range
    /// mapped again) and drop those it says are gone.
    fn settle(&mut self, carried: Vec<Carried>, remapped: Vec<(usize, usize)>) {
        let mut remapped = remapped.into_iter();
        let mut keep = Vec::with_capacity(carried.len());
        for (d, c) in self.diags.iter_mut().zip(carried) {
            let (start, end) = match c {
                Carried::At(start, end) => (start, end),
                Carried::Inside => remapped.next().unwrap_or((d.start, d.end)),
                Carried::Gone => {
                    keep.push(false);
                    continue;
                }
            };
            (d.start, d.end) = (start, end.max(start));
            keep.push(true);
        }
        if keep.contains(&false) {
            let mut k = keep.iter();
            self.diags.retain(|_| *k.next().unwrap_or(&true));
            let mut k = keep.iter();
            self.ranges.retain(|_| *k.next().unwrap_or(&true));
        }
    }

    /// The heap bytes this holds: its diagnostics, their messages and the published ranges.
    pub fn heap_bytes(&self) -> usize {
        self.diags.capacity() * std::mem::size_of::<Diag>()
            + self.diags.iter().map(|d| d.message.len()).sum::<usize>()
            + self.ranges.capacity() * std::mem::size_of::<[u32; 4]>()
    }

    /// The diagnostics.
    pub fn diags(&self) -> &[Diag] {
        &self.diags
    }

    /// The diagnostics, to store.
    pub fn into_diags(self) -> Vec<Diag> {
        self.diags
    }
}

// --- outgoing param builders (the JSON-RPC envelope is added by the client) ---

/// `initialize` params: announce the workspace root and the client capabilities. With `folders` (RFC-0045
/// R1) the client declares `workspace.workspaceFolders` and sends them; `None` (the `RUSE_LSP_ROOT=cwd`
/// kill-switch) sends neither, as before.
pub(in crate::lsp) fn initialize_params(
    root_uri: &str,
    folders: Option<&[super::roots::Folder]>,
) -> Value {
    let mut params = json!({
        "processId": std::process::id(),
        "rootUri": root_uri,
        "capabilities": client_capabilities(folders.is_some())
    });
    if let Some(folders) = folders {
        let list: Vec<Value> = folders.iter().map(super::roots::Folder::json).collect();
        params["workspaceFolders"] = Value::Array(list);
    }
    params
}

/// The LSP 3.17 `ClientCapabilities` ruse sends (#1014): exactly what the client handles, nothing more.
/// Servers gate features on these (rust-analyzer offers no code-action literals and no snippet items
/// without them), and over-claiming makes a server send shapes ruse drops. Each entry is grounded in the
/// code that handles it in the capability table of `docs/design/lsp.md` § "Client capabilities"; a feature
/// PR that starts handling a capability flips it here and in that table, and the pinning test
/// (`client_capabilities_are_pinned`) makes the change visible. `folders`: whether
/// `workspace.workspaceFolders` is declared (RFC-0045 R1; not under the `RUSE_LSP_ROOT=cwd` kill-switch).
pub(in crate::lsp) fn client_capabilities(folders: bool) -> Value {
    let mut caps = json!({
        // Positions are UTF-16 code units throughout (`sync::lsp_pos`, `LineStarts::lsp_pos_to_byte`);
        // the server's `positionEncoding` reply is not read, so only UTF-16 is offered.
        "general": { "positionEncodings": ["utf-16"] },
        "workspace": {
            // A server `workspace/applyEdit` is applied when it answers a command the user ran (#1937).
            "applyEdit": true,
            "workspaceEdit": {
                // `parse_workspace_edit` reads the versioned `documentChanges` form (#1927). Resource
                // operations (create/rename/delete) are parsed and checked but not applied yet (RFC-0048
                // slice 1), so `resourceOperations` is not claimed; each slice that applies a kind adds it
                // (R7).
                "documentChanges": true,
                // An edit with text only is checked whole, then applied whole or not at all; one with
                // resource operations is checked whole, then runs in order and stops at the first failure
                // (RFC-0048 R4). That is `textOnlyTransactional` (#2418, D-093).
                "failureHandling": "textOnlyTransactional"
            },
            "executeCommand": { "dynamicRegistration": false }
        },
        "textDocument": {
            // didOpen/didChange (ranged, RFC-0044)/didClose; no willSave, willSaveWaitUntil or didSave.
            "synchronization": {
                "dynamicRegistration": false,
                "willSave": false,
                "willSaveWaitUntil": false,
                "didSave": false
            },
            // Diagnostics keep range, severity and message; related information, tags, the document
            // version and `data` are not read.
            "publishDiagnostics": { "relatedInformation": false },
            "completion": {
                "dynamicRegistration": false,
                "completionItem": {
                    // `snippet::expand` renders a 3.17 snippet body (#785).
                    "snippetSupport": true,
                    // Only what may arrive late without harm. Resolve is lazy (on selection), and an
                    // accept waits a bounded time for the selected item's resolve in flight (#1018), so
                    // `additionalTextEdits` (an auto-import) may come with it. `detail` fills the pum's
                    // type column before any resolve. A resolved `command` is not run.
                    "resolveSupport": {
                        "properties": ["documentation", "additionalTextEdits"]
                    },
                    // Documentation is shown as text in the docs panel, not rendered Markdown.
                    "documentationFormat": ["plaintext"]
                },
                // `completion_params` says how the request was triggered (#1018).
                "contextSupport": true
            },
            // The hover panel shows the text as is.
            "hover": { "dynamicRegistration": false, "contentFormat": ["plaintext"] },
            // `parse_location` reads `LocationLink` (`targetUri`, `targetSelectionRange`).
            "definition": { "dynamicRegistration": false, "linkSupport": true },
            "references": { "dynamicRegistration": false },
            "formatting": { "dynamicRegistration": false },
            // No `textDocument/prepareRename` is sent.
            "rename": { "dynamicRegistration": false, "prepareSupport": false },
            // `parse_code_actions` takes `CodeAction` literals of any kind, with an inline edit and/or a
            // command. No `codeAction/resolve` is sent, so no `resolveSupport`/`dataSupport`; disabled
            // actions would be offered as live, so no `disabledSupport`.
            "codeAction": {
                "dynamicRegistration": false,
                "codeActionLiteralSupport": {
                    "codeActionKind": {
                        "valueSet": [
                            "",
                            "quickfix",
                            "refactor",
                            "refactor.extract",
                            "refactor.inline",
                            "refactor.rewrite",
                            "source",
                            "source.organizeImports",
                            "source.fixAll"
                        ]
                    }
                }
            }
        }
    });
    if folders {
        // The folder list lives on the client: it answers `workspace/workspaceFolders` and sends
        // `didChangeWorkspaceFolders` adds (RFC-0045 R1).
        caps["workspace"]["workspaceFolders"] = Value::Bool(true);
    }
    caps
}

/// `textDocument/didOpen` params.
pub(in crate::lsp) fn did_open_params(
    uri: &str,
    language_id: &str,
    version: i64,
    text: &str,
) -> Value {
    json!({
        "textDocument": {
            "uri": uri,
            "languageId": language_id,
            "version": version,
            "text": text
        }
    })
}

/// `textDocument/didChange` params — full-document sync (the whole new text as one change).
pub(in crate::lsp) fn did_change_params(uri: &str, version: i64, text: &str) -> Value {
    json!({
        "textDocument": { "uri": uri, "version": version },
        "contentChanges": [ { "text": text } ]
    })
}

/// `textDocument/didChange` params with one ranged change (RFC-0044): `start..end` (UTF-16 positions in the
/// text the server holds) replaced by `text`.
pub(in crate::lsp) fn did_change_range_params(
    uri: &str,
    version: i64,
    start: (u32, u32),
    end: (u32, u32),
    text: &str,
) -> Value {
    json!({
        "textDocument": { "uri": uri, "version": version },
        "contentChanges": [ {
            "range": {
                "start": { "line": start.0, "character": start.1 },
                "end": { "line": end.0, "character": end.1 }
            },
            "text": text
        } ]
    })
}

/// `textDocument/hover` and `textDocument/definition` share the `{ textDocument, position }` shape.
pub fn position_params(uri: &str, line: u32, character: u32) -> Opaque {
    Opaque(json!({
        "textDocument": { "uri": uri },
        "position": { "line": line, "character": character }
    }))
}

/// `textDocument/formatting` params: the document + the editor's indent options.
pub fn formatting_params(uri: &str, tab_size: u32, insert_spaces: bool) -> Opaque {
    Opaque(json!({
        "textDocument": { "uri": uri },
        "options": { "tabSize": tab_size, "insertSpaces": insert_spaces }
    }))
}

/// One parsed `TextEdit`: `((start_line, start_char), (end_line, end_char), newText)` in LSP UTF-16 positions.
pub type LspTextEdit = ((u32, u32), (u32, u32), String);

/// Parse a formatting response (a `TextEdit[]`) into [`LspTextEdit`]s the session maps to byte ranges. Null
/// / non-array → no edits. `None` when any edit is malformed ([`parse_edit_array`]): the batch is refused
/// whole, never applied without it (#2418).
pub fn parse_text_edits(result: &Opaque) -> Option<Vec<LspTextEdit>> {
    match result.0.as_array() {
        Some(arr) => parse_edit_array(arr),
        None => Some(Vec::new()),
    }
}

/// Parse a `TextEdit[]` JSON array into [`LspTextEdit`]s (shared by formatting and workspace edits): `None`
/// when any element lacks a `range` with two whole-number positions or a string `newText` (#2418). One
/// malformed edit makes the batch unreadable: applying the rest would leave a change the server never
/// meant.
fn parse_edit_array(arr: &[Value]) -> Option<Vec<LspTextEdit>> {
    arr.iter().map(parse_text_edit).collect()
}

/// One `TextEdit`, `None` when malformed.
fn parse_text_edit(e: &Value) -> Option<LspTextEdit> {
    let range = e.get("range")?;
    let s = range.get("start")?;
    let end = range.get("end")?;
    let text = e.get("newText")?.as_str()?.to_string();
    let pos = |p: &Value, k: &str| u32::try_from(p.get(k)?.as_u64()?).ok();
    Some((
        (pos(s, "line")?, pos(s, "character")?),
        (pos(end, "line")?, pos(end, "character")?),
        text,
    ))
}

/// `textDocument/rename` params: the symbol position + the new name.
pub fn rename_params(uri: &str, line: u32, character: u32, new_name: &str) -> Opaque {
    Opaque(json!({
        "textDocument": { "uri": uri },
        "position": { "line": line, "character": character },
        "newName": new_name
    }))
}

/// The document one `WorkspaceEdit` entry edits: its `uri` and the document `version` the server computed
/// the edits against (`documentChanges[].textDocument.version`; `None` for the `changes` map form or a
/// null version, which name no version).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditTarget {
    pub uri: String,
    pub version: Option<i64>,
}

/// The edits a `WorkspaceEdit` makes to one file: its [`EditTarget`] and the [`LspTextEdit`]s in that
/// document's UTF-16 positions.
pub type FileEdit = (EditTarget, Vec<LspTextEdit>);

/// One entry of a `WorkspaceEdit`, in the order the server sent it (LSP 3.17: `documentChanges` apply in
/// order): text edits to one document, or a resource operation with its options (RFC-0048 R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Text(FileEdit),
    Create {
        uri: String,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Rename {
        old: String,
        new: String,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Delete {
        uri: String,
        recursive: bool,
        ignore_if_not_exists: bool,
    },
    /// An entry with a `kind` that is none of the three, or a file operation without its URI(s): it can be
    /// neither applied nor skipped without breaking the order, so it declines the edit.
    Invalid {
        kind: String,
    },
    /// A text entry (no `kind`) that cannot be read: no `textDocument.uri`, `edits` not an array, or an
    /// edit in it malformed ([`parse_edit_array`]). Kept in its place, so the entries after it keep their
    /// wire index (`failedChange`, #2418), and it declines the edit. `uri` is the one it names, if any.
    Malformed {
        uri: Option<String>,
    },
}

impl Change {
    /// Whether this entry creates, renames or deletes a file (or is [`Change::Invalid`]).
    pub fn is_resource(&self) -> bool {
        !matches!(self, Change::Text(_) | Change::Malformed { .. })
    }
}

/// A parsed `WorkspaceEdit`, by how it is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceEdit {
    /// Text edits only, every entry in wire order (one with no edits included, so the index of each is the
    /// index the server sent): checked whole, then applied whole, or declined whole when any check fails
    /// (`textOnlyTransactional`, #2418).
    Text(Vec<FileEdit>),
    /// At least one resource operation: the ordered changes, checked whole before any is applied
    /// (RFC-0048 R3); any failure declines all of it.
    Resources(Vec<Change>),
    /// Text edits only, with the entry at `index` unreadable ([`Change::Malformed`]): declined whole
    /// (#2418).
    Malformed { index: usize, uri: Option<String> },
}

impl Default for WorkspaceEdit {
    fn default() -> WorkspaceEdit {
        WorkspaceEdit::Text(Vec::new())
    }
}

impl From<Vec<FileEdit>> for WorkspaceEdit {
    fn from(edit: Vec<FileEdit>) -> WorkspaceEdit {
        WorkspaceEdit::Text(edit)
    }
}

impl From<Vec<Change>> for WorkspaceEdit {
    /// A list with no resource operation takes the text path (RFC-0048 R1), unless an entry of it is
    /// malformed.
    fn from(changes: Vec<Change>) -> WorkspaceEdit {
        if changes.iter().any(Change::is_resource) {
            return WorkspaceEdit::Resources(changes);
        }
        let mut text = Vec::with_capacity(changes.len());
        for (index, change) in changes.into_iter().enumerate() {
            match change {
                Change::Text(edit) => text.push(edit),
                Change::Malformed { uri } => return WorkspaceEdit::Malformed { index, uri },
                _ => unreachable!("no resource operation: checked above"),
            }
        }
        WorkspaceEdit::Text(text)
    }
}

impl WorkspaceEdit {
    /// Whether it changes nothing: no entry with an edit (a malformed edit is something to decline).
    pub fn is_empty(&self) -> bool {
        match self {
            WorkspaceEdit::Text(edit) => edit.iter().all(|(_, e)| e.is_empty()),
            WorkspaceEdit::Resources(changes) => changes.is_empty(),
            WorkspaceEdit::Malformed { .. } => false,
        }
    }
}

/// Parse a `WorkspaceEdit` (a rename response) into its ordered [`Change`]s (RFC-0048 R1). Handles both
/// the `changes: { uri: TextEdit[] }` map (text only) and the `documentChanges` array, whose entries are
/// `{ textDocument: { uri, version }, edits }` or a `CreateFile`/`RenameFile`/`DeleteFile` with a `kind`,
/// keeping each text entry's version so the caller can decline one computed against a document state it no
/// longer has. Every entry keeps its place, one with no edits or one that cannot be read
/// ([`Change::Malformed`]) included, so an entry's index is the one the server sent (`failedChange`, #2418);
/// the `changes` map has no order, so its entries are in URI order (serde_json's map is a `BTreeMap` while its
/// `preserve_order` feature is off in the runtime graph, pinned by
/// `the_changes_map_is_taken_in_uri_order_whatever_the_wire_order`). `changeAnnotations` are ignored (no
/// `changeAnnotationSupport` is advertised). Empty / null → no changes.
pub fn parse_workspace_edit(result: &Opaque) -> Vec<Change> {
    parse_workspace_edit_value(&result.0)
}

/// [`parse_workspace_edit`] of a `WorkspaceEdit` inside a larger message.
fn parse_workspace_edit_value(result: &Value) -> Vec<Change> {
    if let Some(dcs) = result.get("documentChanges").and_then(Value::as_array) {
        return dcs.iter().map(parse_document_change).collect();
    }
    if let Some(map) = result.get("changes").and_then(Value::as_object) {
        return map
            .iter()
            .map(|(uri, edits)| {
                let target = EditTarget {
                    uri: uri.clone(),
                    version: None,
                };
                text_change(target, edits)
            })
            .collect();
    }
    Vec::new()
}

/// A text entry for `target` with the `TextEdit[]` `edits`: [`Change::Malformed`] when they cannot be read.
fn text_change(target: EditTarget, edits: &Value) -> Change {
    match edits.as_array().and_then(|a| parse_edit_array(a)) {
        Some(edits) => Change::Text((target, edits)),
        None => Change::Malformed {
            uri: Some(target.uri),
        },
    }
}

/// One `documentChanges` entry: a text edit ([`Change::Malformed`] when it names no document or its edits
/// cannot be read) or a resource operation by its `kind`.
fn parse_document_change(dc: &Value) -> Change {
    let Some(kind) = dc.get("kind") else {
        let doc = dc.get("textDocument");
        let Some(uri) = doc.and_then(|d| d.get("uri")).and_then(Value::as_str) else {
            return Change::Malformed { uri: None };
        };
        let version = doc.and_then(|d| d.get("version")).and_then(Value::as_i64);
        let target = EditTarget {
            uri: uri.to_string(),
            version,
        };
        return text_change(target, dc.get("edits").unwrap_or(&Value::Null));
    };
    let uri = |k: &str| dc.get(k).and_then(Value::as_str).map(str::to_string);
    let opt = |k: &str| {
        dc.get("options")
            .and_then(|o| o.get(k))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let invalid = || Change::Invalid {
        kind: kind
            .as_str()
            .map_or_else(|| kind.to_string(), str::to_string),
    };
    match kind.as_str() {
        Some("create") => match uri("uri") {
            Some(uri) => Change::Create {
                uri,
                overwrite: opt("overwrite"),
                ignore_if_exists: opt("ignoreIfExists"),
            },
            None => invalid(),
        },
        Some("rename") => match (uri("oldUri"), uri("newUri")) {
            (Some(old), Some(new)) => Change::Rename {
                old,
                new,
                overwrite: opt("overwrite"),
                ignore_if_exists: opt("ignoreIfExists"),
            },
            _ => invalid(),
        },
        Some("delete") => match uri("uri") {
            Some(uri) => Change::Delete {
                uri,
                recursive: opt("recursive"),
                ignore_if_not_exists: opt("ignoreIfNotExists"),
            },
            None => invalid(),
        },
        _ => invalid(),
    }
}

/// `textDocument/completion` params: the position and the `context` saying how it was triggered (#1018,
/// [`Trigger`]).
pub fn completion_params(uri: &str, line: u32, character: u32, trigger: Trigger<'_>) -> Opaque {
    let mut params = position_params(uri, line, character);
    params.0["context"] = match trigger {
        Trigger::Char(c) => json!({ "triggerKind": 2, "triggerCharacter": c }),
        Trigger::Invoked => json!({ "triggerKind": 1 }),
        Trigger::Incomplete => json!({ "triggerKind": 3 }),
    };
    params
}

/// How a completion request was triggered (LSP `CompletionTriggerKind`), as its `context` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger<'a> {
    /// Invoked: `<C-x><C-o>` (1).
    Invoked,
    /// Typing one of the server's trigger characters (2, with the character, #1018).
    Char(&'a str),
    /// A key typed while the menu shows an incomplete list: asked again for the new prefix (3, #2362).
    Incomplete,
}

/// `textDocument/codeAction` params: a zero-width range at the cursor + the diagnostics overlapping it
/// (so the server offers their quickfixes, alongside cursor-position assists/refactors). `diagnostics` are
/// the LSP `Diagnostic`s the caller reconstructs from its normalized model.
pub fn code_action_params(
    uri: &str,
    line: u32,
    character: u32,
    diagnostics: &[ContextDiagnostic<'_>],
) -> Opaque {
    let diagnostics: Vec<Value> = diagnostics
        .iter()
        .map(|d| {
            let ((sl, sc), (el, ec)) = (d.start, d.end);
            json!({
                "range": {
                    "start": {"line": sl, "character": sc},
                    "end": {"line": el, "character": ec}
                },
                "severity": d.severity.to_lsp(),
                "message": d.message,
            })
        })
        .collect();
    Opaque(json!({
        "textDocument": { "uri": uri },
        "range": {
            "start": { "line": line, "character": character },
            "end": { "line": line, "character": character }
        },
        "context": { "diagnostics": diagnostics }
    }))
}

/// One diagnostic of a `textDocument/codeAction` request's context, rebuilt from the normalized model: its
/// range in LSP UTF-16 positions `(line, character)`, its severity and its message.
pub struct ContextDiagnostic<'a> {
    pub start: (u32, u32),
    pub end: (u32, u32),
    pub severity: Severity,
    pub message: &'a str,
}

/// `workspace/executeCommand` params for a code action's server command: its id and arguments.
pub fn execute_command_params(command: &str, arguments: &Opaque) -> Opaque {
    Opaque(json!({ "command": command, "arguments": arguments.0 }))
}

/// The result of a server `workspace/applyEdit`: applied, or `failure` says why it was declined whole.
pub fn apply_edit_result(failure: Option<&str>) -> Opaque {
    Opaque(match failure {
        None => json!({ "applied": true }),
        Some(r) => json!({ "applied": false, "failureReason": r }),
    })
}

/// The result of a server `workspace/applyEdit` declined whole because of its change at index
/// `failed_change` (RFC-0048 R4, #2418): the index the server sent (`documentChanges` order; the `changes`
/// map's URIs in order). LSP 3.17 sends `failedChange` with an advertised `failureHandling`, which is
/// `textOnlyTransactional` (D-093).
pub fn apply_edit_failed(reason: &str, failed_change: usize) -> Opaque {
    Opaque(json!({ "applied": false, "failureReason": reason, "failedChange": failed_change }))
}

/// The edit a server `workspace/applyEdit` request's `params` carry; none when they have no `edit`.
pub fn parse_apply_edit(params: &Opaque) -> WorkspaceEdit {
    params
        .0
        .get("edit")
        .map_or_else(WorkspaceEdit::default, |e| {
            parse_workspace_edit_value(e).into()
        })
}

/// One code action the picker shows/applies: its `title`, the inline `WorkspaceEdit` it makes, and/or a
/// server `command` (id + arguments) to run via `workspace/executeCommand` (whose effect returns as a
/// server `workspace/applyEdit`). An action has at least one of `edit`/`command`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeAction {
    pub title: String,
    /// Its inline edit. One with resource operations ([`WorkspaceEdit::Resources`]) is checked whole when
    /// picked (RFC-0048), and its command runs only if the edit applies.
    pub edit: WorkspaceEdit,
    /// `(command id, arguments)` when the action runs a server command ([`execute_command_params`]);
    /// `None` for a pure edit.
    pub command: Option<(String, Opaque)>,
}

/// Parse a `textDocument/codeAction` response (a `(Command | CodeAction)[]`) into actionable actions — those
/// with an inline `WorkspaceEdit` and/or a `command` (a bare `Command` object counts as command-only). An
/// action with NEITHER is dropped. Empty / null → none.
pub fn parse_code_actions(result: &Opaque) -> Vec<CodeAction> {
    let Some(arr) = result.0.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|a| {
            let title = a.get("title")?.as_str()?.to_string();
            let edit: WorkspaceEdit = a.get("edit").map_or_else(WorkspaceEdit::default, |e| {
                parse_workspace_edit_value(e).into()
            });
            // A CodeAction's `command` is an object; a bare `Command` action IS that object.
            let cmd_obj = a.get("command").filter(|c| c.is_object()).unwrap_or(a);
            let command = cmd_obj.get("command").and_then(Value::as_str).map(|id| {
                let args = cmd_obj
                    .get("arguments")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                (id.to_string(), Opaque(Value::Array(args)))
            });
            (!edit.is_empty() || command.is_some()).then_some(CodeAction {
                title,
                edit,
                command,
            })
        })
        .collect()
}

/// One completion candidate the pum shows/inserts: `label` (displayed), `insert` (text put into the buffer),
/// an optional `detail` (a type/signature shown dimmed on the right), plus the lazily-`resolve`d extras.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    /// The text to insert: for a snippet item (`snippet == true`) this is the raw LSP snippet BODY the
    /// accept path expands via [`super::snippet::expand`]; otherwise it is inserted literally.
    pub insert: String,
    pub detail: Option<String>,
    /// Whether `insert` is an LSP snippet body (`insertTextFormat == 2`) needing expansion.
    pub snippet: bool,
    /// Documentation text (with the item, or filled by `completionItem/resolve`): the docs panel beside
    /// the pum shows the selected item's (#1018).
    pub documentation: Option<String>,
    /// `additionalTextEdits`, e.g. an auto-import, applied with the insert on accept as one undo step
    /// (F-014). LSP 3.17 scopes them to the completed document: they never name another file. `None` when
    /// one cannot be read: the accept is then refused whole, never applied without it (#2560, D-093).
    pub additional: Option<Vec<LspTextEdit>>,
    /// The ORIGINAL server item JSON — the `completionItem/resolve` request param (carries `data`).
    pub raw: Opaque,
    /// Whether this item has already been resolved (so it is not resolved again).
    pub resolved: bool,
}

/// Parse a completion response into [`CompletionItem`]s. Accepts both a `CompletionList` (`{ items: [...] }`)
/// and a bare `CompletionItem[]`. Per item, the inserted text is `textEdit.newText` → `insertText` → `label`
/// (the edit's range is not used: accept replaces the typed identifier). For a snippet item
/// (`insertTextFormat == 2`) that text is the raw snippet body, flagged `snippet`, which the accept path
/// expands ([`super::snippet::expand`]). Null / empty → no items. Each item's JSON is moved into its
/// [`CompletionItem::raw`], not copied: the reply is read on the loop (#2252).
pub fn parse_completion(result: Opaque) -> Vec<CompletionItem> {
    parse_completion_list(result).items
}

/// A parsed completion reply: its items, and whether the server marked the list incomplete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionList {
    pub items: Vec<CompletionItem>,
    /// `CompletionList.isIncomplete`: typing more must ask the server again rather than filter these
    /// items (#2362). A bare `CompletionItem[]` is complete.
    pub incomplete: bool,
}

/// [`parse_completion`], keeping the list's `isIncomplete`.
pub fn parse_completion_list(result: Opaque) -> CompletionList {
    let (arr, incomplete) = match result.0 {
        Value::Object(mut list) => {
            let incomplete = list.get("isIncomplete").and_then(Value::as_bool) == Some(true);
            match list.remove("items") {
                Some(Value::Array(items)) => (items, incomplete),
                _ => {
                    return CompletionList {
                        items: Vec::new(),
                        incomplete,
                    }
                }
            }
        }
        Value::Array(arr) => (arr, false),
        _ => return CompletionList::default(),
    };
    let items = arr
        .into_iter()
        .filter_map(|it| {
            let label = it.get("label")?.as_str()?.to_string();
            let snippet = it.get("insertTextFormat").and_then(Value::as_u64) == Some(2);
            // Both formats resolve the insert text as textEdit.newText → insertText → label. For a snippet
            // the resolved text is the raw SNIPPET BODY (`${1:…}`) that the accept path expands; for a plain
            // item it is inserted literally.
            let insert = it
                .get("textEdit")
                .and_then(|te| te.get("newText"))
                .and_then(Value::as_str)
                .or_else(|| it.get("insertText").and_then(Value::as_str))
                .map_or_else(|| label.clone(), str::to_string);
            let detail = it.get("detail").and_then(Value::as_str).map(str::to_string);
            Some(CompletionItem {
                label,
                insert,
                detail,
                snippet,
                documentation: documentation_text(&it),
                additional: parse_additional_text_edits(&it),
                raw: Opaque(it),
                resolved: false,
            })
        })
        .collect();
    CompletionList { items, incomplete }
}

/// The documentation text of a completion/resolve item — `documentation` as a plain string or a
/// `MarkupContent { value }` (reusing [`markup_text`]). `None` when absent.
fn documentation_text(item: &Value) -> Option<String> {
    item.get("documentation").and_then(markup_text)
}

/// The `additionalTextEdits` of a completion/resolve item: a `TextEdit[]` in the completed document (LSP
/// 3.17 gives them no URI). Absent or null → none. `None` when the field is not an array or any edit in it
/// is malformed ([`parse_edit_array`]): the accept that would apply them is refused whole, as a formatting
/// reply or a workspace edit with one is (#2560, D-093), never applied without it.
pub(in crate::lsp) fn parse_additional_text_edits(item: &Value) -> Option<Vec<LspTextEdit>> {
    match item.get("additionalTextEdits") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(arr)) => parse_edit_array(arr),
        Some(_) => None,
    }
}

/// Whether `item` carries a `data` field — the signal that the server expects a `completionItem/resolve`
/// round-trip (F-014). Items without `data` are used as-is (the capability-absent fallback).
pub fn has_resolve_data(item: &CompletionItem) -> bool {
    item.raw.0.get("data").is_some()
}

/// Merge a `completionItem/resolve` RESULT into `item` in place: fill `detail` (when the result supplies one),
/// `documentation`, and `additionalTextEdits`; mark `resolved`. NEVER touches `insert`/`snippet` — the accept
/// path always uses the ORIGINAL insert, so resolve can't duplicate or change the inserted text (F-014). A
/// null / non-object result is a no-op beyond marking resolved (the fallback: keep the original item).
pub fn apply_resolve(item: &mut CompletionItem, resolved: &Opaque) {
    let resolved = &resolved.0;
    item.resolved = true;
    if !resolved.is_object() {
        return;
    }
    if let Some(d) = resolved.get("detail").and_then(Value::as_str) {
        item.detail = Some(d.to_string());
    }
    if let Some(doc) = documentation_text(resolved) {
        item.documentation = Some(doc);
    }
    // A resolve that sends none keeps the item's own; one with an unreadable edit makes the item's
    // edits unreadable (#2560).
    match parse_additional_text_edits(resolved) {
        Some(extra) if extra.is_empty() => {}
        extra => item.additional = extra,
    }
}

/// The display lines of a hover response, or `None` when the server has nothing. Handles `contents` as a
/// plain string, a `MarkedString`/`MarkupContent` object (`{value}`), or an array of either.
pub fn parse_hover(result: &Opaque) -> Option<Vec<String>> {
    let text = markup_text(result.0.get("contents")?)?;
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    (!lines.is_empty()).then_some(lines)
}

fn markup_text(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    if let Some(o) = v.as_object() {
        return o.get("value").and_then(Value::as_str).map(str::to_string);
    }
    if let Some(arr) = v.as_array() {
        let parts: Vec<String> = arr.iter().filter_map(markup_text).collect();
        return (!parts.is_empty()).then(|| parts.join("\n"));
    }
    None
}

/// The `(uri, line, character)` of one `Location`/`LocationLink` — reading `uri`/`targetUri` +
/// `range`/`targetSelectionRange`/`targetRange`, taking the range START. `None` if the shape is unexpected.
fn parse_location(loc: &Value) -> Option<(String, u32, u32)> {
    let uri = loc
        .get("uri")
        .or_else(|| loc.get("targetUri"))
        .and_then(Value::as_str)?
        .to_string();
    let range = loc
        .get("range")
        .or_else(|| loc.get("targetSelectionRange"))
        .or_else(|| loc.get("targetRange"))?;
    let start = range.get("start")?;
    let line = start.get("line")?.as_u64()? as u32;
    let character = start.get("character")?.as_u64()? as u32;
    Some((uri, line, character))
}

/// The `(uri, line, character)` of a definition response — the first of a `Location`, a `Location[]`, or a
/// `LocationLink[]`. `None` if empty.
pub fn parse_definition(result: &Opaque) -> Option<(String, u32, u32)> {
    parse_locations(result).into_iter().next()
}

/// EVERY `(uri, line, character)` of a references/definition response — each `Location`/`LocationLink` in
/// the array, or a single bare `Location`. Empty/null → no locations. Used by `textDocument/references`.
pub fn parse_locations(result: &Opaque) -> Vec<(String, u32, u32)> {
    let result = &result.0;
    if let Some(arr) = result.as_array() {
        arr.iter().filter_map(parse_location).collect()
    } else {
        parse_location(result).into_iter().collect()
    }
}

/// `textDocument/references` params: the symbol position + whether to include its declaration.
pub fn references_params(
    uri: &str,
    line: u32,
    character: u32,
    include_declaration: bool,
) -> Opaque {
    Opaque(json!({
        "textDocument": { "uri": uri },
        "position": { "line": line, "character": character },
        "context": { "includeDeclaration": include_declaration }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The parsers read a reply as the coordinator hands it over: an `Opaque`.
    fn parse_hover(v: &Value) -> Option<Vec<String>> {
        super::parse_hover(&Opaque(v.clone()))
    }
    fn parse_definition(v: &Value) -> Option<(String, u32, u32)> {
        super::parse_definition(&Opaque(v.clone()))
    }
    fn parse_locations(v: &Value) -> Vec<(String, u32, u32)> {
        super::parse_locations(&Opaque(v.clone()))
    }
    fn parse_text_edits(v: &Value) -> Option<Vec<LspTextEdit>> {
        super::parse_text_edits(&Opaque(v.clone()))
    }
    fn parse_workspace_edit(v: &Value) -> Vec<Change> {
        super::parse_workspace_edit(&Opaque(v.clone()))
    }
    /// The text entries of a parse that has no resource operation.
    fn text_only(v: &Value) -> Vec<FileEdit> {
        match WorkspaceEdit::from(parse_workspace_edit(v)) {
            WorkspaceEdit::Text(edit) => edit,
            other => panic!("not text only: {other:?}"),
        }
    }
    fn parse_code_actions(v: &Value) -> Vec<CodeAction> {
        super::parse_code_actions(&Opaque(v.clone()))
    }
    fn parse_completion(v: Value) -> Vec<CompletionItem> {
        super::parse_completion(Opaque(v))
    }
    fn apply_resolve(item: &mut CompletionItem, v: &Value) {
        super::apply_resolve(item, &Opaque(v.clone()))
    }

    /// #1014: the advertised `ClientCapabilities`, pinned whole. A change here is a claim about what the
    /// client handles: update the table in `docs/design/lsp.md` § "Client capabilities" with it.
    #[test]
    fn client_capabilities_are_pinned() {
        let pinned = r#"{
          "general": {"positionEncodings": ["utf-16"]},
          "workspace": {
            "applyEdit": true,
            "workspaceEdit": {"documentChanges": true, "failureHandling": "textOnlyTransactional"},
            "executeCommand": {"dynamicRegistration": false}
          },
          "textDocument": {
            "synchronization": {"dynamicRegistration": false, "willSave": false,
                                "willSaveWaitUntil": false, "didSave": false},
            "publishDiagnostics": {"relatedInformation": false},
            "completion": {"dynamicRegistration": false, "completionItem": {
              "snippetSupport": true,
              "resolveSupport": {"properties": ["documentation", "additionalTextEdits"]},
              "documentationFormat": ["plaintext"]
            }, "contextSupport": true},
            "hover": {"dynamicRegistration": false, "contentFormat": ["plaintext"]},
            "definition": {"dynamicRegistration": false, "linkSupport": true},
            "references": {"dynamicRegistration": false},
            "formatting": {"dynamicRegistration": false},
            "rename": {"dynamicRegistration": false, "prepareSupport": false},
            "codeAction": {"dynamicRegistration": false, "codeActionLiteralSupport": {"codeActionKind": {
              "valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                           "refactor.rewrite", "source", "source.organizeImports", "source.fixAll"]
            }}}
          }
        }"#;
        let mut pinned: Value = serde_json::from_str(pinned).unwrap();
        assert_eq!(client_capabilities(false), pinned);
        let init = initialize_params("file:///w", None);
        assert_eq!(init["capabilities"], pinned);
        assert_eq!(init["rootUri"], "file:///w");
        assert!(init.get("workspaceFolders").is_none(), "{init}");
        // RFC-0045 R1: with folders, the capability and the list.
        pinned["workspace"]["workspaceFolders"] = json!(true);
        assert_eq!(client_capabilities(true), pinned);
        let w = super::super::roots::Folder::new(std::path::PathBuf::from("/w"));
        let init = initialize_params("file:///w", Some(std::slice::from_ref(&w)));
        assert_eq!(init["capabilities"], pinned);
        assert_eq!(
            init["workspaceFolders"],
            json!([{"uri": super::super::path_to_uri(w.path()), "name": "w"}])
        );
    }

    /// #1018: a completion request says how it was triggered, as nvim's does: invoked (1), by typing the
    /// server's trigger character (2, with the character), or again for an incomplete list (3, #2362).
    #[test]
    fn completion_params_carry_the_trigger_context() {
        let invoked = completion_params("file:///a.rs", 2, 6, Trigger::Invoked);
        assert_eq!(invoked["position"], json!({"line": 2, "character": 6}));
        assert_eq!(invoked["context"], json!({"triggerKind": 1}));
        let typed = completion_params("file:///a.rs", 0, 4, Trigger::Char("::"));
        assert_eq!(
            typed["context"],
            json!({"triggerKind": 2, "triggerCharacter": "::"})
        );
        // #2362: a key typed over an incomplete list asks again, as nvim's `TriggerForIncompleteCompletions`.
        let again = completion_params("file:///a.rs", 0, 5, Trigger::Incomplete);
        assert_eq!(again["context"], json!({"triggerKind": 3}));
    }

    /// #1014: each property advertised in `completionItem.resolveSupport` is one `apply_resolve` merges and
    /// one that may arrive late: `additionalTextEdits`, since an accept waits for the selected item's
    /// resolve in flight (#1018), but never `detail` (the pum's type column would stay empty until
    /// resolved). The insert text is left alone.
    #[test]
    fn completion_resolve_support_matches_apply_resolve() {
        let caps = client_capabilities(true);
        let props: Vec<&str> = caps["textDocument"]["completion"]["completionItem"]
            ["resolveSupport"]["properties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        assert!(props.contains(&"additionalTextEdits") && !props.contains(&"detail"));
        let mut item = parse_completion(json!([{"label": "HashMap", "data": 1}]))
            .pop()
            .unwrap();
        let mut resolved = serde_json::Map::new();
        for p in &props {
            let v = match *p {
                "documentation" => json!({"kind": "plaintext", "value": "A hash map."}),
                "additionalTextEdits" => json!([{"newText": "use std::collections::HashMap;\n",
                    "range": {"start": {"line": 0, "character": 0},
                              "end": {"line": 0, "character": 0}}}]),
                other => {
                    panic!("advertised resolve property {other} is not merged by apply_resolve")
                }
            };
            resolved.insert((*p).to_string(), v);
        }
        apply_resolve(&mut item, &Value::Object(resolved));
        assert_eq!(item.documentation.as_deref(), Some("A hash map."));
        assert_eq!(item.additional.as_ref().map(Vec::len), Some(1));
        assert_eq!(item.insert, "HashMap");
    }

    /// RFC-0048 R1: the `documentChanges` entries are kept in order, text and resource operations alike,
    /// with each operation's options (absent = false); an unknown `kind`, or an operation without its URI,
    /// is [`Change::Invalid`]; an edit with any of them is [`WorkspaceEdit::Resources`], one without stays
    /// on the text path; a code action carrying one stays listed with it.
    #[test]
    fn workspace_edit_resource_operations_are_parsed_in_order() {
        let te = json!({"range": {"start": {"line": 0, "character": 0},
                                   "end": {"line": 0, "character": 0}}, "newText": "mod m;\n"});
        // rust-analyzer 1.99.0's measured module rename: the text edit, then the rename.
        let mixed = json!({"documentChanges": [
            {"textDocument": {"uri": "file:///a.rs", "version": 1}, "edits": [te]},
            {"kind": "rename", "oldUri": "file:///foo.rs", "newUri": "file:///bar.rs"},
            {"kind": "create", "uri": "file:///m.rs", "options": {"ignoreIfExists": true}},
            {"kind": "delete", "uri": "file:///d", "options": {"recursive": true, "ignoreIfNotExists": true}},
            {"kind": "rename", "oldUri": "file:///x.rs", "newUri": "file:///y.rs",
             "options": {"overwrite": true}, "annotationId": "a"},
            {"kind": "chmod", "uri": "file:///m.rs"},
            {"kind": "create"}
        ]});
        let parsed = parse_workspace_edit(&mixed);
        assert_eq!(parsed.len(), 7);
        let text = || {
            let at = EditTarget {
                uri: "file:///a.rs".into(),
                version: Some(1),
            };
            Change::Text((at, vec![((0, 0), (0, 0), "mod m;\n".to_string())]))
        };
        assert_eq!(
            parsed,
            vec![
                text(),
                Change::Rename {
                    old: "file:///foo.rs".into(),
                    new: "file:///bar.rs".into(),
                    overwrite: false,
                    ignore_if_exists: false
                },
                Change::Create {
                    uri: "file:///m.rs".into(),
                    overwrite: false,
                    ignore_if_exists: true
                },
                Change::Delete {
                    uri: "file:///d".into(),
                    recursive: true,
                    ignore_if_not_exists: true
                },
                Change::Rename {
                    old: "file:///x.rs".into(),
                    new: "file:///y.rs".into(),
                    overwrite: true,
                    ignore_if_exists: false
                },
                Change::Invalid {
                    kind: "chmod".into()
                },
                Change::Invalid {
                    kind: "create".into()
                },
            ]
        );
        assert!(matches!(
            WorkspaceEdit::from(parsed),
            WorkspaceEdit::Resources(c) if c.len() == 7
        ));
        let only_text = json!({"documentChanges": [
            {"textDocument": {"uri": "file:///a.rs", "version": 1}, "edits": [te]}
        ]});
        assert_eq!(text_only(&only_text).len(), 1, "no resource op: text path");
        let actions = parse_code_actions(&json!([
            {"title": "Create module", "edit": {"documentChanges": [{"kind": "create", "uri": "file:///m.rs"}]}},
            {"title": "Fix", "edit": {"changes": {"file:///a.rs": [te]}}}
        ]));
        assert_eq!(actions.len(), 2);
        assert!(matches!(&actions[0].edit, WorkspaceEdit::Resources(c) if c.len() == 1));
        assert!(matches!(&actions[1].edit, WorkspaceEdit::Text(e) if e.len() == 1));
        // A server `applyEdit` with one, and the reply naming the failing change.
        let params =
            Opaque(json!({"edit": {"documentChanges": [{"kind": "delete", "uri": "file:///d"}]}}));
        assert!(matches!(
            parse_apply_edit(&params),
            WorkspaceEdit::Resources(_)
        ));
        assert_eq!(
            apply_edit_failed("why", 2).0,
            json!({"applied": false, "failureReason": "why", "failedChange": 2})
        );
    }

    #[test]
    fn parses_publish_diagnostics_into_byte_ranges() {
        let bytes = b"fn main() {\n    let x = 1\n}\n"; // missing ';' on line 1
        let raw = json!({
            "uri": "file:///x.rs",
            "diagnostics": [{
                "range": { "start": {"line": 1, "character": 13}, "end": {"line": 1, "character": 13} },
                "severity": 1,
                "message": "expected `;`"
            }]
        });
        let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, &bytes[..]).snapshot();
        let conv = Converted::from_value(raw.into(), &snap).unwrap();
        let diags = conv.diags();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Error);
        assert_eq!(&*diags[0].message, "expected `;`");
        // line 1 col 13 = end of "    let x = 1" (13 chars) → the byte just past the '1'.
        let line1 = bytes.iter().position(|&c| c == b'\n').unwrap() + 1;
        assert_eq!(diags[0].start, line1 + 13);
    }

    /// #2354: diagnostics out of order, several on one line, map as one by one; the remap costs each
    /// line its positions are on once, not once per position.
    #[test]
    fn a_set_maps_in_one_walk_and_charges_each_line_once() {
        let bytes = "abcdefgh\n😀xyz\n".as_bytes();
        let at = |l: u32, c: u32| json!({"line": l, "character": c});
        let d = |s: Value, e: Value| json!({"range": {"start": s, "end": e}, "message": "m"});
        let raw = json!({"uri": "file:///x.rs", "diagnostics": [
            d(at(1, 2), at(1, 4)),
            d(at(0, 6), at(0, 2)), // an end before its start: an empty range at the start
            d(at(0, 1), at(1, 1)), // mid-surrogate: past the emoji
            d(at(0, 3), at(9, 0)), // past the last line: the end of the text
        ]});
        let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, bytes).snapshot();
        let mut conv = Converted::from_value(raw.into(), &snap).unwrap();
        let ranges = |c: &Converted| -> Vec<(usize, usize)> {
            c.diags().iter().map(|d| (d.start, d.end)).collect()
        };
        assert_eq!(ranges(&conv), [(13, 15), (6, 6), (1, 13), (3, 17)]);
        conv.remap(&snap);
        assert_eq!(ranges(&conv), [(13, 15), (6, 6), (1, 13), (3, 17)]);
        // Lines 0 (9 bytes) and 1 (8 bytes) once each; line 9 is past the end: 0. Eight positions.
        assert_eq!(conv.remap_cost(&snap), 9 + 8 + 8 * POSITION_COST);
    }

    /// #2355: a carry on the loop charges the diff, one position per diagnostic carried and the remap
    /// of those inside the edit; over the budget it leaves the set as it was.
    #[test]
    fn a_carry_within_a_budget_charges_what_it_does() {
        let doc = |b: &[u8]| ruse_core::Document::new(ruse_core::DocumentId::FIRST, b).snapshot();
        let from = doc(b"aa\nbb\ncc\ndd\n");
        let to = doc(b"aa\n//\nbb\ncc\nXdd\n");
        let at = |l: u32, c: u32| json!({"line": l, "character": c});
        let d = |l: u32| json!({"range": {"start": at(l, 0), "end": at(l, 2)}, "message": "m"});
        let raw = json!({"uri": "file:///x.rs", "diagnostics": [d(0), d(2), d(3)]});
        let set = Converted::from_value(raw.into(), &from).unwrap();
        // The diff: the longer text's 16 bytes / 8. Two carried, one (line 2) remapped: its 3-byte line,
        // two positions.
        let diff = 16 / DIFF_BYTES_PER_COST;
        let cost = diff + 2 * POSITION_COST + (3 + 2 * POSITION_COST);
        let mut short = cost - 1;
        let mut over = set.clone();
        assert!(!over.carry_within(&from, &to, None, &mut short));
        assert_eq!(over, set, "left as it was");
        assert_eq!(short, cost - 1 - diff, "the diff ran: charged");
        let mut none = 0;
        assert!(!over.carry_within(&from, &to, None, &mut none));
        assert_eq!(none, 0, "no room for the diff: not run");
        let mut budget = cost + 5;
        let mut within = set.clone();
        assert!(within.carry_within(&from, &to, None, &mut budget));
        assert_eq!(budget, 5);
        let mut free = set.clone();
        free.carry(&from, &to, None);
        assert_eq!(within, free);
        let ranges: Vec<(usize, usize)> = free.diags().iter().map(|d| (d.start, d.end)).collect();
        assert_eq!(ranges, [(0, 2), (6, 8), (13, 15)]);
        // The same text: only the diff is charged, and nothing moves.
        let mut budget = 100;
        let mut same = set.clone();
        assert!(same.carry_within(&from, &from, None, &mut budget));
        assert_eq!((same, budget), (set, 100 - 12 / DIFF_BYTES_PER_COST));
    }

    /// A document on `text`, a snapshot of it, then `txns` applied (each a list of `(at, delete, insert)`):
    /// the snapshot before, the one after and the edits since, read together.
    fn edited(
        text: &[u8],
        txns: &[&[(usize, usize, &str)]],
    ) -> (
        ruse_core::DocumentSnapshot,
        ruse_core::DocumentSnapshot,
        EditsSince,
    ) {
        use ruse_core::{Document, DocumentId, Edit, EditList, Transaction, TransactionOrigin};
        let mut doc = Document::new(DocumentId::FIRST, text);
        let from = doc.snapshot();
        for txn in txns {
            let edits = txn
                .iter()
                .map(|&(at, del, ins)| Edit::replace(BytePos(at), del, ins.as_bytes().to_vec()))
                .collect();
            let list = EditList::new(edits).expect("sorted, apart");
            let txn = Transaction::new(doc.revision(), list, TransactionOrigin::UserInput);
            doc.apply(txn).expect("in range");
        }
        let es = doc.edits_since(from.revision()).expect("kept");
        (from, doc.snapshot(), es)
    }

    /// An LSP range: (line, character) to (line, character).
    type Range = ((u32, u32), (u32, u32));

    /// A set of the ranges `at` converted against `snap`.
    fn set_of(snap: &ruse_core::DocumentSnapshot, at: &[Range]) -> Converted {
        let pos = |(l, c): (u32, u32)| json!({"line": l, "character": c});
        let diags: Vec<Value> = at
            .iter()
            .map(|&(s, e)| json!({"range": {"start": pos(s), "end": pos(e)}, "message": "m"}))
            .collect();
        let raw = json!({"uri": "file:///x.rs", "diagnostics": diags});
        Converted::from_value(raw.into(), snap).unwrap()
    }

    fn spans(c: &Converted) -> Vec<(usize, usize)> {
        c.diags().iter().map(|d| (d.start, d.end)).collect()
    }

    /// RFC-0051: with the edits since, a diagnostic inside the span is replayed through each of them by
    /// the store's rule (start `Bias::After`, end `Bias::Before`, a point over its character); outside
    /// the span it is carried through the span, as with none. With none (`None`), one inside is mapped
    /// again from its published range, not left where it was.
    #[test]
    fn a_carry_replays_the_edits_inside_the_span_only() {
        // "////" typed above everything, then "X" at the start of "ee" (P2, a longer line typed).
        let (from, to, es) = edited(
            b"aa\nbb\ncc\ndd\nee\n",
            &[&[(0, 0, "////\n")], &[(17, 0, "X")]],
        );
        assert_eq!(to.bytes(), b"////\naa\nbb\ncc\ndd\nXee\n");
        let at = [
            ((0, 0), (0, 2)), // "aa", at the start of the first edit: it moves past it
            ((2, 0), (2, 2)), // "cc", between the edits
            ((2, 1), (2, 1)), // a point before the second "c"
            ((4, 0), (4, 2)), // "ee", outside the span
        ];
        let set = set_of(&from, &at);
        let mut with = set.clone();
        with.carry(&from, &to, Some(&es));
        assert_eq!(spans(&with), [(5, 7), (11, 13), (12, 12), (18, 20)]);
        // With none kept: the ones inside are mapped again by line ("aa" onto "////", "cc" onto "bb").
        let mut without = set.clone();
        without.carry(&from, &to, None);
        assert_eq!(spans(&without), [(0, 2), (8, 10), (9, 9), (18, 20)]);
        // Within a budget: the diff (the longer text's 21 bytes / 8), one position for the one outside,
        // one per list for each of the three replayed.
        let cost = 21 / DIFF_BYTES_PER_COST + POSITION_COST + 3 * 2 * POSITION_COST;
        let mut budget = cost;
        let mut within = set.clone();
        assert!(within.carry_within(&from, &to, Some(&es), &mut budget));
        assert_eq!((budget, &within), (0, &with));
        let mut short = cost - 1;
        let mut over = set.clone();
        assert!(!over.carry_within(&from, &to, Some(&es), &mut short));
        assert_eq!(over, set, "left as it was");

        // P4 (`dd` on "aa", `u`): the texts are equal, so nothing is replayed and "aa" stays, where the
        // replay alone drops it (its text deleted, then restored).
        let (from, to, es) = edited(b"aa\nbb\n", &[&[(0, 3, "")], &[(0, 0, "aa\n")]]);
        let set = set_of(&from, &[((0, 0), (0, 2))]);
        let mut kept = set.clone();
        kept.carry(&from, &to, Some(&es));
        assert_eq!(spans(&kept), [(0, 2)]);
        let mut replayed = set.clone();
        let mut budget = usize::MAX;
        assert!(replayed.replay_within(&from, &to, &es, &mut budget));
        assert!(replayed.diags().is_empty(), "the whole-set replay drops it");
    }

    /// RFC-0051 Q7: the whole-set replay charges one position per diagnostic per list and reads no text;
    /// a point with nothing to cover (the end of the text after a line break) goes when deleted text
    /// surrounded it, as its `AnchorPolicy::Invalidate` anchors do.
    #[test]
    fn the_whole_set_replay_charges_per_list_and_invalidates_a_bare_point() {
        // "bc" typed at the end, then "\nbc" deleted: the point at the end was strictly inside it.
        let (from, to, es) = edited(b"a\n", &[&[(2, 0, "bc")], &[(1, 3, "")]]);
        assert_eq!(to.bytes(), b"a");
        let set = set_of(&from, &[((1, 0), (1, 0)), ((0, 0), (0, 1))]);
        assert_eq!(spans(&set), [(2, 2), (0, 1)]);
        let mut budget = 2 * 2 * POSITION_COST;
        let mut short = budget - 1;
        let mut over = set.clone();
        assert!(!over.replay_within(&from, &to, &es, &mut short));
        assert_eq!(
            (&over, short),
            (&set, budget - 1),
            "left as it was, nothing charged"
        );
        let mut replayed = set.clone();
        assert!(replayed.replay_within(&from, &to, &es, &mut budget));
        assert_eq!(budget, 0);
        assert_eq!(spans(&replayed), [(0, 1)]);
    }

    /// RFC-0051's target rule: edits that are not the ones between the two texts (read before a later
    /// target, or for another base) are a bug at the site that read them: a debug assertion.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "read for a carry")]
    fn edits_read_for_another_target_are_a_debug_assertion() {
        let (from, _, es) = edited(b"aa\nbb\n", &[&[(0, 0, "x")]]);
        let (_, to, _) = edited(b"aa\nbb\n", &[&[(0, 0, "x")], &[(0, 0, "y")]]);
        let mut set = set_of(&from, &[((1, 0), (1, 2))]);
        set.carry(&from, &to, Some(&es));
    }

    /// RFC-0051's target rule, in a release build: edits that are not the ones between the two texts are
    /// not replayed; the carry falls back to the span, as with none kept.
    #[test]
    #[cfg(not(debug_assertions))]
    fn edits_read_for_another_target_fall_back_to_the_span() {
        let (from, _, es) = edited(b"aa\nbb\ncc\n", &[&[(0, 0, "x")]]);
        let (_, to, _) = edited(b"aa\nbb\ncc\n", &[&[(0, 0, "//\n")], &[(10, 0, "X")]]);
        let set = set_of(&from, &[((1, 0), (1, 2))]);
        let (mut stale, mut none) = (set.clone(), set);
        stale.carry(&from, &to, Some(&es));
        none.carry(&from, &to, None);
        assert_eq!(stale, none);
        let mut budget = usize::MAX;
        assert!(!stale.replay_within(&from, &to, &es, &mut budget));
    }

    proptest::proptest! {
        #![proptest_config(crate::test_cases(256))]

        /// RFC-0051, no regression: with the edits since, every diagnostic outside the span is carried
        /// exactly as the span alone carries it, and with none (`None`) every diagnostic is; whatever is
        /// replayed lands within the text.
        #[test]
        fn outside_the_span_a_carry_with_edits_is_the_span_carry(
            init in proptest::collection::vec(proptest::sample::select(b"ab\n".to_vec()), 0..24),
            txns in proptest::collection::vec(
                (proptest::prelude::any::<usize>(), 0usize..4,
                 proptest::collection::vec(proptest::sample::select(b"x\n".to_vec()), 0..3)),
                1..5),
            at in proptest::collection::vec((0u32..8, 0u32..4, 0u32..8, 0u32..4), 1..6),
        ) {
            use ruse_core::{Document, DocumentId, Edit, EditList, Transaction, TransactionOrigin};
            let mut doc = Document::new(DocumentId::FIRST, init);
            let from = doc.snapshot();
            for (p, d, ins) in txns {
                let len = doc.len();
                let p = p % (len + 1);
                let list = EditList::new(vec![Edit::replace(BytePos(p), d.min(len - p), ins)])
                    .expect("one edit");
                doc.apply(Transaction::new(doc.revision(), list, TransactionOrigin::UserInput))
                    .expect("in range");
            }
            let to = doc.snapshot();
            let es = doc.edits_since(from.revision()).expect("kept");
            let span = super::super::sync::raw_span(from.bytes(), to.bytes());
            for (sl, sc, el, ec) in at {
                let (s, e) = if (sl, sc) <= (el, ec) { ((sl, sc), (el, ec)) } else { ((el, ec), (sl, sc)) };
                let set = set_of(&from, &[(s, e)]);
                let d = &set.diags()[0];
                let outside = span.is_none_or(|sp| carry_diag(&from, d.start, d.end, sp) != Carried::Inside);
                let (mut with, mut without) = (set.clone(), set.clone());
                with.carry(&from, &to, Some(&es));
                without.carry(&from, &to, None);
                if outside {
                    proptest::prop_assert_eq!(&with, &without);
                }
                for d in with.diags() {
                    proptest::prop_assert!(d.start <= d.end && d.end <= to.bytes().len());
                }
            }
        }
    }

    /// Carry the ranges `at` (line, start character, end character on that line) published against
    /// `from` to `to`, and read the bytes they land on (`None`: dropped).
    fn carried(from: &[u8], to: &[u8], at: &[(u32, u32, u32)]) -> Vec<(usize, usize)> {
        let doc = |b: &[u8]| ruse_core::Document::new(ruse_core::DocumentId::FIRST, b).snapshot();
        let (from, to) = (doc(from), doc(to));
        let pos = |l: u32, c: u32| json!({"line": l, "character": c});
        let diags: Vec<Value> = at
            .iter()
            .map(|&(l, s, e)| json!({"range": {"start": pos(l, s), "end": pos(l, e)}, "message": "m"}))
            .collect();
        let raw = json!({"uri": "file:///x.rs", "diagnostics": diags});
        let mut set = Converted::from_value(raw.into(), &from).unwrap();
        set.carry(&from, &to, None);
        set.diags().iter().map(|d| (d.start, d.end)).collect()
    }

    /// #2355: the change is the common prefix and suffix, not widened to the line rules a ranged
    /// `didChange` keeps, so a diagnostic whose text the edit did not touch is not dropped: a byte typed
    /// inside a range on a line with an ill-formed byte widens the range, as its anchors would.
    #[test]
    fn a_carry_does_not_widen_the_change() {
        let got = carried(b"\xffabc\nok\n", b"\xffaZbc\nok\n", &[(0, 0, 4), (1, 0, 2)]);
        assert_eq!(got, [(0, 5), (6, 8)]);
        // One long line, a byte typed mid-line: those before it stay, those after it move by one.
        let line = "x".repeat(1 << 16);
        let mut typed = line.clone().into_bytes();
        typed.insert(1 << 15, b'y');
        let at = [
            (0, 10, 20),
            (0, (1 << 15) - 5, (1 << 15) + 5),
            (0, 60_000, 60_010),
        ];
        let got = carried(line.as_bytes(), &typed, &at);
        assert_eq!(
            got,
            [(10, 20), ((1 << 15) - 5, (1 << 15) + 6), (60_001, 60_011)]
        );
    }

    /// #2355 review: an old and a new character sharing their leading bytes (`é` C3 A9, `è` C3 A8) do
    /// not cut the change mid-character: the replaced character is inside it whole, so no position is
    /// carried into a character. A range over it alone and a point at the line's end (anchored over it)
    /// go, as the store drops them; a range that also covers "x" keeps "x".
    #[test]
    fn a_carry_never_lands_inside_a_character() {
        let got = carried(
            "é\nzz\n".as_bytes(),
            "è\nzz\n".as_bytes(),
            &[(0, 1, 1), (0, 0, 1)],
        );
        assert!(got.is_empty(), "{got:?}");
        let got = carried(
            "xé y".as_bytes(),
            "xè y".as_bytes(),
            &[(0, 0, 2), (0, 3, 4)],
        );
        assert_eq!(got, [(0, 1), (4, 5)]);
    }

    /// #2355 review: points cost no scan of their line, on the loop or anywhere: at the end of one long
    /// line, past the last line, a carry is charged the diff and one position each, and nothing else.
    #[test]
    fn points_on_a_long_line_are_charged_one_position_each() {
        let doc = |b: &[u8]| ruse_core::Document::new(ruse_core::DocumentId::FIRST, b).snapshot();
        let line = "x".repeat(1 << 20);
        let from = doc(line.as_bytes());
        let to = doc(format!("y{line}").as_bytes());
        let pos = |l: u32, c: u32| json!({"line": l, "character": c});
        let mut diags = vec![];
        for _ in 0..16 {
            diags.push(json!({"range": {"start": pos(0, 1 << 20), "end": pos(0, 1 << 20)}, "message": "m"}));
            diags.push(json!({"range": {"start": pos(9, 0), "end": pos(9, 0)}, "message": "m"}));
        }
        let raw = json!({"uri": "file:///x.rs", "diagnostics": diags});
        let mut set = Converted::from_value(raw.into(), &from).unwrap();
        let cost = ((1 << 20) + 1) / DIFF_BYTES_PER_COST + 32 * POSITION_COST;
        let mut budget = cost;
        assert!(set.carry_within(&from, &to, None, &mut budget));
        assert_eq!(budget, 0);
        // Each point stays over the line's last "x", one byte on.
        assert!(set
            .diags()
            .iter()
            .all(|d| (d.start, d.end) == ((1 << 20) + 1, (1 << 20) + 1)));
    }

    /// #2355: a point is carried over the character the store anchors it over (`model::point_span`):
    /// it goes when that character is deleted, and moves with it otherwise, as the store's anchors do.
    #[test]
    fn a_carried_point_goes_with_its_character() {
        // Before "b": "b" deleted.
        assert!(carried(b"abc", b"ac", &[(0, 1, 1)]).is_empty());
        // Before "b": text typed before it moves it; text typed after it does not.
        assert_eq!(carried(b"abc", b"aXbc", &[(0, 1, 1)]), [(2, 2)]);
        assert_eq!(carried(b"abc", b"abXc", &[(0, 1, 1)]), [(1, 1)]);
        // At the line's end, over the last character: "c" deleted, it goes; "X" appended, it stays.
        assert!(carried(b"abc\n", b"ab\n", &[(0, 3, 3)]).is_empty());
        assert_eq!(carried(b"abc\n", b"abcX\n", &[(0, 3, 3)]), [(3, 3)]);
        // On an empty line, over its line break: `dd` on it, it goes.
        assert!(carried(b"a\n\nb\n", b"a\nb\n", &[(1, 0, 0)]).is_empty());
    }

    #[test]
    fn parse_hover_handles_string_markup_and_array() {
        assert_eq!(
            parse_hover(&json!({"contents": "line1\nline2"})),
            Some(vec!["line1".into(), "line2".into()])
        );
        assert_eq!(
            parse_hover(&json!({"contents": {"kind": "markdown", "value": "fn f()"}})),
            Some(vec!["fn f()".into()])
        );
        assert_eq!(
            parse_hover(&json!({"contents": ["a", {"value": "b"}]})),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(parse_hover(&json!({})), None);
        assert_eq!(parse_hover(&Value::Null), None);
    }

    #[test]
    fn parse_text_edits_reads_ranges_and_text() {
        let edits = json!([
            {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":4}},"newText":"fn "},
            {"range":{"start":{"line":1,"character":2},"end":{"line":1,"character":2}},"newText":"    "}
        ]);
        let parsed = parse_text_edits(&edits).expect("well-formed");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], ((0, 0), (0, 4), "fn ".to_string()));
        assert_eq!(parsed[1], ((1, 2), (1, 2), "    ".to_string()));
        assert_eq!(parse_text_edits(&Value::Null), Some(Vec::new()));
    }

    /// #2418 (B3): one malformed `TextEdit` (no `newText`, no `end`, a position that is not a whole number
    /// or past `u32`) makes the batch unreadable: `None`, never the rest without it.
    #[test]
    fn a_malformed_text_edit_makes_the_batch_unreadable() {
        let ok = json!({"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":"x"});
        for bad in [
            json!({"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}}),
            json!({"range":{"start":{"line":0,"character":0}},"newText":"x"}),
            json!({"range":{"start":{"line":-1,"character":0},"end":{"line":0,"character":1}},"newText":"x"}),
            json!({"range":{"start":{"line":0,"character":0.5},"end":{"line":0,"character":1}},"newText":"x"}),
            json!({"range":{"start":{"line":4_294_967_296u64,"character":0},"end":{"line":0,"character":1}},"newText":"x"}),
            json!({"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},"newText":7}),
        ] {
            assert_eq!(
                parse_text_edits(&json!([ok.clone(), bad.clone()])),
                None,
                "{bad}"
            );
        }
        assert_eq!(parse_text_edits(&json!([ok])).map(|e| e.len()), Some(1));
    }

    #[test]
    fn parse_workspace_edit_reads_changes_and_document_changes() {
        let te = |c1, c2, t: &str| json!({"range":{"start":{"line":0,"character":c1},"end":{"line":0,"character":c2}},"newText":t});
        // `changes` map form.
        let changes = json!({"changes": {"file:///a.rs": [te(4, 7, "bar")], "file:///b.rs": [te(0, 3, "bar")]}});
        let mut parsed = text_only(&changes);
        parsed.sort_by(|a, b| a.0.uri.cmp(&b.0.uri));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0.uri, "file:///a.rs");
        assert_eq!(parsed[0].1, vec![((0, 4), (0, 7), "bar".to_string())]);
        assert_eq!(
            parsed[0].0.version, None,
            "the changes map names no version"
        );
        assert_eq!(parsed[1].0.uri, "file:///b.rs");
        // `documentChanges` array form.
        let docs = json!({"documentChanges": [
            {"textDocument": {"uri": "file:///a.rs", "version": 1}, "edits": [te(4, 7, "baz")]}
        ]});
        let parsed = text_only(&docs);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0.uri, "file:///a.rs");
        assert_eq!(parsed[0].0.version, Some(1), "the document version is kept");
        assert_eq!(parsed[0].1, vec![((0, 4), (0, 7), "baz".to_string())]);
        // A null version (a document the server does not track as open) names no version.
        let unversioned = json!({"documentChanges": [
            {"textDocument": {"uri": "file:///a.rs", "version": null}, "edits": [te(4, 7, "baz")]}
        ]});
        assert_eq!(text_only(&unversioned)[0].0.version, None);
        // Null → empty.
        assert_eq!(parse_workspace_edit(&Value::Null), Vec::new());
    }

    /// #2418 (B4): every `documentChanges` entry keeps its wire index: one with no edits stays as an empty
    /// text entry, and one that cannot be read (no document, `edits` not an array, a malformed edit) stays
    /// as [`Change::Malformed`]; a text-only edit with one is [`WorkspaceEdit::Malformed`] at that index.
    #[test]
    fn every_document_change_keeps_its_wire_index() {
        let te = json!({"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":0}},"newText":"x"});
        let doc = |uri: &str| json!({"uri": uri, "version": null});
        let wire = json!({"documentChanges": [
            {"textDocument": doc("file:///a.rs"), "edits": []},
            {"edits": [te.clone()]},
            {"textDocument": doc("file:///b.rs"), "edits": {}},
            {"textDocument": doc("file:///c.rs"), "edits": [te.clone(), {"newText": "y"}]},
            {"kind": "create", "uri": "file:///d.rs"},
            {"textDocument": doc("file:///e.rs"), "edits": [te.clone()]}
        ]});
        let parsed = parse_workspace_edit(&wire);
        assert_eq!(parsed.len(), 6, "{parsed:?}");
        assert!(
            matches!(&parsed[0], Change::Text((t, e)) if t.uri == "file:///a.rs" && e.is_empty())
        );
        assert_eq!(parsed[1], Change::Malformed { uri: None });
        assert_eq!(
            parsed[2],
            Change::Malformed {
                uri: Some("file:///b.rs".into())
            }
        );
        assert_eq!(
            parsed[3],
            Change::Malformed {
                uri: Some("file:///c.rs".into())
            }
        );
        assert!(matches!(&parsed[5], Change::Text((t, _)) if t.uri == "file:///e.rs"));
        // Without the create, a text-only edit: declined at its first unreadable entry.
        let mut text: Vec<Change> = parsed.clone();
        text.remove(4);
        assert_eq!(
            WorkspaceEdit::from(text),
            WorkspaceEdit::Malformed {
                index: 1,
                uri: None
            }
        );
        // An edit whose entries all have no edits changes nothing.
        let empty =
            json!({"documentChanges": [{"textDocument": doc("file:///a.rs"), "edits": []}]});
        assert!(WorkspaceEdit::from(parse_workspace_edit(&empty)).is_empty());
        // The `changes` map: a malformed entry too.
        let map = json!({"changes": {"file:///a.rs": [te], "file:///b.rs": [{"newText": "y"}]}});
        assert_eq!(
            WorkspaceEdit::from(parse_workspace_edit(&map)),
            WorkspaceEdit::Malformed {
                index: 1,
                uri: Some("file:///b.rs".into())
            }
        );
    }

    /// #2418: the `changes` map's entries, so its `failedChange` indexes, are in URI order whatever order the
    /// server wrote them in. Fails if serde_json's `preserve_order` feature reaches the runtime graph.
    #[test]
    fn the_changes_map_is_taken_in_uri_order_whatever_the_wire_order() {
        let te = r#"{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "x"}"#;
        let wire = format!(r#"{{"changes": {{"file:///b.rs": [{te}], "file:///a.rs": [{te}]}}}}"#);
        let v: Value = serde_json::from_str(&wire).unwrap();
        let uris: Vec<String> = parse_workspace_edit(&Opaque(v))
            .into_iter()
            .map(|c| match c {
                Change::Text((t, _)) => t.uri,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(uris, ["file:///a.rs", "file:///b.rs"]);
    }

    /// #2362: a list keeps its `isIncomplete`; a bare array and a list without it are complete.
    #[test]
    fn parse_completion_list_keeps_is_incomplete() {
        let parse = |v: Value| super::parse_completion_list(Opaque(v));
        let inc = parse(json!({"isIncomplete": true, "items": [{"label": "a"}]}));
        assert!(inc.incomplete);
        assert_eq!(inc.items.len(), 1);
        assert!(parse(json!({"isIncomplete": true, "items": []})).incomplete);
        assert!(!parse(json!({"isIncomplete": false, "items": [{"label": "a"}]})).incomplete);
        assert!(!parse(json!({"items": [{"label": "a"}]})).incomplete);
        assert!(!parse(json!([{"label": "a"}])).incomplete);
        assert!(!parse(Value::Null).incomplete);
    }

    #[test]
    fn parse_completion_handles_list_array_snippet_and_null() {
        // CompletionList form; insertText overrides label.
        let list = json!({"isIncomplete": false, "items": [
            {"label": "width", "insertText": "width", "detail": "fn width(&self) -> u16"},
            {"label": "with_capacity", "kind": 3}
        ]});
        let items = parse_completion(list.clone());
        assert_eq!(items.len(), 2);
        // Each item's JSON is moved into it whole (#2252): the resolve request sends it back as it came.
        assert_eq!(items[1].raw, list["items"][1]);
        assert_eq!(items[0].label, "width");
        assert_eq!(items[0].detail.as_deref(), Some("fn width(&self) -> u16"));
        assert_eq!(items[1].insert, "with_capacity"); // no insertText → label
                                                      // Bare array form + a textEdit-driven insert.
        let arr = json!([
            {"label": "foo", "textEdit": {"range": {}, "newText": "foo()"}}
        ]);
        let foo = &parse_completion(arr)[0];
        assert_eq!(foo.insert, "foo()");
        assert!(!foo.snippet, "a plain item is not a snippet");
        // Snippet item (insertTextFormat 2): keep the raw BODY + flag it (the accept path expands it).
        let snip = json!([
            {"label": "println!", "insertText": "println!(\"$1\")$0", "insertTextFormat": 2}
        ]);
        let s = &parse_completion(snip)[0];
        assert_eq!(s.insert, "println!(\"$1\")$0");
        assert!(s.snippet);
        assert!(parse_completion(Value::Null).is_empty());
    }

    #[test]
    fn resolve_merges_extras_without_touching_insert() {
        // An item with `data` is resolvable; one without is used as-is (fallback).
        let items = parse_completion(json!([
            {"label": "HashMap", "insertText": "HashMap", "data": {"id": 7}},
            {"label": "plain", "insertText": "plain"}
        ]));
        let (mut hm, plain) = (items[0].clone(), items[1].clone());
        assert!(has_resolve_data(&hm));
        assert!(!has_resolve_data(&plain));

        // Resolve fills detail + documentation + additionalTextEdits (auto-import), never the insert text.
        let resolved = json!({
            "label": "HashMap",
            "detail": "struct std::collections::HashMap",
            "documentation": {"kind": "markdown", "value": "A hash map."},
            "insertText": "SHOULD_BE_IGNORED",
            "additionalTextEdits": [
                {"range": {"start": {"line":0,"character":0}, "end": {"line":0,"character":0}},
                 "newText": "use std::collections::HashMap;\n"}
            ]
        });
        apply_resolve(&mut hm, &resolved);
        assert!(hm.resolved);
        assert_eq!(
            hm.detail.as_deref(),
            Some("struct std::collections::HashMap")
        );
        assert_eq!(hm.documentation.as_deref(), Some("A hash map."));
        assert_eq!(
            hm.insert, "HashMap",
            "resolve must NOT change the insert text"
        );
        assert_eq!(hm.additional.as_ref().map(Vec::len), Some(1)); // the import edit

        // A null / non-object result is a no-op beyond marking resolved (fallback keeps the original).
        let mut p2 = plain.clone();
        apply_resolve(&mut p2, &Value::Null);
        assert!(p2.resolved);
        assert_eq!(p2.detail, plain.detail);
        assert_eq!(p2.insert, "plain");
    }

    #[test]
    fn parse_definition_handles_location_array_and_link() {
        let loc = json!({"uri":"file:///a.rs","range":{"start":{"line":3,"character":5},"end":{"line":3,"character":9}}});
        assert_eq!(parse_definition(&loc), Some(("file:///a.rs".into(), 3, 5)));
        assert_eq!(
            parse_definition(&json!([loc.clone()])),
            Some(("file:///a.rs".into(), 3, 5))
        );
        let link = json!([{
            "targetUri":"file:///b.rs",
            "targetSelectionRange":{"start":{"line":7,"character":2},"end":{"line":7,"character":8}}
        }]);
        assert_eq!(parse_definition(&link), Some(("file:///b.rs".into(), 7, 2)));
        assert_eq!(parse_definition(&json!([])), None);
        assert_eq!(parse_definition(&Value::Null), None);
    }

    #[test]
    fn parse_code_actions_keeps_edit_and_command_actions() {
        let te = |c1, c2, t: &str| json!({"range":{"start":{"line":3,"character":c1},"end":{"line":3,"character":c2}},"newText":t});
        let result = json!([
            // Edit-only.
            {"title": "Import Foo", "kind": "quickfix",
             "edit": {"changes": {"file:///a.rs": [te(0, 0, "use x::Foo;\n")]}}},
            // Command-only (kept now) — a CodeAction with a command object + arguments.
            {"title": "Run rustfmt", "command": {"title": "fmt", "command": "rust-analyzer.fmt", "arguments": [1, 2]}},
            // A bare Command (command id + arguments at top level) is command-only too.
            {"title": "Reload", "command": "rust-analyzer.reload", "arguments": ["x"]},
            // An action with NEITHER edit nor command is dropped.
            {"title": "Nothing"}
        ]);
        let actions = parse_code_actions(&result);
        assert_eq!(
            actions.len(),
            3,
            "edit-only + command-only(x2) kept; empty dropped"
        );
        assert_eq!(actions[0].title, "Import Foo");
        assert!(
            matches!(&actions[0].edit, WorkspaceEdit::Text(e) if e[0].0.uri == "file:///a.rs"),
            "{:?}",
            actions[0].edit
        );
        assert!(actions[0].command.is_none());
        let (id, args) = actions[1].command.as_ref().unwrap();
        assert_eq!(id, "rust-analyzer.fmt");
        let args = &args.0;
        assert_eq!(args.as_array().map(Vec::len), Some(2), "{args}");
        assert!(actions[1].edit.is_empty());
        assert_eq!(
            actions[2].command.as_ref().unwrap().0,
            "rust-analyzer.reload"
        );
        assert!(parse_code_actions(&Value::Null).is_empty());
        assert!(parse_code_actions(&json!([])).is_empty());
    }

    #[test]
    fn parse_locations_collects_every_reference() {
        let locs = json!([
            {"uri":"file:///a.rs","range":{"start":{"line":1,"character":4},"end":{"line":1,"character":7}}},
            {"uri":"file:///b.rs","range":{"start":{"line":9,"character":0},"end":{"line":9,"character":3}}}
        ]);
        let got = parse_locations(&locs);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], ("file:///a.rs".into(), 1, 4));
        assert_eq!(got[1], ("file:///b.rs".into(), 9, 0));
        // A single bare Location → one entry; null → none.
        assert_eq!(parse_locations(&locs[0]).len(), 1);
        assert!(parse_locations(&Value::Null).is_empty());
    }

    #[test]
    fn missing_severity_defaults_to_error() {
        let raw = json!({
            "uri": "file:///x.rs",
            "diagnostics": [{
                "range": { "start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1} },
                "message": "oops"
            }]
        });
        let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, "x").snapshot();
        let conv = Converted::from_value(raw.into(), &snap).unwrap();
        assert_eq!(conv.diags()[0].severity, Severity::Error);
    }
}
