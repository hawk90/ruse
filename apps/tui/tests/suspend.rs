//! What a suspend asks of the session (#988), against nvim v0.12.6 (`nvim --clean` in tmux) and Emacs 31.1
//! (`emacs -nw -Q`): `:sus[pend][!]` / `:st[op][!]` and Normal / Visual CTRL-Z ask the event loop to
//! suspend, with `'autowrite'` writing the changed buffers first unless `!` is given; CTRL-Z drops an armed
//! operator and its count, and ends Visual. Emacs `C-z` / `C-x C-z` (`suspend-frame`) save nothing. The
//! terminal side (modes popped, the process stopped, the modes pushed again on SIGCONT) is
//! `tests/pty_suspend.rs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use ruse_core::Mode;
use ruse_tui::headless::{Headless, Profile};

/// A scratch directory with `a.txt` holding `text`.
fn file(text: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "ruse-suspend-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&d).unwrap();
    let f = std::path::absolute(d.join("a.txt")).unwrap();
    std::fs::write(&f, text).unwrap();
    f
}

/// Whether the focused buffer counts as changed.
fn modified(h: &Headless) -> bool {
    let ws = h.workspace();
    ws.document(ws.focused_buffer()).unwrap().is_modified()
}

fn read(f: &Path) -> String {
    std::fs::read_to_string(f).unwrap()
}

/// nvim: with `'autowrite'`, `:st!` writes nothing, `:st` and CTRL-Z write the changed buffer first.
#[test]
fn autowrite_writes_before_a_suspend_unless_bang() {
    let f = file("hello\n");
    let mut h = Headless::visiting(Profile::Vim, &f);
    h.keys(":set aw<CR>ix<Esc>:st!<CR>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "hello\n");
    h.keys(":st<CR>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "xhello\n");
    h.keys("iy<Esc><C-z>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "yxhello\n");
}

/// Without `'autowrite'` a changed buffer stays unsaved, and the suspend is no error.
#[test]
fn a_suspend_without_autowrite_writes_nothing() {
    let f = file("hello\n");
    let mut h = Headless::visiting(Profile::Vim, &f);
    for line in ["sus", "suspend!", "sto"] {
        h.keys(&format!("ix<Esc>:{line}<CR>"));
        assert!(h.take_suspend(), ":{line}");
        assert_eq!(h.emsg(), "", ":{line}");
    }
    assert_eq!(read(&f), "hello\n");
}

/// #1908, nvim 0.12.6 (`nvim --clean` in tmux): `'autowriteall'` implies `'autowrite'`, so `:sus`, `:st`
/// and CTRL-Z write the changed buffer first and say `"a.txt" 1L, 7B written`; `:st!` / `:sus!` write
/// nothing.
#[test]
fn autowriteall_writes_before_a_suspend_unless_bang() {
    let f = file("hello\n");
    let mut h = Headless::visiting(Profile::Vim, &f);
    h.keys(":set awa<CR>ix<Esc>:sus!<CR>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "hello\n");
    h.keys(":st!<CR>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "hello\n");
    h.keys(":sus<CR>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "xhello\n");
    assert!(h.status().ends_with("1L, 7B written"), "{:?}", h.status());
    h.keys("iy<Esc><C-z>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "yxhello\n");
    assert_eq!(h.emsg(), "");
}

/// #1908, nvim's `autowrite_all`: a `'readonly'` buffer is skipped without a message, and `'nowrite'`
/// writes nothing; the suspend still happens and the buffer stays changed.
#[test]
fn a_suspend_autowrite_skips_readonly_and_nowrite() {
    for setup in ["set aw ro", "set awa nowrite"] {
        let f = file("hello\n");
        let mut h = Headless::visiting(Profile::Vim, &f);
        h.keys(&format!(":{setup}<CR>ix<Esc>:sus<CR>"));
        assert!(h.take_suspend(), "{setup}");
        assert_eq!(read(&f), "hello\n", "{setup}");
        assert_eq!(h.emsg(), "", "{setup}");
        assert!(modified(&h), "{setup}");
    }
}

/// #1908, nvim 0.12.6 on a mode-444 file with `'noreadonly'`: the autowrite fails with E505, the buffer
/// stays changed, and the suspend still happens (nvim's `ex_stop` ignores `autowrite_all`'s result).
#[cfg(unix)]
#[test]
fn a_failed_autowrite_reports_and_still_suspends() {
    use std::os::unix::fs::PermissionsExt;
    let f = file("hello\n");
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o444)).unwrap();
    let mut h = Headless::visiting(Profile::Vim, &f);
    h.keys(":set aw noro<CR>ix<Esc>:sus<CR>");
    assert!(h.take_suspend());
    assert_eq!(read(&f), "hello\n");
    assert_eq!(h.emsg(), "E505");
    assert!(modified(&h));
}

/// nvim's `nv_suspend`: CTRL-Z clears the operator and the count, and ends Visual.
#[test]
fn ctrl_z_drops_the_operator_and_ends_visual() {
    let mut h = Headless::vim("abcd\n");
    h.keys("v<C-z>");
    assert!(h.take_suspend());
    assert_eq!(h.mode(), Mode::Normal);
    h.keys("d<C-z>x");
    assert!(h.take_suspend());
    assert_eq!(
        h.text(),
        "bcd\n",
        "the `d` was dropped; `x` deletes one char"
    );
    h.keys("3<C-z>x");
    assert!(h.take_suspend());
    assert_eq!(h.text(), "cd\n", "the count was dropped");
}

/// CTRL-Z suspends from Normal and Visual only.
#[test]
fn ctrl_z_in_insert_does_not_suspend() {
    let mut h = Headless::vim("abcd\n");
    h.keys("i<C-z><Esc>");
    assert!(!h.take_suspend());
}

/// Emacs `C-z` and `C-x C-z` are `suspend-frame`, which saves nothing; so is `M-x suspend-frame`.
#[test]
fn emacs_suspend_frame() {
    let f = file("hello\n");
    let mut h = Headless::visiting(Profile::Emacs, &f);
    for keys in ["x<C-z>", "<C-x><C-z>", "<M-x>suspend-frame<CR>"] {
        h.keys(keys);
        assert!(h.take_suspend(), "{keys}");
    }
    assert_eq!(read(&f), "hello\n");
    assert_eq!(h.text(), "xhello\n");
}
