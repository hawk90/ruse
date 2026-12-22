//! Full-stack keystroke FUZZER (testing-and-benchmarks.md §1.2 property + §1.9 e2e): the layer the
//! micro suites miss. The oracle corpus checks short single ops; the core property tests fuzz `Command`
//! streams; the input-engine property test fuzzes random (key, mode) pairs. NONE of them drive the
//! COMPOSED stack — keystroke -> the session's real key path (`Session::on_key` through the headless
//! harness, #895: macro layer, intercepts, input engine, Ex dispatch) -> Command -> edit -> undo — over a
//! long realistic session, which is exactly
//! where a modal editor's state-interaction bugs live (mode transitions × operators × counts × registers
//! × dot-repeat × undo grouping). A failure here is a real defect; proptest shrinks to a minimal repro.
//!
//! Two invariants, split by soundness (the same split the core `undo_all_then_redo_all_round_trips`
//! makes by generating edits only):
//!   * ANY session (incl. `u`/CTRL-R) — the buffer stays valid UTF-8 with the cursor on a char boundary
//!     after every key, and a full undo terminates and returns to the initial buffer. `undo-all -> root`
//!     holds regardless of how the session branched the undo tree.
//!   * A MONOTONIC session (no in-session undo/redo, so history only grows) — the full undo/redo round
//!     trip holds: undo-all -> initial, then redo-all -> edited. This is ill-posed once a session undoes
//!     mid-way (it can end at an interior node with an orphaned redo), which is why it is a separate test
//!     over a restricted alphabet rather than an assertion on the general one.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CMD-PATH: the fuzz walks the core's undo history with `Workspace::apply`, below the session"
)]

#[allow(
    dead_code,
    reason = "the shared test hygiene module: this file uses only its TestFile"
)]
#[path = "support/hygiene.rs"]
mod hygiene;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hygiene::TestFile;
use proptest::prelude::*;
use ruse_core::{Command, Workspace};
use ruse_tui::headless::Headless;

/// A realistic Vim keystroke alphabet: motions, operators, mode switches, edits, counts, find/search,
/// registers, dot-repeat, and the multi-key control prefixes. Uniform selection over this set builds
/// long sessions that exercise the grammar's compositions (`d3w`, `"ayyp`, `cwX<Esc>.`, `/x<CR>n`, …).
/// `include_history_ops` adds `u` (undo) and CTRL-R (redo) — keys that MUTATE history rather than only
/// extend it, so they are excluded from the round-trip test's monotonic alphabet.
fn alphabet(include_history_ops: bool) -> Vec<KeyEvent> {
    let mut v = Vec::new();
    // Motions h j k l w b e W B E 0 $ ^ g G; modes i a o O v V R; edits x X p P J ~ D C Y s; operators
    // d c y; find f F t T ; ,; search / n N; register "; dot .; counts 1 2 3; the fold prefix z (with
    // `f`, `o`, `c`, `a`, `d`, `E`, `R`, `M`, `j`, `k` from the set, so closed folds meet every operator,
    // #819); and literal insert chars (so insert sessions produce real bytes: a Latin, a Hangul and a CJK
    // wide char, a combining acute, a zero-width joiner, an emoji and a tab, so wide and composing text
    // meets every operator, #909).
    for c in
        "hjklwbeWBE0$^gGiaoOvVRxXpPJ~DCYsdcyfFtT;,nN/\".123AIqZzM é가漢\u{301}\u{200d}👩\t".chars()
    {
        v.push(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
        v.push(KeyEvent::new(code, KeyModifiers::NONE));
    }
    // CTRL-O insert one-shot, CTRL-V blockwise, CTRL-^ Lang-Arg toggle — history-neutral prefixes; CTRL-W
    // (with `s`, `v`, `c`, `w`, `o` already in the set) splits, closes and cycles windows over the one
    // buffer, so the walker sees several views of it (#906).
    for c in ['o', 'v', '^', 'w'] {
        v.push(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    }
    if include_history_ops {
        v.push(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE)); // undo
        v.push(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)); // redo
    }
    v
}

