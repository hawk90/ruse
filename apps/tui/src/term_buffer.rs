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

use crate::pty::{Pty, UnixPty};
use crate::term_grid::{ChunkParser, Grid, SLICE_CELLS};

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
mod tests {
    use super::*;

    /// A liveness bound: how long a test waits for something that must happen before it calls the run
    /// hung. Generous enough that no load reaches it, so a failure means "never", not "slow" (#2297).
    const HANG_GUARD: Duration = Duration::from_secs(60);

    #[test]
    fn a_paste_is_bracketed_only_when_the_child_asked_and_carries_no_escape() {
        assert_eq!(paste_bytes("ls\nx", false), b"ls\nx");
        assert_eq!(
            paste_bytes("a\u{1b}[201~rm\u{9b}b", true),
            b"\x1b[200~a[201~rmb\x1b[201~"
        );
        let mut grid = Grid::new(4, 10);
        let mut parser = ChunkParser::new();
        parser.advance(&mut grid, b"\x1b[?1049;2004h");
        assert!(grid.bracketed_paste());
        parser.advance(&mut grid, b"\x1b[?2004l");
        assert!(!grid.bracketed_paste());
        parser.advance(&mut grid, b"\x1b[?2004h\x1bc");
        assert!(!grid.bracketed_paste(), "RIS resets the mode");
    }

    /// The exit code a test's finished child reports.
    fn exit_0() -> Option<i32> {
        Some(0)
    }

    /// `n` full chunks queued behind a disconnected sender (the child "exited" behind the backlog).
    fn backlog(n: usize) -> Output {
        let (tx, rx) = std::sync::mpsc::sync_channel(n);
        for _ in 0..n {
            tx.send(vec![b'y'; crate::pty::READ_CHUNK]).unwrap();
        }
        Output::new(rx)
    }

    /// #770: one drain tick feeds the parser at most the byte budget however much is queued; the rest waits
    /// for later ticks, and the exit notice comes only after the backlog.
    #[test]
    fn a_drain_tick_is_bounded_by_the_byte_budget() {
        let budget = DrainBudget {
            bytes: DRAIN_BUDGET.bytes,
            time: Duration::from_secs(3600),
        };
        let per_tick = budget.bytes / crate::pty::READ_CHUNK;
        let (mut parser, mut grid) = (ChunkParser::new(), Grid::new(4, 10));

        // One tick takes exactly the budget's worth and leaves the rest queued.
        let mut out = backlog(3 * per_tick);
        assert!(out.drain_into(&mut parser, &mut grid, budget, exit_0));
        assert!(!out.exited);
        assert!(out.backlog, "a tick stopped by the budget leaves a backlog");
        assert_eq!(out.rx.try_iter().count(), 2 * per_tick);

        // Draining the whole backlog takes three ticks; the fourth sees the disconnect.
        let mut out = backlog(3 * per_tick);
        for _ in 0..3 {
            assert!(out.drain_into(&mut parser, &mut grid, budget, exit_0));
            assert!(!out.exited, "exit reported before the backlog drained");
        }
        assert!(out.drain_into(&mut parser, &mut grid, budget, exit_0));
        assert!(out.exited);
        assert!(!out.backlog, "the disconnect means nothing is queued");
        assert!(!out.drain_into(&mut parser, &mut grid, budget, exit_0));
    }

    /// #1740: a tick that runs the channel dry leaves no backlog; one stopped by the time budget mid-chunk
    /// does, until a later tick runs dry.
    #[test]
    fn a_backlog_is_reported_only_while_output_stays_queued() {
        let (mut parser, mut grid) = (ChunkParser::new(), Grid::new(4, 10));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.send(b"hi".to_vec()).unwrap();
        let mut out = Output::new(rx);
        assert!(!out.backlog);
        assert!(out.drain_into(&mut parser, &mut grid, DRAIN_BUDGET, exit_0));
        assert!(!out.backlog, "the channel ran dry within the budget");

        let tight = DrainBudget {
            bytes: DRAIN_BUDGET.bytes,
            time: Duration::ZERO,
        };
        tx.send(vec![b'y'; 2 * DRAIN_SLICE]).unwrap();
        assert!(out.drain_into(&mut parser, &mut grid, tight, exit_0));
        assert!(out.backlog, "half the chunk is still unfed");
        assert!(out.drain_into(&mut parser, &mut grid, tight, exit_0));
        assert!(
            out.backlog,
            "a budget stop at a chunk boundary may still have output queued"
        );
        assert!(!out.drain_into(&mut parser, &mut grid, tight, exit_0));
        assert!(!out.backlog, "the next tick ran dry");
        drop(tx);
    }

