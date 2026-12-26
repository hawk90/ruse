pub(crate) mod lifecycle;

use super::*;
use std::time::Instant;

/// #603: a C0 punctuation chord reaches the child as its control byte, also in the `CTRL-4`..`CTRL-7`
/// form crossterm decodes from a legacy terminal, never as the bare digit.
#[test]
fn ctrl_chords_forward_as_control_bytes() {
    let ctrl = |c| {
        encode_key(
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
            KeyModes::default(),
        )
    };
    assert_eq!(ctrl('a'), Some(vec![0x01]));
    assert_eq!(ctrl(' '), Some(vec![0x00]));
    assert_eq!(ctrl('4'), Some(vec![0x1c]));
    assert_eq!(ctrl('\\'), Some(vec![0x1c]));
    assert_eq!(ctrl('5'), Some(vec![0x1d]));
    assert_eq!(ctrl(']'), Some(vec![0x1d]));
    assert_eq!(ctrl('7'), Some(vec![0x1f]));
}

/// #784: each chord reaches the child as xterm (normal cursor-key mode) sends it — Alt as an ESC
/// prefix, modified cursor keys in the `CSI 1;<mod>` form, and the editing/function keys that used to
/// be dropped.
#[test]
fn key_chords_forward_as_xterm_sequences() {
    let (n, s, a, c) = (
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL,
    );
    let cases: &[(KeyCode, KeyModifiers, &[u8])] = &[
        (KeyCode::Char('b'), n, b"b"),
        (KeyCode::Char('B'), s, b"B"),
        (KeyCode::Char('b'), a, b"\x1bb"),
        (KeyCode::Char('B'), a | s, b"\x1bB"),
        (KeyCode::Char('.'), a, b"\x1b."),
        (KeyCode::Char('b'), a | c, b"\x1b\x02"),
        (KeyCode::Char('1'), c, b"1"), // no control byte: never the macro register's 0x80 tag
        (KeyCode::Char('/'), c, b"\x1f"),
        (KeyCode::Enter, a, b"\x1b\r"),
        (KeyCode::Backspace, a, b"\x1b\x7f"),
        (KeyCode::Up, n, b"\x1b[A"),
        (KeyCode::Up, s, b"\x1b[1;2A"),
        (KeyCode::Left, c, b"\x1b[1;5D"),
        (KeyCode::Right, a, b"\x1b[1;3C"),
        (KeyCode::Down, c | s, b"\x1b[1;6B"),
        (KeyCode::Home, n, b"\x1b[H"),
        (KeyCode::End, s, b"\x1b[1;2F"),
        (KeyCode::BackTab, s, b"\x1b[Z"),
        (KeyCode::Tab, s, b"\x1b[Z"),
        (KeyCode::Insert, n, b"\x1b[2~"),
        (KeyCode::Delete, n, b"\x1b[3~"),
        (KeyCode::Delete, c, b"\x1b[3;5~"),
        (KeyCode::PageUp, n, b"\x1b[5~"),
        (KeyCode::PageDown, s, b"\x1b[6;2~"),
        (KeyCode::F(1), n, b"\x1bOP"),
        (KeyCode::F(4), n, b"\x1bOS"),
        (KeyCode::F(1), s, b"\x1b[1;2P"),
        (KeyCode::F(5), n, b"\x1b[15~"),
        (KeyCode::F(10), n, b"\x1b[21~"),
        (KeyCode::F(11), n, b"\x1b[23~"),
        (KeyCode::F(12), c, b"\x1b[24;5~"),
    ];
    for &(code, mods, want) in cases {
        let got = encode_key(KeyEvent::new(code, mods), KeyModes::default());
        assert_eq!(got.as_deref(), Some(want), "{code:?} + {mods:?}");
    }
    assert_eq!(
        encode_key(KeyEvent::new(KeyCode::F(13), n), KeyModes::default()),
        None
    );
}

/// The bytes `key` + `mods` sends after the child wrote `setup` to a fresh grid.
fn sent_after(setup: &[u8], code: KeyCode, mods: KeyModifiers) -> Vec<u8> {
    let mut grid = crate::vterm::grid::Grid::new(4, 10);
    vte::Parser::new().advance(&mut grid, setup);
    encode_key(KeyEvent::new(code, mods), grid.key_modes()).expect("an encodable key")
}

