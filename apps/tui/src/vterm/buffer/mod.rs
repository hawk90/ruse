//! Session-side terminal state (F-011). A [`Terminal`] owns its PTY and a VT [`Grid`]: incoming bytes are
//! fed to the `vte` parser (slice 2), which drives the grid the renderer paints. Slice 1's line-mode
//! `AnsiStrip` is gone — the grid handles colors, cursor addressing, erases, and the alternate screen.
//!
//! **Determinism boundary (F-022):** terminal input/output is external and non-deterministic — it is not
//! recorded as `Command`s, and `--replay` ignores it. The only text it puts in a `Document` is the
//! read-only snapshot Terminal-Normal shows (#1007), which is not an edit (no transaction, no undo step).

#![cfg(unix)]

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::platform::pty::{Pty, UnixPty};
use crate::vterm::grid::{ChunkParser, Grid, SLICE_CELLS};

mod snapshot;
pub use snapshot::Snapshot;

/// The text of `grid`'s Terminal-Normal snapshot, built as [`Terminal::take_snapshot`] builds it (the
/// copy of its spans the terminal keeps included). Only for the `term_snapshot` bench (#1898), which has
/// no PTY to drive a [`Terminal`]; re-exported at the crate root as `term_snapshot_text`.
#[doc(hidden)]
pub fn snapshot_text(grid: &Grid) -> Vec<u8> {
    let snap = snapshot::snapshot(grid);
    std::hint::black_box(snap.spans.clone());
    snap.text
}

/// How much output one [`Terminal::drain`] may feed the VT parser (#770), under the `RUSE_SCHED=tick`
/// kill-switch only: the scheduler feeds a terminal slice by slice ([`Terminal::feed_slice`]) within one
/// budget shared by every lane (`sched::BUDGET`, RFC-0038 B2). A child that floods output (`yes`) never
/// keeps the event loop feeding: the rest waits for the next pass, so keys (CTRL-C, `:q!`) still get read.
/// The backlog stays bounded: the PTY channel holds `pty::CHANNEL_CHUNKS` chunks and [`Output`] at most
/// one partly fed chunk, and past that the reader stops and the child blocks on a full PTY.
#[derive(Clone, Copy, Debug)]
pub struct DrainBudget {
    /// Bytes fed per tick at most.
    pub bytes: usize,
    /// Wall time per tick: checked between slices, so one tick overshoots by at most one slice.
    pub time: Duration,
}

/// The per-terminal, per-tick budget of the `RUSE_SCHED=tick` kill-switch (one release, RFC-0038): the
/// budget from before the scheduler, kept as it was.
pub const DRAIN_BUDGET: DrainBudget = DrainBudget {
    bytes: 64 * 1024,
    time: Duration::from_millis(8),
};

/// The parser is fed in slices of at most this many bytes, so a time budget can stop a pass inside a 4 KiB
/// chunk and overshoots by at most one slice. Since #1807 a scroll rotates row handles and copies no cell:
/// a slice of `y\n` (128 scrolls) on a 50×200 grid is ~0.1 ms (bench `term_scroll`, ~0.8 µs a line). The
/// costly bytes write many cells instead (ED and EL fills, IL/DL inside a scroll region, SU/SD, DECALN, RIS):
/// 256 bytes of them cost 6-9 times a scroll slice on a 50×200 grid and 13-42 times on 100×400, so a slice
/// also ends once its sequences wrote [`SLICE_CELLS`] cells (#2205; bench `term_slice`,
/// `spec/perf-baseline.yaml`).
pub(crate) const DRAIN_SLICE: usize = 256;

/// The PTY output side of a terminal: the channel, the chunk being fed (kept across ticks when a budget
/// stops mid-chunk), and whether the child has exited.
struct Output {
    rx: Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    /// Bytes of `chunk` already fed.
    at: usize,
    /// The cells a slice may write before it ends early ([`SLICE_CELLS`]; smaller in tests).
    slice_cells: usize,
    /// Set once the channel disconnects, the backlog is fed and the child has exited. Guards `send` (no
    /// writes to a dead child) and makes the `[Process exited N]` line appear exactly once; the buffer
    /// stays as a readable screen until closed.
    exited: bool,
    /// The last tick stopped on its budget, not because the channel ran dry (#1740): output may still be
    /// queued, so the event loop should drain again without waiting a full tick. A tick that stops on the
    /// budget exactly as the channel empties reports a backlog once; the next tick clears it.
    backlog: bool,
}