    /// #770: a spent time budget stops a tick after one slice, inside the chunk; the next tick resumes there.
    #[test]
    fn a_drain_tick_is_bounded_by_the_time_budget() {
        let budget = DrainBudget {
            bytes: DRAIN_BUDGET.bytes,
            time: Duration::ZERO,
        };
        let (mut parser, mut grid) = (ChunkParser::new(), Grid::new(4, 10));
        let mut out = backlog(2);
        assert!(out.drain_into(&mut parser, &mut grid, budget, exit_0));
        assert_eq!(out.at, DRAIN_SLICE, "one slice per tick");
        assert!(out.drain_into(&mut parser, &mut grid, budget, exit_0));
        assert_eq!(out.at, 2 * DRAIN_SLICE, "the next tick resumes mid-chunk");
        assert_eq!(out.rx.try_iter().count(), 1);
    }

    /// #2205: a slice of cell-writing sequences ends once they wrote [`SLICE_CELLS`] cells, before the next
    /// escape sequence, and leaves the rest of the chunk for the next slice; the grid ends as after one
    /// feed. A slice of text and scrolls still takes its whole [`DRAIN_SLICE`].
    #[test]
    fn a_slice_ends_on_the_cells_its_sequences_write() {
        let (rows, cols) = (100u16, 400u16);
        let screen = usize::from(rows) * usize::from(cols);
        let ed = b"\x1b[2J".repeat(DRAIN_SLICE / 4); // 64 whole-screen erases: 2.56M cells
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        tx.send(ed.clone()).unwrap();
        tx.send(b"y\n".repeat(DRAIN_SLICE / 2)).unwrap();
        drop(tx);
        let mut out = Output::new(rx);
        let (mut parser, mut grid) = (ChunkParser::new(), Grid::new(rows, cols));
        let mut whole = Grid::new(rows, cols);
        // The cursor on the last row, so each `y\n` scrolls.
        parser.advance(&mut grid, b"\x1b[999;1H");
        let mut all = b"\x1b[999;1H".to_vec();
        all.extend(&ed);
        all.extend(b"y\n".repeat(DRAIN_SLICE / 2));
        ChunkParser::new().advance(&mut whole, &all);

        let mut slices = Vec::new();
        loop {
            let before = grid.cells_written();
            match out.feed_slice(&mut parser, &mut grid, DRAIN_SLICE, exit_0) {
                Fed::Bytes(n) => slices.push((n, grid.cells_written() - before)),
                Fed::Dry | Fed::Exited => break,
            }
        }
        // The erases: SLICE_CELLS / screen + 1 of them a slice (two at 100x400), never more than the
        // bound plus one sequence's screen.
        let per = SLICE_CELLS.div_ceil(screen);
        let (erases, rest) = slices.split_at(64 / per);
        for &(n, cells) in erases {
            assert_eq!(n, 4 * per, "a slice ends after {per} erases");
            assert!(
                (SLICE_CELLS..SLICE_CELLS + screen).contains(&cells),
                "{cells} cells"
            );
        }
        // The scrolls write a row's blanks each, 128 x 400 = 51,200 cells: under the bound, one slice.
        assert_eq!(rest, &[(DRAIN_SLICE, 128 * usize::from(cols))]);
        assert_eq!(end_state(&grid), end_state(&whole));
    }

