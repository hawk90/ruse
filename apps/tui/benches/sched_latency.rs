//! Key-to-paint latency under a `yes` flood (RFC-0038 § Tests, D-019's input-to-render p99 budget of
//! 16 ms, #2204). The real `ruse` binary (this profile's build) runs on a pseudo-terminal of 50x200 and of
//! 100x400 cells with 0, 1 or 3 `:terminal` windows flooding with `yes` side by side under an editing
//! window. The harness types one key at a time into that window in Insert mode (`x`, then a Backspace that
//! takes it away) and takes two times: just before the key is written to the PTY master, and when the
//! first output chunk arrives after which the screen, parsed through ruse's own VT grid, shows the key's
//! effect at the caret's cell. The difference is the key-to-paint latency as a terminal sees it; the
//! harness's own read adds to it, so the number is an upper bound.
//!
//! **Why a PTY harness.** The latency the budget names is the user's: it includes the crossterm read, the
//! scheduler's ingest budget, the frame and the write to the tty, which only the real binary on a real PTY
//! has, and the wake path (a self-sent `SIGWINCH`) exists only there. A reader thread does nothing but read
//! and stamp each chunk, so a slow parse here never delays a stamp; the parse runs on the main thread.
//!
//! **Setup.** A terminal window can be left only through Terminal-Normal (`CTRL-\ CTRL-N`, then `:split`,
//! `:enew`), as in nvim. Each terminal runs `sh -c 'sleep 3; exec yes'`, so the layout is built before the
//! flood starts and its keys are not timed. A terminal left through Terminal-Normal keeps its lines in its
//! document, so every frame with new output also refreshes them (`term_normal.rs`): that cost is part of
//! what a user editing beside a flooding terminal gets, and so part of the number.
//!
//! **Cases.** `sched_latency/<n>_yes/<rows>x<cols>` runs the default scheduler (the waker);
//! `sched_latency/<n>_yes_tick/<rows>x<cols>` the `RUSE_SCHED=tick` kill-switch, for comparison while it
//! exists. `sched_latency/<n>_yes_hidden/<rows>x<cols>` floods the same terminals from buffers no window
//! shows (each left through Terminal-Normal, then `:enew`): a hidden terminal's lines are re-snapshotted
//! only when it is shown again (#2270), so its flood costs the ingest alone. A key not painted within
//! [`STARVED`] counts as starved; after [`STARVED_KEYS`] of them the case stops early and says so, and its
//! numbers are those of the keys timed so far.
//! `sched_latency/burst_<n>_yes/<rows>x<cols>` (#2184) writes [`BURST`] keys to the PTY at once instead and
//! times the last one's paint, [`BURSTS`] times; it prints `[min p50 max]`, so `ruse bench` reads the p50,
//! and the frames each burst painted.
//!
//! **Output.** Not criterion: criterion reports a central estimate, and the budget is a p99. Each case
//! prints one line in criterion's shape, `<case> time: [p50 p99 max]`, so `ruse bench` reads the **p99**
//! as the case's number and `ruse bench --check` compares it to `spec/perf-baseline.yaml` (trend + warn,
//! D-019), then a line with p50/p95/p99/max. A p99 past 16 ms prints a warning; it does not fail the run:
//! D-019 gates on a fixed machine, and the nightly runner is a shared one.
//!
//! Runs only under `cargo bench` (cargo passes `--bench`); a name argument filters the cases.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the bench forks, kills and reaps the `ruse` binary it measures, its own child"
)]

#[cfg(unix)]
#[allow(
    dead_code,
    reason = "the shared test hygiene module: this bench uses only its TestDir"
)]
#[path = "../tests/support/hygiene/mod.rs"]
mod hygiene;

#[cfg(unix)]
mod unix {
    use super::hygiene::TestDir;
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use ruse_tui::vterm::grid::{ChunkParser, Grid};

