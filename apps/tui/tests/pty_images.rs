//! Image blocks through the real binary on a PTY with the Kitty graphics protocol forced on (#1920): an
//! image link that names something other than a regular file keeps its placeholder, and the session
//! still takes keys and quits.

#![cfg(unix)]

mod support;

use std::path::Path;
use support::{Editor, Scratch};

#[test]
fn an_image_link_naming_a_fifo_keeps_the_placeholder_and_the_session_runs() {
    let dir = Scratch::new();
    let fifo = std::ffi::CString::new(dir.path("pipe.png").to_string_lossy().as_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    dir.file("doc.md", b"# Title\n\n![alt](pipe.png)\n\nlast line\n");
    let mut ed = Editor::start_env(&dir, &[Path::new("doc.md")], &["RUSE_GRAPHICS=kitty"]);
    ed.wait_for("[image: pipe.png");
    ed.keys_then_wait_for(":set ts?\r", "tabstop=");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}
