//! A whole frame (the between-keys frame work plus the paint) with one to four windows (#1003): every
//! window paints its own buffer's syntax, conceal and signs, each distinct buffer queried once over the
//! ranges its windows show.
//!
//! Fixtures: a 20,000-line Rust file and a 5,000-line Markdown file with image links (temporary files),
//! on a 160x50 terminal. Each case starts deep in the Rust file (line 15,000), where the face map once
//! cost the view's offset (#2089). A measured iteration is one key and its frame, then the paint:
//! - `1_pane_scroll`: one window scrolls a line down or up;
//! - `2_panes_same_doc_far`: two windows on the Rust file, one at the top and one deep; the deep one
//!   scrolls (two disjoint ranges, D1);
//! - `4_panes_4_docs`: four windows on four buffers (two Rust, two Markdown); the focused one scrolls;
//! - `4_panes_idle`: the same layout, the paint alone with nothing changed (every query cached);
//! - `4_panes_edit`: the same layout, `x` then `P` in the focused Rust window (two edits, two reparses);
//! - `1_pane_md_deep_scroll`: one window at the end of the Markdown file scrolls a line down or up, so
//!   every frame queries a new range (the decorations walk only the nodes in it, #2097);
//! - `1_pane_edit` / `1_pane_edit_indent_folds`: `xP` in one window on the Rust file, without folds and
//!   with `foldmethod=indent` (its 4,000 folds closed), which recomputes the folds on every edit and
//!   carries their open/closed state through it by three anchors each (#2081).

#[allow(
    dead_code,
    reason = "the shared test hygiene module: this bench uses only its TestDir"
)]
#[path = "../tests/support/hygiene/mod.rs"]
mod hygiene;
use hygiene::TestDir;
use std::hint::black_box;
use std::path::Path;

use criterion::{criterion_group, criterion_main, Criterion};
use ruse_tui::headless::{Headless, Profile};

const COLS: u16 = 160;
const ROWS: u16 = 50;

/// The fixture directory, with the four files written.
fn fixtures() -> TestDir {
    let dir = TestDir::new("bench-frame-panes");
    let rust = "/// A block comment line.\nfn f(a: u32) -> u32 {\n    let b = a * 2; // twice\n    b + 1\n}\n"
        .repeat(4_000);
    let md = "# Heading\n\nSome **bold** and `code` text.\n\n![a picture](pic.png)\n".repeat(1_000);
    std::fs::write(dir.join("a.rs"), &rust).expect("a.rs");
    std::fs::write(dir.join("b.rs"), &rust).expect("b.rs");
    std::fs::write(dir.join("c.md"), &md).expect("c.md");
    std::fs::write(dir.join("d.md"), &md).expect("d.md");
    dir
}

fn open(dir: &Path) -> Headless {
    Headless::visiting_sized(Profile::Vim, &dir.join("a.rs"), COLS, ROWS)
}

/// Four windows on `d.md`, `c.md`, `b.rs` and `a.rs`, the last focused and deep.
fn four(dir: &Path) -> Headless {
    let mut h = Headless::visiting_sized(Profile::Vim, &dir.join("d.md"), COLS, ROWS);
    for f in ["c.md", "b.rs", "a.rs"] {
        h.keys(&format!(":split<CR>:e {}<CR>", dir.join(f).display()));
    }
    h.keys("15000G");
    assert_eq!(h.workspace().window_count(), 4, "{}", h.status());
    h
}

fn bench_frame_panes(c: &mut Criterion) {
    let dir = fixtures();
    let mut g = c.benchmark_group("frame_panes");
    let scroll = |g: &mut criterion::BenchmarkGroup<'_, _>, name: &str, mut h: Headless| {
        let mut down = true;
        g.bench_function(name, |b| {
            b.iter(|| {
                h.keys(if down { "<C-e>" } else { "<C-y>" });
                down = !down;
                black_box(h.screen().len())
            })
        });
    };
    let mut h = open(&dir);
    h.keys("15000G");
    scroll(&mut g, "1_pane_scroll", h);
    let mut h = open(&dir);
    h.keys(":split<CR>gg<C-w>w15000G");
    scroll(&mut g, "2_panes_same_doc_far", h);
    scroll(&mut g, "4_panes_4_docs", four(&dir));
    let mut h = four(&dir);
    g.bench_function("4_panes_idle", |b| b.iter(|| black_box(h.screen().len())));
    let mut h = four(&dir);
    g.bench_function("4_panes_edit", |b| {
        b.iter(|| {
            h.keys("xP");
            black_box(h.screen().len())
        })
    });
    let mut h = Headless::visiting_sized(Profile::Vim, &dir.join("c.md"), COLS, ROWS);
    h.keys("G");
    scroll(&mut g, "1_pane_md_deep_scroll", h);
    // The same `xP` in one window, without folds and with the file's 4,000 indent folds: every edit
    // recomputes them and carries each one's open/closed state through it by its anchors (#2081).
    for (name, setup) in [
        ("1_pane_edit", "15000G"),
        ("1_pane_edit_indent_folds", ":set fdm=indent<CR>15000G"),
    ] {
        let mut h = open(&dir);
        h.keys(setup);
        g.bench_function(name, |b| {
            b.iter(|| {
                h.keys("xP");
                black_box(h.screen().len())
            })
        });
    }
    g.finish();
}

criterion_group!(benches, bench_frame_panes);
criterion_main!(benches);