impl Output {
    fn new(rx: Receiver<Vec<u8>>) -> Output {
        Output {
            rx,
            chunk: Vec::new(),
            at: 0,
            slice_cells: SLICE_CELLS,
            exited: false,
            backlog: false,
        }
    }

    /// One drain tick (#770) under the kill-switch: feed queued output to the parser in slices until it
    /// runs out or `budget` is spent; a tick always feeds at least one slice when output is pending, so a
    /// flood still progresses. `true` if anything changed. See [`Output::feed_slice`] for the exit notice.
    fn drain_into(
        &mut self,
        parser: &mut ChunkParser,
        grid: &mut Grid,
        budget: DrainBudget,
        exit_code: impl Fn() -> Option<i32>,
    ) -> bool {
        let start = Instant::now();
        let mut fed = 0usize;
        let mut changed = false;
        self.backlog = true;
        while fed < budget.bytes && (fed == 0 || start.elapsed() < budget.time) {
            match self.feed_slice(parser, grid, budget.bytes - fed, &exit_code) {
                Fed::Bytes(n) => {
                    fed += n;
                    changed = true;
                }
                Fed::Dry => {
                    self.backlog = false;
                    break;
                }
                Fed::Exited => {
                    self.backlog = false;
                    changed = true;
                    break;
                }
            }
        }
        changed
    }

    /// Feed one slice of queued output to the parser: at most [`DRAIN_SLICE`] bytes and at most `max`, the
    /// rest of a chunk kept for the next call. A slice whose sequences write [`SLICE_CELLS`] cells ends
    /// early, before the next escape sequence ([`ChunkParser::advance_slice`], #2205). A disconnect shows
    /// `[Process exited N]` once, as nvim's default `TermClose` handler does (#1818), an overlay on the line
    /// below the cursor, not grid text (#1834), with `N` from `exit_code`, and sets `exited`; it is only seen
    /// after the backlog, so the last output lands first. A child that closed its output but has not exited
    /// yet gets the notice on a later call.
    fn feed_slice(
        &mut self,
        parser: &mut ChunkParser,
        grid: &mut Grid,
        max: usize,
        exit_code: impl Fn() -> Option<i32>,
    ) -> Fed {
        while self.at == self.chunk.len() {
            match self.rx.try_recv() {
                Ok(chunk) => {
                    self.chunk = chunk;
                    self.at = 0;
                }
                Err(TryRecvError::Empty) => return Fed::Dry,
                Err(TryRecvError::Disconnected) => {
                    if let (false, Some(code)) = (self.exited, exit_code()) {
                        self.exited = true;
                        grid.set_exit_notice(format!("[Process exited {code}]"));
                        return Fed::Exited;
                    }
                    return Fed::Dry;
                }
            }
        }
        let end = self
            .chunk
            .len()
            .min(self.at + DRAIN_SLICE)
            .min(self.at + max);
        let n = parser.advance_slice(grid, &self.chunk[self.at..end], self.slice_cells);
        self.at += n;
        Fed::Bytes(n)
    }
}

/// What one [`Output::feed_slice`] did.
enum Fed {
    /// Fed this many bytes; more may be queued.
    Bytes(usize),
    /// Nothing queued (or the channel ended and the notice is already shown, or waits for the status).
    Dry,
    /// The channel ended and the exit notice was just drawn.
    Exited,
}

/// A live terminal buffer: its PTY, the output side, the VT parser, and the screen grid.
pub struct Terminal {
    pty: UnixPty,
    out: Output,
    parser: ChunkParser,
    grid: Grid,
    /// Keys or a paste were dropped since the last [`Terminal::take_dropped_input`]: the child is not
    /// reading and the PTY's outgoing queue is full (#1805).
    dropped_input: bool,
    /// For a terminal started without a command: its argv as exec ran it (`argv[0]` looked up on `PATH`),
    /// joined with spaces. While it equals `'shell'`, a clean exit closes the terminal (#1818).
    plain_shell: Option<String>,
    /// The grid changed (output, the exit notice, a resize) since the last [`Terminal::take_snapshot`].
    changed: bool,
    /// The styles of the last snapshot's text (#1007), which the renderer paints Terminal-Normal with.
    snapshot_spans: Vec<crate::highlight::Span>,
    /// The grid's dropped-row count at the last snapshot (#1847).
    snapshot_dropped: u64,
    /// Snapshots taken so far ([`Terminal::snapshots_taken`]).
    #[cfg(test)]
    snapshots: u64,
}

