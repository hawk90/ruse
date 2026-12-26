//! Command-level edit traces — the v0 product pillar (RFC-0012): every edit session is a replayable,
//! shareable list of semantic [`Command`]s. The same format is the test corpus and the `:trace save` /
//! `ruse --replay` feature. Recording at the *command* level (not keystrokes) means a trace survives keymap
//! changes; determinism is a contract — the same initial document + the same trace ⇒ the same final state,
//! which holds automatically because the core is IO-free (all external inputs are Effects).
//!
//! The file format is deliberately dependency-free and human-readable:
//! ```text
//! # ruse-trace v1 doc_hash=<hex>
//! enter_insert
//! insert_char 104
//! enter_normal
//! ```
//!
//! Ex edits are recorded too, as resolved [`ExCmd`]s (`ex_*` verbs, RFC-0020): line numbers, patterns and
//! the bytes `:r`/`:!` read are values, so replay needs no Ex parser and does no IO. A trace the editor
//! saves starts with `ex_set` lines holding the editing options the core reads, as they were when the
//! session began, and `ex_begin`/`ex_end` bracket the commands that undo as one step (`:normal`, `:g`'s
//! `normal`, a macro). These are additive verbs: a `v1` trace written before them parses and replays as
//! before.

use crate::command::{Command, CommandParseError};
use crate::editor::{apply_command, EditorOption, EditorState, ExCmd};
use crate::register::{Register, MAX_REGISTER_BYTES};

/// How far a replay may grow the document past its initial size (#1912): one maximal register value
/// ([`MAX_REGISTER_BYTES`], the `INT_MAX` E1240 limit a trace line is already held to). Each command has
/// its own ceiling (`MAX_PUT_BYTES` for a put or an indent), but a sequence of them does
/// not: `O` copies a wide indent each time, so a short trace can build gigabytes. Interactive editing has
/// no such ceiling, as nvim has none; a replay reads a file it did not write and stops with
/// [`TraceError::DocumentTooLarge`] instead (docs/design/command-engine.md §7.3).
pub const MAX_REPLAY_GROWTH: usize = MAX_REGISTER_BYTES;

/// The trace file format version.
pub const TRACE_FORMAT_VERSION: u32 = 1;

/// A recorded edit session: the initial-document fingerprint plus the commands that were applied.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Trace {
    pub format_version: u32,
    pub doc_hash: u64,
    pub commands: Vec<Command>,
}

/// Why a trace could not be parsed or replayed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TraceError {
    BadHeader(String),
    UnsupportedVersion(u32),
    BadCommand {
        line: usize,
        err: CommandParseError,
    },
    /// The initial document does not match the one the trace was recorded against.
    HashMismatch {
        expected: u64,
        actual: u64,
    },
    /// An `ex_end` with no open `ex_begin` (at `line`), or a group still open at the end of the trace
    /// (`line` is the last line).
    UnbalancedGroup {
        line: usize,
    },
    /// A record at `line` past a live limit: an `ex_edits` batch with more edits or text than
    /// `apply_edits` takes, or an `ex_register` value past the register size limit (RFC-0020 R6).
    TooLarge {
        line: usize,
    },
    /// The replay stopped: command number `command` (1-based, counting [`Trace::commands`]) left the
    /// document at `bytes`, more than [`MAX_REPLAY_GROWTH`] past its initial size (#1912).
    DocumentTooLarge {
        command: usize,
        bytes: usize,
    },
}

