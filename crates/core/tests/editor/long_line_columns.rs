//! #1109: the wanted screen column (`curswant`, measured after every command since #1103) and the block
//! geometry walk a long non-ASCII line in linear time. Before the fix each character's width re-segmented
//! the whole line, so one `$` on a long CJK line took seconds. The bound is loose (debug build); the
//! quadratic version is orders of magnitude over it. It bounds this thread's CPU time, which a loaded
//! machine barely stretches, not wall time (#2297).

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: the test drives a bare EditorState with the core's apply_command"
)]

use std::time::Duration;

use ruse_core::{apply_command, Command, EditorState, Motion, SelectKind};

/// Two long lines of `unit`, so `j`/`k` have somewhere to go.
fn two_lines(unit: &str, n: usize) -> Vec<u8> {
    let line = unit.repeat(n);
    format!("{line}\n{line}\n").into_bytes()
}

/// The clock the work is bounded by: this thread's CPU time (`clock_gettime(CLOCK_THREAD_CPUTIME_ID)`,
/// declared here as core's trace tests do, since the kernel crate takes no `libc` dependency), where the
/// layout is known (64-bit macOS and Linux); elsewhere wall time since the first call, the best there is.
fn work_clock() -> Duration {
    #[cfg(all(
        any(target_os = "macos", target_os = "linux"),
        target_pointer_width = "64"
    ))]
    {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        extern "C" {
            fn clock_gettime(clock: i32, tp: *mut Timespec) -> i32;
        }
        #[cfg(target_os = "macos")]
        const CLOCK_THREAD_CPUTIME_ID: i32 = 16;
        #[cfg(target_os = "linux")]
        const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
        let mut t = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `t` is a valid, writable `struct timespec` for this target, and the clock id is the
        // platform's CLOCK_THREAD_CPUTIME_ID.
        let rc = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &raw mut t) };
        assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
        Duration::new(
            u64::try_from(t.tv_sec).unwrap(),
            u32::try_from(t.tv_nsec).unwrap(),
        )
    }
    #[cfg(not(all(
        any(target_os = "macos", target_os = "linux"),
        target_pointer_width = "64"
    )))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
}

fn run(bytes: Vec<u8>, cmds: &[Command]) -> (EditorState, Duration) {
    let mut st = EditorState::new(bytes);
    let start = work_clock();
    for c in cmds {
        apply_command(&mut st, c);
    }
    (st, work_clock() - start)
}

const LIMIT: Duration = Duration::from_secs(5);

#[test]
fn vertical_moves_and_dollar_on_a_long_non_ascii_line_are_linear() {
    // 60k wide Hangul syllables (180 kB per line), and a combining-mark line (`e` + U+0301).
    for (unit, n) in [("가", 60_000), ("e\u{301}", 60_000)] {
        let bytes = two_lines(unit, n);
        let line_len = unit.len() * n;
        let (st, took) = run(
            bytes,
            &[
                Command::MoveLineEnd,
                Command::Move(1, Motion::Down),
                Command::Move(1, Motion::Up),
                Command::MoveLineStart,
                Command::Move(1, Motion::Down),
            ],
        );
        assert!(took < LIMIT, "{unit:?}: {took:?}");
        assert_eq!(st.cursor().0, line_len + 1, "{unit:?}: column 0 of line 2");
    }
}

#[test]
fn a_visual_block_over_long_non_ascii_lines_is_linear() {
    let n = 60_000;
    let (st, took) = run(
        two_lines("가", n),
        &[
            Command::EnterVisual {
                kind: SelectKind::Blockwise,
            },
            Command::MoveLineEnd,
            Command::Move(1, Motion::Down),
            Command::YankSelection,
        ],
    );
    assert!(took < LIMIT, "{took:?}");
    assert_eq!(
        st.cursor().0,
        0,
        "a block yank returns to the top-left corner"
    );
}
