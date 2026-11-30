//! `shell.rs`'s tests: the argv and command lines nvim builds, and the runner.

#![allow(clippy::print_stderr)] // test-only skip diagnostics when an expected POSIX tool is absent

use super::*;
use std::time::{Duration, Instant};

/// `sh -c`, whatever `$SHELL` the tests run under.
static SH: std::sync::LazyLock<Shell> =
    std::sync::LazyLock::new(|| Shell::new("sh", DEFAULT_CMDFLAG));

/// Whether `program` resolves on PATH — skip a test gracefully when the tool is missing.
fn has(program: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {program}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn shell(program: &str, cmdflag: &str) -> Shell {
    Shell::new(program, cmdflag)
}

/// `sh -c` with `'shelltemp'` on and `'shellredir'` `redir`.
fn temp_sh(redir: &str) -> Shell {
    Shell {
        temp: true,
        redir: redir.into(),
        ..Shell::new("sh", DEFAULT_CMDFLAG)
    }
}

/// #1815: `'shellredir'`'s default follows the shell's name as nvim v0.12.6's does (`$SHELL` set to a
/// link of that name, `:echo &srr`): the name after the last `/`, up to the first space.
#[test]
fn shellredir_default_follows_the_shell_name() {
    for (program, want) in [
        ("sh", ">%s 2>&1"),
        ("/bin/bash", ">%s 2>&1"),
        ("/x/zsh-beta", ">%s 2>&1"),
        ("/x/bash -l", ">%s 2>&1"),
        ("fish", ">%s 2>&1"),
        ("dash", ">%s 2>&1"),
        ("pdksh", ">%s 2>&1"),
        ("csh", ">&"),
        ("/bin/tcsh", ">&"),
        ("/x/argsh", ">"),
        ("bash.exe", ">"),
        ("nu", ">"),
    ] {
        assert_eq!(default_redir(program), want, "{program}");
        assert_eq!(Shell::new(program, "-c").redir, want, "{program}");
    }
}

/// #1815: the command lines nvim v0.12.6 hands `'shell'` (probed with a `'shell'` script logging its
/// argv): `'shellquote'` round the command, then under `'shelltemp'` `(...)`, ` < in` and the
/// redirection (`%s` the file, else a space and the file; `%%` a `%` only in a format), all inside
/// `'shellxquote'`, whose `(` escapes `'shellxescape'` with `^` everywhere, the redirection too.
#[test]
fn ex_lines_are_nvims() {
    let mut sh = Shell::new("sh", "-c");
    assert_eq!(sh.ex_line("echo a;b", None, None), "echo a;b");
    sh.quote = "Q".into();
    assert_eq!(sh.ex_line("echo a", None, None), "Qecho aQ");
    assert_eq!(
        sh.ex_line("cat", Some("T/0"), Some("T/1")),
        "(QcatQ) < T/0 >T/1 2>&1"
    );
    assert_eq!(sh.ex_line("cat", Some("T/0"), None), "(QcatQ) < T/0");
    sh.quote.clear();
    for (redir, want) in [
        (">", "(echo hi) > T/0"),
        (">%s", "(echo hi) >T/0"),
        ("2>%s", "(echo hi) 2>T/0"),
        (">&", "(echo hi) >& T/0"),
        ("%s", "(echo hi) T/0"),
        ("x%sy", "(echo hi) xT/0y"),
        (">%%", "(echo hi) >%% T/0"),
        (">%%s", "(echo hi) >%%s T/0"),
        (">% >%s", "(echo hi) >% >T/0"),
        ("", "(echo hi)  T/0"),
    ] {
        sh.redir = redir.into();
        assert_eq!(sh.ex_line("echo hi", None, Some("T/0")), want, "{redir}");
    }
    let fish = Shell::new("/usr/bin/fish", "-c");
    assert_eq!(
        fish.ex_line("cat", Some("T/0"), Some("T/1")),
        "begin; cat; end < T/0 >T/1 2>&1"
    );
    assert_eq!(fish.ex_line("cat", None, None), "cat");
}

/// #1815: `'shellxquote'` wraps what every argv hands the shell (`:terminal {cmd}` too), probed as
/// above; `'shellxescape'` applies only with `(`, and `^` itself may be escaped.
#[test]
fn argv_wraps_the_command_in_shellxquote() {
    let mut sh = Shell::new("sh", "-c");
    let last = |sh: &Shell, cmd: &str| sh.argv(Some(cmd)).unwrap().pop().unwrap();
    for (xquote, xescape, cmd, want) in [
        ("X", "", "echo a;b", "Xecho a;bX"),
        ("X", ";&", "echo a;b", "Xecho a;bX"),
        ("(", "", "echo a;b", "(echo a;b)"),
        ("(", ";&", "echo a;b&c", "(echo a^;b^&c)"),
        ("(", "^;", "echo a;b&c^d", "(echo a^;b&c^^d)"),
        ("\"(", ";&", "echo a;b&c", "\"(echo a;b&c)\""),
        ("\"", "", "echo a", "\"echo a\""),
        ("((", "", "echo a", "((echo a(("),
        (
            "(",
            ";&",
            "(echo a;b) >T/0 2>&1",
            "((echo a^;b) >T/0 2>^&1)",
        ),
    ] {
        sh.xquote = xquote.into();
        sh.xescape = xescape.into();
        assert_eq!(last(&sh, cmd), want, "{xquote} {xescape}");
    }
    assert_eq!(sh.argv(None).unwrap(), ["sh"], "no command, no quoting");
    sh.xquote = "X".into();
    sh.quote = "Q".into();
    assert_eq!(last(&sh, &sh.ex_line("echo a", None, None)), "XQecho aQX");
    assert_eq!(
        last(&sh, &sh.ex_line("echo a", None, Some("T/0"))),
        "X(Qecho aQ) >T/0 2>&1X"
    );
}

/// #1815: `'shellquote'` and `'shellxquote'` reach the shell on every Ex shell-out (`printf %s,` as
/// `'shell'` prints what it was handed).
#[test]
fn the_quotes_reach_the_shell() {
    let sh = Shell {
        quote: "Q".into(),
        xquote: "X".into(),
        ..shell("printf %s,", "f")
    };
    assert_eq!(capture(&sh, "c").unwrap().text, "f,XQcQX,");
    assert_eq!(read(&sh, "c").unwrap().text, "f,XQcQX,");
    assert_eq!(pipe(&sh, "c", b"in").unwrap().text, "f,XQcQX,");
    assert_eq!(filter(&sh, "c", b"in").unwrap().text, "f,XQcQX,");
}

/// #1815: with `'noshelltemp'` (nvim's default) `'shellredir'` is not used: stderr is read with stdout
/// whatever it says, as nvim v0.12.6 `:set srr=>` `:2r !echo hi; echo err >&2` reads both lines.
#[test]
fn shellredir_is_ignored_without_shelltemp() {
    let sh = Shell {
        redir: ">".into(),
        ..shell("sh", "-c")
    };
    assert_eq!(
        read(&sh, "echo hi; echo err >&2").unwrap().text,
        "hi\nerr\n"
    );
}

/// #1815: `'shelltemp'` reads a filter's and `:r !`'s output from the temp file `'shellredir'` writes,
/// as nvim v0.12.6: `>%s 2>&1` takes stderr too, `>` leaves it on the pipe to be shown, `2>%s` reads
/// stderr alone. The input comes from a temp file, so stdin is not a pipe.
#[test]
fn shelltemp_reads_what_shellredir_writes() {
    let cmd = "tr a-z A-Z; echo err >&2";
    let out = filter(&temp_sh(">%s 2>&1"), cmd, b"two\n").unwrap();
    assert_eq!((out.text.as_str(), out.shown.as_str()), ("TWO\nerr\n", ""));
    let out = filter(&temp_sh(">"), cmd, b"two\n").unwrap();
    assert_eq!((out.text.as_str(), out.shown.as_str()), ("TWO\n", "err\n"));
    let out = filter(&temp_sh("2>%s"), cmd, b"two\n").unwrap();
    assert_eq!((out.text.as_str(), out.shown.as_str()), ("err\n", "TWO\n"));
    // `>&` is the csh form; Linux's `sh` (dash) rejects `cmd >& file`, so this case runs under bash.
    let csh_form = Shell {
        temp: true,
        redir: ">&".into(),
        ..Shell::new("bash", DEFAULT_CMDFLAG)
    };
    let out = read(&csh_form, "echo hi; echo err >&2; exit 3").unwrap();
    assert_eq!(out.text, "hi\nerr\n");
    assert_eq!(out.failure().as_deref(), Some("shell returned 3"));
    let out = filter(
        &temp_sh(">%s"),
        "[ -p /dev/stdin ] && echo pipe || cat",
        b"file\n",
    );
    assert_eq!(out.unwrap().text, "file\n");
}

/// #1815: `:w !` under `'shelltemp'` reads its input from a temp file and shows the pipe's output.
#[test]
fn shelltemp_pipe_reads_its_input_from_a_file() {
    let out = pipe(
        &temp_sh(">"),
        "[ -f /dev/stdin ] && echo file; cat; echo err >&2",
        b"in\n",
    )
    .unwrap();
    assert_eq!(out.text, "file\nin\nerr\n");
}

/// #1815: a `'shellredir'` that writes no output file is nvim's E485 and changes nothing; the temp
/// directory is gone afterwards either way.
#[test]
fn shelltemp_without_an_output_file_is_e485() {
    let err = filter(&temp_sh("x%sy"), "cat", b"keep\n").expect_err("no output file");
    assert!(
        err.to_string().starts_with("E485: Can't read file "),
        "{err}"
    );
    let ShellError::NoOutputFile(path) = err else {
        panic!("{err:?}")
    };
    assert!(
        !path.parent().unwrap().exists(),
        "{path:?}'s directory stayed"
    );
    // `printf %s,` as 'shell' prints the command line, which names the input file.
    let sh = Shell {
        temp: true,
        ..shell("printf %s,", "f")
    };
    let out = pipe(&sh, "c", b"in").unwrap();
    let input = out.text.split(" < ").nth(1).unwrap().trim_end_matches(',');
    let dir = std::path::Path::new(input).parent().unwrap();
    assert!(dir.starts_with(std::env::temp_dir()), "{dir:?}");
    assert!(!dir.exists(), "{dir:?} stayed");
}

/// #1815: the temp directory is the user's alone, and so is the input file in it.
#[test]
fn shelltemp_files_are_owner_only() {
    let dir = TempDir::new().unwrap();
    write_new(&dir.0.join("0"), b"x").unwrap();
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.0), 0o700);
    assert_eq!(mode(&dir.0.join("0")), 0o600);
    assert!(
        write_new(&dir.0.join("0"), b"y").is_err(),
        "an existing file is reused"
    );
    let path = dir.0.clone();
    drop(dir);
    assert!(!path.exists());
}