/// A stable, deterministic 64-bit fingerprint of the initial document (FNV-1a — not the randomized std
/// hasher, so a trace's `doc_hash` is reproducible across runs and machines).
#[must_use]
pub fn doc_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl Trace {
    /// Record a trace of `commands` applied to a document with `initial` bytes.
    #[must_use]
    pub fn record(initial: &[u8], commands: Vec<Command>) -> Trace {
        Trace {
            format_version: TRACE_FORMAT_VERSION,
            doc_hash: doc_hash(initial),
            commands,
        }
    }

    /// Record a trace whose replay starts from the editing `options` the session had when it began
    /// (RFC-0020 R4): they are written as `ex_set` lines before the commands, so a replay on a machine
    /// with another config gives the same document. Then the `registers` that held a value when it began
    /// ([`crate::RegisterStore::filled`]), as `ex_register` lines (R6), so a `p` of one replays the same
    /// text. A group still open (a `:trace save` run from inside a `:normal` or a macro) is closed at the
    /// end, so the saved trace parses.
    #[must_use]
    pub fn record_with_options(
        initial: &[u8],
        options: &[EditorOption],
        registers: &[(Option<char>, Register)],
        commands: Vec<Command>,
    ) -> Trace {
        let mut all: Vec<Command> = options
            .iter()
            .map(|o| Command::Ex(ExCmd::Set(o.clone())))
            .chain(registers.iter().map(|(name, value)| {
                Command::Ex(ExCmd::Register {
                    name: *name,
                    value: value.clone(),
                })
            }))
            .collect();
        let mut depth = 0usize;
        for c in &commands {
            match c {
                Command::Ex(ExCmd::Begin(_)) => depth += 1,
                Command::Ex(ExCmd::End) => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        all.extend(commands);
        all.extend(std::iter::repeat_n(Command::Ex(ExCmd::End), depth));
        Trace::record(initial, all)
    }

    /// Serialize to the text format.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut s = format!(
            "# ruse-trace v{} doc_hash={:016x}\n",
            self.format_version, self.doc_hash
        );
        for c in &self.commands {
            s.push_str(&c.to_line());
            s.push('\n');
        }
        s
    }

    /// Parse the text format. Blank lines and `#` comments (after the header) are ignored.
    pub fn from_text(text: &str) -> Result<Trace, TraceError> {
        let mut lines = text.lines();
        let header = lines.next().unwrap_or("");
        let (version, hash) = parse_header(header)?;
        if version != TRACE_FORMAT_VERSION {
            return Err(TraceError::UnsupportedVersion(version));
        }
        let mut commands = Vec::new();
        let mut depth = 0usize;
        let mut last = 1;
        for (i, line) in lines.enumerate() {
            last = i + 2;
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let cmd = Command::from_line(t).map_err(|err| match err {
                CommandParseError::TooLarge(_) => TraceError::TooLarge { line: i + 2 },
                err => TraceError::BadCommand { line: i + 2, err },
            })?;
            match cmd {
                Command::Ex(ExCmd::Begin(_)) => depth += 1,
                Command::Ex(ExCmd::End) => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or(TraceError::UnbalancedGroup { line: i + 2 })?;
                }
                _ => {}
            }
            commands.push(cmd);
        }
        if depth > 0 {
            return Err(TraceError::UnbalancedGroup { line: last });
        }
        Ok(Trace {
            format_version: version,
            doc_hash: hash,
            commands,
        })
    }

    /// Replay this trace onto a document with `initial` bytes, returning the final editor state. Fails if
    /// the initial bytes don't match the recorded `doc_hash` (the determinism contract's precondition), and
    /// stops with [`TraceError::DocumentTooLarge`] once a command grows the document more than
    /// [`MAX_REPLAY_GROWTH`] past `initial`.
    pub fn replay(&self, initial: &[u8]) -> Result<EditorState, TraceError> {
        self.replay_until(initial, |_| false)
    }

    /// [`Trace::replay`], stopping after the first command once `stop` holds for the state it left (a
    /// group then stays open). For fuzz tests that must bound the work a generated trace can ask for.
    /// The `trace_parse` cargo-fuzz target (`fuzz/fuzz_targets/trace_parse.rs`) mirrors this loop through
    /// the public API; keep the two in step.
    pub(crate) fn replay_until(
        &self,
        initial: &[u8],
        stop: impl FnMut(&EditorState) -> bool,
    ) -> Result<EditorState, TraceError> {
        self.replay_within(initial, MAX_REPLAY_GROWTH, stop)
    }

    /// [`Trace::replay_until`] with a `growth` budget in place of [`MAX_REPLAY_GROWTH`], so a test can
    /// reach it without building gigabytes.
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CMD-PATH: a trace replays its commands on a bare EditorState, the core's own executor"
    )]
    fn replay_within(
        &self,
        initial: &[u8],
        growth: usize,
        mut stop: impl FnMut(&EditorState) -> bool,
    ) -> Result<EditorState, TraceError> {
        let limit = initial.len().saturating_add(growth);
        let actual = doc_hash(initial);
        if actual != self.doc_hash {
            return Err(TraceError::HashMismatch {
                expected: self.doc_hash,
                actual,
            });
        }
        let mut st = EditorState::new(initial.to_vec());
        // An `ex_begin`/`ex_end` group undoes as one step, as `:normal` and a macro replay do live: the
        // OUTERMOST group holds one undo block open (an inner one folds into it, as the live block does).
        let mut depth = 0usize;
        for (i, c) in self.commands.iter().enumerate() {
            match c {
                Command::Ex(ExCmd::Begin(_)) => {
                    if depth == 0 {
                        st.doc_mut().begin_undo_block();
                    }
                    depth += 1;
                }
                Command::Ex(ExCmd::End) => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        st.doc_mut().end_undo_block();
                    }
                }
                _ => {
                    let _effects = apply_command(&mut st, c);
                    let bytes = st.bytes().len();
                    if bytes > limit {
                        return Err(TraceError::DocumentTooLarge {
                            command: i + 1,
                            bytes,
                        });
                    }
                }
            }
            if stop(&st) {
                break;
            }
        }
        Ok(st)
    }
}