/// #1743: DECCKM sends the unmodified cursor keys and Home/End as SS3, a modified one keeps the
/// `CSI 1;<mod>` form, and DECRST or RIS restores CSI; checked against nvim 0.12.6 `:terminal`.
/// Combined DECSETs count, and the function keys do not change.
#[test]
fn decckm_sends_the_cursor_keys_as_ss3() {
    let (n, s, c) = (
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::CONTROL,
    );
    let cases: &[(&[u8], KeyCode, KeyModifiers, &[u8])] = &[
        (b"\x1b[?1h", KeyCode::Up, n, b"\x1bOA"),
        (b"\x1b[?1h", KeyCode::Left, n, b"\x1bOD"),
        (b"\x1b[?1h", KeyCode::Home, n, b"\x1bOH"),
        (b"\x1b[?1h", KeyCode::End, n, b"\x1bOF"),
        (b"\x1b[?1049;1h", KeyCode::Down, n, b"\x1bOB"),
        (b"\x1b[?1h", KeyCode::Up, s, b"\x1b[1;2A"),
        (b"\x1b[?1h", KeyCode::Up, c, b"\x1b[1;5A"),
        (b"\x1b[?1h", KeyCode::Home, s, b"\x1b[1;2H"),
        (b"\x1b[?1h", KeyCode::PageUp, n, b"\x1b[5~"),
        (b"\x1b[?1h", KeyCode::F(1), n, b"\x1bOP"),
        (b"\x1b[?1h\x1b[?1l", KeyCode::Up, n, b"\x1b[A"),
        (b"\x1b[?1h\x1bc", KeyCode::Up, n, b"\x1b[A"),
        (b"\x1b=", KeyCode::Up, n, b"\x1b[A"), // DECKPAM alone leaves the cursor keys
        (b"\x1b=", KeyCode::Char('1'), n, b"1"),
    ];
    for &(setup, code, mods, want) in cases {
        let got = sent_after(setup, code, mods);
        assert_eq!(got, want, "{code:?} + {mods:?} after {setup:?}");
    }
}

/// #1743: modifyOtherKeys (`CSI > 4 ; n m`) as xterm sends it, `CSI 27;<mod>;<code>~`. Level 1
/// modifies only a chord the legacy form cannot tell apart, level 2 every modified key; `CSI > 4 m`,
/// `CSI > 4 n` and RIS turn it off. nvim's `:terminal` ignores the mode (it sends `1` for `C-1`).
#[test]
fn modify_other_keys_sends_chords_as_csi_27() {
    let (n, s, a, c) = (
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL,
    );
    let (one, two): (&[u8], &[u8]) = (b"\x1b[>4;1m", b"\x1b[>4;2m");
    let cases: &[(&[u8], KeyCode, KeyModifiers, &[u8])] = &[
        (b"", KeyCode::Char('1'), c, b"1"),
        (one, KeyCode::Char('1'), c, b"\x1b[27;5;49~"),
        (one, KeyCode::Char('.'), c, b"\x1b[27;5;46~"),
        (one, KeyCode::Char('a'), c, b"\x01"),
        (one, KeyCode::Char('A'), c | s, b"\x1b[27;6;65~"),
        (one, KeyCode::Char('a'), c | s, b"\x1b[27;6;65~"),
        (one, KeyCode::Char('a'), c | a, b"\x1b[27;7;97~"),
        (one, KeyCode::Char('a'), a, b"\x1ba"),
        (one, KeyCode::Char('A'), s, b"A"),
        (one, KeyCode::Enter, c, b"\x1b[27;5;13~"),
        (one, KeyCode::Enter, s, b"\x1b[27;2;13~"),
        (one, KeyCode::Enter, n, b"\r"),
        (one, KeyCode::Tab, c, b"\x1b[27;5;9~"),
        (one, KeyCode::Tab, s, b"\x1b[Z"),
        (one, KeyCode::Backspace, c, b"\x7f"),
        (one, KeyCode::Up, c, b"\x1b[1;5A"),
        (two, KeyCode::Char('a'), c, b"\x1b[27;5;97~"),
        (two, KeyCode::Char('a'), a, b"\x1b[27;3;97~"),
        (two, KeyCode::Char('1'), c, b"\x1b[27;5;49~"),
        (two, KeyCode::Char('A'), s, b"A"),
        (two, KeyCode::Char('a'), n, b"a"),
        (two, KeyCode::Backspace, c, b"\x1b[27;5;127~"),
        (two, KeyCode::Esc, a, b"\x1b[27;3;27~"),
        (two, KeyCode::Esc, n, b"\x1b"),
        (two, KeyCode::Up, s, b"\x1b[1;2A"),
        (two, KeyCode::F(5), c, b"\x1b[15;5~"),
        (b"\x1b[>4;2m\x1b[>4m", KeyCode::Char('1'), c, b"1"),
        (b"\x1b[>4;2m\x1b[>4n", KeyCode::Char('1'), c, b"1"),
        (b"\x1b[>4;2m\x1bc", KeyCode::Char('1'), c, b"1"),
        (
            b"\x1b[>4;2m\x1b[>1;0m",
            KeyCode::Char('1'),
            c,
            b"\x1b[27;5;49~",
        ),
        (
            b"\x1b[>4;2m\x1b[>4;9m",
            KeyCode::Char('1'),
            c,
            b"\x1b[27;5;49~",
        ),
    ];
    for &(setup, code, mods, want) in cases {
        let got = sent_after(setup, code, mods);
        assert_eq!(got, want, "{code:?} + {mods:?} after {setup:?}");
    }
}

