//! File encodings on a real PTY (RFC-0025 slice 2, #1673): the start file is read with the config's
//! `files.fileencodings`, the status line flags an encoding that is not UTF-8 (`[latin1]`), and the read and
//! write messages are nvim v0.12.6's (`[converted]`, `[CONVERSION ERROR in line N]`, E513).

#![cfg(unix)]

use crate::support;

use std::path::Path;

use support::{wait_for_file, Editor, Scratch};

fn user_config(dir: &Scratch, text: &str) {
    std::fs::create_dir_all(dir.path("home/ruse")).unwrap();
    std::fs::write(dir.path("home/ruse/config.toml"), text).unwrap();
}

#[test]
fn the_start_file_is_read_with_the_configured_fileencodings() {
    let dir = Scratch::new();
    user_config(&dir, "[files]\nfileencodings = \"ucs-bom,utf-8,latin1\"\n");
    let file = dir.file("l.txt", b"caf\xe9\n");
    let mut ed = Editor::start(&dir, &[Path::new("l.txt")]);
    let rows = ed.wait_for_row("[latin1]");
    assert!(rows.iter().any(|r| r.starts_with("café")), "{rows:#?}");
    // Unmodified, it writes Latin-1 back.
    ed.keys(":w\r");
    ed.wait_for("[converted] 1L, 5B written");
    wait_for_file(&file, b"caf\xe9\n");
    // A character Latin-1 cannot hold fails the write, and the file is not touched.
    ed.keys("A\u{d55c}\x1b:w\r");
    ed.wait_for("E513: Write error, conversion failed in line 1");
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9\n");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}

#[test]
fn a_forced_read_shows_its_conversion_error() {
    let dir = Scratch::new();
    let file = dir.file("j.txt", b"a\x87\x90b\n");
    let mut ed = Editor::start(&dir, &[Path::new("j.txt")]);
    ed.wait_for_row("j.txt");
    // nvim's default 'shortmess' `F` gives no file message on `:e`.
    ed.keys(":set shm-=F\r:e ++enc=cp932\r");
    ed.wait_for("[converted][CONVERSION ERROR in line 1] 1L, 5B");
    ed.wait_for_row("[cp932]");
    // The kept bytes show as `<87><90>` and are written back as they were.
    ed.wait_for("a<87><90>b");
    ed.keys(":w\r");
    ed.wait_for("written");
    wait_for_file(&file, b"a\x87\x90b\n");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
}