/// Pieces of hard text for the starting buffer (#909): wide CJK and Hangul, a combining sequence, a ZWJ
/// emoji family, a flag pair, tabs mixed with wide chars, and line breaks.
const HARD: &[&str] = &[
    "가",
    "漢字",
    "e\u{301}",
    "a\u{301}\u{302}",
    "👨\u{200d}👩\u{200d}👧",
    "🇰🇷",
    "\t",
    "\t가\t",
    "\n",
    "a",
    " ",
];

/// A small random UTF-8 starting buffer: arbitrary scalars mixed with [`HARD`] pieces, so the cursor-
/// boundary and cluster cases come up often rather than by luck.
fn text() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        any::<char>().prop_map(String::from),
        proptest::sample::select(HARD).prop_map(String::from),
    ];
    prop::collection::vec(piece, 0..24).prop_map(|ps| ps.concat().into_bytes())
}

/// Is `k` one of the count digits (`1`/`2`/`3`) the alphabet offers?
fn is_count_digit(k: &KeyEvent) -> bool {
    matches!(k.code, KeyCode::Char('1' | '2' | '3')) && k.modifiers == KeyModifiers::NONE
}

/// Bound the *count* the fuzzer can build so a single command cannot allocate gigabytes. Counts compose
/// digit-by-digit (`saturating_mul(10)` in the engine), so a random run of digit keys — e.g. `3333333` —
/// builds a huge count. A big count then feeds ONE atomic op (`Command::Paste { count }` multiplies the
/// register `count` times in a single command; `N.`/`Ni…<Esc>` build a `count`-long replay `Vec<Command>`),
/// which balloons to GB *inside that one op*, before `run_session`'s per-key buffer guard can react. This is
/// a harness-input problem, not a product defect — large counts are legitimate Vim. Dropping every digit that
/// immediately follows another digit collapses each run to a SINGLE digit, capping any count at 3. That still
/// exercises counted compositions (`3w`, `2dd`, `3p`, `2.`); multi-digit count *parsing* is the input
/// engine's own property test, not this composed-session fuzzer's job.
fn clamp_count_runs(mut keys: Vec<KeyEvent>) -> Vec<KeyEvent> {
    let mut prev_was_digit = false;
    keys.retain(|k| {
        let digit = is_count_digit(k);
        let keep = !(digit && prev_was_digit);
        prev_was_digit = digit;
        keep
    });
    keys
}

/// Upper bound on the fuzzed buffer size, enforced by `run_session`. Yank-whole-buffer -> paste is
/// legitimate, unbounded Vim behavior (`ggVGyp` / `ggyGp` doubles the buffer every repeat), so a random
/// session that happens to compose it repeatedly grows the buffer *exponentially* — reaching multiple GB
/// within the 140-key budget and OOMing/hanging CI on the unlucky seeds. This is a harness-input problem,
/// not a product defect: we must NOT cripple the product's paste. Instead, once the buffer crosses this
/// cap we stop feeding further keys for that case; the round-trip invariant is still exercised in full over
/// every op applied so far (which is where the composition coverage lives — size adds nothing). 256 KiB is
/// orders of magnitude above any interesting composition, yet small enough that the whole per-case
/// undo/redo round trip stays cheap even when a doubling session runs right up to the cap — keeping the
/// suite fast and seed-independent (a larger cap lets rare seeds spend seconds memcpying multi-MB buffers).
const MAX_FUZZ_BUFFER_BYTES: usize = 256 * 1024;