use crate::{wait_until, HANG_GUARD};

/// Read `rx` until the output contains `needle` or `limit` passes; whether it was seen.
fn wait_for(rx: &Receiver<Vec<u8>>, needle: &str, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    while Instant::now() < deadline {
        if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(50)) {
            out.extend_from_slice(&chunk);
            if String::from_utf8_lossy(&out).contains(needle) {
                return true;
            }
        }
    }
    false
}

/// RFC-0038: the reader wakes the loop when the child exits, also while a process the child left
/// behind still holds the PTY open, so no EOF comes (Linux; macOS revokes the tty when the session
/// leader exits). There is no tick left to notice the exit (`closes_on_exit`, #1818).
///
/// #2297: the shell exits when the test says so, not after a sleep the test thread could outlast, and
/// the output's wake is waited for, not slept for: a wake landing after the clear would pass the test
/// with no exit wake at all. The echo is off, so the go line itself is no output to wake the loop. The
/// background `sleep` outlives every wait here and is hung up with the shell's group on `Drop`.
#[test]
fn a_child_exit_wakes_the_loop_without_eof() {
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
    let script = "stty -echo; sleep 300 & echo ruse_up; read go; exit 0";
    let Ok((mut pty, rx)) = UnixPty::spawn(&["/bin/sh", "-c", script], 24, 80, sched.pump()) else {
        return; // no PTY available (sandbox)
    };
    assert!(
        wait_for(&rx, "ruse_up\r\n", HANG_GUARD),
        "the shell never started"
    );
    // The reader wakes the loop after it queues the output: wait for that wake, then clear it, so only
    // the exit may wake the loop from here on.
    assert!(
        wait_until(HANG_GUARD, || sched.woken()),
        "the output never woke the loop"
    );
    sched.ingest(&mut || Duration::ZERO, &mut |_| crate::sched::Step::Dry);
    pty.write(b"go\n").expect("the go line queues");
    assert!(
        wait_until(HANG_GUARD, || pty.has_exited()),
        "the shell never exited"
    );
    assert!(
        wait_until(HANG_GUARD, || sched.woken()),
        "the exit never woke the loop"
    );
}

