//! The central scheduler's wake-up (RFC-0038 slice 1, D-079, #1870) through the real binary on an 80x24
//! PTY: a `:terminal`'s output is painted when it arrives, with no key and no polling tick, and an idle
//! `:terminal` costs the event loop no passes. `RUSE_SCHED=tick` (the one-release kill-switch) brings the
//! 33 ms tick back. The pass count comes from the debug build's `RUSE_DEBUG_PASS_FILE`. The child is
//! `/bin/sh` (the harness sets no SHELL).

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::{Duration, Instant};
use support::{Editor, Scratch};

/// How many passes the editor's main loop has made, as it last wrote them to `file`.
fn passes(file: &Path) -> u64 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Start ruse in `dir` with `env`, counting its passes in `passes.txt`, and open a `:terminal` whose shell
/// shows its prompt.
fn terminal(dir: &Scratch, env: &[&str]) -> (Editor, std::path::PathBuf) {
    let file = dir.path("passes.txt");
    let pass_env = format!("RUSE_DEBUG_PASS_FILE={}", file.display());
    let env: Vec<&str> = env.iter().copied().chain([pass_env.as_str()]).collect();
    let mut ed = Editor::start_env(dir, &[], &env);
    ed.keys_then_wait_for(":terminal\r", "$");
    (ed, file)
}

/// Output that arrives a second after the last key is painted without another key: the PTY reader wakes
/// the loop (on Unix there is no tick left to pick it up). It must show well before the first idle timer
/// (the disk check, `persist::journal::IDLE` = 4 s after the last key), which would paint it too.
#[test]
fn terminal_output_paints_without_a_key() {
    for env in [&[][..], &["RUSE_SCHED=tick"][..]] {
        let dir = Scratch::new();
        let (mut ed, _) = terminal(&dir, env);
        // The typed line echoes `ruse_$((6*7))`; only the shell's output reads `ruse_42`.
        let typed = Instant::now();
        ed.keys("sleep 1; echo ruse_$((6*7))\r");
        ed.wait_for("ruse_42");
        let took = typed.elapsed();
        assert!(
            took < Duration::from_millis(3500),
            "{env:?}: painted after {took:?}"
        );
        ed.keys("\u{1c}\u{e}:qa!\r");
        assert_eq!(ed.exit_status(), 0, "{env:?}");
    }
}

/// An idle `:terminal` makes the loop pass at most once a second (an idle timer, the disk check every
/// `persist::journal::IDLE`, may fall in the window), where the kill-switch's tick makes about 30.
#[test]
fn an_idle_terminal_makes_no_passes() {
    let dir = Scratch::new();
    let (mut ed, file) = terminal(&dir, &[]);
    ed.settle();
    let before = passes(&file);
    std::thread::sleep(Duration::from_secs(1));
    let idle = passes(&file) - before;
    assert!(idle <= 1, "{idle} passes in an idle second");
    ed.keys("\u{1c}\u{e}:qa!\r");
    assert_eq!(ed.exit_status(), 0);

    let dir = Scratch::new();
    let (mut ed, file) = terminal(&dir, &["RUSE_SCHED=tick"]);
    ed.settle();
    let before = passes(&file);
    std::thread::sleep(Duration::from_secs(1));
    let ticked = passes(&file) - before;
    assert!(ticked >= 10, "the kill-switch ticked only {ticked} times");
    ed.keys("\u{1c}\u{e}:qa!\r");
    assert_eq!(ed.exit_status(), 0);
}