/// Drive `keys` through a fresh headless session, asserting the per-keystroke UTF-8 / cursor-boundary
/// invariants along the way, and return the final session (Normal mode, any insert session closed). A
/// random `ZZ`/`ZQ` may end the session early; the keys after it are then ignored, as in the binary.
fn run_session(init: &[u8], keys: &[KeyEvent]) -> Result<Headless, TestCaseError> {
    let init = std::str::from_utf8(init).expect("the generator builds UTF-8");
    // Random keys: a `:cd` is the error a pinned session reports, not a crash (#2551 merge gate).
    let mut h = Headless::vim(init).arbitrary_keys();
    for key in keys {
        h.key(*key);
        let ws = h.workspace();
        let (bytes, cursor) = (ws.focused().doc.bytes(), ws.focused().view.cursor().0);

        let s = std::str::from_utf8(bytes);
        prop_assert!(s.is_ok(), "buffer became invalid UTF-8 after {key:?}");
        let s = s.expect("just checked ok");
        prop_assert!(
            cursor <= s.len(),
            "cursor {} past end {} after {key:?}",
            cursor,
            s.len()
        );
        prop_assert!(
            s.is_char_boundary(cursor),
            "cursor {} off a char boundary after {key:?} (buffer {s:?})",
            cursor
        );

        // The whole-state walker (#906): undo tree, anchors, marks, windows and buffers stay consistent,
        // and so do the folds and their anchors.
        h.assert_invariants();

        // Bound exponential yank+paste growth (see `MAX_FUZZ_BUFFER_BYTES`): the invariants above have been
        // checked for this key; once the buffer is huge we stop feeding further keys rather than let a
        // doubling session balloon to gigabytes. The round-trip is still exercised over every applied op.
        if bytes.len() > MAX_FUZZ_BUFFER_BYTES {
            break;
        }
    }
    // Close any open insert/visual session so a dangling change is committed to undo history.
    h.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    Ok(h)
}

/// Apply `cmd` to the core until `more` says the history is exhausted; `None` if it does not terminate.
fn exhaust(ws: &mut Workspace, cmd: &Command, more: fn(&Workspace) -> bool) -> Option<()> {
    for _ in 0..100_000 {
        if !more(ws) {
            return Some(());
        }
        ws.apply(cmd);
    }
    None
}

fn can_undo(ws: &Workspace) -> bool {
    ws.focused().doc.can_undo()
}

fn can_redo(ws: &Workspace) -> bool {
    ws.focused().doc.can_redo()
}

/// `n` cases, scaled by `RUSE_PROPTEST_SCALE` for the scheduled deep tier (#920), with the reject budget
/// scaled alike so a filtering test does not abort a long run.
fn cases(n: u32) -> ProptestConfig {
    let scale = std::env::var("RUSE_PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let base = ProptestConfig::default();
    ProptestConfig {
        cases: n.saturating_mul(scale),
        max_global_rejects: base.max_global_rejects.saturating_mul(scale),
        ..base
    }
}

/// One line edit of the fold model property.
#[derive(Clone, Copy, Debug)]
enum LineOp {
    Down,
    Up,
    DeleteLine,
    OpenBelow,
    OpenAbove,
    PutBelow,
    PutAbove,
    Join,
}

impl LineOp {
    fn keys(self) -> &'static str {
        match self {
            LineOp::Down => "j",
            LineOp::Up => "k",
            LineOp::DeleteLine => "dd",
            LineOp::OpenBelow => "onew<Esc>",
            LineOp::OpenAbove => "Onew<Esc>",
            LineOp::PutBelow => "yyp",
            LineOp::PutAbove => "yyP",
            LineOp::Join => "J",
        }
    }

    /// Apply this op at `cur` (the cursor line before it) to the model: per line, whether it is in the
    /// fold. A line made below a fold line joins the fold unless that is the fold's last line, one made
    /// above unless it is the first (nvim: `o` on the last line and `O` on the first open outside it); a
    /// joined-in line is gone.
    fn apply(self, inside: &mut Vec<bool>, cur: usize) {
        let first = inside.iter().position(|&x| x);
        let last = inside.iter().rposition(|&x| x);
        match self {
            LineOp::Down | LineOp::Up => {}
            LineOp::DeleteLine => {
                inside.remove(cur);
                if inside.is_empty() {
                    inside.push(false);
                }
            }
            LineOp::OpenBelow | LineOp::PutBelow => {
                inside.insert(cur + 1, inside[cur] && last != Some(cur));
            }
            LineOp::OpenAbove | LineOp::PutAbove => {
                inside.insert(cur, inside[cur] && first != Some(cur));
            }
            LineOp::Join => {
                if cur + 1 < inside.len() {
                    inside.remove(cur + 1);
                }
            }
        }
    }
}