fn parse_header(line: &str) -> Result<(u32, u64), TraceError> {
    // `# ruse-trace v1 doc_hash=<hex>`
    let bad = || TraceError::BadHeader(line.to_string());
    let mut version = None;
    let mut hash = None;
    for tok in line.split_whitespace() {
        if let Some(v) = tok.strip_prefix('v') {
            version = v.parse().ok();
        } else if let Some(h) = tok.strip_prefix("doc_hash=") {
            hash = u64::from_str_radix(h, 16).ok();
        }
    }
    if !line.contains("ruse-trace") {
        return Err(bad());
    }
    Ok((version.ok_or_else(bad)?, hash.ok_or_else(bad)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The source of the trace line form: `command/line_form/mod.rs`, then every other `.rs` file under
    /// `command/line_form/` in name order (#1530), so a decoder moved into a child is still scraped.
    fn line_form_source() -> String {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/command/line_form");
        let mut children: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs") && !p.ends_with("mod.rs"))
            .collect();
        children.sort();
        std::iter::once(dir.join("mod.rs"))
            .chain(children)
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect()
    }

    /// Every verb the trace codec knows, scraped from `Command::from_line`'s match arms so new verbs are
    /// fuzzed without editing this list.
    fn verbs() -> Vec<String> {
        line_form_source()
            .lines()
            .chain(include_str!("editor/ex_cmd/codec/mod.rs").lines())
            .filter_map(|l| {
                let rest = l.trim_start().strip_prefix('"')?;
                let (verb, tail) = rest.split_once('"')?;
                let ok = tail.trim_start().starts_with("=>")
                    && !verb.is_empty()
                    && verb.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
                ok.then(|| verb.to_string())
            })
            .collect()
    }

    /// Every motion token, scraped from the body of `motion_token`.
    fn motions() -> Vec<String> {
        let src = line_form_source();
        let start = src.find("fn motion_token").unwrap();
        let end = src[start..].find("fn motion_from_token").unwrap() + start;
        src[start..end]
            .lines()
            .filter_map(|l| {
                let (_, rhs) = l.split_once("=> \"")?;
                Some(rhs.split('"').next()?.to_string())
            })
            .collect()
    }

    /// A hostile argument: huge, negative, empty, non-numeric, non-ASCII or control-laden.
    fn hostile_arg() -> impl Strategy<Value = String> {
        prop_oneof![
            Just(String::new()),
            Just("0".to_string()),
            // A zero count with a char (`virtual_replace_char 0 120`, #1347).
            Just("0 120".to_string()),
            Just("-1".to_string()),
            Just("4294967295".to_string()),
            Just("18446744073709551616".to_string()),
            Just("1114112".to_string()),
            Just("55296".to_string()),
            "[0-9]{1,3}",
            "[ -~]{0,12}",
            any::<String>().prop_map(|s| s.chars().take(12).collect()),
        ]
    }

    /// #907: a trace line with a maximal count (`emacs_kill_word 4294967295`, `change 4294967295 word_fwd`)
    /// replays in bounded time. Motion steps stopped only after `count` iterations, so such a line spun for
    /// minutes on a four-byte buffer; they now stop at the first step that does not move.
    #[test]
    fn maximal_counts_replay_in_bounded_time() {
        let mut args: Vec<String> = ["4294967295", "4294967295 4294967295"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for m in motions() {
            for pre in ["", "left ", "right "] {
                args.push(format!("{pre}4294967295 {m}"));
                args.push(format!("{pre}{m} 4294967295"));
            }
        }
        let started = std::time::Instant::now();
        let mut slow = Vec::new();
        for v in verbs() {
            for a in &args {
                let line = format!("{v} {a}");
                if let Ok(c) = Command::from_line(&line) {
                    // The cost is this thread's CPU time, which load barely stretches (#2297).
                    let t = work_clock();
                    let _ = Trace::record(b"ab\nc d", vec![c]).replay(b"ab\nc d");
                    let took = work_clock() - t;
                    if took > std::time::Duration::from_millis(500) {
                        slow.push(format!("{line:?}: {took:?}"));
                    }
                }
            }
        }
        assert!(slow.is_empty(), "slow replays: {slow:#?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
    }

    /// #1347: a count of 0 never comes from a key (`0` is a motion), but a hand-edited trace can carry one
    /// (`virtual_replace_char 0 120` panicked on a subtract overflow). Every verb with a zero count, alone
    /// or paired with a char or a motion, replays on a few small documents without a panic.
    #[test]
    fn zero_counts_replay_without_a_panic() {
        let mut args: Vec<String> = ["0", "0 0", "0 120", "0 10", "0 44032"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for m in motions() {
            for pre in ["", "left ", "right "] {
                args.push(format!("{pre}0 {m}"));
                args.push(format!("{pre}{m} 0"));
            }
        }
        for v in verbs() {
            for a in &args {
                let line = format!("{v} {a}");
                if let Ok(c) = Command::from_line(&line) {
                    for initial in [&b"a\n"[..], b"", b"\tX\n", b"ab\nc d"] {
                        // A panic here fails the test; the planner's panic location names the culprit.
                        let _ = Trace::record(initial, vec![c.clone()]).replay(initial);
                    }
                }
            }
        }
    }

    /// #1347: the issue's trace line decodes to a zero count and replays as `1grx`.
    #[test]
    fn a_zero_count_virtual_replace_line_replays_as_count_one() {
        let initial = b"a\n";
        assert_eq!(
            Command::from_line("virtual_replace_char 0 120"),
            Ok(Command::VirtualReplaceChar(0, 'x'))
        );
        let text = format!(
            "# ruse-trace v1 doc_hash={:016x}\nvirtual_replace_char 0 120\n",
            doc_hash(initial)
        );
        let st = Trace::from_text(&text).unwrap().replay(initial).unwrap();
        assert_eq!(st.bytes(), b"x\n");
        assert_eq!(st.cursor().0, 0);
    }

    /// The largest document a fuzzed replay goes on editing. A hostile count makes one put grow the buffer
    /// to its 64 MiB bound (`MAX_PUT_BYTES`). Word motions were O(line²) on that one long line (#1213:
    /// one such case ran past CI's 20-minute job limit); since #1224 they are linear, but every command
    /// still makes a few O(line) passes (the wanted-column measure among them), about 10 s per command on
    /// 64 MiB in a debug build. The fuzz checks that parsing and replay never panic, not long-line speed,
    /// so the replay stops once the document is past this size: 256 KiB keeps a command under ~50 ms
    /// unoptimized while the fuzz still edits buffers well past the 4 KiB it stopped at before #1224.
    const FUZZ_DOC_LIMIT: usize = 256 << 10;

    /// Replay `cmds` on `initial` as [`Trace::replay`] does, stopping once the document passes
    /// [`FUZZ_DOC_LIMIT`].
    fn fuzz_replay(initial: &[u8], cmds: Vec<Command>) -> Result<EditorState, TraceError> {
        Trace::record(initial, cmds).replay_until(initial, |st| st.bytes().len() > FUZZ_DOC_LIMIT)
    }

    /// #1213: the case that hung CI's `rust` job. A put with a maximal count fills the buffer with one
    /// 64 MiB line; `i_CTRL-W` on it then ran for minutes (since #1224: about 1 s in release, 12 s in a
    /// debug build, nearly all of it per-command passes over the line). The fuzz replay stops after the put.
    #[test]
    fn fuzz_replay_stops_once_a_put_grows_the_buffer() {
        let cmds = [
            "set_expr_register 0",
            "paste_after 4294967295",
            "insert_delete_word_back",
        ]
        .iter()
        .map(|l| Command::from_line(l).unwrap())
        .collect();
        let started = work_clock();
        let st = fuzz_replay(b"ab\nc d", cmds).unwrap();
        let took = work_clock() - started;
        assert!(st.bytes().len() > FUZZ_DOC_LIMIT, "the put ran");
        assert!(took < std::time::Duration::from_secs(30), "{took:?}");
    }

    /// The `trace_parse` fuzz input of #1906, kept in the fuzz corpus: a `set_indents` line of level
    /// 9333334 grows the line to tens of MiB, then each `open_above` copies that indent. Unbounded, its
    /// replay took over 30 s in the fuzz build; parsing it takes microseconds.
    const INDENT_GROWTH: &[u8] = include_bytes!("../../../fuzz/corpus/trace_parse/indent-growth");

    /// #1906: the input parses within 1 s, and the fuzz replay stops after the indent grows the buffer.
    #[test]
    fn the_indent_growth_fuzz_input_parses_and_replays_in_bounded_time() {
        let text = String::from_utf8_lossy(INDENT_GROWTH);
        let started = work_clock();
        let trace = Trace::from_text(&text).unwrap();
        let parsed = work_clock() - started;
        assert!(parsed < std::time::Duration::from_secs(1), "{parsed:?}");
        assert_eq!(trace.commands.len(), 70);
        let initial = b"ab\ncd\n";
        let started = work_clock();
        let st = fuzz_replay(initial, trace.commands).unwrap();
        let took = work_clock() - started;
        assert!(st.bytes().len() > FUZZ_DOC_LIMIT, "the indent ran");
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    }

    /// The CPU time this thread has used: `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`, declared here because
    /// the kernel crate takes no `libc` dependency (the symbol is in the C library std already links).
    /// Unlike wall time it does not grow while the thread waits for a CPU, so machine load barely moves it.
    /// The layout is the 64-bit macOS/Linux one: `clockid_t` is an `int`, `timespec` two 64-bit fields.
    #[cfg(all(
        any(target_os = "macos", target_os = "linux"),
        target_pointer_width = "64"
    ))]
    #[allow(
        unsafe_code,
        reason = "one FFI call to clock_gettime; the crate denies unsafe code"
    )]
    fn thread_cpu() -> std::time::Duration {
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
        std::time::Duration::new(
            u64::try_from(t.tv_sec).unwrap(),
            u32::try_from(t.tv_nsec).unwrap(),
        )
    }

    /// The clock a test bounds work by (#2297): this thread's CPU time where [`thread_cpu`] exists, so load
    /// does not fail a cheap step; elsewhere wall time since the first call, the best there is.
    fn work_clock() -> std::time::Duration {
        #[cfg(all(
            any(target_os = "macos", target_os = "linux"),
            target_pointer_width = "64"
        ))]
        {
            thread_cpu()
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

    /// #1906, #2195: parse cost grows linearly with the trace. Eight times the lines cost about eight times
    /// the CPU (7.9-8.3× measured, idle and at load ~150), where a quadratic parse costs 64×; the bound is
    /// 32× as before: 4× over linear, so cache contention under load cannot reach it, and 2× under quadratic.
    ///
    /// It measures the thread's CPU time, not wall time: under load the wall ratio of the same parse
    /// reached 40-130× (the large parse spans scheduler quanta the small one fits inside), so a wall bound
    /// failed healthy runs (#2195). A work counter was considered and rejected: `from_text` would have to
    /// bump it, so it would count only the work the current code already does, and the regressions this
    /// guards (a rescan of the text or of `commands` per line, a front insert, string rebuilding) add work
    /// no counter placed today would see. CPU time sees any of them. Each size is the best of five runs, in
    /// turns, and a ratio past the bound is measured again (three tries) before it fails: a quadratic parse
    /// fails every try.
    #[cfg(all(
        any(target_os = "macos", target_os = "linux"),
        target_pointer_width = "64"
    ))]
    #[test]
    fn parse_time_grows_linearly_with_the_trace() {
        let text = String::from_utf8_lossy(INDENT_GROWTH);
        let (header, body) = text.split_once('\n').unwrap();
        let sized = |n: usize| format!("{header}\n{}", format!("{body}\n").repeat(n));
        let time = |t: &str| {
            let started = thread_cpu();
            let trace = Trace::from_text(t).unwrap();
            let took = thread_cpu() - started;
            assert!(!trace.commands.is_empty());
            took
        };
        let (small, large) = (sized(50), sized(400));
        let mut tries = Vec::new();
        for _ in 0..3 {
            let (mut ts, mut tl) = (std::time::Duration::MAX, std::time::Duration::MAX);
            for _ in 0..5 {
                ts = ts.min(time(&small));
                tl = tl.min(time(&large));
            }
            if tl < ts * 32 {
                return;
            }
            tries.push((ts, tl));
        }
        panic!(
            "parse of {} bytes vs {} bytes, (small, large) per try: {tries:?}",
            small.len(),
            large.len()
        );
    }

    /// A `v1` trace written before RFC-0020 (no `ex_*` verbs, no starting options) still parses and
    /// replays as it did (INV-ADDITIVE).
    #[test]
    fn a_trace_from_before_ex_verbs_still_replays() {
        let initial = b"hello\nworld\n";
        let old = format!(
            "# ruse-trace v1 doc_hash={:016x}\nmove_line_end\nenter_insert_after\ninsert_char 33\n\
             enter_normal\n# a comment\n\nmove 1 down\ndelete 1 line\n",
            doc_hash(initial)
        );
        let trace = Trace::from_text(&old).expect("an old trace parses");
        assert_eq!(trace.commands.len(), 6);
        let st = trace.replay(initial).expect("replay");
        assert_eq!(st.bytes(), b"hello!\n");
    }

    #[test]
    fn unbalanced_groups_are_typed_errors() {
        let head = format!("# ruse-trace v1 doc_hash={:016x}\n", doc_hash(b""));
        assert_eq!(
            Trace::from_text(&format!("{head}ex_end\n")),
            Err(TraceError::UnbalancedGroup { line: 2 })
        );
        assert_eq!(
            Trace::from_text(&format!("{head}ex_begin normal\nex_begin global\nex_end\n")),
            Err(TraceError::UnbalancedGroup { line: 4 })
        );
        assert!(Trace::from_text(&format!("{head}ex_begin macro\nex_end\n")).is_ok());
        // Saved from inside a group: the open groups are closed, so the file parses.
        let open = vec![
            Command::Ex(ExCmd::Begin(crate::editor::GroupKind::Macro)),
            Command::Ex(ExCmd::Begin(crate::editor::GroupKind::Normal)),
        ];
        let t = Trace::record_with_options(b"", &[], &[], open);
        assert_eq!(
            Trace::from_text(&t.to_text()).map(|t| t.commands.len()),
            Ok(4)
        );
    }

    /// The commands between `ex_begin` and `ex_end` undo as one step on replay, as `:normal` does live;
    /// without the group they are separate steps.
    #[test]
    fn a_group_replays_as_one_undo_step() {
        let initial = b"a\nb\n";
        let body = |grouped: bool| {
            let mut cmds = Vec::new();
            if grouped {
                cmds.push(Command::Ex(ExCmd::Begin(crate::editor::GroupKind::Normal)));
            }
            for at in [0, 2] {
                cmds.push(Command::Ex(ExCmd::Place(crate::text::pos::BytePos(at))));
                cmds.push(Command::AppendLineEnd);
                cmds.push(Command::InsertChar('x'));
                cmds.push(Command::EnterNormal);
                cmds.push(Command::Ex(ExCmd::UndoSync));
            }
            if grouped {
                cmds.push(Command::Ex(ExCmd::End));
            }
            cmds.push(Command::Undo);
            Trace::record(initial, cmds).replay(initial).unwrap()
        };
        assert_eq!(body(true).bytes(), b"a\nb\n");
        assert_eq!(body(false).bytes(), b"ax\nb\n");
    }

    /// A v1 trace written before `ExCmd::Place` carried a `BytePos` (RFC-0022 slice 2) still parses to
    /// the same command, encodes back to the same text, and replays to the same cursor (INV-ADDITIVE).
    #[test]
    fn a_v1_ex_place_line_decodes_to_the_same_byte_position() {
        let initial = b"ab\ncd\n";
        let text = "# ruse-trace v1 doc_hash=58100c163f98d177\nex_place 4\n";
        let t = Trace::from_text(text).unwrap();
        assert_eq!(
            t.commands,
            vec![Command::Ex(ExCmd::Place(crate::text::pos::BytePos(4)))]
        );
        assert_eq!(t.to_text(), text);
        assert_eq!(
            t.replay(initial).unwrap().cursor(),
            crate::text::pos::BytePos(4)
        );
    }

    /// A saved trace starts from the session's options, whatever the replaying defaults are.
    #[test]
    fn starting_options_are_replayed_first() {
        let initial = b"x Foo foo\n";
        let search = Command::Search {
            op: crate::command::SearchOp::Move,
            count: 1,
            pattern: "foo".into(),
            backward: false,
            offset: crate::command::SearchOffset::None,
        };
        let opts = [
            EditorOption::IgnoreCase(true),
            EditorOption::SmartCase(true),
        ];
        let t = Trace::record_with_options(initial, &opts, &[], vec![search.clone()]);
        let t = Trace::from_text(&t.to_text()).unwrap();
        assert_eq!(t.replay(initial).unwrap().cursor().0, 2);
        let plain = Trace::record(initial, vec![search]);
        assert_eq!(plain.replay(initial).unwrap().cursor().0, 6);
        let t = Trace::record_with_options(initial, &opts, &[], vec![]);
        assert!(t
            .to_text()
            .contains("ex_set ignorecase 1\nex_set smartcase 1\n"));
    }

    /// The registers filled before the trace began are written after the options (RFC-0020 R6), so a put
    /// of one replays the same text.
    #[test]
    fn starting_registers_are_replayed_before_the_commands() {
        let initial = b"a\n";
        let regs = [
            (None, Register::linewise(b"un\n".to_vec())),
            (Some('q'), Register::charwise(b"Q".to_vec())),
        ];
        let cmds = vec![
            Command::Paste {
                count: 1,
                after: true,
                move_after: false,
            },
            Command::SetRegister(Some('q')),
            Command::Paste {
                count: 1,
                after: true,
                move_after: false,
            },
        ];
        let t = Trace::record_with_options(initial, &[], &regs, cmds);
        let text = t.to_text();
        assert!(
            text.contains("ex_register - l 756e0a\nex_register 113 c 51\n"),
            "{text}"
        );
        let st = Trace::from_text(&text).unwrap().replay(initial).unwrap();
        assert_eq!(st.bytes(), b"a\nuQn\n");
    }

    /// A record past a live limit is a typed error, found without decoding its bytes.
    #[test]
    fn records_past_the_live_limits_are_typed_errors() {
        let head = format!("# ruse-trace v1 doc_hash={:016x}\n", doc_hash(b""));
        let many = "0:0:- ".repeat(crate::MAX_APPLY_EDITS + 1);
        assert_eq!(
            Trace::from_text(&format!("{head}ex_edits lsp {many}\n")),
            Err(TraceError::TooLarge { line: 2 })
        );
    }

    /// The #1912 growth sequence at a test size: a put of `width` spaces before `a` makes that line's
    /// indent `width` wide, then each `open_above` copies the indent (autoindent) and `undo_newer` changes
    /// nothing. With `leave` an `enter_normal` follows each open instead, which drops the untyped indent
    /// as nvim does.
    fn growth_trace(initial: &[u8], width: usize, opens: usize, leave: bool) -> Trace {
        let mut lines = vec![
            "ex_register - c 20".to_string(),
            format!("paste_before {width}"),
        ];
        for _ in 0..opens {
            lines.push("open_above".into());
            lines.push(if leave { "enter_normal" } else { "undo_newer" }.into());
        }
        let text = format!(
            "# ruse-trace v1 doc_hash={:016x}\n{}\n",
            doc_hash(initial),
            lines.join("\n")
        );
        Trace::from_text(&text).unwrap()
    }

    /// #1912: a trace whose commands each stay within their own ceiling, but which together grow the
    /// document past the replay budget, stops with a typed error naming the command that crossed it, not
    /// with a silently truncated result.
    #[test]
    fn a_trace_that_grows_the_document_past_the_budget_stops_with_a_typed_error() {
        let initial = b"a\n";
        let mib = 1 << 20;
        let trace = growth_trace(initial, mib, 20, false);
        let Err(err) = trace.replay_within(initial, 4 * mib, |_| false) else {
            panic!("the replay ran past the budget");
        };
        // The put (command 2) adds 1 MiB; each open adds 1 MiB and a newline more, so the third open,
        // command 7 (two records per open after the first two), is the first past 4 MiB of growth.
        let TraceError::DocumentTooLarge { command, bytes } = err else {
            panic!("{err:?}");
        };
        assert_eq!(command, 7);
        assert_eq!(bytes, initial.len() + 4 * mib + 3);
    }

    /// #1912: the budget counts growth past the initial document, so a large file that a trace does not
    /// grow replays as before, and a session that leaves insert after each open (dropping the untyped
    /// indent, as nvim does) stays within it.
    #[test]
    fn the_replay_budget_counts_growth_and_leaves_normal_traces_alone() {
        let mib = 1 << 20;
        let initial = b"a\n";
        let st = growth_trace(initial, mib, 20, true)
            .replay_within(initial, 4 * mib, |_| false)
            .unwrap();
        assert_eq!(st.bytes().len(), mib + initial.len() + 20);

        let big = vec![b'x'; 8 * mib];
        let trace = Trace::from_text(&format!(
            "# ruse-trace v1 doc_hash={:016x}\nenter_insert\ninsert_char 104\nenter_normal\n",
            doc_hash(&big)
        ))
        .unwrap();
        let st = trace.replay_within(&big, mib, |_| false).unwrap();
        assert_eq!(st.bytes().len(), 8 * mib + 1);
        assert_eq!(MAX_REPLAY_GROWTH, MAX_REGISTER_BYTES);
    }

    #[test]
    fn verb_scrape_finds_the_codec() {
        let v = verbs();
        assert!(v.len() > 50, "verb scrape found only {}", v.len());
        assert!(v.iter().any(|x| x == "insert_char"));
    }

    proptest! {
        #![proptest_config(crate::test_cases(512))]

        /// Arbitrary text never panics the trace parser: it is a trace or a typed error.
        #[test]
        fn from_text_never_panics_on_arbitrary_text(s in any::<String>()) {
            let _ = Trace::from_text(&s);
            let _ = Trace::from_text(&format!("# ruse-trace v1 doc_hash=0\n{s}"));
        }

        /// Arbitrary bytes, lossily decoded the way a reader of a corrupt file would see them.
        #[test]
        fn from_text_never_panics_on_arbitrary_bytes(b in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = Trace::from_text(&String::from_utf8_lossy(&b));
        }

        /// Every known verb with a hostile argument parses or errors; whatever parses re-serializes to a
        /// line that parses back to the same command, and survives replay on a small document.
        #[test]
        fn known_verbs_with_hostile_args_never_panic(
            picks in proptest::collection::vec((any::<proptest::sample::Index>(), hostile_arg()), 1..8),
            initial in "[a-c \n]{0,24}",
        ) {
            let verbs = verbs();
            let mut text = format!("# ruse-trace v1 doc_hash={:016x}\n", doc_hash(initial.as_bytes()));
            for (i, arg) in &picks {
                text.push_str(&format!("{} {}\n", verbs[i.index(verbs.len())], arg));
            }
            // Parse line by line so one bad line does not hide the rest.
            let mut cmds = Vec::new();
            for line in text.lines().skip(1) {
                if let Ok(c) = Command::from_line(line) {
                    let again = Command::from_line(&c.to_line());
                    prop_assert_eq!(again.as_ref(), Ok(&c), "line {:?}", line);
                    cmds.push(c);
                }
            }
            let _ = Trace::from_text(&text);
            let _ = fuzz_replay(initial.as_bytes(), cmds);
        }
    }
}