/// #1815: a filter's output past its limit under `'shelltemp'` is refused, as through the pipe.
#[test]
fn shelltemp_output_past_the_limit_is_truncated() {
    let out = through_temp(&temp_sh(">%s"), "printf abcdef", None, true, 3).unwrap();
    assert!(out.truncated);
    assert_eq!(out.raw, b"abc");
    let out = through_temp(&temp_sh(">%s"), "printf abc", None, true, 3).unwrap();
    assert!(!out.truncated);
}

/// #628: the argv nvim's `shell_build_argv` builds (probed with nvim v0.12.6 `:terminal`, a `'shell'`
/// script printing its arguments): `'shell'` and `'shellcmdflag'` split into words, quotes dropped,
/// `\` escaping `\` and `"` only inside quotes; the command stays one argument, spaces and all.
#[test]
fn argv_splits_shell_and_cmdflag_as_nvim() {
    let sh = shell(r#"/bin/argsh -a "b c" d\"e "f\"g""#, r#"-x "y z""#);
    assert_eq!(
        sh.argv(Some(r#"echo  "a b"  c"#)).unwrap(),
        [
            "/bin/argsh",
            "-a",
            "b c",
            r"d\e f\g",
            "-x",
            "y z",
            r#"echo  "a b"  c"#
        ]
    );
    assert_eq!(sh.argv(None).unwrap()[..2], ["/bin/argsh", "-a"]);
    assert_eq!(shell("sh", "").argv(Some("ls")).unwrap(), ["sh", "ls"]);
    assert_eq!(shell(" \tsh  ", "-c").argv(None).unwrap(), ["sh"]);
}

/// #628: an empty `'shell'` is nvim's E91, for `:!` as for `:terminal`.
#[test]
fn an_empty_shell_is_e91() {
    for program in ["", "  "] {
        let err = capture(&shell(program, "-c"), "true").expect_err("no shell");
        assert_eq!(err.to_string(), "E91: 'shell' option is empty");
    }
}

/// #628: the command runs through `'shell'` with `'shellcmdflag'` before it.
#[test]
fn capture_runs_through_shell_and_cmdflag() {
    let out = capture(&shell("printf %s,", "flag"), "the cmd").expect("printf runs");
    assert_eq!(out.text, "flag,the cmd,");
    let out =
        filter(&shell("sh -e", "-c"), "tr a-z A-Z; false; echo no", b"ab\n").expect("sh runs");
    assert_eq!(out.text, "AB\n", "-e from 'shell' stops the script");
}

/// #1796: unlike the PTY's `forkpty`, `std::process::Command` puts SIGPIPE (which the Rust runtime
/// ignores) back to its default and empties the signal mask before exec, so a `:!` pipeline's producer
/// is killed by SIGPIPE (status 141) once its reader exits.
#[test]
fn a_shell_pipeline_producer_dies_of_sigpipe() {
    let out = capture(&SH, "(yes; echo \"yes=$?\" >&2) | head -n1 >/dev/null; :").expect("sh runs");
    assert_eq!(out.text.trim(), format!("yes={}", 128 + libc::SIGPIPE));
}

/// #1819: std resets only SIGPIPE, so a signal ignored when ruse started (SIGUSR2 stands in) reached
/// `:!` commands and filters still ignored. They now start with every signal at its default and none
/// blocked, as in nvim. `perl -e` as 'shell' 'shellcmdflag' runs the reporting script directly.
#[test]
fn a_shell_command_starts_with_default_dispositions() {
    use crate::child_signals::{
        has_perl, ignored_in, with_usr2_ignored_and_usr1_blocked, DISPOSITIONS_PL,
    };
    if !has_perl() {
        return;
    }
    let out = with_usr2_ignored_and_usr1_blocked(|| capture(&shell("perl", "-e"), DISPOSITIONS_PL))
        .expect("perl runs");
    let ignored = ignored_in(&out.text);
    assert!(
        !ignored.contains(&"USR2"),
        "SIGUSR2 is ignored: {}",
        out.text
    );
    assert!(
        !ignored.contains(&"PIPE"),
        "SIGPIPE is ignored: {}",
        out.text
    );
    assert!(
        out.text.contains("blk=[]"),
        "a signal is blocked: {}",
        out.text
    );
}

#[test]
fn capture_reads_command_stdout() {
    let out = capture(&SH, "printf 'a\\nb\\n'").expect("printf runs");
    assert_eq!(out.text, "a\nb\n");
    assert_eq!(out.failure(), None);
}

#[test]
fn filter_pipes_stdin_through_the_command() {
    if !has("sort") {
        eprintln!("skipping: `sort` not on PATH");
        return;
    }
    let out = filter(&SH, "sort", b"gamma\nalpha\nbeta\n").expect("sort runs");
    assert_eq!(out.text, "alpha\nbeta\ngamma\n");
}

/// #875: a filter gets and gives back raw bytes, so a buffer that is not UTF-8 survives `:%!cat`.
#[test]
fn filter_passes_bytes_that_are_not_utf8() {
    if !has("cat") {
        eprintln!("skipping: `cat` not on PATH");
        return;
    }
    let out = filter(&SH, "cat", b"a\xff\n").expect("cat runs");
    assert_eq!(out.raw, b"a\xff\n");
}

#[test]
fn filter_transforms_with_tr() {
    if !has("tr") {
        eprintln!("skipping: `tr` not on PATH");
        return;
    }
    let out = filter(&SH, "tr a-z A-Z", b"one\ntwo\n").expect("tr runs");
    assert_eq!(out.text, "ONE\nTWO\n");
}

/// #854: input larger than the pipe buffers must not deadlock against a command that streams output.
#[test]
fn filter_streams_input_larger_than_the_pipe_buffers() {
    if !has("cat") {
        eprintln!("skipping: `cat` not on PATH");
        return;
    }
    let input = "0123456789abcdef\n".repeat(64 * 1024); // 1 MiB
    let (tx, rx) = std::sync::mpsc::channel();
    let sent = input.clone();
    std::thread::spawn(move || {
        let _ = tx.send(filter(&SH, "cat", sent.as_bytes()).map_err(|e| e.to_string()));
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("`cat` filter of 1 MiB deadlocked")
        .expect("cat runs");
    assert_eq!(out.text.len(), input.len());
    assert!(out.text == input);
}

#[test]
fn a_failing_command_is_not_an_error_and_yields_its_output() {
    // nvim v0.12.6 `:2!cat; exit 1` keeps what `cat` wrote and reports `shell returned 1`; the caller
    // decides what to show.
    let out = filter(&SH, "cat; exit 1", b"keep\n").expect("cat still emitted stdout");
    assert_eq!(out.text, "keep\n");
    assert_eq!(out.failure().as_deref(), Some("shell returned 1"));
}

/// #861: stderr is captured with stdout, in write order, as Vim's `2>&1` shellredir does. nvim v0.12.6
/// `:%!echo out; echo err >&2; exit 3` leaves `out\nerr\n` and says `shell returned 3`.
#[test]
fn stderr_is_captured_in_order_with_stdout() {
    let out = filter(&SH, "echo out; echo err >&2; exit 3", b"x\n").expect("sh runs");
    assert_eq!(out.text, "out\nerr\n");
    assert_eq!(out.code, Some(3));
    let out = capture(&SH, "nonexistent_cmd_zz_861").expect("sh runs");
    assert!(out.text.contains("nonexistent_cmd_zz_861"), "{out:?}");
    assert_eq!(out.failure().as_deref(), Some("shell returned 127"));
}

/// #855: output past the limit kills the command and comes back cut to the limit, marked truncated, so
/// `:r !yes` neither grows without bound nor runs forever.
#[test]
fn output_past_the_limit_is_cut_off_and_the_command_killed() {
    if !has("yes") {
        eprintln!("skipping: `yes` not on PATH");
        return;
    }
    let out = run(&SH, "yes", None, 1000).expect("yes runs");
    assert!(out.truncated);
    assert_eq!(out.raw.len(), 1000);
    assert!(
        out.failure().is_some_and(|n| n.contains("truncated")),
        "{out:?}"
    );
    let out = capture(&SH, "yes").expect("yes runs");
    assert!(out.truncated);
    assert_eq!(out.raw.len(), MAX_OUTPUT);
    // A filter would replace the lines with the cut-off text, so it refuses instead.
    let err = filter(&SH, "yes", b"x\n").expect_err("an endless filter is refused");
    assert!(
        matches!(err, ShellError::TooLarge(n) if n == MAX_OUTPUT),
        "{err:?}"
    );
    assert!(err.to_string().contains("buffer unchanged"), "{err}");
    // Output that fits is whole.
    let out = run(&SH, "printf abc", None, 3).expect("printf runs");
    assert!(!out.truncated);
    assert_eq!(out.raw, b"abc");
}

thread_local! {
    static STARTED: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// An interrupt hook that sees CTRL-C 200 ms after the test started, once the shell surely runs.
fn ctrl_c_after_200ms() -> bool {
    STARTED.with(|s| {
        s.get()
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(200))
    })
}

/// Run `f` with [`ctrl_c_after_200ms`] as this thread's interrupt hook; returns what `f` returned and how
/// long it took, and checks the interrupt was left raised for the caller to take.
fn interrupted<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    STARTED.with(|s| s.set(Some(Instant::now())));
    ruse_core::interrupt::set_hook(Some(ctrl_c_after_200ms));
    let t0 = Instant::now();
    let got = f();
    let took = t0.elapsed();
    ruse_core::interrupt::set_hook(None);
    assert!(
        ruse_core::interrupt::take(),
        "the interrupt stays raised for the caller"
    );
    (got, took)
}

/// Whether process `pid` is gone, waiting up to two seconds for it to be killed and reaped.
fn gone(pid: libc::pid_t) -> bool {
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        // SAFETY: signal 0 checks for existence only; nothing is delivered.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// #855: CTRL-C (the interrupt checkpoint) ends a running command at once: the shell's whole process
/// group is killed, a background job included, and `:!` gets `Interrupted`, not the output.
#[test]
fn an_interrupt_kills_the_running_command_and_its_group() {
    let dir = std::env::temp_dir().join(format!("ruse-shell-855-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pidfile = dir.join("pid");
    let _ = std::fs::remove_file(&pidfile);
    let cmd = format!("sleep 30 & echo $! > '{}'; wait", pidfile.display());
    let (got, took) = interrupted(|| capture(&SH, &cmd));
    assert!(matches!(got, Err(ShellError::Interrupted)), "{got:?}");
    assert!(took < Duration::from_secs(5), "took {took:?}");
    let pid: libc::pid_t = std::fs::read_to_string(&pidfile)
        .expect("the shell wrote its job's pid")
        .trim()
        .parse()
        .unwrap();
    assert!(
        gone(pid),
        "the background `sleep` {pid} outlived the interrupt"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// #1748: CTRL-C sends SIGTERM first, so a command that traps it can clean up (here: remove its temp
/// file) and exit within the grace, before any SIGKILL; nvim's `proc_stop` does the same.
#[test]
fn an_interrupt_lets_the_command_clean_up_on_sigterm() {
    let dir = std::env::temp_dir().join(format!("ruse-shell-1748-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tmp = dir.join("lock");
    let cmd = format!(
        "touch '{0}'; trap 'rm -f \"{0}\"; exit 0' TERM; while :; do sleep 0.05; done",
        tmp.display()
    );
    let (got, took) = interrupted(|| capture(&SH, &cmd));
    assert!(matches!(got, Err(ShellError::Interrupted)), "{got:?}");
    assert!(
        took < Duration::from_secs(2),
        "the trap ran within the grace, so no SIGKILL wait: {took:?}"
    );
    assert!(!tmp.exists(), "the SIGTERM trap never cleaned up");
    let _ = std::fs::remove_dir_all(&dir);
}

/// #1748: a command that ignores SIGTERM is still ended: SIGKILL follows once the grace runs out.
#[test]
fn an_interrupt_kills_a_command_that_ignores_sigterm() {
    let (got, took) = interrupted(|| capture(&SH, "trap '' TERM; sleep 30"));
    assert!(matches!(got, Err(ShellError::Interrupted)), "{got:?}");
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(6),
        "SIGKILL comes after the 2 s grace: {took:?}"
    );
}

/// #1787: a grandchild in the command's group that ignores SIGTERM does not outlive the cancel: the
/// shell exits on SIGTERM at once, the cancel returns, and the group is SIGKILLed when the grace runs
/// out. nvim leaves such a process running; ruse does not.
#[test]
fn an_interrupt_kills_a_grandchild_that_ignores_sigterm() {
    let dir = std::env::temp_dir().join(format!("ruse-shell-1787-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pidfile = dir.join("pid");
    let _ = std::fs::remove_file(&pidfile);
    // The subshell ignores SIGTERM and execs `sleep`, which keeps the ignored disposition.
    let cmd = format!(
        "(trap '' TERM; exec sleep 30) & echo $! > '{}'; wait",
        pidfile.display()
    );
    let (got, took) = interrupted(|| capture(&SH, &cmd));
    assert!(matches!(got, Err(ShellError::Interrupted)), "{got:?}");
    assert!(
        took < Duration::from_secs(2),
        "the shell exited on SIGTERM, so the cancel does not wait out the grace: {took:?}"
    );
    let pid: libc::pid_t = std::fs::read_to_string(&pidfile)
        .expect("the shell wrote its job's pid")
        .trim()
        .parse()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    // SAFETY: signal 0 checks for existence only; nothing is delivered.
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: as above.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        // SAFETY: `pid` is the test's own grandchild; do not leak it past a failure.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !alive,
        "the grandchild {pid} that ignores SIGTERM survived the cancel"
    );
}

/// #855: the wait after the command closed its output is interruptible too.
#[test]
fn an_interrupt_ends_a_command_that_closed_its_output() {
    let (got, took) = interrupted(|| capture(&SH, "exec >&- 2>&-; sleep 30"));
    assert!(matches!(got, Err(ShellError::Interrupted)), "{got:?}");
    assert!(took < Duration::from_secs(5), "took {took:?}");
}

/// #1837: the shell has no controlling terminal and leads its own session and group, as nvim's `:!`
/// shell: a read of `/dev/tty` fails at once (ENXIO), whatever terminal the tests run on.
#[test]
fn the_shell_has_no_controlling_terminal() {
    let t0 = Instant::now();
    let out = capture(
        &SH,
        "read -r x </dev/tty; echo rc=$?; [ \"$(ps -o pgid= -p $$ | tr -d ' ')\" = $$ ] && echo leader",
    )
    .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(
        out.text.contains("rc=1") || out.text.contains("rc=2"),
        "{}",
        out.text
    );
    assert!(out.text.contains("leader"), "{}", out.text);
}

/// Run `f` with [`ctrl_c_after_200ms`] as this thread's interrupt hook, for a filter or `:r !` read: they
/// take the interrupt themselves (nvim's `do_filter` resets `got_int`), so none is left raised.
fn interrupted_taken<T>(f: impl FnOnce() -> T) -> T {
    STARTED.with(|s| s.set(Some(Instant::now())));
    ruse_core::interrupt::set_hook(Some(ctrl_c_after_200ms));
    let got = f();
    ruse_core::interrupt::set_hook(None);
    assert!(
        !ruse_core::interrupt::take(),
        "a filter or read takes the interrupt, as do_filter resets got_int"
    );
    got
}

/// #1747: an interrupted filter keeps what the command wrote before CTRL-C, through a pipe and through
/// `'shelltemp'`'s temp file alike, as nvim v0.12.6's `do_filter` does (it reads that output and deletes
/// the lines); what it would have written later is not there, and no `shell returned` note is given.
#[test]
fn an_interrupted_filter_keeps_its_partial_output() {
    let cmd = "printf 'a\\nb\\n'; sleep 30; echo c";
    for sh in [SH.clone(), temp_sh(">%s 2>&1")] {
        let t0 = Instant::now();
        let out = interrupted_taken(|| filter(&sh, cmd, b"one\ntwo\n")).expect("partial output");
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        assert!(out.interrupted, "temp={}", sh.temp);
        assert_eq!(out.raw, b"a\nb\n", "temp={}", sh.temp);
        assert_eq!(out.failure(), None, "temp={}", sh.temp);
        // Nothing written yet: the output is empty, so the filter removes the lines, as in nvim.
        let out =
            interrupted_taken(|| filter(&sh, "sleep 30; echo c", b"one\n")).expect("no output");
        assert!(out.interrupted && out.raw.is_empty(), "{out:?}");
    }
}

/// #1747: an interrupted `:r !` read keeps its partial output too (nvim's `do_filter` with no input).
#[test]
fn an_interrupted_read_keeps_its_partial_output() {
    for sh in [SH.clone(), temp_sh(">%s 2>&1")] {
        let out = interrupted_taken(|| read(&sh, "echo a; sleep 30")).expect("partial output");
        assert!(out.interrupted, "temp={}", sh.temp);
        assert_eq!(out.text, "a\n", "temp={}", sh.temp);
    }
}

/// #1747: `:w !` still reports the interrupt as an error and leaves it raised for the caller.
#[test]
fn an_interrupted_write_pipe_is_an_error() {
    for sh in [SH.clone(), temp_sh(">%s 2>&1")] {
        let (got, _) = interrupted(|| pipe(&sh, "echo a; sleep 30", b"x\n"));
        assert!(matches!(got, Err(ShellError::Interrupted)), "{got:?}");
    }
}