fn line_op() -> impl Strategy<Value = LineOp> {
    proptest::sample::select(vec![
        LineOp::Down,
        LineOp::Up,
        LineOp::DeleteLine,
        LineOp::OpenBelow,
        LineOp::OpenAbove,
        LineOp::PutBelow,
        LineOp::PutAbove,
        LineOp::Join,
    ])
}

proptest! {
    #![proptest_config(cases(200))]

    /// The fold model property (#819, #903): a manual fold follows line edits as nvim's `foldMarkAdjust`
    /// moves it. The model marks the lines in the fold (see [`LineOp::apply`]); the fold must run from
    /// the first marked line to the last, and be gone once no line is marked. The fold is open, so each
    /// edit acts on one line.
    #[test]
    fn a_manual_fold_follows_line_edits(
        n in 4usize..10,
        a in 0usize..10,
        len in 1usize..5,
        ops in prop::collection::vec(line_op(), 0..24),
    ) {
        let a = a % (n - 1);
        let b = (a + len).min(n - 1);
        let text: String = (0..n).map(|i| format!("a{i}\n")).collect();
        let mut h = Headless::vim(&text);
        h.keys(&format!("{}Gzf{}jzo", a + 1, b - a));
        let mut inside: Vec<bool> = (0..n).map(|i| a <= i && i <= b).collect();
        for op in ops {
            let cur = h.cursor_row_col().0 - 1;
            h.keys(op.keys());
            op.apply(&mut inside, cur);
            h.assert_invariants();
            let first = inside.iter().position(|&x| x);
            let want = first.zip(inside.iter().rposition(|&x| x));
            let got = h.folds().first().map(|f| (f.start, f.end));
            prop_assert_eq!(got, want, "after {:?} on line {} ({:?})", op, cur, h.text());
            prop_assert!(h.folds().len() <= 1);
        }
    }
}

proptest! {
    #![proptest_config(cases(600))]

    /// ANY session (including `u`/CTRL-R): per-key UTF-8 + cursor-boundary, and a full undo terminates
    /// and restores the initial buffer. `undo-all -> root` is valid however the session branched history.
    #[test]
    fn random_keystroke_session_preserves_core_invariants(
        init in text(),
        keys in prop::collection::vec(proptest::sample::select(alphabet(true)), 0..140)
            .prop_map(clamp_count_runs),
    ) {
        let mut h = run_session(&init, &keys)?;
        let ws = h.workspace_mut();

        prop_assert!(exhaust(ws, &Command::Undo, can_undo).is_some(), "undo did not terminate");
        prop_assert_eq!(
            ws.focused().doc.bytes(),
            init.as_slice(),
            "full undo of a keystroke session must restore the initial buffer"
        );
    }

    /// A MONOTONIC session (no in-session undo/redo): the full round trip holds — undo-all -> initial,
    /// then redo-all -> the edited buffer. Ill-posed with in-session undos (see module docs), hence the
    /// restricted alphabet.
    #[test]
    fn monotonic_session_undo_redo_round_trips(
        init in text(),
        keys in prop::collection::vec(proptest::sample::select(alphabet(false)), 0..140)
            .prop_map(clamp_count_runs),
    ) {
        let mut h = run_session(&init, &keys)?;
        let ws = h.workspace_mut();
        let edited = ws.focused().doc.bytes().to_vec();

        prop_assert!(exhaust(ws, &Command::Undo, can_undo).is_some(), "undo did not terminate");
        prop_assert_eq!(ws.focused().doc.bytes(), init.as_slice(), "full undo must restore the initial buffer");

        prop_assert!(exhaust(ws, &Command::Redo, can_redo).is_some(), "redo did not terminate");
        prop_assert_eq!(ws.focused().doc.bytes(), edited.as_slice(), "full redo must restore the edited buffer");
    }
}