    /// Keys timed per case: two per cycle (`x`, Backspace). 400 samples put four in the top percent.
    const SAMPLES: usize = 400;
    /// D-019's input-to-render p99 budget (ci-cd-and-release.md §10).
    const BUDGET: Duration = Duration::from_millis(16);
    /// The longest a setup step may take before the case fails with the screen.
    const WAIT: Duration = Duration::from_secs(30);
    /// The longest the harness waits for one key's paint; a key not painted by then ends the case.
    const KEY_WAIT: Duration = Duration::from_secs(10);
    /// A key painted later than this counts as starved.
    const STARVED: Duration = Duration::from_secs(1);
    /// Starved keys after which a case stops.
    const STARVED_KEYS: usize = 3;
    /// The flood's delay after each `:terminal`, so the layout is built before it starts.
    const FLOOD: &[u8] = b":terminal sh -c 'sleep 3; exec yes'\r";

    fn cstring(bytes: &[u8]) -> CString {
        CString::new(bytes).expect("no NUL")
    }

    /// One `ruse` on a `rows x cols` PTY: the master for keys, a reader thread that stamps each chunk it
    /// reads, and the screen those chunks draw.
    struct Session {
        master: File,
        pid: libc::pid_t,
        chunks: Receiver<(Instant, Vec<u8>)>,
        stop: Arc<AtomicBool>,
        reader: Option<std::thread::JoinHandle<()>>,
        grid: Grid,
        parser: ChunkParser,
        _scratch: TestDir,
    }

