//! CTRL-C interrupts a long-running command through the real binary on a PTY (#898, #682, #683, #787).
//!
//! Raw mode makes CTRL-C a key, so only the terminal shows whether the editor reads it while it is busy.
//! Each test starts a command that would run for a long time (a self-invoking macro, a huge count-insert,
//! a `:g` over many lines), sends CTRL-C while it runs, then `:wq`. Expected, as in nvim (`got_int`): the
//! command stops within moments, the editor takes the next keys, and the file shows the work stopped early.

#![cfg(unix)]

use crate::support;

use std::path::Path;
use std::time::{Duration, Instant};
use support::{Editor, Scratch};

const CTRL_C: &[u8] = b"\x03";

/// The count insert's CPU from CTRL-C to exit grows with what it inserted before CTRL-C (stopping it,
/// writing the line, laying out the window over it), so its bound is per MB inserted plus a constant
/// rather than [`CPU_BUDGET`]: a fixed bound would fail a fast machine that inserts more in the 300 ms.
/// Measured (debug build, Apple Silicon, load ~250 on 12 CPUs, 2026-12-12; CTRL-C sent 50 ms to 3 s after
/// the insert started): 0.78 s for 6.9 MB, 1.04 s for 9.4 MB, 1.85 s for 17.4 MB, 2.76 s for 25.3 MB,
/// 3.49 s for 31.5 MB: about 0.11 s per MB and nothing fixed worth the name. The bound is 3x that rate
/// plus 0.5 s; #1294's regression (5 s laying out the rows of a 1 MB line) is far over it. That CTRL-C
/// stops the insert at all is the file-size check's job, not this one's.
const COUNT_INSERT_BASE: Duration = Duration::from_millis(500);
/// See [`COUNT_INSERT_BASE`].
const COUNT_INSERT_PER_MB: Duration = Duration::from_millis(330);

/// The most CPU time (user + system) the editor may spend from the step (CTRL-C, or the command itself) to
/// its exit: the interrupt, the rest of the command, `:wq`. CTRL-C must stop the command "within moments",
/// and what made that fail before was work, not waiting (#1294: the count insert took up to 5 s laying out
/// the rows of its 1 MB line). A wall-clock budget also counts the time a loaded machine gives the CPU to
/// others (#2287), so the work is bounded on CPU time, which load barely inflates, and the wall clock only
/// by [`support::HANG_GUARD`]. Measured (debug build, Apple Silicon, load ~270 on 12 CPUs, 2026-12-12):
/// 15-70 ms for every test that uses it. 0.5 s is 7x the worst of those, about 3x on a CI runner half
/// as fast, and still fails a step that costs seconds, as #1294's did.
const CPU_BUDGET: Duration = Duration::from_millis(500);

/// Wait (bounded by [`support::HANG_GUARD`]) for the editor to exit with status 0 after `what`, sent at
/// `t0` when the editor had used `at_step` of CPU ([`Editor::cpu_now`]), and return the CPU it spent from
/// then to its exit; `None` where the platform gives no live reading.
fn cpu_to_exit(
    ed: &mut Editor,
    what: &str,
    t0: Instant,
    at_step: Option<Duration>,
) -> Option<Duration> {
    let status = ed.exit_within(support::HANG_GUARD);
    let took = t0.elapsed();
    assert_eq!(status, Some(0), "no exit {took:?} after {what}");
    let total = ed.cpu_time().expect("the editor was reaped");
    Some(total.saturating_sub(at_step?))
}

/// As [`cpu_to_exit`], then check the CPU against [`CPU_BUDGET`].
fn exits_within_budget(ed: &mut Editor, what: &str, t0: Instant, at_step: Option<Duration>) {
    if let Some(cpu) = cpu_to_exit(ed, what, t0, at_step) {
        assert!(
            cpu < CPU_BUDGET,
            "{cpu:?} of CPU from {what} to exit (budget {CPU_BUDGET:?})"
        );
    }
}

/// Interrupt the long command (the caller first waits until it runs: [`wait_until_busy`] or a marker),
/// then save and quit. Returns the CPU the editor spent from
/// CTRL-C to its exit ([`cpu_to_exit`]); the caller checks it.
fn interrupt_then_wq(ed: &mut Editor) -> Option<Duration> {
    let at_step = ed.cpu_now();
    let t0 = Instant::now();
    ed.send(CTRL_C);
    ed.send(b":wq\r");
    cpu_to_exit(ed, "CTRL-C", t0, at_step)
}

/// CPU the editor must spend on the work just sent before CTRL-C goes in: proof the work is running, so
/// the interrupt cannot land before it starts. A fixed 300 ms wait stood in for this and failed under
/// load, where the editor had not begun the repeat when CTRL-C came (#2285). Every interrupted command
/// here runs for seconds, far past this.
const BUSY: Duration = Duration::from_millis(100);