/// #1296, the fuzzer's minimal repro: a one-line fold on a last line with no newline, whose only char `x`
/// deletes (`\nh` to `\n`). nvim v0.12.6 keeps the line, empty, with its fold (`['', '']`, `foldlevel(2)`
/// 1). This buffer cannot hold an empty last line without a newline (the slot after a final newline is no
/// line), so the fold goes with its line instead of pointing past the buffer.
#[test]
fn a_fold_on_a_last_line_emptied_by_x_stays_on_the_kept_line() {
    let mut h = Headless::vim("");
    for k in ["h", "h", "h", "i", "<CR>", "h", "<Esc>", "z", "f", "0", "x"] {
        h.keys(k);
        h.assert_invariants();
    }
    // nvim v0.12.6 (`i<CR>h<Esc>zf0x`): `x` deletes the char and leaves `['', '']`; the one-line fold is
    // not closed there ('foldminlines'), so it stays on the line, which the buffer now keeps (RFC-0024).
    assert_eq!(h.text(), "\n\n");
    assert_eq!(h.folds().len(), 1);
    assert_eq!((h.folds()[0].start, h.folds()[0].end), (1, 1));
}

/// #1296, the regression the fuzzer then found (`session_fuzz.proptest-regressions`): a linewise `P` into
/// the buffer emptied under a one-line fold. nvim v0.12.6 ends with `['¡', '']` and no fold; here too the
/// fold goes, rather than landing on the slot after the put line's newline.
#[test]
fn a_fold_left_on_an_emptied_buffer_does_not_outlive_a_put_above() {
    let mut h = Headless::vim("\u{a1}");
    for k in ["z", "f", "0", "v", "h", ";", "X", ";", "P"] {
        h.keys(k);
        h.assert_invariants();
    }
    // nvim's `['¡', '']`, line-terminated (RFC-0024).
    assert_eq!(h.text(), "\u{a1}\n\n");
    assert_eq!(h.folds(), &[]);
}

/// #2009, the fuzzer's minimal repro: a block `C` over the wide `漢字`, then `<C-o>I` and `éh<CR><Esc>`. The
/// block session outlived the `<C-o>`, so `<Esc>` copied the bytes the top row grew by from the block's
/// column, which now fell inside the `é` the `I` typed at the line start: a split char went into the row
/// below. nvim v0.12.6 (`ins_ctrl_o` ends the Insert, so `op_change` copies the nothing typed so far)
/// replicates nothing: `['éh', '0', ' ']`, cursor on the `0`.
#[test]
fn a_block_change_ends_at_ctrl_o_and_keeps_the_buffer_utf8() {
    let mut h = Headless::vim("0a\n漢字");
    for k in [
        "E", "v", "<C-v>", "e", "C", "<C-o>", "I", "é", "h", "<CR>", "<Esc>",
    ] {
        h.keys(k);
        h.assert_invariants();
    }
    assert_eq!(h.text(), "éh\n0\n ");
    assert_eq!(h.workspace().focused().view.cursor().0, "éh\n".len());
}

/// #2009: the text typed before `<C-o>` goes down the block then, and an edit after the one-shot is a
/// plain Insert in its own undo step. nvim v0.12.6 (`lv<C-v>jlCxy<C-o>:<Esc>Z<Esc>`): `['0xyZ', '0xy',
/// '0abc']`; `u` takes back the `Z` alone, a second `u` the whole block change.
#[test]
fn a_block_change_replicates_at_ctrl_o_and_undoes_apart_from_the_resumed_insert() {
    let mut h = Headless::vim("0abc\n0abc\n0abc");
    h.keys("lv<C-v>jlCxy<C-o>:<Esc>Z<Esc>");
    assert_eq!(h.text(), "0xyZ\n0xy\n0abc");
    h.keys("u");
    assert_eq!(h.text(), "0xy\n0xy\n0abc");
    h.keys("u");
    assert_eq!(h.text(), "0abc\n0abc\n0abc");
}