impl Terminal {
    /// Spawn `argv` on a PTY sized `rows × cols`, with a matching grid. Its reader and writer threads run
    /// on `pump`, the lanes the caller registers with the scheduler (`Scheduler::register_pty`).
    pub(crate) fn spawn(
        argv: &[&str],
        rows: u16,
        cols: u16,
        pump: crate::sched::Pump,
    ) -> std::io::Result<Terminal> {
        let (pty, rx) = UnixPty::spawn(argv, rows, cols, pump)?;
        Ok(Terminal {
            pty,
            out: Output::new(rx),
            parser: ChunkParser::new(),
            grid: Grid::new(rows, cols),
            dropped_input: false,
            plain_shell: None,
            changed: false,
            snapshot_spans: Vec::new(),
            snapshot_dropped: 0,
            #[cfg(test)]
            snapshots: 0,
        })
    }

    /// The grid's scrollback and screen as Terminal-Normal's text (#1007); keeps its styles for
    /// [`Terminal::snapshot_spans`].
    pub fn take_snapshot(&mut self) -> Snapshot {
        self.changed = false;
        #[cfg(test)]
        {
            self.snapshots += 1;
        }
        let snap = snapshot::snapshot(&self.grid);
        self.snapshot_spans.clone_from(&snap.spans);
        self.snapshot_dropped = snap.dropped;
        snap
    }

    /// How many lines dropped off the top of the scrollback since the last [`Terminal::take_snapshot`]
    /// (#1847): a line of that snapshot is this many lines higher in the next one.
    pub fn dropped_since_snapshot(&self) -> usize {
        usize::try_from(self.grid.dropped_rows() - self.snapshot_dropped).unwrap_or(usize::MAX)
    }

    /// `'scrollback'` (#1847): the most rows the scrollback keeps.
    pub fn scrollback(&self) -> usize {
        self.grid.scrollback_max()
    }

    /// Set `'scrollback'`; a lower value drops the oldest rows past it at once, as nvim does.
    pub fn set_scrollback(&mut self, rows: usize) {
        let before = self.grid.dropped_rows();
        self.grid.set_scrollback_max(rows);
        if self.grid.dropped_rows() != before {
            self.changed = true;
        }
    }

    /// How many [`Terminal::take_snapshot`]s this terminal has taken: a hidden terminal takes none while
    /// output arrives (#2270).
    #[cfg(test)]
    pub(crate) fn snapshots_taken(&self) -> u64 {
        self.snapshots
    }

    /// Whether the grid changed since the last [`Terminal::take_snapshot`].
    pub fn changed_since_snapshot(&self) -> bool {
        self.changed
    }

    /// The styles of the last snapshot's text, as byte ranges of it.
    pub fn snapshot_spans(&self) -> &[crate::highlight::Span] {
        &self.snapshot_spans
    }

    /// Mark this terminal as started without a command, running `argv_line` (see [`Self::plain_shell`]).
    pub fn set_plain_shell(&mut self, argv_line: String) {
        self.plain_shell = Some(argv_line);
    }

    /// Whether the terminal should close now (#1818), as nvim's default `TermClose` handler closes it: it
    /// was started without a command, its argv still reads as `'shell'` (`shell`), and the child exited 0.
    pub fn closes_on_exit(&self, shell: &str) -> bool {
        self.plain_shell.as_deref() == Some(shell) && self.pty.exit_code() == Some(0)
    }

    /// The child's pid (the `term://` buffer name holds it).
    pub fn pid(&self) -> u32 {
        self.pty.pid()
    }

    /// Whether the child still runs (Emacs's `confirm-kill-processes` asks about it, #619). The child's own
    /// state, not the output's (#1738): an exited child stops counting at once, while its queued output
    /// and the `[Process exited N]` notice after it are still drained tick by tick.
    pub fn is_running(&self) -> bool {
        !self.out.exited && !self.pty.has_exited()
    }

    /// Forward keystroke bytes to the child (Terminal mode). It never blocks (#1805): when the child has
    /// stopped reading and the outgoing queue is full, the bytes are dropped and
    /// [`Terminal::take_dropped_input`] reports it, so the session can say so. A dead child silently drops
    /// them.
    pub fn send(&mut self, bytes: &[u8]) {
        if !self.out.exited
            && matches!(self.pty.write(bytes), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
        {
            self.dropped_input = true;
        }
    }

    /// Queue an answer the terminal itself owes the child (a grid reply to a DA, CPR or colour query,
    /// #1780). Never blocks (#1805); unlike a keystroke, an answer that does not fit the full queue is
    /// dropped silently, as a child that stopped reading is not waiting for it. `false` when dropped.
    pub fn reply(&mut self, bytes: &[u8]) -> bool {
        !self.out.exited && self.pty.write(bytes).is_ok()
    }

    /// Whether input was dropped since the last call (#1805), clearing the flag.
    pub fn take_dropped_input(&mut self) -> bool {
        std::mem::take(&mut self.dropped_input)
    }

    /// Forward a bracketed paste (`\n` line endings) to the child: see [`paste_bytes`].
    pub fn paste(&mut self, text: &str) {
        let bytes = paste_bytes(text, self.grid.bracketed_paste());
        self.send(&bytes);
    }

    /// Replace the PTY's output with a channel the test feeds (the child's own output is dropped), so a
    /// test controls exactly what the lane holds.
    #[cfg(test)]
    pub(crate) fn feed_from_test(&mut self) -> std::sync::mpsc::SyncSender<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        self.out = Output::new(rx);
        tx
    }