/// #770: a child that floods output while nobody drains fills the bounded channel and then blocks,
/// and `Drop` still returns while the reader is parked on the full channel.
///
/// The flood is finite: twice what the channel holds in full chunks, more than the channel and a
/// kernel PTY buffer (tens of KiB) can take in, and the child marks a file once all of it is written.
/// The bound is checked by count, never by a wait (#1894, #2297): the reader's [`reader_probe`] shows it
/// found the channel full, then found it full again with nothing read in between (it waits on the
/// channel rather than reading on), and that by then it had read no more than the channel holds plus
/// the chunk in its hand. With nobody draining, it stays parked, so the child can never finish. Counting
/// the chunks by draining them could not measure the bound: every chunk taken frees a slot the reader
/// refills on its next retry, as often as the draining thread is preempted.
#[test]
fn a_flood_fills_the_bounded_channel_and_then_blocks() {
    let flood = 2 * CHANNEL_CHUNKS * READ_CHUNK;
    let dir = crate::TestDir::new("2094");
    let marker = dir.path("done");
    let script = format!("yes | head -c {flood}; touch '{}'", marker.display());
    let Ok((pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", &script], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    let pid = pty.child_pid();
    let mut fulls = Vec::new();
    let parked = wait_until(HANG_GUARD, || {
        fulls = crate::platform::pty::reader_probe::fulls(pid);
        fulls.len() >= 2
    });
    assert!(
        parked,
        "the reader never found the channel full twice: {fulls:?}"
    );
    assert!(
        fulls.iter().all(|&n| n == fulls[0]),
        "the reader read on while the channel was full: {fulls:?}"
    );
    let bound = (CHANNEL_CHUNKS + 1) * READ_CHUNK;
    assert!(
        fulls[0] <= bound,
        "{} bytes read with the channel full, against {bound}",
        fulls[0]
    );
    let finished = marker.exists();
    assert!(
        !finished,
        "the child wrote all {flood} bytes with nobody draining: the reader read past the bound"
    );
    // Drop with the receiver still alive and the reader parked on the full channel: a liveness bound.
    let start = Instant::now();
    drop(pty);
    assert!(start.elapsed() < HANG_GUARD, "Drop hung on a full channel");
    drop(rx);
}

/// How the drop of one PTY went: how long `Drop` itself took, when (after `Drop` began) the reaper
/// thread reaped the child, if it did, and what was done to the child, for a failure message (#2143).
struct Teardown {
    took: Duration,
    gone_after: Option<Duration>,
    trace: String,
}

impl Teardown {
    /// When the child was reaped; panics with the trace (and `context`) when it was not.
    fn gone(&self, context: &str) -> Duration {
        self.gone_after
            .unwrap_or_else(|| panic!("the reaper never reaped the child{context}\n{}", self.trace))
    }
}

/// The longest a test waits for the reaper to reap a dropped child: [`HANGUP`] gives up 6 s after
/// `Drop`, so this only bounds a hang, never a slow but healthy reap (#2143).
const REAP_CEILING: Duration = Duration::from_secs(60);

/// Spawn `script` under `sh -c`, wait for it to print `READY`, drop the PTY, and wait for the reaper
/// thread's own reap event for the child (#2143), not a wall-clock poll of its pid. `None` when the
/// environment denies a PTY.
fn drop_after_ready(script: &str) -> Option<Teardown> {
    let (pty, rx) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80).ok()?;
    assert!(wait_for(&rx, "READY", HANG_GUARD), "child never got ready");
    let pid = pty.child_pid();
    let start = Instant::now();
    drop(pty);
    let took = start.elapsed();
    let (end, events) = crate::platform::child::reap::trace::wait_end(pid, start, REAP_CEILING);
    let gone_after = match end {
        Some((at, crate::platform::child::reap::trace::Event::Reaped(_))) => Some(at - start),
        _ => None,
    };
    let mut trace = format!(
        "pid {pid}, Drop took {took:?}, waited {:?}; events since Drop:",
        start.elapsed()
    );
    for (after, event) in &events {
        trace.push_str(&format!("\n  +{after:?} {event:?}"));
    }
    if gone_after.is_none() {
        // Whether the child still runs, is an unreaped zombie, or is no longer ours.
        trace.push_str(&format!(
            "\n  now: peek = {:?}",
            crate::platform::child::reap::peek(pid)
        ));
    }
    Some(Teardown {
        took,
        gone_after,
        trace,
    })
}

/// #771: a child that ignores SIGHUP no longer hangs `Drop` in a blocking `waitpid`: it is ended after
/// the grace period (SIGTERM since #1788) and reaped.
///
/// The bound on `Drop` is a hang guard, and the child waits past it (as long as the test runs, #2311), so
/// a `Drop` that waited for the child could not return in time by the child's own exit (#2297).
#[test]
fn drop_kills_a_child_that_ignores_sighup() {
    let Some(t) = drop_after_ready(&format!(
        "trap '' HUP; echo READY; {}",
        crate::UNTIL_ORPHANED
    )) else {
        return; // no PTY available (sandbox)
    };
    assert!(t.took < HANG_GUARD, "Drop took {:?}", t.took);
    t.gone("");
}

/// A hangup whose SIGHUP grace no load outlasts (#2508): only the test ends it
/// ([`crate::platform::child::reap::release`]), once it has seen what was done to the child before.
const PATIENT_HANGUP: &crate::platform::child::Escalation = &[
    crate::platform::child::Step {
        signal: libc::SIGHUP,
        grace: HANG_GUARD,
    },
    crate::platform::child::Step {
        signal: libc::SIGTERM,
        grace: HANG_GUARD,
    },
    crate::platform::child::Step {
        signal: libc::SIGKILL,
        grace: crate::platform::child::KILL_GRACE,
    },
];

/// Spawn `script` under `sh -c`, wait for it to print `READY`, and drop the PTY with
/// [`PATIENT_HANGUP`] ([`TEST_HANGUP`]). Returns the child's pid, when `Drop` began, and the reaper's
/// trace for it when `Drop` returned (what was done to it by then). `None` when the environment denies
/// a PTY.
fn drop_patiently(
    script: &str,
) -> Option<(
    libc::pid_t,
    Instant,
    crate::platform::child::reap::trace::Trace,
)> {
    let (pty, rx) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80).ok()?;
    assert!(wait_for(&rx, "READY", HANG_GUARD), "child never got ready");
    let pid = pty.child_pid();
    TEST_HANGUP.with(|t| t.set(Some(PATIENT_HANGUP)));
    let start = Instant::now();
    drop(pty);
    TEST_HANGUP.with(|t| t.set(None));
    let at_return = crate::platform::child::reap::trace::so_far(pid, start);
    drop(rx);
    Some((pid, start, at_return))
}

