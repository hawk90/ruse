use super::*;
use crate::ui::window::folds::tests::fl;

// ── foldmethod=indent (slice 3) — every expectation is pinned against nvim v0.12.4. ──────────────────

#[test]
fn indent_level_maps_columns_over_shiftwidth() {
    // 4-space at sw=4 → 1, 8-space → 2 (nvim foldlevel()).
    assert_eq!(line_indent_level(b"    x", 4, 4), 1);
    assert_eq!(line_indent_level(b"        x", 4, 4), 2);
    // Floor: a 2-space and a 6-space indent at sw=4 → 0 and 1 (nvim-verified).
    assert_eq!(line_indent_level(b"  x", 4, 4), 0);
    assert_eq!(line_indent_level(b"      x", 4, 4), 1);
    // A tab expands to `tab_width` columns: at ts=sw=4 one tab = 4 cols = level 1; two tabs = level 2.
    assert_eq!(line_indent_level(b"\tx", 4, 4), 1);
    assert_eq!(line_indent_level(b"\t\tx", 4, 4), 2);
    // No indent → 0.
    assert_eq!(line_indent_level(b"x", 4, 4), 0);
    // `tabstop` and `shiftwidth` apart (#601): one tab at ts=8/sw=4 is 8 cols = level 2 (nvim).
    assert_eq!(line_indent_level(b"\tx", 8, 4), 2);
    assert_eq!(line_indent_level(b"    x", 8, 2), 2);
}

#[test]
fn compute_indent_folds_nested_matches_nvim() {
    // nvim table (sw=4): a0/·b1/·c2/··d3/··e4/·f5/g6  (· = one indent level of 4 spaces).
    // foldlevel(): 0,1,1,2,2,1,0. Fold ranges at fdl=0: outer [1,5] L1, inner [3,4] L2 (0-based).
    let text = b"a0\n    b1\n    c2\n        d3\n        e4\n    f5\ng6\n";
    let folds = compute_indent_folds(text, 4, 4);
    assert_eq!(
        folds,
        vec![fl(1, 5, false, 1), fl(3, 4, false, 2)],
        "outer level-1 fold [1,5] + inner level-2 fold [3,4], both open until foldlevel applied"
    );
}

#[test]
fn compute_indent_folds_blank_lines_follow_next_nonblank() {
    // (nvim ranges via foldclosed at fdl=0.)
    // Trailing blank before a dedent is EXCLUDED: a0/·b/·c/<blank>/dd → fold [1,2] (blank line 3 out).
    assert_eq!(
        compute_indent_folds(b"a0\n    b\n    c\n\ndd\n", 4, 4),
        vec![fl(1, 2, false, 1)]
    );
    // Interior blank between same-level lines is INCLUDED: a0/·b/<blank>/·c/dd → fold [1,3].
    assert_eq!(
        compute_indent_folds(b"a0\n    b\n\n    c\ndd\n", 4, 4),
        vec![fl(1, 3, false, 1)]
    );
    // Blank between a deeper line and a same-outer-level line stays in the OUTER fold: a0/·b/··c/<blank>/·e/ff
    // → outer [1,4] L1 (blank line 4 included); inner ··c is a lone line, a one-line fold [2,2] L2 (#2117).
    assert_eq!(
        compute_indent_folds(b"a0\n    b\n        c\n\n    e\nff\n", 4, 4),
        vec![fl(1, 4, false, 1), fl(2, 2, false, 2)]
    );
}

#[test]
fn compute_indent_folds_foldignore_hash_is_like_blank() {
    // nvim default foldignore="#": a `#`-leading line takes the surrounding level and is included, like a
    // blank. a0/·b/#c/·d → single fold [1,3] L1 (the `#c` line sits inside it).
    assert_eq!(
        compute_indent_folds(b"a0\n    b\n#c\n    d\n", 4, 4),
        vec![fl(1, 3, false, 1)]
    );
}

#[test]
fn compute_indent_folds_level_jump_nests_one_fold_per_level() {
    // #2154: a 0→2 indent jump makes a level-1 fold AROUND a level-2 one on the same lines, as nvim nests
    // them (nvim: one `zo` leaves the lines closed, `foldlevel()` is 2). a0/··b/··c/d0 → [1,2] L1 + [1,2] L2.
    assert_eq!(
        compute_indent_folds(b"a0\n        b\n        c\nd0\n", 4, 4),
        vec![fl(1, 2, false, 1), fl(1, 2, false, 2)]
    );
    // A 1→3 jump inside a fold: a/·b/···c/···d/·e/f at sw=2 → [1,4] L1, [2,3] L2, [2,3] L3 (nvim levels
    // 1,2,3; `zR` sets 'foldlevel' 3).
    let folds = compute_indent_folds(b"a\n  b\n      c\n      d\n  e\nf\n", 2, 2);
    assert_eq!(
        folds,
        vec![fl(1, 4, false, 1), fl(2, 3, false, 2), fl(2, 3, false, 3)]
    );
    assert_eq!(max_level(&folds), 3);
}

