//! Raw input decoding through a real PTY (#896): the bytes a terminal sends, split across reads the way a
//! slow link or a big paste splits them, decoded by the real binary. Results are read from disk.
//!
//! Each chunk passed to `raw_chunks` reaches the editor as its own read. Expected bytes are nvim v0.12.6's
//! (Vim profile) or Emacs 31.1's (Emacs profile) for the same input, except where a test says otherwise.

#![cfg(unix)]

use crate::support;

use std::path::Path;

use support::{Editor, Scratch};

/// Start on `f.txt` holding `start` with `env`, feed `chunks`, then quit with `quit`; return the file.
fn run(env: &[&str], start: &[u8], chunks: &[&[u8]], quit: &[u8]) -> Vec<u8> {
    let dir = Scratch::new();
    let file = dir.file("f.txt", start);
    let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], env);
    ed.raw_chunks(chunks);
    ed.raw_chunks(&[quit]);
    assert_eq!(ed.exit_status(), 0, "exits cleanly after {chunks:?}");
    std::fs::read(&file).unwrap()
}

fn vim(start: &[u8], chunks: &[&[u8]]) -> Vec<u8> {
    run(&[], start, chunks, b":wq\r")
}

fn user_config(dir: &Scratch, toml: &str) {
    std::fs::create_dir_all(dir.path("home/ruse")).unwrap();
    std::fs::write(dir.path("home/ruse/config.toml"), toml).unwrap();
}

/// The escape deadline set past any harness pacing (RFC-0030 Side effects): a test of joining, not of
/// timing, so a split the harness paces can never straddle the deadline.
const LONG_TTM: &str = "[input]\nttimeoutlen = 10000\n";

fn vim_joined(start: &[u8], chunks: &[&[u8]]) -> Vec<u8> {
    let dir = Scratch::new();
    user_config(&dir, LONG_TTM);
    let file = dir.file("f.txt", start);
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.raw_chunks(chunks);
    ed.raw_chunks(&[b":wq\r"]);
    assert_eq!(ed.exit_status(), 0, "exits cleanly after {chunks:?}");
    std::fs::read(&file).unwrap()
}

/// [`vim`] on an editor that says when it read each ESC ([`Editor::start_proving_splits`], #2510), so a
/// chunk after an ESC reaches it in a read of its own on Linux too; with whether that is proven here.
fn vim_split(start: &[u8], chunks: &[&[u8]]) -> (Vec<u8>, bool) {
    let dir = Scratch::new();
    let file = dir.file("f.txt", start);
    let mut ed = Editor::start_proving_splits(&dir, &[Path::new("f.txt")], &[]);
    let proven = ed.splits_proven();
    ed.raw_chunks(chunks);
    ed.raw_chunks(&[b":wq\r"]);
    assert_eq!(ed.exit_status(), 0, "exits cleanly after {chunks:?}");
    (std::fs::read(&file).unwrap(), proven)
}

/// `C-x C-s` then `C-x C-c`.
const EMACS_SAVE_QUIT: &[u8] = b"\x18\x13\x18\x03";

fn emacs(start: &[u8], chunks: &[&[u8]]) -> Vec<u8> {
    run(&["RUSE_PROFILE=emacs"], start, chunks, EMACS_SAVE_QUIT)
}

#[test]
fn a_csi_key_split_across_reads_decodes_as_one_key() {
    // Down arrow (`CSI B`, and the SS3 form) cut after its introducer, then `x`.
    for down in [&b"\x1b["[..], b"\x1bO"] {
        assert_eq!(
            vim_joined(b"abc\ndef\n", &[down, b"Bx"]),
            b"abc\nef\n",
            "{down:?}"
        );
    }
    // Normal-mode <Del> (`CSI 3 ~`, bound since #605) cut inside its parameters.
    assert_eq!(vim_joined(b"abc\n", &[b"\x1b[3", b"~"]), b"bc\n");
    // A cut inside the parameters of a modified arrow (Shift-Down, `CSI 1 ; 2 B`).
    assert_eq!(
        vim_joined(b"abc\ndef\n", &[b"\x1b[1;", b"2B", b"x"]),
        b"abc\nef\n"
    );
}

