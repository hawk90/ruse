//! RFC-0042 slice 1 (#2183): the keys that edit a large buffer read its lines from the core's line index,
//! never by counting newlines over the whole text, and build no line list from scratch. Each key's
//! whole-text work is read from the core's debug-build [`scan_meter`] while the real key path runs
//! (`Headless`: the event loop's frame work before every key). Before the slice, `x` in the middle of the
//! buffer counted the newlines before the cursor several times over (the fold follower, the line report,
//! the change list, `U`), and `u` again in the undo replay and its cursor placement.

use ruse_core::pos::scan_meter;
use ruse_tui::headless::Headless;

/// About 2 MB of 80-byte lines.
const LINES: usize = 26_000;

fn text() -> String {
    (0..LINES)
        .map(|i| {
            format!("{i:08} alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo\n")
        })
        .collect()
}

/// `keys` from the middle of the buffer, after `setup`: the whole-text work each key of `keys` did.
fn tally(setup: &str, keys: &[&str]) -> Vec<(String, scan_meter::Tally)> {
    let text = text();
    let mut h = Headless::vim_named_sized(&text, "big.txt", 100, 30);
    h.keys(&format!("{}G", LINES / 2));
    h.keys(setup);
    let _ = scan_meter::take();
    keys.iter()
        .map(|k| {
            h.keys(k);
            ((*k).to_string(), scan_meter::take())
        })
        .collect()
}

/// A key's newline scans read at most this much: a few lines around the edit, not the buffer (2 MB).
/// Before the slice, `dd` alone read 4 MB.
const SCANNED_MAX: usize = 8 << 10;

#[test]
fn edit_and_undo_keys_read_no_whole_buffer() {
    if !cfg!(debug_assertions) {
        // The meter counts in debug builds only.
        return;
    }
    let keys = [
        "x", "x", "dd", "p", "P", ".", "u", "u", "<C-r>", "i", "a", "b", "<CR>", "<Esc>", "o",
        "<Esc>", "xP", "U", "J", "yyp", ">>",
    ];
    for (k, t) in tally("", &keys) {
        assert_eq!(
            t.line_lists, 0,
            "`{k}` built a line list from scratch: {t:?}"
        );
        assert!(
            t.scanned <= SCANNED_MAX,
            "`{k}` counted newlines over {} bytes: {t:?}",
            t.scanned
        );
        // The flat buffer builds the new text once per change (RFC-0042 slices 2-6 would not); never
        // more, so no key copies the text beside its edits.
        assert!(t.texts <= 2, "`{k}` built {} texts: {t:?}", t.texts);
    }
}

/// Changes with no frame between them (a mapping, `:normal`) carry the line index through all of them:
/// none rebuilds it from the text.
#[test]
fn several_changes_before_a_frame_carry_the_line_index() {
    if !cfg!(debug_assertions) {
        return;
    }
    for (k, t) in tally("", &[":normal xxPdd<CR>", ":normal 5x<CR>"]) {
        assert_eq!(
            t.line_lists, 0,
            "`{k}` built a line list from scratch: {t:?}"
        );
        assert!(
            t.scanned <= SCANNED_MAX,
            "`{k}` counted newlines over {} bytes: {t:?}",
            t.scanned
        );
    }
}