#[test]
fn compute_indent_folds_single_indented_line_is_a_one_line_fold() {
    // #2117: a lone indented line is a one-line fold (nvim: `foldlevel()` 1; `foldclosed` stays -1 even at
    // fdl=0, since a one-line fold never shows closed).
    assert_eq!(
        compute_indent_folds(b"a0\n    b\ncc\n", 4, 4),
        vec![fl(1, 1, false, 1)]
    );
    // An empty buffer / all-flat buffer has no folds.
    assert!(compute_indent_folds(b"", 4, 4).is_empty());
    assert!(compute_indent_folds(b"a\nb\nc\n", 4, 4).is_empty());
}

#[test]
fn apply_foldlevel_closes_folds_deeper_than_level() {
    // From the nested nvim table: outer L1 [1,5], inner L2 [3,4].
    let mut folds = compute_indent_folds(
        b"a0\n    b1\n    c2\n        d3\n        e4\n    f5\ng6\n",
        4,
        4,
    );
    // fdl=0 → level>0 closed → BOTH closed (nvim foldclosed=1 for lines 2..6, inner subsumed).
    apply_foldlevel(&mut folds, 0);
    assert!(folds.iter().all(|f| f.closed), "fdl=0 closes every fold");
    // fdl=1 → only level>1 closed → inner [3,4] closed, outer open (nvim: only [4,5] closed at fdl=1).
    apply_foldlevel(&mut folds, 1);
    assert!(!folds[0].closed, "outer L1 open at fdl=1");
    assert!(folds[1].closed, "inner L2 closed at fdl=1");
    // fdl=2 ≥ max → nothing closed (nvim: all foldclosed=-1).
    apply_foldlevel(&mut folds, 2);
    assert!(folds.iter().all(|f| !f.closed), "fdl>=max opens all");
}

#[test]
fn max_level_reports_deepest_fold() {
    let folds = compute_indent_folds(b"a\n    b\n        c\n            d\n", 4, 4);
    // a/·b/··c/···d → runs [1,3] L1, [2,3] L2 and the lone line [3,3] L3, a one-line fold (#2117; nvim's
    // `zR` sets 'foldlevel' 3).
    assert_eq!(max_level(&folds), 3);
    assert_eq!(max_level(&[]), 0);
}

/// #2081: a recomputed fold takes the state of the fold it continues (same level, overlapping lines);
/// a new fold keeps the `foldlevel` state; carrying from an unchanged set changes nothing.
#[test]
fn carry_closed_keeps_the_state_of_the_fold_continued() {
    // a/·b/·c/d/·e/·f/g at sw=2: [1,2] and [4,5], both closed at fdl=0; the second one opened.
    let text = b"a\n  b\n  c\nd\n  e\n  f\ng\n";
    let mut old = compute_indent_folds(text, 2, 2);
    apply_foldlevel(&mut old, 0);
    old[1].closed = false;
    let mut same = compute_indent_folds(text, 2, 2);
    apply_foldlevel(&mut same, 0);
    carry_closed(&old, &mut same);
    assert_eq!(same, old, "no edit: carrying is the identity");
    // The open fold [4,5] split in two ([4,4] and [5,6]): both halves stay open; a fold that overlaps
    // nothing old stays as the level left it.
    let mut new = vec![
        fl(1, 2, true, 1),
        fl(4, 4, true, 1),
        fl(5, 6, true, 1),
        fl(9, 10, true, 1),
    ];
    carry_closed(&old, &mut new);
    let closed: Vec<bool> = new.iter().map(|f| f.closed).collect();
    assert_eq!(closed, [true, false, false, true]);
    // A fold at another level does not carry.
    let mut inner = vec![fl(4, 5, true, 2)];
    carry_closed(&old, &mut inner);
    assert!(inner[0].closed);
}

/// The indexed `carry_closed` takes the same fold as the scan it replaced (the first of `old`, in its
/// order, at the same level overlapping the new one), overlapping old folds and all: random sets.
#[test]
fn carry_closed_matches_the_first_overlapping_fold_of_a_scan() {
    let mut seed: u64 = 0x2081;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(seed >> 33).unwrap_or(0) % n
    };
    for _ in 0..300 {
        let mut random = |count: usize| -> Vec<Fold> {
            (0..count)
                .map(|_| {
                    let start = next(60);
                    fl(start, start + next(8), next(2) == 0, 1 + next(3))
                })
                .collect()
        };
        let old = random(20);
        let mut new = random(20);
        let want: Vec<bool> = new
            .iter()
            .map(|f| {
                old.iter()
                    .find(|o| o.level == f.level && o.start <= f.end && f.start <= o.end)
                    .map_or(f.closed, |o| o.closed)
            })
            .collect();
        carry_closed(&old, &mut new);
        let got: Vec<bool> = new.iter().map(|f| f.closed).collect();
        assert_eq!(got, want, "old {old:?}");
    }
}
