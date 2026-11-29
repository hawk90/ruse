//! Replays a recorded vttest run against the terminal grid (#1752). The fixture
//! `fixtures/vttest/menus-1-2.json` holds vttest 2.7 (20251205)'s output on a 24x80 PTY for menu 1
//! (cursor movements) and menu 2 (screen features), cut into one piece per screen (each ends where vttest
//! waits for RETURN), and the screen text nvim 0.12.6 `:terminal` (libvterm) shows after each piece. The
//! pieces go through one grid in order, as the child wrote them, and the grid must show each screen.
//! `python3 tools/parity/vttest_record.py` records and regenerates it (its docstring has the steps).
//!
//! The text is compared with trailing blanks trimmed; styles are not compared. `RUSE_VTTEST_DUMP=1` prints
//! every screen the grid shows next to the expected one.

#![cfg(unix)]

use ruse_tui::term_grid::{ChunkParser, Grid};
use serde_json::Value;

const FIXTURE: &str = include_str!("fixtures/vttest/menus-1-2.json");

/// Screens the grid does not show as libvterm does, each with the reason. A screen listed here must still
/// differ, so fixing the grid fails this test until the entry goes.
const KNOWN_DIVERGENT: &[(&str, &str)] = &[
    (
        "1.1 DECALN and a border of * and +",
        "IND (`ESC D`) and NEL (`ESC E`) do nothing in the grid, so the left border columns are not drawn",
    ),
    (
        "1.2 the same after DECCOLM set (no 132 columns: 80 max)",
        "IND and NEL, as in 1.1",
    ),
    (
        "1.3 autowrap mixing control and print characters",
        "the bottom border row 1.1 left without IND/NEL shows through",
    ),
    (
        "2.1 wrap around (DECAWM)",
        "the grid always wraps: DECAWM reset (`CSI ? 7 l`) is not supported",
    ),
    (
        "2.7 soft scroll in region 12..13",
        "CUU/CUD from inside the scroll region do not stop at its margins",
    ),
    (
        "2.9 jump scroll in region 12..13",
        "CUU/CUD and the scroll margins, as in 2.7",
    ),
    (
        "2.15 save and restore cursor, DEC line drawing",
        "the grid has no DEC special graphics charset (SCS `ESC ( 0`), so line-drawing characters print as ASCII",
    ),
];

fn screen_text(g: &Grid) -> Vec<String> {
    let (rows, cols) = g.size();
    (0..rows)
        .map(|r| {
            let line: String = (0..cols)
                .filter_map(|c| {
                    g.cell(r, c)
                        .map(|(t, _)| if t.is_empty() { " " } else { t })
                })
                .collect();
            line.trim_end().to_string()
        })
        .collect()
}

#[test]
fn vttest_menus_1_and_2_match_libvterm() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture parses");
    assert_eq!(fixture["vttest"], "2.7 (20251205)");
    let rows = fixture["rows"].as_u64().unwrap() as u16;
    let cols = fixture["cols"].as_u64().unwrap() as u16;
    let dump = std::env::var_os("RUSE_VTTEST_DUMP").is_some();

    let mut grid = Grid::new(rows, cols);
    let mut parser = ChunkParser::new();
    let mut mismatched = Vec::new();
    let mut still_divergent = Vec::new();
    let screens = fixture["screens"].as_array().unwrap();
    assert!(screens.len() >= 20, "menus 1 and 2 have 20 screens");
    for screen in screens {
        let name = screen["name"].as_str().unwrap();
        // Recorded as Latin-1 text, one char per byte (vttest writes 7-bit bytes only).
        let bytes: Vec<u8> = screen["output"]
            .as_str()
            .unwrap()
            .chars()
            .map(|c| u8::try_from(u32::from(c)).expect("one byte per char"))
            .collect();
        parser.advance(&mut grid, &bytes);
        let _ = grid.take_replies();
        let want: Vec<String> = screen["screen"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        let got = screen_text(&grid);
        if dump {
            eprintln!("=== {name}");
            for (g, w) in got.iter().zip(&want) {
                eprintln!("{} |{g}", if g == w { ' ' } else { '!' });
                if g != w {
                    eprintln!("  >|{w}");
                }
            }
        }
        let known = KNOWN_DIVERGENT.iter().any(|(n, _)| *n == name);
        match (got == want, known) {
            (false, false) => mismatched.push(name.to_string()),
            (true, true) => still_divergent.push(name.to_string()),
            _ => {}
        }
    }
    assert!(
        mismatched.is_empty(),
        "screens differ from libvterm (RUSE_VTTEST_DUMP=1 shows them): {mismatched:?}"
    );
    assert!(
        still_divergent.is_empty(),
        "now match libvterm, remove from KNOWN_DIVERGENT: {still_divergent:?}"
    );
}