#[test]
fn a_utf8_char_split_across_reads_is_one_char() {
    // `한` is ED 95 9C. ruse waits for the rest of the character; nvim gives up after its timeout, so the
    // expected bytes here are the typed text, not nvim's.
    assert_eq!(
        vim(b"abc\n", &[b"i\xed", b"\x95\x9c", b"\x1b"]),
        "한abc\n".as_bytes()
    );
}

#[test]
fn vim_alt_key_is_esc_then_the_key() {
    // `ESC 0` in one read decodes as Alt-0; nvim treats an unmapped `<M-0>` as `<Esc>0`.
    assert_eq!(
        vim(b"abc\n", &[b"iX", b"\x1b0", b"iY", b"\x1b"]),
        b"YXabc\n"
    );
    // The common case: `<Esc>:w` typed fast enough to share a read must not insert a `:`.
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"abc\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.raw_chunks(&[b"iX", b"\x1b:wq\r"]);
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"Xabc\n");
}

#[test]
fn emacs_meta_key_in_one_read() {
    // `M-u` upcase-word, `M-d` kill-word.
    assert_eq!(emacs(b"one two\n", &[b"\x1bu"]), b"ONE two\n");
    assert_eq!(emacs(b"one two\n", &[b"\x1bd"]), b" two\n");
}

#[test]
fn emacs_esc_is_the_meta_prefix_across_reads() {
    // Emacs 31.1 binds `ESC u` to upcase-word: ESC is a prefix, so the key may come in a later read.
    assert_eq!(emacs(b"one two\n", &[b"\x1b", b"u"]), b"ONE two\n");
    assert_eq!(emacs(b"one two\n", &[b"\x1b", b"d", b"\x1bu"]), b" TWO\n");
    // `ESC x` is M-x: the minibuffer reads a command name.
    assert_eq!(
        emacs(b"one two\n", &[b"\x1b", b"x", b"upcase-word\r"]),
        b"ONE two\n"
    );
    // The prefix is consumed by one key: plain text after it inserts again.
    assert_eq!(emacs(b"ab\n", &[b"\x1b", b"f", b"Z"]), b"abZ\n");
}

const KITTY: &[&str] = &["TERM=xterm-kitty"];

#[test]
fn kitty_protocol_is_pushed_and_its_keys_decode() {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"abc\n");
    let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], KITTY);
    ed.wait_for("\u{1b}[>3u"); // TERM=xterm-kitty pushes the kitty flags
                               // Esc arrives as `CSI 27 u`; a key release (`:3`) is not a second keypress.
    ed.raw_chunks(&[b"ix\x1b[120;1:3u", b"\x1b[27u", b":wq\r"]);
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"xabc\n");
    ed.wait_for("\u{1b}[<u"); // pops them on exit
}

#[test]
fn kitty_alt_key_is_esc_then_the_key() {
    // Alt-0 as `CSI 48 ; 3 u`.
    assert_eq!(
        run(
            KITTY,
            b"abc\n",
            &[b"iX", b"\x1b[48;3u", b"iY\x1b[27u"],
            b":wq\r"
        ),
        b"YXabc\n"
    );
}