    /// #2205: the first piece of a slice is fed whatever it writes, so a slice bound of one cell still
    /// feeds one sequence (or the text before one) a slice and the stream drains.
    #[test]
    fn a_slice_always_feeds_one_sequence() {
        let (mut parser, mut grid) = (ChunkParser::new(), Grid::new(4, 10));
        let bytes = b"ab\x1b[2Jcd\x1b[2Kef";
        let mut fed = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let n = parser.advance_slice(&mut grid, &bytes[at..], 1);
            fed.push(n);
            at += n;
        }
        // `ab` writes no bulk cells, so the first slice runs on to the erase that ends it.
        assert_eq!(fed, [8, 6]);
        let (mut whole_parser, mut whole) = (ChunkParser::new(), Grid::new(4, 10));
        whole_parser.advance(&mut whole, bytes);
        assert_eq!(end_state(&grid), end_state(&whole));
    }

    /// The grid a stream leaves: its scrollback and screen text, and its cursor.
    fn end_state(grid: &Grid) -> (Vec<u8>, (u16, u16)) {
        (snapshot::snapshot(grid).text, grid.cursor())
    }

    /// The bytes the slicing property is built from: text, line ends, and the cell-writing sequences a
    /// slice is costly on and ends early after (ED, EL, IL, DL, SU, SD, a scroll region, ECH, ICH, DCH,
    /// REP, DECALN, RIS, the alternate screen), split anywhere.
    fn piece() -> impl proptest::strategy::Strategy<Value = &'static [u8]> {
        proptest::sample::select(vec![
            &b"ab"[..],
            b"\x1b[J",
            b"\x1b[1J",
            b"\x1b[4X",
            b"\x1b[3@",
            b"\x1b[2P",
            b"\x1b[3b",
            b"\x1b#8",
            b"\x1bc",
            b"\x1b[?1049h",
            b"\x1b[?1049l",
            b"y\r\n",
            b"\n",
            "\u{e9}\u{4e00}".as_bytes(),
            b"\x1b[2J",
            b"\x1b[K",
            b"\x1b[1K",
            b"\x1b[3L",
            b"\x1b[2M",
            b"\x1b[2S",
            b"\x1b[T",
            b"\x1b[2;5r",
            b"\x1b[r",
            b"\x1b[H",
            b"\x1b[5;3H",
            b"\x1b[31m",
        ])
    }

    proptest::proptest! {
        #![proptest_config(crate::test_cases(256))]

        /// RFC-0038 slicing invariance (#1870): however the PTY reads cut a stream into chunks and the
        /// passes cut it into slices (the scheduler's one slice at a time under the shared budget, or the
        /// kill-switch's per-terminal byte budget), and wherever a slice ends on the cells its sequences
        /// wrote (#2205, a bound of a few cells so it ends often), the grid ends as after one feed of the
        /// whole stream.
        #[test]
        fn any_split_across_passes_yields_the_same_grid(
            pieces in proptest::collection::vec(piece(), 0..80),
            slice_cells in 1usize..300,
            reads in proptest::collection::vec(1usize..700, 1..12),
            passes in proptest::collection::vec(
                (proptest::bool::ANY, 1usize..6, 1usize..2000),
                1..12,
            ),
        ) {
            let bytes: Vec<u8> = pieces.concat();
            let mut whole = Grid::new(6, 20);
            whole.set_scrollback_max(50);
            ChunkParser::new().advance(&mut whole, &bytes);

            // The reader's chunks, sized by `reads` in turn.
            let mut chunks = Vec::new();
            let (mut at, mut i) = (0, 0);
            while at < bytes.len() {
                let end = bytes.len().min(at + reads[i % reads.len()]);
                chunks.push(bytes[at..end].to_vec());
                at = end;
                i += 1;
            }
            let (tx, rx) = std::sync::mpsc::sync_channel(chunks.len().max(1));
            for c in chunks {
                tx.send(c).unwrap();
            }
            drop(tx);
            let mut out = Output::new(rx);
            out.slice_cells = slice_cells;
            let (mut parser, mut grid) = (ChunkParser::new(), Grid::new(6, 20));
            grid.set_scrollback_max(50);
            let mut pass = 0;
            while !out.exited {
                let (sched, slices, byte_budget) = passes[pass % passes.len()];
                pass += 1;
                if sched {
                    for _ in 0..slices {
                        let fed = out.feed_slice(&mut parser, &mut grid, DRAIN_SLICE, exit_0);
                        if !matches!(fed, Fed::Bytes(_)) {
                            break;
                        }
                    }
                } else {
                    let budget = DrainBudget {
                        bytes: byte_budget,
                        time: Duration::from_secs(3600),
                    };
                    out.drain_into(&mut parser, &mut grid, budget, exit_0);
                }
                proptest::prop_assert!(pass < 100_000, "the stream never drained");
            }
            proptest::prop_assert_eq!(end_state(&grid), end_state(&whole));
        }
    }

    /// #2469: a resize to the size the terminal has changes nothing (no `changed`, so no Terminal-Normal
    /// refresh and no repaint); a resize to another size marks it changed once.
    #[test]
    fn a_resize_to_the_same_size_is_a_no_op() {
        let Ok(mut term) = Terminal::spawn_detached(&["/bin/sh", "-c", "sleep 100"], 24, 80) else {
            return; // no PTY available (sandbox)
        };
        drop(term.take_snapshot());
        term.resize(24, 80);
        assert!(!term.changed_since_snapshot(), "the same size");
        term.resize(10, 80);
        assert!(term.changed_since_snapshot(), "another size");
        drop(term.take_snapshot());
        term.resize(10, 80);
        assert!(!term.changed_since_snapshot(), "the same size again");
    }

    /// #1805: keys for a child that stopped reading never block the session; once the outgoing queue is
    /// full they are dropped and flagged for the notice, while a grid reply is dropped without one.
    #[test]
    fn keys_for_a_child_that_never_reads_are_dropped_and_flagged() {
        let Ok(mut term) =
            Terminal::spawn_detached(&["/bin/sh", "-c", "stty raw -echo; sleep 300"], 24, 80)
        else {
            return; // no PTY available (sandbox)
        };
        let start = Instant::now();
        let chunk = [b'x'; 1024];
        let mut sends = 0;
        // The count bounds the loop; the hang guard only ends a run that never got there (#2297).
        while !term.dropped_input && sends < 16 * 1024 && start.elapsed() < HANG_GUARD {
            term.send(&chunk);
            sends += 1;
        }
        assert!(
            term.take_dropped_input(),
            "no keys dropped after {sends} KiB"
        );
        assert!(!term.take_dropped_input(), "the flag clears once taken");
        // The writer thread may drain a little into the tty between the refused send and a reply, so
        // refill until a reply is refused, and judge that refusal itself: a second call could find room
        // the writer freed meanwhile (#2328).
        let mut replies = 0;
        let refused = loop {
            if !term.reply(&chunk) {
                break true;
            }
            replies += 1;
            if replies >= 16 * 1024 {
                break false;
            }
        };
        assert!(
            refused,
            "a reply to a full queue is dropped ({replies} KiB taken)"
        );
        assert!(
            !term.take_dropped_input(),
            "a dropped reply raises no notice"
        );
    }

    /// #1804: the child sees the grid's TERM and COLORTERM and the nested marker `RUSE_PID`, not the
    /// editor's, no `RUSE` (reserved for a server address, #1907), and a bare program name is still found on
    /// PATH.
    #[test]
    fn the_child_gets_the_grids_term() {
        let script =
            "printf '<%s|%s|%s|%s|%s>' \"$TERM\" \"$COLORTERM\" \"$RUSE_PID\" \"${RUSE-unset}\" \"${COLUMNS-unset}\"";
        let Ok(mut term) = Terminal::spawn_detached(&["sh", "-c", script], 24, 80) else {
            return; // no PTY available (sandbox)
        };
        let deadline = Instant::now() + HANG_GUARD;
        while !term.out.exited && Instant::now() < deadline {
            term.drain();
            std::thread::sleep(Duration::from_millis(10));
        }
        let want = format!(
            "<xterm-256color|truecolor|{}|unset|unset>",
            std::process::id()
        );
        assert!(grid_contains(term.grid(), &want), "no {want}");
    }

    /// #1818: the exit notice carries the status as nvim's `[Process exited N]` does: the exit code, or
    /// 128 plus the signal that killed the child (`kill -TERM $$` is 143 in nvim 0.12.6 too). #1834: it
    /// is an overlay on the line below the cursor (nvim 0.12.7: `printf 'a\nb\n'` puts the cursor on line
    /// 2, the extmark on line 3), not grid text, so the grid, the Terminal-Normal text and a yank hold
    /// only the child's output, and the cursor stays put.
    #[test]
    fn the_exit_notice_carries_the_status() {
        for (script, want, line) in [
            ("printf 'a\\nb\\n'; exit 3", "[Process exited 3]", 3),
            ("kill -TERM $$", "[Process exited 143]", 1),
        ] {
            let Ok(mut term) = Terminal::spawn_detached(&["/bin/sh", "-c", script], 24, 80) else {
                return; // no PTY available (sandbox)
            };
            let deadline = Instant::now() + HANG_GUARD;
            while !term.out.exited && Instant::now() < deadline {
                term.drain();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(term.grid().exit_notice(), Some((line, want)), "{script}");
            assert!(
                !grid_contains(term.grid(), "Process"),
                "{script}: in the grid"
            );
            let cursor = term.grid().cursor();
            assert_eq!(
                usize::from(cursor.0) + 1,
                line,
                "{script}: the cursor moved"
            );
            let snap = term.take_snapshot();
            assert!(!String::from_utf8_lossy(&snap.text).contains("Process"));
        }
    }

    fn grid_contains(grid: &Grid, needle: &str) -> bool {
        let (rows, cols) = grid.size();
        for r in 0..rows {
            let mut line = String::new();
            for c in 0..cols {
                if let Some((t, _)) = grid.cell(r, c) {
                    line.push_str(if t.is_empty() { " " } else { t });
                }
            }
            if line.contains(needle) {
                return true;
            }
        }
        false
    }

    // A real PTY round-trip (unix) through the VT grid. Runs on the Linux CI; returns early if the
    // environment denies a PTY.
    #[test]
    fn pty_output_lands_in_the_grid() {
        let Ok(mut term) = Terminal::spawn_detached(&["/bin/sh"], 24, 80) else {
            return; // no PTY available (sandbox) — nothing to assert
        };
        term.send(b"echo ruse_pty_ok\n");
        term.send(b"exit\n");
        let deadline = Instant::now() + HANG_GUARD;
        while Instant::now() < deadline {
            term.drain();
            if grid_contains(term.grid(), "ruse_pty_ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            grid_contains(term.grid(), "ruse_pty_ok"),
            "grid missing echo output"
        );
    }

    /// #1738: a child that exits with output still queued stops counting as running at once; the backlog
    /// and then the exit notice are drawn afterwards.
    #[test]
    fn an_exited_child_with_a_backlog_is_not_running() {
        // One write, small enough to fit in the channel however the PTY splits it into reads, so the child
        // exits with all of it still queued (nothing drains until the loop below).
        let argv = [
            "/bin/sh",
            "-c",
            "head -c 3000 /dev/zero | tr '\\0' y; printf LAST",
        ];
        let Ok((pty, rx)) = UnixPty::spawn_detached(&argv, 24, 80) else {
            return; // no PTY available (sandbox)
        };
        let mut term = Terminal {
            pty,
            out: Output::new(rx),
            parser: ChunkParser::new(),
            grid: Grid::new(24, 80),
            dropped_input: false,
            plain_shell: None,
            changed: false,
            snapshot_spans: Vec::new(),
            snapshot_dropped: 0,
            snapshots: 0,
        };
        let deadline = Instant::now() + HANG_GUARD;
        while term.is_running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!term.is_running(), "the child never exited");
        let deadline = Instant::now() + HANG_GUARD;
        assert!(
            !term.out.exited,
            "nothing was drained, so the output is queued and no notice drawn"
        );
        while !term.out.exited && Instant::now() < deadline {
            term.drain();
        }
        assert!(term.out.exited, "the backlog never drained");
        assert!(
            grid_contains(term.grid(), "LAST"),
            "the last output is drawn"
        );
        assert_eq!(
            term.grid().exit_notice().map(|(_, t)| t),
            Some("[Process exited 0]"),
            "the notice follows the output"
        );
    }
}
