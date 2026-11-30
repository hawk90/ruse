//! CTRL-C interrupts a long-running command through the real binary on a PTY (#898, #682, #683, #787).
//!
//! Raw mode makes CTRL-C a key, so only the terminal shows whether the editor reads it while it is busy.
//! Each test starts a command that would run for a long time (a self-invoking macro, a huge count-insert,
//! a `:g` over many lines), sends CTRL-C while it runs, then `:wq`. Expected, as in nvim (`got_int`): the
//! command stops within moments, the editor takes the next keys, and the file shows the work stopped early.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};
use support::{Editor, Scratch};

const CTRL_C: &[u8] = b"\x03";

/// How long the editor may take, from CTRL-C to the end of `:wq`, to count as responsive. A debug build
/// under a 16-process CPU load takes at most about 0.4 s for each test here (#1294: the count insert took
/// up to 5 s before a window scrolled into its 1 MB line stopped laying out the rows it skips).
const RESPONSIVE: Duration = Duration::from_secs(5);

/// Let the long command get going, interrupt it, then save and quit. Returns how long the editor took from
/// CTRL-C to exiting, failing the test if it did not exit within [`RESPONSIVE`].
fn interrupt_then_wq(ed: &mut Editor) -> Duration {
    std::thread::sleep(Duration::from_millis(300));
    let t0 = Instant::now();
    ed.send(CTRL_C);
    ed.send(b":wq\r");
    let status = ed.exit_within(RESPONSIVE);
    let took = t0.elapsed();
    assert_eq!(status, Some(0), "no exit {took:?} after CTRL-C");
    took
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
    interrupt_then_wq(&mut ed);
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
    interrupt_then_wq(&mut ed);
    let text = std::fs::read(dir.path("f.txt")).unwrap();
    assert!(text.len() < 100_000_000, "{} bytes", text.len());
    assert!(text.starts_with(b"xx"), "the repeat ran");
}

#[test]
fn ctrl_c_stops_a_global_normal_over_many_lines() {
    let dir = Scratch::new();
    let lines = 200_000;
    dir.file("f.txt", "a\n".repeat(lines).as_bytes());
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.send(b":g/a/normal Ab\r");
    interrupt_then_wq(&mut ed);
    let text = String::from_utf8(std::fs::read(dir.path("f.txt")).unwrap()).unwrap();
    assert_eq!(text.lines().count(), lines);
    let done = text.lines().filter(|l| *l == "ab").count();
    assert!(
        done < lines,
        "CTRL-C did not stop the :g ({done} lines changed)"
    );
}

/// #855: CTRL-C ends a `:!` that would run for half a minute, and the editor takes the next keys.
#[test]
fn ctrl_c_cancels_a_shell_command() {
    let dir = Scratch::new();
    dir.file("f.txt", b"a\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.send(b":!sleep 30\r");
    interrupt_then_wq(&mut ed);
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
    let t0 = Instant::now();
    ed.send(b":r !read -r x </dev/tty; echo rc=$?\r");
    ed.send(b":wq\r");
    let status = ed.exit_within(RESPONSIVE);
    assert_eq!(status, Some(0), "no exit {:?} after the read", t0.elapsed());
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
            "printf 'a\\nb\\n'; : > '{}'; sleep 30; echo c\n",
            marker.display()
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
        support::wait_until(Duration::from_secs(5), || marker.exists()),
        "the filter never ran"
    );
    let t0 = Instant::now();
    ed.send(CTRL_C);
    // The buffer after the interrupt, written aside; then one undo, and the file itself.
    ed.send(format!(":w {}\ru:wq\r", part.display()).as_bytes());
    let status = ed.exit_within(RESPONSIVE);
    assert_eq!(status, Some(0), "no exit {:?} after CTRL-C", t0.elapsed());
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
    let t0 = Instant::now();
    ed.send(b"99999999/foo\rD:wq\r");
    assert_eq!(ed.exit_within(RESPONSIVE), Some(0), "{:?}", t0.elapsed());
    assert_eq!(std::fs::read(dir.path("f.txt")).unwrap(), b"foo\nbar\n\n");
}