/// RFC-0030 R6 (#1118): modifyOtherKeys (`CSI > 4 ; 2 m`) is requested where nvim 0.13.0 requests it, once the
/// probe's DA1 fence replied with no kitty reply (the harness answers DA1 only), and reset (`CSI > 4 ; 0 m`)
/// before the alternate screen is left. Not on `TERM=dumb`, a kitty `$TERM`, VTE below 5400, under
/// `RUSE_NO_KITTY`, or when crossterm reads the keys (`RUSE_INPUT=crossterm`).
#[test]
fn modify_other_keys_is_requested_where_nvim_requests_it() {
    let rows: &[(&[&str], bool)] = &[
        (&["TERM=xterm-256color"], true),
        (&["TERM=tmux-256color"], true),
        (&["TERM=xterm"], true),
        (&["TERM=vt100"], true),
        (&["TERM=xterm", "VTE_VERSION=6003"], true),
        (&["TERM=dumb"], false),
        (&["TERM=xterm-kitty"], false),
        (&["TERM=xterm", "VTE_VERSION=5202"], false),
        (&["TERM=xterm", "RUSE_NO_KITTY=1"], false),
        (&["TERM=xterm", "RUSE_INPUT=crossterm"], false),
    ];
    for &(env, asked) in rows {
        let dir = Scratch::new();
        dir.file("f.txt", b"abc\n");
        let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], env);
        ed.raw_chunks(&[b":q\r"]);
        assert_eq!(ed.exit_status(), 0, "{env:?}");
        // Everything up to the teardown, so the check below sees the whole session.
        let shown = ed.wait_for("\u{1b}[?1049l");
        let leave = shown.rfind("\u{1b}[?1049l").unwrap();
        let on = shown.find("\u{1b}[>4;2m");
        let off = shown.rfind("\u{1b}[>4;0m");
        assert_eq!(on.is_some(), asked, "{env:?}: requested");
        assert_eq!(off.is_some(), asked, "{env:?}: reset");
        if asked {
            assert!(on < off && off < Some(leave), "{env:?}: {shown:?}");
        } else {
            assert!(!shown.contains("\u{1b}[>4;"), "{env:?}");
        }
    }
}

/// RFC-0030 R6: a reader that fails to open (a debug build's `RUSE_DEBUG_READER_FAIL`) leaves crossterm's, so
/// modifyOtherKeys is not requested and the legacy keys still work (`C-u` clears the command line).
#[test]
fn a_reader_that_fails_to_open_asks_for_no_modify_other_keys() {
    if !cfg!(debug_assertions) {
        eprintln!("skipped: RUSE_DEBUG_READER_FAIL is a debug build's hook");
        return;
    }
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"x\n");
    let env = &["TERM=xterm-256color", "RUSE_DEBUG_READER_FAIL=1"];
    let mut ed = Editor::start_env(&dir, &[Path::new("f.txt")], env);
    ed.raw_chunks(&[b":abc", b"\x15s/x/y/\r", b":wq\r"]);
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"y\n");
    let shown = ed.wait_for("\u{1b}[?1049l");
    assert!(!shown.contains("\u{1b}[>4;"), "{shown:?}");
}

/// #1118: under modifyOtherKeys the keys a legacy terminal cannot send arrive, each split across reads: in
/// Insert mode `C-i` is a Tab, `C-m` a new line and `C-[` leaves Insert (nvim's `i_CTRL-I`, `i_CTRL-M`,
/// `i_CTRL-[`), and Shift on a letter is the uppercase letter (`S-a` is nvim's `A`, append at the end).
#[test]
fn modify_other_keys_keys_decode_split_across_reads() {
    // What the legacy Tab, CR and Esc bytes do (a Tab follows 'expandtab').
    let legacy = vim_joined(b"\n", &[b"ia\tb\rc\x1bx"]);
    assert_eq!(
        legacy.iter().filter(|&&b| b == b'\n').count(),
        2,
        "{legacy:?}"
    );
    assert_eq!(
        vim_joined(
            b"\n",
            &[
                b"ia",
                b"\x1b[27;5;1",
                b"05~b",
                b"\x1b[27;5;109~",
                b"c\x1b[27;",
                b"5;91~x"
            ]
        ),
        legacy
    );
    assert_eq!(
        vim_joined(b"xy\n", &[b"\x1b[27;2", b";97~Z", b"\x1b"]),
        b"xyZ\n"
    );
    // Alt-Shift-a, sent unshifted as tmux does: Esc, then `A`.
    assert_eq!(vim_joined(b"xy\n", &[b"\x1b[27;4;97~Z", b"\x1b"]), b"xyZ\n");
    // tmux `extended-keys-format csi-u` (formatOtherKeys=1): the same keys.
    assert_eq!(
        vim_joined(b"\n", &[b"ia\x1b[105;5", b"ub\x1b[109;5uc\x1b[91;5ux"]),
        legacy
    );
    assert_eq!(
        vim_joined(b"xy\n", &[b"\x1b[97;2", b"uZ", b"\x1b"]),
        b"xyZ\n"
    );
    // Shift on a key that is no ASCII letter is kept, as nvim keeps it (`<S-:>`), and it still runs as `:`.
    assert_eq!(vim_joined(b"x\n", &[b"\x1b[27;2;58~s/x/y/\r"]), b"y\n");
    assert_eq!(vim_joined(b"x\n", &[b"\x1b[58;2us/x/y/\r"]), b"y\n");
}

