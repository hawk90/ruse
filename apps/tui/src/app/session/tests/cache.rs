//! RFC-0039 R3's differential test (CACHE-004): a cache hit never changes the result. Random edits, undos,
//! scrolls, window switches, pattern and option changes run through a real session; after each step every
//! cache it holds answers what a fresh computation from the current document answers.

use std::collections::HashMap;

use proptest::prelude::*;
use ruse_core::{BytePos, DocumentId};

use crate::app::session::Session;
use crate::headless::Headless;
use crate::highlight::{CachedHighlight, CachedSearch};
use crate::ui::window::folds::Fold;
use crate::ui::window::line_index::LineIndex;

/// A Rust file with indented blocks, two tab-indented lines (so `'tabstop'` and `'vartabstop'` move the
/// indent levels) and words the searches find.
const TEXT: &str = "fn main() {\n    let a = 1;\n    if a > 0 {\n        let b = a;\n\
                    \t\tlet c = b;\n    }\n}\n\nfn other() {\n\tlet d = 2;\n    // let it be\n}\n";

/// The steps the test draws from: edits, undo and redo, scrolls, window changes, and changes to the
/// pattern, the case options and the options the indent folds read.
const STEPS: &[&str] = &[
    "x",
    "dd",
    "u",
    "<C-r>",
    "ofn x() {<CR>let y = 3;<CR>}<Esc>",
    "O    let z = 4;<Esc>",
    ">>",
    "<<",
    "J",
    "p",
    "jj",
    "k",
    "<C-e>",
    "<C-y>",
    "G",
    "gg",
    ":set sw=2<CR>",
    ":set sw=4<CR>",
    ":set sw=0<CR>",
    ":set ts=4<CR>",
    ":set ts=8<CR>",
    ":set vts=2,6<CR>",
    ":set vts=<CR>",
    "/let<CR>",
    "/fn<CR>",
    ":set ic<CR>",
    ":set noic<CR>",
    ":nohlsearch<CR>",
    ":set hlsearch<CR>",
    ":split<CR>",
    "<C-w>w",
    ":only<CR>",
    ":set fdm=manual<CR>",
    ":set fdm=indent<CR>",
    "zR",
    "zM",
];

/// The line index `idx` answers what a fresh scan of `bytes` answers.
fn assert_index_fresh(what: &str, idx: &LineIndex, bytes: &[u8]) {
    let lines = bytes.iter().filter(|&&b| b == b'\n').count() + 1;
    assert_eq!(idx.line_count(), lines, "{what}: line count");
    for l in 0..=lines {
        assert_eq!(
            idx.nth_line_start(l),
            ruse_core::text::pos::nth_line_start(bytes, l).0,
            "{what}: start of line {l}"
        );
    }
    for b in 0..=bytes.len() {
        assert_eq!(
            idx.line_of(b),
            ruse_core::text::pos::line_of(bytes, BytePos(b)),
            "{what}: line of byte {b}"
        );
    }
}

/// The folds' ranges and levels (their open state is the View's, not derived from the text).
fn shape(folds: &[Fold]) -> Vec<(usize, usize, usize)> {
    folds.iter().map(|f| (f.start, f.end, f.level)).collect()
}