/// Wait until the editor has spent [`BUSY`] of CPU since now, bounded by [`support::HANG_GUARD`], and
/// return true. Only on a platform that gives no CPU reading at all does it return false at once: nothing
/// then shows the work runs, and a fixed wait would only guess it (#2297), so the caller skips the test.
/// An editor that exited (a crash on the command) fails here, never skips.
#[must_use]
fn wait_until_busy(ed: &mut Editor) -> bool {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return false;
    }
    let Some(base) = ed.cpu_now() else {
        panic!(
            "no CPU reading: the editor exited on the command ({:?})",
            ed.try_status()
        );
    };
    let busy = support::wait_until(support::HANG_GUARD, || {
        assert!(ed.is_running(), "the editor exited on the command");
        ed.cpu_now()
            .is_some_and(|now| now.saturating_sub(base) >= BUSY)
    });
    assert!(busy, "the work never ran {BUSY:?} of CPU");
    true
}

/// [`interrupt_then_wq`] with the post-CTRL-C CPU checked against [`CPU_BUDGET`].
fn interrupt_then_wq_within_budget(ed: &mut Editor) {
    if let Some(cpu) = interrupt_then_wq(ed) {
        assert!(
            cpu < CPU_BUDGET,
            "{cpu:?} of CPU from CTRL-C to exit (budget {CPU_BUDGET:?})"
        );
    }
}

