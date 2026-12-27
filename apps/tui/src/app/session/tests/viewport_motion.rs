//! `H` / `M` / `L` are one motion in every mode (#2512): Visual lands where Normal does, 'scrolloff'
//! included, and an operator ignores 'scrolloff' as nvim's does. Ground truth is nvim v0.13.0's
//! (`tools/parity/fixtures/nvim/i2512.jsonl`).

use ruse_core::{Mode, SelectKind};

use crate::headless::{Headless, Profile};

fn hundred_lines() -> String {
    (1..=100).map(|i| format!("line {i}\n")).collect()
}

fn session(scrolloff: usize) -> Headless {
    let mut h = Headless::with_size(Profile::Vim, &hundred_lines(), 80, 24);
    h.set_options(&format!("scrolloff={scrolloff}"))
        .expect("scrolloff is settable");
    h
}

/// The 1-based line the cursor is on after `keys`.
fn line_after(scrolloff: usize, keys: &str) -> usize {
    let mut h = session(scrolloff);
    h.keys(keys);
    h.cursor_row_col().0
}

/// The lines `keys` leave in the buffer.
fn lines_left(scrolloff: usize, keys: &str) -> usize {
    let mut h = session(scrolloff);
    h.keys(keys);
    h.text().lines().count()
}

#[test]
fn visual_viewport_motions_land_where_normal_ones_do() {
    for so in [0, 5] {
        for (normal, visual) in [
            ("L", "vL"),
            ("L", "VL"),
            ("L", "<C-v>L"),
            ("3L", "v3L"),
            ("M", "VM"),
            ("50GH", "50GvH"),
            ("50G2H", "50G<C-v>2H"),
            ("50GM", "50GVM"),
        ] {
            let want = line_after(so, normal);
            assert_ne!(want, line_after(so, ""), "{normal} so={so} moves");
            assert_eq!(line_after(so, visual), want, "{visual} so={so}");
        }
    }
    let mut h = session(5);
    h.keys("vL");
    assert_eq!(
        h.mode(),
        Mode::Visual {
            kind: SelectKind::Charwise
        }
    );
}

#[test]
fn visual_viewport_motion_keeps_scrolloff_and_an_operator_drops_it() {
    // nvim: `VLd` from line 1 deletes through `L`'s line, 5 lines above the bottom with 'scrolloff' 5;
    // `dL` deletes through the bottom line whatever 'scrolloff' is.
    let bottom = 100 - lines_left(0, "dL");
    assert_eq!(100 - lines_left(5, "dL"), bottom);
    assert_eq!(100 - lines_left(0, "VLd"), bottom);
    assert_eq!(100 - lines_left(5, "VLd"), bottom - 5);
    assert_eq!(line_after(5, "L"), bottom - 5);
}

/// Terminal-Normal takes the same `H` / `M` / `L` (#2512): over a terminal's lines they land where they
/// land over the same lines in a file buffer, as in nvim; before, the keys did nothing there.
#[cfg(unix)]
#[test]
fn terminal_normal_viewport_motions_land_where_normal_ones_do() {
    use std::time::{Duration, Instant};
    let Some(seq) = ["/usr/bin/seq", "/bin/seq"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
    else {
        return;
    };
    let mut h = Headless::with_size(Profile::Vim, "a\n", 80, 24);
    h.keys(&format!(":set scrolloff=5<CR>:terminal {seq} 100<CR>"));
    let term = h.workspace().focused_buffer();
    h.keys("<C-\\><C-n>");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !h.text().lines().any(|l| l == "100") {
        assert!(
            Instant::now() < deadline,
            "the terminal never printed its lines"
        );
        std::thread::sleep(Duration::from_millis(20));
        if let Some(t) = h.session_mut().terminals.get_mut(&term) {
            t.drain();
        }
        h.keys("<Esc>");
    }
    assert_eq!(h.mode(), Mode::TerminalNormal);
    let lines = h.text();
    let mut file = Headless::with_size(Profile::Vim, &lines, 80, 24);
    file.set_options("scrolloff=5")
        .expect("scrolloff is settable");
    for keys in ["ggL", "gg3L", "ggM", "G", "GH", "G2H", "GM"] {
        h.keys(keys);
        file.keys(keys);
        assert_eq!(h.mode(), Mode::TerminalNormal, "{keys}");
        assert_eq!(h.cursor_row_col().0, file.cursor_row_col().0, "{keys}");
    }
    h.keys("gg");
    let top = h.cursor_row_col().0;
    h.keys("L");
    assert!(
        h.cursor_row_col().0 > top + 10,
        "L moved in Terminal-Normal"
    );
}