/// Every cache the session holds equals a fresh computation from the current documents. `search` is the
/// search-span cache a painter keeps across frames, fed the lookup the paint makes.
fn assert_caches_fresh(s: &Session, search: &mut CachedSearch) {
    let ws = &s.ed.ws;
    let focused = ws.focused().doc;
    // L1 / C3: the focused buffer's index, and every other shown buffer's.
    assert_index_fresh("focused line index", &s.line_idx, focused.bytes());
    for i in 0..ws.window_count() {
        let p = ws.pane(i);
        if p.view.doc() == ws.focused_buffer() {
            continue;
        }
        let idx = s
            .pane_idx
            .get(p.view.doc(), p.doc.revision())
            .expect("a shown buffer's index is at its revision");
        assert_index_fresh("pane line index", idx, p.doc.bytes());
    }
    // C1: the focused buffer's highlighter, at the key it last answered.
    if let Some(h) = s.highlighters.get(&ws.focused_buffer()) {
        let (rev, rows, ranges) = h.key().expect("the frame refreshed it").clone();
        assert_eq!(
            rev,
            focused.revision(),
            "the highlighter is at the revision"
        );
        let mut fresh = CachedHighlight::for_ext("rs").expect("grammar");
        fresh.set_image_rows(rows);
        fresh.refresh(rev, &focused.text_arc(), &ranges);
        assert_eq!(h.current().0, fresh.current().0, "highlight spans");
        assert_eq!(h.current().1, fresh.current().1, "image blocks");
    }
    // C2: the search spans of the focused window's view, through a cache kept across steps.
    let top = s.line_idx.nth_line_start(ws.focused().view.top());
    let visible = top..s.line_idx.nth_line_start(ws.focused().view.top() + 20);
    let rev = focused.revision();
    let cached = s.focus_highlights(search, rev, focused.bytes(), visible.clone());
    let fresh = s.focus_highlights(&mut CachedSearch::default(), rev, focused.bytes(), visible);
    assert_eq!(cached, fresh, "search spans");
    // C4: every shown View under the indent method has the folds its text and options give.
    for i in 0..ws.window_count() {
        let p = ws.pane(i);
        let o = p.view.window_options();
        if crate::ui::window::folds::method(o) != crate::input::FoldMethod::Indent {
            continue;
        }
        let vid = ws.window_view(i);
        let want = crate::ui::window::folds::compute_indent_folds(
            p.doc.bytes(),
            p.view.tabs(),
            p.view.shift_width(),
        );
        let have = crate::ui::window::folds::for_view(&s.folds, vid);
        assert_eq!(shape(have), shape(&want), "indent folds of window {i}");
        let key = s.fold_rev.get(&vid).expect("an indent View has a key");
        assert_eq!(key.doc, p.view.doc());
        assert_eq!(key.rev, p.doc.revision());
    }
}

/// Run `steps` (indices into [`STEPS`]) and check the caches after each.
fn run(steps: &[usize]) {
    let mut h = Headless::vim_named(TEXT, "main.rs");
    h.keys(":set fdm=indent hlsearch sw=4 ts=8<CR>/let<CR>");
    let mut search = CachedSearch::default();
    assert_caches_fresh(h.session(), &mut search);
    for &i in steps {
        h.keys(STEPS[i]);
        // A command that failed (E35, E21) leaves the session as it was: the caches must still hold.
        h.keys("<Esc>");
        assert_caches_fresh(h.session(), &mut search);
    }
    // Every buffer the session ever indexed is one it shows: no index outlives its window.
    let shown: Vec<DocumentId> = {
        let ws = &h.session().ed.ws;
        (0..ws.window_count())
            .map(|i| ws.pane(i).view.doc())
            .collect()
    };
    let held: HashMap<DocumentId, ()> = h.session().pane_idx.iter().map(|(d, _)| (d, ())).collect();
    assert!(held.keys().all(|d| shown.contains(d)), "{held:?} {shown:?}");
}

/// #2159 (RFC-0039 R3, C4's key): `'shiftwidth'` and `'tabstop'` are inputs of the indent folds, so
/// setting one recomputes them without an edit. nvim v0.12.7 (`did_set_shiftwidth_tabstop` →
/// `foldUpdateAll`): levels 0,1,1,2,2,0 at sw=4, then 0,2,2,4,4,0 after `:set sw=2`.
#[test]
fn indent_folds_follow_shiftwidth_and_tabstop() {
    let mut h = Headless::vim("a\n    b\n    c\n        d\n        e\nf\n");
    h.keys(":set sw=4 ts=8 fdm=indent fdl=0<CR>");
    let levels = |h: &Headless| h.fold_lines().iter().map(|l| l[2]).collect::<Vec<_>>();
    assert_eq!(levels(&h), [0, 1, 1, 2, 2, 0]);
    h.keys(":set sw=2<CR>");
    assert_eq!(levels(&h), [0, 2, 2, 4, 4, 0]);
    let mut t = Headless::vim("a\n\tb\n\t\tc\nd\n");
    t.keys(":set sw=4 ts=8 fdm=indent fdl=0<CR>");
    assert_eq!(levels(&t), [0, 2, 4, 0]);
    t.keys(":set ts=4<CR>");
    assert_eq!(levels(&t), [0, 1, 2, 0]);
}

proptest! {
    // 32 cases, unscaled: ~0.7 s a case in debug, and the deep tier has no room for its 16x (#2807).
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn every_cache_equals_a_fresh_computation(
        steps in proptest::collection::vec(0..STEPS.len(), 1..14),
    ) {
        run(&steps);
    }
}
