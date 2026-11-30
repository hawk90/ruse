//! `'shortmess'` on a real 80x24 PTY (RFC-0027 §2, #1677). Every bottom row asserted here was captured from
//! `nvim --clean` v0.12.6 in tmux at 80x24 with the same files and keys (ruse's bar for nvim's status line):
//! `f.txt` is `abc\ndef\nghi\n` (3 lines, 12 bytes) and `s.txt` is `foo\nbar\nfoo\n`. At the default
//! `'cmdheight'` 1 the bar is row 23 and the message row 24.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::time::Duration;

use support::{Editor, Scratch};

const ESC: &str = "\u{1b}";
const HIT_ENTER: &str = "Press ENTER or type command to continue";

fn start(dir: &Scratch) -> Editor {
    dir.file("f.txt", b"abc\ndef\nghi\n");
    dir.file("s.txt", b"foo\nbar\nfoo\n");
    Editor::start(dir, &[Path::new("f.txt")])
}

/// Wait until the message row (row 24) reads `want`; panic with the screen when it does not.
fn wait_message(ed: &mut Editor, want: &str) {
    let ok = support::wait_until(Duration::from_secs(10), || ed.rows()[23] == want);
    assert!(ok, "message row is not {want:?}:\n{}", ed.rows().join("\n"));
}

/// E28, E29: `:w` under `W`, `l` unset and `w` (nvim: `"f.txt" 3L, 12B`, `"f.txt" 3 lines, 12 bytes
/// written`, `"f.txt" 3L, 12B [w]`, `"f.txt" 3 lines, 12 bytes [w]`); `:w >>` says `appended` or `[a]`.
#[test]
fn the_write_message_follows_l_w_and_big_w() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys_then_wait_for(":w\r", "\"f.txt\" 3L, 12B written");
    ed.keys(":set shm+=W\r:w\r");
    wait_message(&mut ed, "\"f.txt\" 3L, 12B");
    ed.keys(":set shm-=W shm-=l\r:w\r");
    wait_message(&mut ed, "\"f.txt\" 3 lines, 12 bytes written");
    ed.keys(":set shm+=w\r:w\r");
    wait_message(&mut ed, "\"f.txt\" 3 lines, 12 bytes [w]");
    ed.keys(":set shm=a\r:w\r");
    wait_message(&mut ed, "\"f.txt\" 3L, 12B [w]");
    ed.keys(":w >> s.txt\r");
    wait_message(&mut ed, "\"s.txt\" 3L, 12B [a]");
    ed.keys(":set shm=\r:w >> s.txt\r");
    wait_message(&mut ed, "\"s.txt\" 3 lines, 12 bytes appended");
    ed.keys(":set shm=W\r:w >> s.txt\r");
    wait_message(&mut ed, "\"s.txt\" 3 lines, 12 bytes");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E30: CTRL-G after a change (`[Modified]`, `[+]` under `m`), and on a `'readonly'` buffer (`[readonly]`,
/// `[RO]` under `r`; nvim gives `[Modified][readonly]` and `[+][RO]`).
#[test]
fn ctrl_g_follows_m_and_r() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys("x\x07");
    wait_message(&mut ed, "\"f.txt\" [Modified] 3 lines --33%--");
    ed.keys(":set shm+=m\r\x07");
    wait_message(&mut ed, "\"f.txt\" [+] 3 lines --33%--");
    ed.keys(":set shm-=m ro\r\x07");
    wait_message(&mut ed, "\"f.txt\" [Modified][readonly] 3 lines --33%--");
    ed.keys(":set shm=a\r\x07");
    wait_message(&mut ed, "\"f.txt\" [+][RO] 3 lines --33%--");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E31: `:e`, `:b` and `:e!` give no file info under the default `F` (nvim leaves its typed line there,
/// and so does ruse since #1678); without `F` they give nvim's: `"s.txt" 3L, 12B`, `"g.txt" [New]`, and for a buffer already loaded
/// CTRL-G's `"f.txt" 3 lines --33%--`.
#[test]
fn editing_gives_no_file_info_under_f_and_nvims_without_it() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys_then_wait_for(":w\r", "written");
    ed.keys(":e s.txt\r");
    ed.wait_for_row("NORMAL  s.txt");
    wait_message(&mut ed, ":e s.txt");
    ed.keys(":w\r:bn\r");
    ed.wait_for_row("NORMAL  f.txt");
    wait_message(&mut ed, ":bn");
    ed.keys(":set shm-=F\r:e s.txt\r");
    wait_message(&mut ed, "\"s.txt\" 3 lines --33%--");
    ed.keys(":e g.txt\r");
    wait_message(&mut ed, "\"g.txt\" [New]");
    ed.keys(":e #\r");
    wait_message(&mut ed, "\"s.txt\" 3 lines --33%--");
    ed.keys(":b1\r");
    wait_message(&mut ed, "\"f.txt\" 3 lines --33%--");
    ed.keys(":set shm-=l\rx:e!\r");
    wait_message(&mut ed, "\"f.txt\" 3 lines, 12 bytes");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E31: a file opened for the first time without `F` gives its size (nvim: `"s.txt" 3L, 12B`).
#[test]
fn a_file_read_without_f_gives_its_size() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys(":set shm-=F\r:e s.txt\r");
    wait_message(&mut ed, "\"s.txt\" 3L, 12B");
    ed.keys(":qa!\r");
    assert_eq!(ed.exit_status(), 0);
}

fn user_config(dir: &Scratch, text: &str) {
    std::fs::create_dir_all(dir.path("home/ruse")).unwrap();
    std::fs::write(dir.path("home/ruse/config.toml"), text).unwrap();
}

/// ruse-1, E32: the startup line is ruse's stand-in for nvim's intro screen, which `I` drops; without `F`
/// the start file's edit message takes its place (`nvim --cmd 'set shm-=F' f.txt`: `"f.txt" 3L, 12B`).
#[test]
fn the_startup_line_follows_big_i_and_f() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    let rows = ed.wait_for_row("ruse — :q to quit");
    assert_eq!(rows[22..], ["NORMAL  f.txt", "ruse — :q to quit"]);
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);

    let dir = Scratch::new();
    user_config(&dir, "render.shortmess = \"ltToOCFI\"\n");
    let mut ed = start(&dir);
    ed.wait_for_row("NORMAL  f.txt");
    wait_message(&mut ed, "");
    ed.keys_then_wait_for(":set shm?\r", "  shortmess=ltToOCFI");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);

    let dir = Scratch::new();
    user_config(&dir, "render.shortmess = \"ltToOC\"\n");
    let mut ed = start(&dir);
    ed.wait_for_row("NORMAL  f.txt");
    wait_message(&mut ed, "\"f.txt\" 3L, 12B");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// E3: a character that is no flag is E539 and the value stays; every nvim flag is taken, and `:set` keeps