/// With no test override, `Drop` and [`finish_reaping`] run on the product's schedule (#2508 review):
/// [`exit_schedule`] has one path, so this is the value the product build sees too. nvim's numbers:
/// SIGHUP, then SIGTERM and SIGKILL 2 s apart; the exit cut 100 ms (#1910).
#[test]
fn without_an_override_the_exit_schedule_is_the_products() {
    let (hangup, cut) = super::exit_schedule();
    let steps: Vec<_> = hangup.iter().map(|s| (s.signal, s.grace)).collect();
    assert_eq!(
        steps,
        [
            (libc::SIGHUP, Duration::from_secs(2)),
            (libc::SIGTERM, Duration::from_secs(2)),
            (libc::SIGKILL, crate::platform::child::KILL_GRACE),
        ]
    );
    assert_eq!(cut, Duration::from_millis(100), "the exit cut");
}

/// #1775: closing a terminal whose child ignores SIGHUP returns at once; the hangup grace and the
/// SIGKILL run on the reaper thread, which still ends and reaps the child.
///
/// #2508: the PTY is dropped with a hangup grace no load outlasts ([`PATIENT_HANGUP`]): when `Drop`
/// returns the child still runs, unreaped, and the trace shows the SIGHUP and nothing after it, so
/// `Drop` did not wait for the escalation. The test then ends the grace itself
/// ([`crate::platform::child::reap::release`]): the reaper's SIGTERM follows and the child is reaped. Per pid, so
/// no isolated copy of the test binary is needed (a process-wide hurry did this before).
#[test]
fn drop_returns_at_once_and_the_reaper_kills_a_child_that_ignores_sighup() {
    let script = format!("trap '' HUP; echo READY; {}", crate::UNTIL_ORPHANED);
    let Some((pid, start, at_return)) = drop_patiently(&script) else {
        return; // no PTY available (sandbox)
    };
    let running = crate::platform::child::reap::peek(pid);
    crate::platform::child::reap::release(pid);
    let (end, events) = crate::platform::child::reap::trace::wait_end(pid, start, REAP_CEILING);
    let trace = format!("at Drop's return: {at_return:?}; since: {events:?}");
    assert!(
        crate::platform::child::reap::trace::sent(&at_return, libc::SIGHUP),
        "Drop did not hang the child up: {trace}"
    );
    assert!(
        !crate::platform::child::reap::trace::sent(&at_return, libc::SIGTERM),
        "the escalation went on before the hangup grace ended: {trace}"
    );
    assert!(
        matches!(running, Ok(None)),
        "the child was not running when Drop returned ({running:?}): {trace}"
    );
    assert!(
        matches!(
            end,
            Some((_, crate::platform::child::reap::trace::Event::Reaped(_)))
        ),
        "the reaper never reaped the child: {trace}"
    );
    assert!(
        crate::platform::child::reap::trace::sent(&events, libc::SIGTERM),
        "no SIGTERM was sent: {trace}"
    );
}