/// #1118: Emacs 31.1's `C-S-<backspace>` (kill-whole-line), which only an extended encoding can send:
/// xterm's `CSI 27 ; 6 ; 127 ~` and tmux's `CSI 127 ; 6 u`.
#[test]
fn emacs_kill_whole_line_arrives_under_modify_other_keys() {
    assert_eq!(emacs(b"one\ntwo\n", &[b"\x1b[27;6;12", b"7~"]), b"two\n");
    assert_eq!(emacs(b"one\ntwo\n", &[b"\x1b[127;6u"]), b"two\n");
}

/// Ctrl keys in the `CSI code ; mods u` form (kitty, or tmux with `extended-keys-format csi-u`) decode on
/// the command line and in Insert mode: `C-u` clears the line, `C-w` deletes a word.
#[test]
fn csi_u_ctrl_keys_decode_without_the_kitty_push() {
    assert_eq!(vim(b"x\n", &[b":abc", b"\x1b[117;5u", b"s/x/y/\r"]), b"y\n");
    assert_eq!(
        vim(b"x\n", &[b"ione two", b"\x1b[119;5u", b"Z", b"\x1b"]),
        b"one Zx\n"
    );
}

/// RFC-0030 R2 P1.
#[test]
fn a_modify_other_keys_key_decodes_and_the_rollback_drops_only_it() {
    assert_eq!(
        vim(b"x\n", &[b":abc", b"\x1b[27;5;117~", b"\x15s/x/y/\r"]),
        b"y\n"
    );
    assert_eq!(
        vim(b"x\n", &[b"ione", b"\x1b[27;5;119~", b"Z", b"\x1b"]),
        b"Zx\n"
    );
    let crossterm = &["RUSE_INPUT=crossterm"];
    assert_eq!(
        run(
            crossterm,
            b"x\n",
            &[b"ione", b"\x1b[27;5;119~", b"Z", b"\x1b"],
            b":wq\r"
        ),
        b"oneZx\n"
    );
}

/// A bracketed paste of `body`, as one byte string.
fn paste(body: &[u8]) -> Vec<u8> {
    [&b"\x1b[200~"[..], body, b"\x1b[201~"].concat()
}

// Bracketed paste (#600). The paste is decoded as ONE unit however it is chunked, so none of its bytes run
// as keys (the payloads would delete the line or quit), its text reaches the buffer, and the key after it is
// a key. A Normal-mode paste is `a{text}<Esc>` (nvim): after a payload ending in a newline the cursor rests
// on the next line's first char, which the trailing `x` deletes. CRLF and a lone CR become one newline.

#[test]
fn paste_in_one_read_runs_none_of_its_bytes() {
    let p = paste(b"dd:q!\r");
    assert_eq!(vim(b"abc\n", &[&p, b"x"]), b"add:q!\nc\n");
}

