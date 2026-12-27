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