/// the last of a flag given twice (nvim: `shortmess=lmrwaoOstTWAIcqFSC`).
#[test]
fn an_unknown_flag_is_e539() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys(":set shm=z\r");
    wait_message(&mut ed, "E539: Illegal character <z>: shm=z");
    ed.keys_then_wait_for(":set shm?\r", "  shortmess=ltToOCF");
    ed.keys(":set shm=ltToOCFlmrwaoOstTWAIcqFSC\r:set shm?\r");
    wait_message(&mut ed, "  shortmess=lmrwaoOstTWAIcqFSC");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// `t`: a write message too long for the message row is cut at its start (`<…/f.txt" 0L, 0B written`, to
/// 79 cells as ruse has no `'showcmd'`); without `t` it wraps whole above the hit-enter prompt (nvim, a
/// 90-char directory; nvim also repeats the first row above, a scrollback artefact).
#[test]
fn a_long_file_message_is_cut_under_t_and_waits_without_it() {
    let dir = Scratch::new();
    let long = "d".repeat(90);
    std::fs::create_dir(dir.path(&long)).unwrap();
    let name = format!("{long}/f.txt");
    dir.file(&name, b"");
    let mut ed = Editor::start(&dir, &[Path::new(&name)]);
    ed.keys(":w\r");
    let msg = format!("\"{name}\" 0L, 0B written");
    wait_message(&mut ed, &format!("<{}", &msg[msg.len() - 78..]));
    ed.keys(":set shm-=t\r:w\r");
    let rows = ed.wait_for_row(HIT_ENTER);
    assert_eq!(rows[21..], [&msg[..80], &msg[80..], HIT_ENTER], "{rows:#?}");
    ed.keys("\r:q\r");
    assert_eq!(ed.exit_status(), 0);
}

/// A command line closed with `<Esc>` or CTRL-C leaves the message row empty, as nvim's does: the message
/// it covered is not shown again (#1677).
#[test]
fn a_closed_command_line_leaves_the_message_row_empty() {
    let dir = Scratch::new();
    let mut ed = start(&dir);
    ed.keys_then_wait_for(":w\r", "\"f.txt\" 3L, 12B written");
    ed.keys(&format!(":{ESC}"));
    wait_message(&mut ed, "");
    ed.keys_then_wait_for(":w\r", "\"f.txt\" 3L, 12B written");
    ed.keys(":\x03");
    wait_message(&mut ed, "");
    ed.keys(":xnosuch\r");
    wait_message(&mut ed, "E492: Not an editor command: xnosuch");
    ed.keys(&format!(":{ESC}"));
    wait_message(&mut ed, "");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}
