//! Image blocks through the real binary on a PTY with the Kitty graphics protocol forced on (#1920): an
//! image link that names something other than a regular file keeps its placeholder, and the session
//! still takes keys and quits.

#![cfg(unix)]

use crate::support;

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

/// #829: an image link names a file beside the document, so `ruse sub/doc.md` from the parent directory
/// finds `sub/x.png` and transmits it, rather than looking for `x.png` in the working directory.
#[test]
fn an_image_path_resolves_against_the_documents_directory() {
    let dir = Scratch::new();
    std::fs::create_dir(dir.path("sub")).unwrap();
    // A PNG signature and IHDR (64x48): enough for the size read and the transmit.
    let mut png = vec![
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 13,
    ];
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&64u32.to_be_bytes());
    png.extend_from_slice(&48u32.to_be_bytes());
    dir.file("sub/x.png", &png);
    dir.file("sub/doc.md", b"# Title\n\n![alt](x.png)\n\nlast line\n");
    let mut ed = Editor::start_env(&dir, &[Path::new("sub/doc.md")], &["RUSE_GRAPHICS=kitty"]);
    ed.wait_for("a=t,f=100");
    assert!(!ed.screen_bytes().contains("not found"));
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}