#[test]
fn ctrl_c_stops_a_self_invoking_macro() {
    let dir = Scratch::new();
    dir.file("f.txt", b"\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    // `qaq` empties a; `qaix<Esc>@aq` records a macro that inserts an `x` and calls itself. It never
    // fails, so only the 100,000-key cap (20,000 runs of its 5 keys) or CTRL-C ends it.
    ed.keys("qaqqaix\x1b@aq");
    ed.send(b"@a");
    if !wait_until_busy(&mut ed) {
        return; // no CPU reading on this platform
    }
    interrupt_then_wq_within_budget(&mut ed);
    let text = std::fs::read(dir.path("f.txt")).unwrap();
    let xs = text.iter().filter(|&&c| c == b'x').count();
    assert!(xs > 1, "the macro ran ({xs} x)");
    assert!(xs < 20_000, "CTRL-C did not stop the macro: {xs} x");
}

#[test]
fn ctrl_c_stops_a_huge_count_insert_and_leaves_insert() {
    let dir = Scratch::new();
    dir.file("f.txt", b"\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    // 999999999 copies would be a gigabyte; the repeat is lazy and stops on CTRL-C (#683), and the
    // `<Esc>` that ends it still runs, so `:wq` is read in Normal mode.
    ed.send(b"999999999ix\x1b");
    if !wait_until_busy(&mut ed) {
        return; // no CPU reading on this platform
    }
    let cpu = interrupt_then_wq(&mut ed);
    let text = std::fs::read(dir.path("f.txt")).unwrap();
    assert!(text.len() < 100_000_000, "{} bytes", text.len());
    assert!(text.starts_with(b"xx"), "the repeat ran");
    if let Some(cpu) = cpu {
        let mb = text.len() as f64 / 1e6;
        let budget = COUNT_INSERT_BASE + COUNT_INSERT_PER_MB.mul_f64(mb);
        assert!(
            cpu < budget,
            "{cpu:?} of CPU from CTRL-C to exit for {mb:.2} MB inserted (budget {budget:?})"
        );
    }
}

#[test]
fn ctrl_c_stops_a_global_normal_over_many_lines() {
    let dir = Scratch::new();
    let lines = 200_000;
    dir.file("f.txt", "a\n".repeat(lines).as_bytes());
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.send(b":g/a/normal Ab\r");
    if !wait_until_busy(&mut ed) {
        return; // no CPU reading on this platform
    }
    interrupt_then_wq_within_budget(&mut ed);
    let text = String::from_utf8(std::fs::read(dir.path("f.txt")).unwrap()).unwrap();
    assert_eq!(text.lines().count(), lines);
    let done = text.lines().filter(|l| *l == "ab").count();
    assert!(
        done < lines,
        "CTRL-C did not stop the :g ({done} lines changed)"
    );
}

/// #855: CTRL-C ends a `:!` that would run for as long as the test does, and the editor takes the next
/// keys. Its wait (`hygiene::UNTIL_ORPHANED`) outlasts [`support::HANG_GUARD`], so a CTRL-C that did not end
/// it fails rather than waiting it out, and it ends with the test however the test ends (#2552).
#[test]
fn ctrl_c_cancels_a_shell_command() {
    let dir = Scratch::new();
    dir.file("f.txt", b"a\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    // The marker says the shell is running; the editor waits idle on it, so no CPU shows that.
    ed.send(format!(":!: > started; {}\r", support::hygiene::UNTIL_ORPHANED).as_bytes());
    assert!(
        support::wait_until(support::HANG_GUARD, || dir.path("started").exists()),
        "the shell command started"
    );
    interrupt_then_wq_within_budget(&mut ed);
    assert_eq!(std::fs::read(dir.path("f.txt")).unwrap(), b"a\n");
}

/// #1837: a shell command that reads `/dev/tty` fails at once instead of hanging until CTRL-C: as in nvim
/// v0.12.6, the shell runs with no controlling terminal (its own session), so the open gives ENXIO. Before,
/// the shell's group had the editor's terminal as a background group and SIGTTIN stopped it.
#[test]
fn a_shell_command_reading_dev_tty_fails_at_once() {
    let dir = Scratch::new();
    dir.file("f.txt", b"a\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    let at_step = ed.cpu_now();
    let t0 = Instant::now();
    ed.send(b":r !read -r x </dev/tty; echo rc=$?\r");
    ed.send(b":wq\r");
    exits_within_budget(&mut ed, "the read", t0, at_step);
    let text = String::from_utf8(std::fs::read(dir.path("f.txt")).unwrap()).unwrap();
    assert!(text.starts_with("a\n") && text.contains("rc="), "{text:?}");
    assert!(!text.contains("rc=0"), "{text:?}");
}

/// #1747: CTRL-C during a filter keeps what the command wrote before it, as nvim v0.12.6's `do_filter`
/// does with `'shelltemp'` on and off alike (measured in a tmux PTY: `:2,3!sh -c 'printf "a\nb\n"; sleep
/// 5; echo c'` and CTRL-C give `one a b four`, and one `u` brings `two three` back). `run` is what starts
/// the filter on lines 2-3 once the option is set: `:{range}!`, or `gq` with `'formatprg'`.
fn interrupted_filter_keeps_partial_output(shelltemp: bool, run: &str) {
    let dir = Scratch::new();
    dir.file("f.txt", b"one\ntwo\nthree\nfour\n");
    let marker = dir.path("printed");
    // The marker tells the test the partial output is written, so CTRL-C comes after it.
    let slow = dir.file(
        "slow.sh",
        format!(
            "printf 'a\\nb\\n'; : > '{}'; {}; echo c\n",
            marker.display(),
            support::hygiene::UNTIL_ORPHANED
        )
        .as_bytes(),
    );
    let part = dir.path("part.txt");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    let opt = if shelltemp {
        "shelltemp"
    } else {
        "noshelltemp"
    };
    ed.keys(&format!(":set {opt}\r"));
    ed.keys(&run.replace("SLOW", &slow.display().to_string()));
    assert!(
        support::wait_until(support::HANG_GUARD, || marker.exists()),
        "the filter never ran"
    );
    let at_step = ed.cpu_now();
    let t0 = Instant::now();
    ed.send(CTRL_C);
    // The buffer after the interrupt, written aside; then one undo, and the file itself.
    ed.send(format!(":w {}\ru:wq\r", part.display()).as_bytes());
    exits_within_budget(&mut ed, "CTRL-C", t0, at_step);
    assert_eq!(
        String::from_utf8(std::fs::read(&part).unwrap()).unwrap(),
        "one\na\nb\nfour\n",
        "{opt}: the partial output replaces the lines"
    );
    assert_eq!(
        String::from_utf8(std::fs::read(dir.path("f.txt")).unwrap()).unwrap(),
        "one\ntwo\nthree\nfour\n",
        "{opt}: one undo restores the lines"
    );
}

#[test]
fn ctrl_c_keeps_a_filters_partial_output_through_a_pipe() {
    interrupted_filter_keeps_partial_output(false, ":2,3!sh SLOW\r");
}

#[test]
fn ctrl_c_keeps_a_filters_partial_output_through_temp_files() {
    interrupted_filter_keeps_partial_output(true, ":2,3!sh SLOW\r");
}

#[test]
fn ctrl_c_keeps_a_formatprg_filters_partial_output() {
    interrupted_filter_keeps_partial_output(false, ":set formatprg=sh\\ SLOW\r2Ggqj");
    interrupted_filter_keeps_partial_output(true, ":set formatprg=sh\\ SLOW\r2Ggqj");
}

#[test]
fn a_huge_search_count_returns_at_once() {
    let dir = Scratch::new();
    dir.file("f.txt", b"foo\nbar\nfoo\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    // The walk over the two matches is periodic, so 99999999 steps cost two (#682); nvim lands on line 3.
    let at_step = ed.cpu_now();
    let t0 = Instant::now();
    ed.send(b"99999999/foo\rD:wq\r");
    exits_within_budget(&mut ed, "the search", t0, at_step);
    assert_eq!(std::fs::read(dir.path("f.txt")).unwrap(), b"foo\nbar\n\n");
}