/// #1788: as in nvim, a closed terminal's child that ignores SIGHUP gets SIGTERM after the hangup grace,
/// not SIGKILL, so its TERM handler runs and it cleans up. Outside exit the full 2 s hangup grace still
/// runs: only `finish_reaping` cuts it short (#1910).
///
/// "Not SIGKILLed" is judged by the child's own exit status (its trap's `exit 0`), not by a wall-clock
/// upper bound on when it went (#2297). "After the hangup grace" is judged by what was done before the
/// grace ended (#2508): the grace is [`PATIENT_HANGUP`]'s, which the test ends itself once it saw no
/// SIGTERM sent and no cleanup made.
#[test]
fn a_child_that_ignores_sighup_gets_sigterm_and_cleans_up() {
    assert_eq!(HANGUP[0].signal, libc::SIGHUP);
    assert_eq!(HANGUP[1].signal, libc::SIGTERM);
    assert_eq!(HANGUP[2].signal, libc::SIGKILL);
    assert_eq!(HANGUP[0].grace, Duration::from_secs(2), "KILL_TIMEOUT_MS");
    assert_eq!(HANGUP[1].grace, Duration::from_secs(2), "KILL_TIMEOUT_MS");
    let dir = crate::TestDir::new("1788");
    let marker = dir.path("cleaned");
    // #2311: the child waits only while the test runs, so a killed run does not leave it behind.
    let script = format!(
        "trap '' HUP; trap 'echo cleaned > {}; exit 0' TERM; echo READY; {}",
        marker.display(),
        crate::UNTIL_ORPHANED
    );
    let Some((pid, start, at_return)) = drop_patiently(&script) else {
        return; // no PTY available (sandbox)
    };
    let early = std::fs::read_to_string(&marker).unwrap_or_default();
    crate::platform::child::reap::release(pid);
    let (end, events) = crate::platform::child::reap::trace::wait_end(pid, start, REAP_CEILING);
    let cleaned = std::fs::read_to_string(&marker).unwrap_or_default();
    let trace = format!("at Drop's return: {at_return:?}; since: {events:?}");
    assert!(
        !crate::platform::child::reap::trace::sent(&at_return, libc::SIGTERM) && early.is_empty(),
        "SIGTERM before the hangup grace ended (marker {early:?}): {trace}"
    );
    let status = match end {
        Some((_, crate::platform::child::reap::trace::Event::Reaped(status))) => status,
        _ => panic!("the reaper never reaped the child (marker {cleaned:?}): {trace}"),
    };
    assert_eq!(cleaned.trim(), "cleaned", "the TERM handler never ran");
    assert_eq!(
        status.and_then(|s| s.code()),
        Some(0),
        "the child ended as {status:?}, not by its trap: SIGKILLed, not let to clean up\n{trace}"
    );
}