    /// How many bytes of the chunk being fed are fed: [`DRAIN_SLICE`] a step (tests).
    #[cfg(test)]
    pub(crate) fn fed_of_chunk(&self) -> usize {
        self.out.at
    }

    /// [`Terminal::spawn`] on a pump no scheduler reads (tests).
    #[cfg(test)]
    pub(crate) fn spawn_detached(argv: &[&str], rows: u16, cols: u16) -> std::io::Result<Terminal> {
        Self::spawn(argv, rows, cols, crate::sched::Pump::detached())
    }

    /// One slice of the terminal's ingest lane (RFC-0038): feed at most [`DRAIN_SLICE`] bytes of pending
    /// output to the grid, then write the grid's answers to the child's queries (DA, CPR, OSC 10/11, #1780)
    /// back to it. `Dry` once nothing is queued; the exit notice, when it is drawn, comes with `Dry`.
    pub(crate) fn feed_slice(&mut self) -> crate::sched::Step {
        let pty = &self.pty;
        let fed = self
            .out
            .feed_slice(&mut self.parser, &mut self.grid, DRAIN_SLICE, || {
                pty.exit_code()
            });
        match fed {
            Fed::Bytes(_) => {
                self.changed = true;
                self.write_replies();
                crate::sched::Step::Fed
            }
            Fed::Exited => {
                self.changed = true;
                crate::sched::Step::Dry
            }
            Fed::Dry => crate::sched::Step::Dry,
        }
    }

    /// Write the grid's answers to the child's queries back to it.
    fn write_replies(&mut self) {
        let replies = self.grid.take_replies();
        if !replies.is_empty() {
            self.reply(&replies);
        }
    }

    /// Drain pending output into the grid via the VT parser, within [`DRAIN_BUDGET`] per call (the
    /// `RUSE_SCHED=tick` kill-switch), then write the grid's answers to the child's queries (DA, CPR,
    /// OSC 10/11, #1780) back to it. Returns `true` if anything changed (new output or the child just
    /// exited).
    pub fn drain(&mut self) -> bool {
        let pty = &self.pty;
        let changed = self
            .out
            .drain_into(&mut self.parser, &mut self.grid, DRAIN_BUDGET, || {
                pty.exit_code()
            });
        self.write_replies();
        self.changed |= changed;
        changed
    }

    /// Whether the last [`drain`](Self::drain) stopped on its budget with output still queued (#1740). Under
    /// the kill-switch the session then polls for input with a zero timeout instead of a full tick, so a
    /// busy terminal drains at the budget's pace while each pass still reads a key.
    pub fn has_backlog(&self) -> bool {
        self.out.backlog
    }

    /// The VT screen grid (for the renderer).
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// Resize the grid AND the PTY (`TIOCSWINSZ`) so the child reflows — called when the window rect changes.
    /// A no-op when the size is unchanged, so the per-frame call does not spam `ioctl`.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        if self.grid.size() == (rows.max(1), cols.max(1)) {
            return;
        }
        self.grid.resize(rows, cols);
        self.changed = true;
        let _ = self.pty.resize(rows, cols);
    }
}

/// The bytes a paste of `text` sends to a terminal child, as nvim's `terminal_paste` does for ESC: ESC and
/// the C1 controls are dropped, so the payload can neither end the child's paste bracket early nor inject a
/// control sequence, and lines are joined with `\n`. Wrapped in `CSI 200 ~` / `CSI 201 ~` when the child
/// enabled bracketed paste (`bracketed`).
#[must_use]
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 12);
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
    }
    let mut buf = [0u8; 4];
    for c in text
        .chars()
        .filter(|&c| !crate::input::opens_control_sequence(c))
    {
        out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    }
    if bracketed {
        out.extend_from_slice(b"\x1b[201~");
    }
    out
}

#[cfg(test)]
mod tests;
