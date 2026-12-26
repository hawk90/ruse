//! Screen differential against pinned Neovim (#2103 item 1, D-095): each screen fixture's window rows and
//! caret, as ruse paints them ([`Headless::screen`]), equal what pinned nvim shows after the same keys at the
//! same size (`screenstring()` per cell, captured by `tools/parity/screen_oracle.py` into
//! `tests/parity/screen/fixtures/corpus.yaml`).
//!
//! THE NORMALISATION (the nvim half is in the oracle's docstring): only the window rows are compared, every
//! screen row but the last two (ruse's bar and its message line; nvim's global status line under
//! `'laststatus'` 3 and its command line), each with trailing blanks trimmed, a wide glyph's right half left out;
//! and the caret cell. nvim runs `'scrolloff'` 3 (ruse's default), `'splitright'`/`'splitbelow'` (where ruse
//! opens a split, #634) and a `'foldtext'` that paints ruse's fold summary (#637). A fixture's `set` runs in
//! ruse through [`Headless::set_options`]; one ruse refuses is a divergence, not a skip. Faces are not compared
//! yet (#2103 slice B2).
//!
//! RATCHET: a divergence is allowed only when `tests/parity/screen/known-divergences.txt` lists the fixture
//! with its open issue (`parity_ratchet/mod.rs`); the test fails on an unlisted divergence and on a listed
//! fixture that now matches. The oracle's own gate is `screen_oracle.py --selftest`.

use ruse_tui::headless::{Headless, Profile};
use serde_json::Value;

use crate::support::parity_ratchet;

/// One frame as compared: the window rows' text and the caret (`None`: hidden).
#[derive(Debug, PartialEq)]
struct Frame {
    rows: Vec<String>,
    caret: Option<(u64, u64)>,
}

/// The compared part of a [`Headless::screen`] golden of a terminal `rows` high: the first `rows - 2` rows'
/// text (after `NN|`, trailing blanks trimmed) and the `caret R,C` line.
fn ruse_frame(golden: &str, rows: usize) -> Frame {
    let lines: Vec<&str> = golden.lines().collect();
    let text = lines
        .iter()
        .take(rows.saturating_sub(2))
        .map(|l| {
            let (_, t) = l.split_once('|').expect("a golden row is `NN|text`");
            t.trim_end().to_string()
        })
        .collect();
    let caret = lines
        .iter()
        .find_map(|l| l.strip_prefix("caret "))
        .expect("a golden has a caret line");
    let caret = caret.split_once(',').map(|(r, c)| {
        (
            r.parse().expect("caret row"),
            c.parse().expect("caret column"),
        )
    });
    Frame { rows: text, caret }
}

/// A corpus frame (`{"text": [...], "caret": [r, c]}`), its rows trimmed as ruse's are.
fn nvim_frame(v: &Value) -> Frame {
    let rows = v["text"]
        .as_array()
        .expect("text")
        .iter()
        .map(|r| r.as_str().expect("a row").trim_end().to_string())
        .collect();
    let c = v["caret"].as_array().expect("caret");
    Frame {
        rows,
        caret: Some((c[0].as_u64().expect("row"), c[1].as_u64().expect("col"))),
    }
}

/// How `got` (ruse) differs from `want` (nvim), one line each; empty when they match.
fn frame_diffs(label: &str, want: &Frame, got: &Frame) -> Vec<String> {
    let mut diffs = Vec::new();
    if want.rows.len() != got.rows.len() {
        diffs.push(format!(
            "{label}: {} window rows, nvim {}",
            got.rows.len(),
            want.rows.len()
        ));
    }
    for (i, (w, g)) in want.rows.iter().zip(&got.rows).enumerate() {
        if w != g {
            diffs.push(format!("{label}: row {i:02} ruse {g:?} nvim {w:?}"));
        }
    }
    if want.caret != got.caret {
        diffs.push(format!(
            "{label}: caret ruse {:?} nvim {:?}",
            got.caret, want.caret
        ));
    }
    diffs
}

fn size(v: &Value) -> (u16, u16) {
    let s = v.as_array().expect("[cols, rows]");
    let n = |x: &Value| u16::try_from(x.as_u64().expect("a size")).expect("a size fits u16");
    (n(&s[0]), n(&s[1]))
}

/// The fixture's lines as a buffer read from a file: each line ends in a newline.
fn ruse_text(fx: &Value) -> String {
    fx["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|l| format!("{}\n", l.as_str().expect("a line")))
        .collect()
}

/// Drive ruse over one fixture and list how its frames differ from nvim's.
fn fixture_diffs(fx: &Value) -> Vec<String> {
    let (cols, rows) = size(&fx["size"]);
    let mut h = Headless::with_size(Profile::Vim, &ruse_text(fx), cols, rows);
    if let Some(set) = fx["set"].as_str() {
        if let Err(e) = h.set_options(set) {
            return vec![format!("`set {set}`: {e}")];
        }
    }
    h.keys(fx["keys"].as_str().expect("keys"));
    let expect = &fx["expect"];
    let mut diffs = frame_diffs(
        "after the keys",
        &nvim_frame(expect),
        &ruse_frame(&h.screen(), usize::from(rows)),
    );
    for step in expect["resized"].as_array().map_or(&[][..], Vec::as_slice) {
        let (c, r) = size(&step["size"]);
        h.resize(c, r);
        diffs.extend(frame_diffs(
            &format!("resized to {c}x{r}"),
            &nvim_frame(step),
            &ruse_frame(&h.screen(), usize::from(r)),
        ));
    }
    diffs
}

fn load_corpus() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/screen/fixtures/corpus.yaml"
    );
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read the screen corpus {path}: {e}"));
    serde_json::from_str(&raw).expect("the corpus is JSON-in-YAML")
}