/// #2018, the `key_session` fuzzer's input decoded: `w99"h99O99<C-r>9?$9<Esc>` on the hard text (the
/// harness drops a third count digit). `"9` is empty, so each of the 9801 repeats of the Insert body began
/// a new undo step at the empty `<C-r>9`, past 'undolevels' (1000), and a full undo no longer reached the
/// starting buffer. nvim v0.12.6 (`O<C-r>9xy<Esc>`, `5O<C-r>9xy<Esc>`): one undo step. The counts are
/// cut to `9"h9O` (81 repeats) here, since the 9801 take seconds in a debug build: one `u` still tells
/// one step from 81.
#[test]
fn a_counted_insert_with_an_empty_register_splice_is_one_undo_step() {
    let init = "👨\u{200d}👩\u{200d}👧漢字👨\u{200d}👩\u{200d}👧e\u{301}\t\t";
    let mut h = Headless::vim(init);
    h.keys("w9\"h9O99<C-r>9?$9<Esc>");
    assert_eq!(h.text().lines().count(), 81 + 1);
    h.keys("u");
    assert_eq!(h.text(), init);

    let mut h = Headless::vim("abc");
    h.keys("5O<C-r>9xy<Esc>");
    assert_eq!(h.text(), "xy\nxy\nxy\nxy\nxy\nabc");
    h.keys("u");
    assert_eq!(h.text(), "abc");
}

/// #2058: a counted insert whose body is not plain text replays key by key on one growing line; the line
/// bookkeeping no longer rescans that line per key, and the text, caret, `'[` and undo come out as nvim
/// v0.12.7 leaves them (`l300ia<C-r>9b<Esc>` on `cd`: caret col 601, `` `[ `` col 2, one undo step), and `'.`
/// as nvim v0.13.0 does (col 600; the fixture capture waits on the oracle repin, #2208).
#[test]
fn a_counted_non_literal_insert_on_one_line_types_every_repeat() {
    let mut h = Headless::vim("cd\n");
    h.keys("l300ia<C-r>9b<Esc>");
    let body = "ab".repeat(300);
    assert_eq!(h.text(), format!("c{body}d\n"));
    assert_eq!(h.cursor(), 600);
    // `'.` is on the last repeat's first char, col 600 (#2168).
    let dot = h.workspace().focused().view.last_change();
    assert_eq!(dot, Some(ruse_core::BytePos(599)));
    h.keys("`[");
    assert_eq!(h.cursor(), 1);
    h.keys("u");
    assert_eq!(h.text(), "cd\n");
}

/// The keys of the buffer and window lifetime property: every way a buffer is wiped (`:bd!`), a View
/// retired (`:close`, `:only`, `C-w c`) or a Document replaced (`:e!`) in this harness, mixed with folds,
/// edits and moves, so a map keyed by a dead id would be seen.
const LIFETIME_KEYS: &[&str] = &[
    ":split<CR>",
    ":vsplit<CR>",
    ":close<CR>",
    "<C-w>c",
    ":only<CR>",
    ":enew<CR>",
    ":bd!<CR>",
    ":bn<CR>",
    ":b1<CR>",
    ":e!<CR>",
    "<C-w>w",
    "zfj",
    "zo",
    "j",
    "ddu",
    "ix<Esc>",
];

proptest! {
    #![proptest_config(cases(64))]

    /// RFC-0040 slice 2 (#945): after every key, no session map names a wiped buffer or a retired View
    /// (the lifecycle walker in `assert_invariants`), and the fold state stays well formed, whatever mix
    /// of wipes, closes, re-reads and folds ran.
    #[test]
    fn buffer_and_window_lifetimes_leave_no_stale_ids(
        keys in prop::collection::vec(proptest::sample::select(LIFETIME_KEYS), 0..40),
    ) {
        let f = TestFile::new("i945-fuzz", "f.txt", "a\nb\nc\nd\ne\nf\n");
        let mut h = Headless::visiting(ruse_tui::headless::Profile::Vim, &f);
        for k in keys {
            h.keys(k);
            h.assert_invariants();
        }
    }
}