/// #771: a background job in its own process group that ignores SIGHUP keeps the slave open after the
/// shell dies, so the master never reaches EOF (on Linux a read only fails once every slave fd is
/// closed). The reader is woken by `Drop` instead, so the join cannot hang.
///
/// The job waits past the hang guard that bounds `Drop` (as long as the test runs, #2311), so a join
/// that waited for the job's EOF could not end in time by the job's own exit (#2297). The job is in its
/// own group, out of the hangup's reach, so the test kills it by the pid it wrote.
#[test]
fn drop_returns_while_a_background_job_holds_the_slave() {
    let dir = crate::TestDir::new("771");
    let pidfile = dir.path("job");
    let script = format!(
        "set -m; (trap '' HUP; {}) & echo $! > '{}'; trap '' HUP; echo READY; wait",
        crate::UNTIL_ORPHANED,
        pidfile.display()
    );
    let Some(t) = drop_after_ready(&script) else {
        return; // no PTY available (sandbox)
    };
    let job: Option<libc::pid_t> = std::fs::read_to_string(&pidfile)
        .ok()
        .and_then(|p| p.trim().parse().ok());
    if let Some(job) = job {
        // SAFETY: `job` is the test's own grandchild, leading its own group; do not leak it.
        unsafe { libc::kill(-job, libc::SIGKILL) };
    }
    assert!(job.is_some(), "the shell never wrote its job's pid");
    assert!(t.took < HANG_GUARD, "Drop took {:?}", t.took);
    t.gone("");
}

/// Everything `rx` delivers until the child closes the PTY, or `limit` passes.
fn read_all(rx: &Receiver<Vec<u8>>, limit: Duration) -> String {
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(chunk) => out.extend_from_slice(&chunk),
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// #1796: the Rust runtime ignores SIGPIPE, and an ignored signal survives exec, so in a terminal the
/// producer of `yes | head -n1` got EPIPE instead of being killed: a producer that ignores write
/// errors spins forever, and `yes` itself exits 1 rather than 141 (128 + SIGPIPE). The child now
/// starts with SIGPIPE at its default, so the pipeline ends promptly with `yes` killed by SIGPIPE.
#[test]
fn a_pipeline_ends_when_its_reader_exits() {
    let script = "(yes; echo \"yes=$?\" >&2) | head -n1; echo DONE";
    let Ok((_pty, rx)) = UnixPty::spawn_detached(&["/bin/sh", "-c", script], 24, 80) else {
        return; // no PTY available (sandbox)
    };
    // `read_all` returns at the hangup, so the bound is only a hang guard (#2297).
    let out = read_all(&rx, HANG_GUARD);
    assert!(out.contains("DONE"), "yes | head -n1 did not end: {out:?}");
    let status = 128 + libc::SIGPIPE;
    assert!(
        out.contains(&format!("yes={status}")),
        "yes was not killed by SIGPIPE: {out:?}"
    );
}

/// #1796: whatever ruse ignores (SIGPIPE, from the Rust runtime; SIGUSR2 here stands in for a signal
/// ignored when ruse started) or blocks on the spawning thread (SIGUSR1) reaches the child at its
/// default and unblocked, as in nvim.
#[test]
fn the_child_starts_with_default_dispositions_and_no_blocked_signals() {
    use crate::platform::child::signals::{
        has_perl, ignored_in, with_usr2_ignored_and_usr1_blocked, DISPOSITIONS_PL,
    };
    if !has_perl() {
        return; // no perl to report the child's dispositions
    }
    let spawned = with_usr2_ignored_and_usr1_blocked(|| {
        UnixPty::spawn_detached(&["perl", "-e", DISPOSITIONS_PL], 24, 80)
    });
    let Ok((_pty, rx)) = spawned else {
        return; // no PTY available (sandbox)
    };
    let out = read_all(&rx, HANG_GUARD);
    let line = out
        .lines()
        .find(|l| l.starts_with("ign="))
        .unwrap_or_else(|| panic!("no report from the child: {out:?}"));
    let ignored = ignored_in(line);
    for sig in ["PIPE", "USR2"] {
        assert!(
            !ignored.contains(&sig),
            "SIG{sig} is ignored in the child: {line}"
        );
    }
    assert!(
        line.contains("blk=[]"),
        "the child inherited a blocked signal: {line}"
    );
}