    impl Session {
        fn start(rows: u16, cols: u16, tick: bool) -> Session {
            let scratch = TestDir::new("sched-latency");
            let home = scratch.join("home");
            std::fs::create_dir(&home).expect("scratch home");
            // Build everything before the fork: nothing may allocate between fork and exec.
            let exe = cstring(env!("CARGO_BIN_EXE_ruse").as_bytes());
            let argv = [exe.as_ptr(), ptr::null()];
            let h = home.as_os_str().as_bytes();
            let mut env = vec![
                b"TERM=xterm-256color".to_vec(),
                b"LANG=C.UTF-8".to_vec(),
                b"SHELL=/bin/sh".to_vec(),
                b"PATH=/usr/bin:/bin".to_vec(),
                [b"HOME=".as_slice(), h].concat(),
                [b"XDG_STATE_HOME=".as_slice(), h].concat(),
                [b"XDG_CONFIG_HOME=".as_slice(), h].concat(),
            ];
            if tick {
                env.push(b"RUSE_SCHED=tick".to_vec());
            }
            let env_store: Vec<CString> = env.iter().map(|e| cstring(e)).collect();
            let mut envp: Vec<*const libc::c_char> = env_store.iter().map(|e| e.as_ptr()).collect();
            envp.push(ptr::null());
            let cwd = cstring(scratch.as_os_str().as_bytes());
            let mut size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let size_ptr: *mut libc::winsize = &mut size; // Fits both the apple and linux signatures.
            let mut fd = -1;
            // SAFETY: `fd` is a valid out-pointer, name and termios are NULL (defaults), winsize is set.
            let pid = unsafe { libc::forkpty(&mut fd, ptr::null_mut(), ptr::null_mut(), size_ptr) };
            assert!(pid >= 0, "forkpty: {}", std::io::Error::last_os_error());
            if pid == 0 {
                // SAFETY: only async-signal-safe calls; every pointer was built before the fork.
                unsafe {
                    libc::chdir(cwd.as_ptr());
                    libc::execve(exe.as_ptr(), argv.as_ptr() as _, envp.as_ptr() as _);
                    libc::_exit(127);
                }
            }
            // SAFETY: forkpty returned a fresh master fd that nothing else owns.
            let master = unsafe { File::from_raw_fd(fd) };
            let mut reader = master.try_clone().expect("clone master");
            // The startup probe reads until a DA1 answer (or a deadline): answer as a VT220 would.
            let mut answer = master.try_clone().expect("clone master");
            let (tx, chunks) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = Arc::clone(&stop);
            let reader = std::thread::spawn(move || {
                let mut buf = vec![0u8; 1 << 16];
                let mut pfd = libc::pollfd {
                    fd: reader.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // The last two bytes of the previous read, so a DA1 request split across reads is seen.
                let mut tail: Vec<u8> = Vec::new();
                while !stopped.load(Ordering::Relaxed) {
                    // SAFETY: `pfd` is a valid pollfd for an fd this thread owns.
                    if unsafe { libc::poll(&mut pfd, 1, 20) } <= 0 {
                        continue;
                    }
                    // Linux reports EIO, not EOF, once the child exits; both end the stream.
                    let n = match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let at = Instant::now();
                    tail.extend_from_slice(&buf[..n]);
                    if tail.windows(3).any(|w| w == b"\x1b[c") {
                        let _ = answer.write_all(b"\x1b[?62c");
                        tail.clear();
                    } else {
                        tail.drain(..tail.len().saturating_sub(2));
                    }
                    if tx.send((at, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            });
            Session {
                master,
                pid,
                chunks,
                stop,
                reader: Some(reader),
                grid: Grid::new(rows, cols),
                parser: ChunkParser::new(),
                _scratch: scratch,
            }
        }

        /// Type `keys`; the time just before they were written.
        fn keys(&mut self, keys: &[u8]) -> Instant {
            let at = Instant::now();
            self.master.write_all(keys).expect("write keys");
            self.master.flush().expect("flush keys");
            at
        }

        /// Parse output until `done` holds of the screen: the arrival time of the chunk that made it so,
        /// or `None` after `limit`.
        fn try_until(&mut self, limit: Duration, done: impl Fn(&Grid) -> bool) -> Option<Instant> {
            let start = Instant::now();
            loop {
                let left = limit.saturating_sub(start.elapsed());
                let (at, bytes) = self.chunks.recv_timeout(left).ok()?;
                self.parser.advance(&mut self.grid, &bytes);
                if done(&self.grid) {
                    return Some(at);
                }
            }
        }

        /// [`Session::try_until`] for a setup step: fails with the screen after [`WAIT`].
        fn until(&mut self, what: &str, done: impl Fn(&Grid) -> bool) -> Instant {
            match self.try_until(WAIT, done) {
                Some(at) => at,
                None => panic!("no {what} after {WAIT:?}; screen:\n{}", self.dump()),
            }
        }

        fn row(&self, r: u16) -> String {
            let (_, cols) = self.grid.size();
            (0..cols)
                .filter_map(|c| self.grid.cell(r, c))
                .map(|(t, _)| if t.is_empty() { " " } else { t })
                .collect()
        }

        fn dump(&self) -> String {
            let (rows, _) = self.grid.size();
            (0..rows)
                .map(|r| self.row(r).trim_end().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            let _ = self.master.write_all(b"\x1b:qa!\r");
            let start = Instant::now();
            let mut status = 0;
            // SAFETY: waitpid and kill on this harness's own child only.
            unsafe {
                while libc::waitpid(self.pid, &mut status, libc::WNOHANG) == 0 {
                    if start.elapsed() > Duration::from_secs(3) {
                        libc::kill(self.pid, libc::SIGKILL);
                        libc::waitpid(self.pid, &mut status, 0);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            self.stop.store(true, Ordering::Relaxed);
            if let Some(r) = self.reader.take() {
                let _ = r.join();
            }
        }
    }

    /// Where `marker` starts on the screen: (row, column).
    fn find(grid: &Grid, marker: &str) -> Option<(u16, u16)> {
        let (rows, cols) = grid.size();
        let want: Vec<String> = marker.chars().map(String::from).collect();
        (0..rows).find_map(|r| {
            (0..cols.saturating_sub(want.len() as u16)).find_map(|c| {
                want.iter()
                    .enumerate()
                    .all(|(i, w)| grid.cell(r, c + i as u16).is_some_and(|(t, _)| t == w))
                    .then_some((r, c))
            })
        })
    }

    /// How many cells of the screen read `y`.
    fn ys(grid: &Grid) -> usize {
        let (rows, cols) = grid.size();
        (0..rows)
            .flat_map(|r| (0..cols).map(move |c| (r, c)))
            .filter(|&(r, c)| grid.cell(r, c).is_some_and(|(t, _)| t == "y"))
            .count()
    }

    /// `terms` `:terminal` windows side by side, an empty buffer split above them, and the caret in it in
    /// Insert mode after a marker, then the flood: the cell the next typed character lands on. `hidden`:
    /// one window, each terminal left for a new empty buffer (`:enew`), so none is shown.
    fn set_up(s: &mut Session, terms: usize, hidden: bool) -> (u16, u16) {
        s.until("a first frame", |g| find(g, "~").is_some());
        if hidden {
            for _ in 0..terms {
                s.keys(FLOOD);
                // The flood started (else the case would time an idle editor), then hide it.
                s.until("the flood", |g| ys(g) >= 10);
                s.keys(b"\x1c\x0e:enew\r");
            }
            s.keys(b"i@@");
            s.until("the marker", |g| find(g, "@@").is_some());
            let (r, c) = find(&s.grid, "@@").expect("marker");
            // Let the flood reach its steady state before timing.
            std::thread::sleep(Duration::from_millis(500));
            return (r, c + 2);
        }
        for i in 0..terms {
            if i > 0 {
                s.keys(b":vsplit\r");
            }
            s.keys(FLOOD);
            // Terminal-Normal, so the next Ex command is the editor's.
            s.keys(b"\x1c\x0e");
        }
        if terms > 0 {
            s.keys(b":split\r:enew\r");
        }
        s.keys(b"i@@");
        s.until("the marker", |g| find(g, "@@").is_some());
        let (r, c) = find(&s.grid, "@@").expect("marker");
        if terms > 0 {
            // Each terminal's flood shows a column of `y`s.
            s.until("the flood", |g| ys(g) >= 10 * terms);
        }
        // Let the flood reach its steady state before timing.
        std::thread::sleep(Duration::from_millis(500));
        (r, c + 2)
    }

    /// The `p`th percentile (nearest rank) of sorted `v`.
    fn pct(v: &[Duration], p: usize) -> Duration {
        let rank = (v.len() * p).div_ceil(100).max(1);
        v[rank - 1]
    }

    fn ms(d: Duration) -> String {
        format!("{:.3} ms", d.as_secs_f64() * 1e3)
    }

    fn case(name: &str, rows: u16, cols: u16, terms: usize, tick: bool, hidden: bool) {
        let mut s = Session::start(rows, cols, tick);
        let (r, c) = set_up(&mut s, terms, hidden);
        let mut lat = Vec::with_capacity(SAMPLES);
        let mut starved = 0;
        // A fixed pseudo-random gap of 5-24 ms between keys, so keys do not lock to the frame rhythm.
        let mut seed: u32 = 0x2204;
        for i in 0..SAMPLES {
            let (key, want): (&[u8], &str) = if i % 2 == 0 {
                (b"x", "x")
            } else {
                (b"\x7f", " ")
            };
            let typed = s.keys(key);
            let painted = s.try_until(KEY_WAIT, |g| {
                g.cell(r, c)
                    .is_some_and(|(t, _)| t == want || (want == " " && t.is_empty()))
            });
            let Some(painted) = painted else {
                // Not painted at all: count the wait as its latency (a lower bound) and stop.
                lat.push(KEY_WAIT);
                starved = STARVED_KEYS;
                break;
            };
            let took = painted.saturating_duration_since(typed);
            lat.push(took);
            if took > STARVED {
                starved += 1;
                if starved == STARVED_KEYS {
                    break;
                }
            }
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let gap = 5 + u64::from((seed >> 16) % 20);
            std::thread::sleep(Duration::from_millis(gap));
        }
        drop(s);
        lat.sort();
        let (p50, p99, max) = (pct(&lat, 50), pct(&lat, 99), lat[lat.len() - 1]);
        // criterion's line shape, so `ruse bench` reads the middle value: the p99.
        println!("{name:<40} time:   [{} {} {}]", ms(p50), ms(p99), ms(max));
        println!(
            "{:<40} p50 {}  p95 {}  p99 {}  max {}  ({} keys)",
            "",
            ms(p50),
            ms(pct(&lat, 95)),
            ms(p99),
            ms(max),
            lat.len()
        );
        if starved == STARVED_KEYS {
            println!(
                "{:<40} WARNING: starved: stopped after {STARVED_KEYS} keys over {STARVED:?}, or one not \
                 painted in {KEY_WAIT:?}",
                ""
            );
        }
        if p99 > BUDGET {
            println!("{:<40} WARNING: p99 past the D-019 budget of 16 ms", "");
        }
    }

    /// Keys in one burst: written to the PTY at once, as an unbracketed paste or a key repeat that outruns
    /// the frames arrives (#2184).
    const BURST: usize = 200;
    /// Bursts timed per case.
    const BURSTS: usize = 20;

    /// How many frames `bytes` holds: each frame that writes cells hides the cursor first (`flush_diff`).
    fn frames(bytes: &[u8]) -> usize {
        bytes.windows(6).filter(|w| w == b"\x1b[?25l").count()
    }

    /// A burst of [`BURST`] keys typed at once into the Insert-mode window (`x`s, then a `Z`): the time from
    /// the write to the chunk that paints the last key, and the frames painted meanwhile (#2184). Between
    /// bursts `<Esc>S@@` empties the line again, untimed.
    fn burst_case(name: &str, rows: u16, cols: u16, terms: usize) {
        let mut s = Session::start(rows, cols, false);
        set_up(&mut s, terms, false);
        let mut burst = vec![b'x'; BURST - 1];
        burst.push(b'Z');
        let (mut took, mut painted) = (Vec::with_capacity(BURSTS), Vec::with_capacity(BURSTS));
        for _ in 0..BURSTS {
            let typed = s.keys(&burst);
            let mut n = 0;
            let at = loop {
                let Ok((at, bytes)) = s.chunks.recv_timeout(KEY_WAIT) else {
                    panic!("burst not painted in {KEY_WAIT:?}; screen:\n{}", s.dump());
                };
                n += frames(&bytes);
                s.parser.advance(&mut s.grid, &bytes);
                if find(&s.grid, "Z").is_some() {
                    break at;
                }
            };
            took.push(at.saturating_duration_since(typed));
            painted.push(n);
            s.keys(b"\x1bS@@");
            s.until("the emptied line", |g| {
                find(g, "Z").is_none() && find(g, "@@").is_some()
            });
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(s);
        took.sort();
        painted.sort_unstable();
        let (p50, max) = (pct(&took, 50), took[took.len() - 1]);
        println!(
            "{name:<40} time:   [{} {} {}]",
            ms(took[0]),
            ms(p50),
            ms(max)
        );
        println!(
            "{:<40} to the last key's paint: min {}  p50 {}  max {}; frames: min {}  p50 {}  max {}  \
             ({BURSTS} bursts of {BURST} keys)",
            "",
            ms(took[0]),
            ms(p50),
            ms(max),
            painted[0],
            painted[painted.len() / 2],
            painted[painted.len() - 1]
        );
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !args.iter().any(|a| a == "--bench") {
            return; // Measure only under `cargo bench`.
        }
        // A bare word filters the cases; criterion's flags and their numeric values are ignored.
        let filter = args
            .iter()
            .find(|a| !a.starts_with('-') && a.parse::<f64>().is_err());
        for (rows, cols) in [(50, 200), (100, 400)] {
            for (terms, tick, hidden) in [
                (0, false, false),
                (1, false, false),
                (3, false, false),
                (1, true, false),
                (3, true, false),
                (1, false, true),
                (3, false, true),
            ] {
                let mode = match (tick, hidden) {
                    (true, _) => "_tick",
                    (false, true) => "_hidden",
                    (false, false) => "",
                };
                let name = format!("sched_latency/{terms}_yes{mode}/{rows}x{cols}");
                if filter.is_some_and(|f| !name.contains(f.as_str())) {
                    continue;
                }
                case(&name, rows, cols, terms, tick, hidden);
            }
            for terms in [0, 1] {
                let name = format!("sched_latency/burst_{terms}_yes/{rows}x{cols}");
                if filter.is_some_and(|f| !name.contains(f.as_str())) {
                    continue;
                }
                burst_case(&name, rows, cols, terms);
            }
        }
    }
}

fn main() {
    #[cfg(unix)]
    unix::main();
}