#[test]
fn paste_with_split_start_and_end_codes() {
    // Cut inside `CSI 200 ~`, inside the body, and inside `CSI 201 ~`.
    let chunks: &[&[u8]] = &[b"\x1b[20", b"0~dd:q!", b"\r\x1b[2", b"01", b"~x"];
    assert_eq!(vim(b"abc\n", chunks), b"add:q!\nc\n");
}

#[test]
fn paste_across_a_64_byte_boundary_with_crlf() {
    // The first read ends 64 bytes in, between CR and LF: the pair is still one newline.
    let mut first = b"\x1b[200~".to_vec();
    first.resize(63, b'd');
    first.push(b'\r');
    assert_eq!(first.len(), 64);
    let body = "d".repeat(63 - 6);
    assert_eq!(
        vim(b"abc\n", &[&first, b"\ndd\r\n\x1b[201~x"]),
        format!("a{body}\ndd\nc\n").as_bytes()
    );
}

#[test]
fn a_large_paste_burst_is_one_unit() {
    // 24 KiB: many decoder reads (crossterm reads 1 KiB at a time) and more than one PTY buffer.
    let n = 24 * 1024 / 7;
    let p = paste(&b"dd:q!\r\n".repeat(n));
    let mut want = b"a".to_vec();
    want.extend_from_slice(&b"dd:q!\n".repeat(n));
    want.extend_from_slice(b"c\n");
    assert_eq!(vim(b"abc\n", &[&p, b"x"]), want);
}

#[test]
fn paste_in_insert_mode_inserts_the_text() {
    // nvim inserts `PP` before the caret; the `Esc` after the paste still leaves Insert.
    let p = paste(b"PP");
    assert_eq!(vim(b"abc\n", &[b"i", &p, b"\x1b"]), b"PPabc\n");
}

#[test]
fn a_paste_during_the_startup_probe_is_one_paste() {
    // #1745: bracketed paste goes on before the probe's queries, so a paste made while the probe reads the
    // terminal arrives marked; here it is already waiting in the input queue when the probe starts. It
    // replays as one Normal-mode paste (`a{text}<Esc>`), not as the keys `ddx`, which would empty the line.
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"abc\n");
    let mut ed = Editor::start_typed(&dir, &[Path::new("f.txt")], &paste(b"ddx"));
    let out = ed.screen_bytes();
    let on = out.find("\x1b[?2004h").expect("bracketed paste is pushed");
    let probe = out.find("\x1b[c").expect("the probe sends DA1");
    assert!(
        on < probe,
        "bracketed paste is on before the probe: {out:?}"
    );
    ed.raw_chunks(&[b":wq\r"]);
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"addxbc\n");
}

/// Start on `f.txt` holding `abc` with the start of a paste, `early`, already typed, so the startup probe
/// reads it and its DA1 fence ends the probe inside the paste; then send `rest` and quit. Returns the file.
fn paste_past_the_probe(early: &[u8], rest: &[u8]) -> Vec<u8> {
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"abc\n");
    let mut ed = Editor::start_typed(&dir, &[Path::new("f.txt")], early);
    ed.raw_chunks(&[rest]);
    ed.raw_chunks(&[b":wq\r"]);
    assert_eq!(ed.exit_status(), 0);
    std::fs::read(&file).unwrap()
}

#[test]
fn a_paste_that_runs_past_the_startup_probe_is_one_paste() {
    // #1789: the probe reads on past its fence while a paste is open, so the rest of the paste is paste
    // text, not the keys `x` and Enter, and the key after the end code is a key.
    assert_eq!(
        paste_past_the_probe(b"\x1b[200~dd", b"x\r\x1b[201~x"),
        b"addx\nc\n"
    );
}

#[test]
fn a_paste_over_4_kib_during_the_startup_probe_is_not_cut() {
    // #1789: 8 KiB read by the probe, twice its cap on typed keys, arrives whole and ends as a paste.
    let n = 8 * 1024 / 7;
    let body = b"dd:q!\r\n".repeat(n);
    let mut rest = body.clone();
    rest.extend_from_slice(b"\x1b[201~x");
    let mut want = b"a".to_vec();
    want.extend_from_slice(&b"dd:q!\n".repeat(n));
    want.extend_from_slice(b"c\n");
    assert_eq!(paste_past_the_probe(b"\x1b[200~", &rest), want);
}