#[test]
fn screen_parity_ruse_vs_neovim_oracle() {
    let corpus = load_corpus();
    let version = corpus["oracle"]["nvim_version"].as_str().unwrap_or("?");
    let fixtures = corpus["fixtures"].as_array().expect("fixtures");
    assert!(!fixtures.is_empty(), "the screen corpus has no fixtures");
    println!("\n=== ruse vs neovim screen ({version}): window rows and caret ===");
    let mut divergent = Vec::new();
    for fx in fixtures {
        let name = fx["name"].as_str().expect("name");
        let diffs = fixture_diffs(fx);
        if diffs.is_empty() {
            println!("  VERIFIED  {name}");
        } else {
            println!("  DIVERGENT {name}");
            for d in &diffs {
                println!("              - {d}");
            }
            divergent.push(name.to_string());
        }
    }
    println!(
        "\n=== tally: {}/{} verified, {} divergent ===",
        fixtures.len() - divergent.len(),
        fixtures.len(),
        divergent.len()
    );
    let names: Vec<&str> = fixtures
        .iter()
        .map(|fx| fx["name"].as_str().expect("name"))
        .collect();
    parity_ratchet::enforce(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/screen/known-divergences.txt"
        ),
        &names,
        &divergent,
    );
}

/// The comparator's own check: a golden's bar and message rows are not compared, trailing blanks are not a
/// difference, and a changed row, a missing row or a moved caret is.
#[test]
fn the_comparator_sees_rows_and_the_caret_but_not_the_bar() {
    let golden = "00|abc\n01|~   \n02|NORMAL  [No Name]\n03|:set nu\ncaret 0,2\nstyles\n";
    let got = ruse_frame(golden, 4);
    assert_eq!(
        got,
        Frame {
            rows: vec!["abc".into(), "~".into()],
            caret: Some((0, 2)),
        }
    );
    let want =
        |rows: &[&str], caret| nvim_frame(&serde_json::json!({"text": rows, "caret": caret}));
    assert!(frame_diffs("t", &want(&["abc  ", "~"], [0, 2]), &got).is_empty());
    assert_eq!(
        frame_diffs("t", &want(&["abd", "~"], [0, 2]), &got).len(),
        1,
        "a changed row"
    );
    assert_eq!(
        frame_diffs("t", &want(&["abc", "~"], [0, 1]), &got).len(),
        1,
        "a moved caret"
    );
    assert!(
        !frame_diffs("t", &want(&["abc", "~", "~"], [0, 2]), &got).is_empty(),
        "a missing row"
    );
    assert!(
        !frame_diffs(
            "t",
            &want(&["abc", "~"], [0, 2]),
            &ruse_frame("00|abc\n01|~\n02|\n03|\ncaret hidden\n", 4)
        )
        .is_empty(),
        "a hidden caret"
    );
}

/// The ratchet over a run: an unlisted divergence, a listed fixture that matches, and a listed name that is no
/// fixture all fail; a listed divergence passes.
#[test]
fn the_ratchet_fails_both_ways() {
    let fixtures = ["a", "b"];
    let listed = vec!["a".to_string()];
    assert!(parity_ratchet::check(&listed, &fixtures, &["a".to_string()]).is_ok());
    assert!(parity_ratchet::check(&listed, &fixtures, &["b".to_string()]).is_err());
    assert!(parity_ratchet::check(&listed, &fixtures, &[]).is_err());
    assert!(parity_ratchet::check(&["c".to_string()], &fixtures, &[]).is_err());
}

/// The comparator replays every resize step: a fixture whose frame after the keys matches but whose resized
/// frame does not diverges, at that step, whatever the known-divergence list holds.
#[test]
fn the_comparator_compares_each_resize_step() {
    let fx = serde_json::json!({
        "name": "t", "lines": ["abc"], "size": [20, 5], "keys": "",
        "expect": {
            "text": ["abc", "~", "~"], "caret": [0, 0],
            "resized": [{"size": [20, 6], "text": ["abc", "~", "~", "~"], "caret": [0, 0]},
                        {"size": [20, 4], "text": ["planted"], "caret": [0, 0]}],
        },
    });
    let diffs = fixture_diffs(&fx);
    assert!(!diffs.is_empty(), "the planted step was not compared");
    assert!(
        diffs.iter().all(|d| d.starts_with("resized to 20x4")),
        "only the planted step differs: {diffs:?}"
    );
}