/// R3 residue, nvim `tui/input.c:549-551`.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the editor's input log (a debug build's hook) proves the ESC was held, or read as the Esc key"
)]
fn paste_start_cut_after_its_esc_joins_within_the_deadline() {
    let rest: &[u8] = b"[200~PP\x1b[201~";
    let dir = Scratch::new();
    user_config(&dir, LONG_TTM);
    let file = dir.file("f.txt", b"abc\n");
    let mut ed = Editor::start_proving_splits(&dir, &[Path::new("f.txt")], &[]);
    ed.send_noted(b"\x1b", b'p');
    ed.raw_chunks(&[rest, b":wq\r"]);
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"aPPbc\n",
        "joined: one paste"
    );
    let (got, proven) = vim_split(b"abc\n", &[b"\x1b", rest]);
    assert!(proven, "a debug build proves the split");
    assert_eq!(
        String::from_utf8_lossy(&got),
        "Abc\n",
        "the declared residue"
    );
}

/// In a `:terminal` (the child is `/bin/sh`), run `setup` on the screen, then `cmd` writing `out.txt`; paste
/// `body`, end the input with `CTRL-D CTRL-D`, and return what the child wrote.
fn terminal_paste(setup: &str, cmd: &str, body: &[u8]) -> Vec<u8> {
    let dir = Scratch::new();
    let out = dir.path("out.txt");
    let done = dir.path("done");
    let mut ed = Editor::start(&dir, &[]);
    // `RE""ADY` prints `READY` only when it runs, so the echoed command line does not match. Once it is on
    // the screen the editor has read everything `setup` wrote before it (mode 2004), so the paste cannot
    // overtake it (#2285). `done` appears when `cmd` has exited, so `out.txt` is complete.
    ed.keys(&format!(
        ":terminal\r{setup}echo RE\"\"ADY; {cmd} > out.txt; : > done\r"
    ));
    ed.wait_for_row("READY");
    ed.raw_chunks(&[&paste(body), b"\x04\x04"]);
    support::wait_until(support::HANG_GUARD, || done.exists());
    std::fs::read(&out).unwrap_or_default()
}

#[test]
fn terminal_mode_paste_goes_to_the_child_without_escapes() {
    // nvim's `terminal_paste`: ESC is dropped, lines end in `\n`, and no bracket unless the child asked.
    assert_eq!(
        terminal_paste("", "cat", b"one\x1b[31mX\r\ntwo\n"),
        b"one[31mX\ntwo\n"
    );
}

#[test]
fn terminal_paste_is_bracketed_when_the_child_enabled_it() {
    // The child turns on mode 2004 first; the paste then arrives wrapped (the wrapper is the only ESC).
    assert_eq!(
        terminal_paste("printf '\\033[?2004h'; ", "cat", b"a\x1b[2Jb\n"),
        b"\x1b[200~a[2Jb\n\x1b[201~"
    );
}

#[test]
fn a_pasted_control_sequence_never_reaches_the_buffer() {
    // TERM-PASTE-2: ESC and C1 controls are dropped (nvim inserts them literally).
    let p = paste("i\u{1b}]52;c;eA==\u{7}\u{9b}2J".as_bytes());
    assert_eq!(vim(b"abc\n", &[&p]), "ai]52;c;eA==\u{7}2Jbc\n".as_bytes());
}

#[test]
fn emacs_paste_inserts_at_point() {
    // `C-x C-c` inside the payload is text, not save-buffers-kill-terminal.
    let p = paste(b"\x18\x03X\r\nY");
    assert_eq!(emacs(b"abc\n", &[&p]), b"\x18\x03X\nYabc\n");
}
