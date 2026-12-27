//! The scroll commands over wrapped lines (#615): `CTRL-E` / `CTRL-Y` / `CTRL-D` / `CTRL-U` / `CTRL-F` /
//! `CTRL-B` count screen rows as nvim v0.12.6 does, with and without `'smoothscroll'`, through the real
//! key path. Ground truth captured headless (`nvim --headless -u NONE`, a 20x10 terminal: 8 text rows),
//! the cursor, top line, skipped columns and wanted column read after each key; ruse's terminal is the
//! same size, its bar and one `'cmdheight'` row leaving the same 8 text rows.

use ruse_tui::headless::{Headless, Profile};

/// nvim's probe buffer: 40 lines, every third one 49 cells wide (three rows of 20).
fn probe() -> String {
    (1..=40)
        .map(|i| {
            if i % 3 == 0 {
                format!("L{i} {}\n", "w".repeat(45))
            } else {
                format!("L{i}\n")
            }
        })
        .collect()
}

/// `(keys, (line, col), top line, skipped columns, wanted column)` after each key, 1-based lines.
type Step = (&'static str, (usize, usize), usize, usize, i64);

const CASES: &[(&str, &[Step])] = &[
    // sc_e0: `:set so=0<CR>`
    (
        ":set so=0<CR>",
        &[
            ("<C-e>", (2, 0), 2, 0, 0),
            ("<C-e>", (3, 0), 3, 0, 0),
            ("<C-e>", (4, 0), 4, 0, 0),
            ("3<C-e>", (7, 0), 7, 0, 0),
            ("<C-y>", (7, 0), 6, 0, 0),
            ("<C-y>", (7, 0), 5, 0, 0),
            ("2<C-y>", (6, 0), 3, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("5G", (5, 0), 1, 0, 0),
            ("<C-e>", (5, 0), 2, 0, 0),
            ("<C-e>", (5, 0), 3, 0, 0),
            ("<C-e>", (5, 0), 4, 0, 0),
            ("<C-e>", (5, 0), 5, 0, 0),
            ("<C-y>", (5, 0), 4, 0, 0),
            ("<C-y>", (5, 0), 3, 0, 0),
            ("<C-y>", (5, 0), 2, 0, 0),
            ("<C-y>", (5, 0), 1, 0, 0),
        ],
    ),
    // sc_e3: `:set so=3<CR>`
    (
        ":set so=3<CR>",
        &[
            ("<C-e>", (3, 0), 2, 0, 0),
            ("<C-e>", (4, 0), 3, 0, 0),
            ("<C-e>", (6, 0), 4, 0, 0),
            ("3<C-e>", (9, 0), 7, 0, 0),
            ("<C-y>", (8, 0), 6, 0, 0),
            ("<C-y>", (6, 0), 5, 0, 0),
            ("2<C-y>", (5, 0), 3, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("5G", (5, 0), 3, 0, 0),
            ("<C-e>", (6, 0), 4, 0, 0),
            ("<C-e>", (6, 0), 5, 0, 0),
            ("<C-e>", (7, 0), 6, 0, 0),
            ("<C-e>", (9, 0), 7, 0, 0),
            ("<C-y>", (8, 0), 6, 0, 0),
            ("<C-y>", (6, 0), 5, 0, 0),
            ("<C-y>", (6, 0), 4, 0, 0),
            ("<C-y>", (5, 0), 3, 0, 0),
        ],
    ),
    // sc_d0: `:set so=0<CR>`
    (
        ":set so=0<CR>",
        &[
            ("<C-d>", (3, 20), 3, 0, 20),
            ("<C-d>", (6, 0), 5, 0, 0),
            ("<C-u>", (3, 20), 3, 0, 20),
            ("<C-u>", (1, 0), 1, 0, 0),
            ("3<C-d>", (3, 0), 3, 0, 0),
            ("<C-d>", (4, 0), 4, 0, 0),
            ("<C-u>", (3, 0), 3, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("20G", (20, 0), 19, 0, 0),
            ("<C-u>", (18, 20), 18, 0, 20),
            ("G", (40, 2), 37, 0, 20),
            ("<C-u>", (39, 19), 36, 0, 19),
            ("<C-d>", (40, 2), 37, 0, 19),
            ("gg", (1, 1), 1, 0, 19),
        ],
    ),
    // sc_d3: `:set so=3<CR>`
    (
        ":set so=3<CR>",
        &[
            ("<C-d>", (4, 1), 3, 0, 20),
            ("<C-d>", (6, 47), 5, 0, 59),
            ("<C-u>", (4, 1), 3, 0, 19),
            ("<C-u>", (2, 1), 1, 0, 19),
            ("3<C-d>", (4, 1), 3, 0, 39),
            ("<C-d>", (6, 39), 4, 0, 39),
            ("<C-u>", (4, 1), 3, 0, 19),
            ("gg", (1, 1), 1, 0, 19),
            ("20G", (20, 2), 18, 0, 19),
            ("<C-u>", (18, 48), 16, 0, 59),
            ("G", (40, 2), 37, 0, 59),
            ("<C-u>", (38, 2), 36, 0, 19),
            ("<C-d>", (40, 2), 37, 0, 19),
            ("gg", (1, 1), 1, 0, 19),
        ],
    ),
    // sc_f0: `:set so=0<CR>`
    (
        ":set so=0<CR>",
        &[
            ("<C-f>", (5, 0), 5, 0, 0),
            ("<C-f>", (9, 0), 9, 0, 0),
            ("<C-b>", (8, 0), 5, 0, 0),
            ("<C-b>", (5, 0), 1, 0, 0),
            ("2<C-f>", (9, 0), 9, 0, 0),
            ("<C-b>", (8, 0), 5, 0, 0),
            ("G", (40, 0), 37, 0, 0),
            ("<C-b>", (38, 0), 34, 0, 0),
            ("<C-f>", (38, 0), 38, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
        ],
    ),
    // sc_f3: `:set so=3<CR>`
    (
        ":set so=3<CR>",
        &[
            ("<C-f>", (6, 0), 5, 0, 0),
            ("<C-f>", (10, 0), 9, 0, 0),
            ("<C-b>", (6, 0), 5, 0, 0),
            ("<C-b>", (2, 0), 1, 0, 0),
            ("2<C-f>", (10, 0), 9, 0, 0),
            ("<C-b>", (6, 0), 5, 0, 0),
            ("G", (40, 0), 37, 0, 0),
            ("<C-b>", (36, 0), 34, 0, 0),
            ("<C-f>", (40, 0), 38, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
        ],
    ),
    // sc_sms_e0: `:set so=0 smoothscroll<CR>`
    (
        ":set so=0 smoothscroll<CR>",
        &[
            ("<C-e>", (2, 0), 2, 0, 0),
            ("<C-e>", (3, 0), 3, 0, 0),
            ("<C-e>", (3, 40), 3, 20, 40),
            ("3<C-e>", (5, 1), 5, 0, 40),
            ("<C-y>", (5, 1), 4, 0, 40),
            ("<C-y>", (5, 1), 3, 40, 40),
            ("2<C-y>", (5, 1), 3, 0, 40),
            ("gg", (1, 1), 1, 0, 40),
            ("5G", (5, 1), 1, 0, 40),
            ("<C-e>", (5, 1), 2, 0, 40),
            ("<C-e>", (5, 1), 3, 0, 40),
            ("<C-e>", (5, 1), 3, 20, 40),
            ("<C-e>", (5, 1), 3, 40, 40),
            ("<C-y>", (5, 1), 3, 20, 40),
            ("<C-y>", (5, 1), 3, 0, 40),
            ("<C-y>", (5, 1), 2, 0, 40),
            ("<C-y>", (5, 1), 1, 0, 40),
        ],
    ),
    // sc_sms_e3: `:set so=3 smoothscroll<CR>`
    (
        ":set so=3 smoothscroll<CR>",
        &[
            ("<C-e>", (3, 0), 2, 0, 0),
            ("<C-e>", (4, 0), 3, 0, 0),
            ("<C-e>", (4, 0), 3, 20, 0),
            ("3<C-e>", (6, 0), 5, 0, 0),
            ("<C-y>", (6, 0), 4, 0, 0),
            ("<C-y>", (5, 0), 3, 40, 0),
            ("2<C-y>", (5, 0), 3, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("5G", (5, 0), 3, 0, 0),
            ("<C-e>", (5, 0), 3, 20, 0),
            ("<C-e>", (5, 0), 3, 40, 0),
            ("<C-e>", (6, 0), 4, 0, 0),
            ("<C-e>", (6, 0), 5, 0, 0),
            ("<C-y>", (6, 0), 4, 0, 0),
            ("<C-y>", (5, 0), 3, 40, 0),
            ("<C-y>", (5, 0), 3, 20, 0),
            ("<C-y>", (5, 0), 3, 0, 0),
        ],
    ),
    // sc_sms_d0: `:set so=0 smoothscroll<CR>`
    (
        ":set so=0 smoothscroll<CR>",
        &[
            ("<C-d>", (3, 40), 3, 20, 40),
            ("<C-d>", (6, 20), 6, 0, 20),
            ("<C-u>", (3, 40), 3, 20, 40),
            ("<C-u>", (1, 0), 1, 0, 0),
            ("3<C-d>", (3, 20), 3, 0, 20),
            ("<C-d>", (5, 0), 4, 0, 0),
            ("<C-u>", (3, 20), 3, 0, 20),
            ("gg", (1, 1), 1, 0, 20),
            ("20G", (20, 2), 18, 20, 20),
            ("<C-u>", (18, 39), 16, 0, 39),
            ("G", (40, 2), 36, 20, 39),
            ("<C-u>", (39, 19), 36, 0, 19),
            ("<C-d>", (40, 2), 36, 20, 19),
            ("gg", (1, 1), 1, 0, 19),
        ],
    ),
    // sc_sms_f0: `:set so=0 smoothscroll<CR>`
    (
        ":set so=0 smoothscroll<CR>",
        &[
            ("<C-f>", (5, 0), 5, 0, 0),
            ("<C-f>", (9, 0), 9, 0, 0),
            ("<C-b>", (8, 0), 5, 0, 0),
            ("<C-b>", (5, 0), 1, 0, 0),
            ("2<C-f>", (9, 0), 9, 0, 0),
            ("<C-b>", (8, 0), 5, 0, 0),
            ("G", (40, 0), 36, 20, 0),
            ("<C-b>", (36, 0), 33, 0, 0),
            ("<C-f>", (36, 40), 36, 20, 40),
            ("gg", (1, 1), 1, 0, 40),
        ],
    ),
    // sc_sms_nu: `:set so=0 smoothscroll nu showbreak=>><CR>`
    (
        ":set so=0 smoothscroll nu showbreak=>><CR>",
        &[
            ("3G", (3, 0), 1, 0, 0),
            ("<C-e>", (3, 0), 2, 0, 0),
            ("<C-e>", (3, 0), 3, 0, 0),
            ("<C-e>", (3, 16), 3, 16, 16),
            ("<C-e>", (3, 30), 3, 32, 34),
            ("<C-y>", (3, 30), 3, 16, 34),
            ("<C-y>", (3, 30), 3, 0, 34),
        ],
    ),
    // jmp3: `:set so=3<CR>`
    (
        ":set so=3<CR>",
        &[
            ("20G", (20, 0), 18, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("19G", (19, 0), 18, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("21G", (21, 0), 19, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("30G", (30, 0), 28, 0, 0),
            ("G", (40, 0), 37, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
        ],
    ),
    // jmp0s: `:set so=0 sms<CR>`
    (
        ":set so=0 sms<CR>",
        &[
            ("20G", (20, 0), 18, 20, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("21G", (21, 0), 19, 0, 0),
            ("G", (40, 0), 36, 20, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("30G", (30, 0), 28, 0, 0),
            ("k", (29, 0), 28, 0, 0),
            ("k", (28, 0), 28, 0, 0),
            ("k", (27, 0), 27, 0, 0),
        ],
    ),
    // jmp0: `:set so=0<CR>`
    (
        ":set so=0<CR>",
        &[
            ("20G", (20, 0), 19, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("21G", (21, 0), 19, 0, 0),
            ("G", (40, 0), 37, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
            ("30G", (30, 0), 28, 0, 0),
        ],
    ),
    // s2_nowrap: `:set so=0 nowrap<CR>`
    (
        ":set so=0 nowrap<CR>",
        &[
            ("<C-d>", (5, 0), 5, 0, 0),
            ("<C-d>", (9, 0), 9, 0, 0),
            ("<C-u>", (5, 0), 5, 0, 0),
            ("<C-f>", (11, 0), 11, 0, 0),
            ("<C-b>", (12, 0), 5, 0, 0),
            ("<C-e>", (12, 0), 6, 0, 0),
            ("<C-e>", (12, 0), 7, 0, 0),
            ("<C-y>", (12, 0), 6, 0, 0),
            ("G", (40, 0), 33, 0, 0),
            ("<C-u>", (36, 0), 29, 0, 0),
            ("<C-b>", (30, 0), 23, 0, 0),
            ("gg", (1, 0), 1, 0, 0),
        ],
    ),
    // s2_fold: `:set so=0<CR>:normal 4Gzf8jgg<CR>`
    (
        ":set so=0<CR>:normal 4Gzf8jgg<CR>",
        &[
            ("<C-e>", (2, 0), 2, 0, 0),
            ("<C-e>", (3, 0), 3, 0, 0),
            ("<C-e>", (4, 0), 4, 0, 0),
            ("<C-y>", (4, 0), 3, 0, 0),
            ("<C-y>", (4, 0), 2, 0, 0),
            ("<C-y>", (4, 0), 1, 0, 0),
            ("<C-d>", (15, 0), 4, 0, 0),
            ("<C-u>", (3, 40), 2, 0, 40),
            ("<C-f>", (14, 2), 14, 0, 40),
            ("<C-b>", (14, 2), 2, 0, 40),
            ("gg", (1, 1), 1, 0, 40),
        ],
    ),
    // s2_fold3: `:set so=3<CR>:normal 4Gzf8jgg<CR>`
    (
        ":set so=3<CR>:normal 4Gzf8jgg<CR>",
        &[
            ("<C-e>", (3, 0), 2, 0, 0),
            ("<C-e>", (3, 0), 3, 0, 0),
            ("<C-e>", (14, 0), 4, 0, 0),
            ("<C-y>", (3, 0), 3, 0, 0),
            ("<C-y>", (3, 0), 2, 0, 0),
            ("<C-y>", (3, 0), 1, 0, 0),
            ("<C-d>", (4, 0), 3, 0, 0),
            ("<C-u>", (2, 0), 1, 0, 0),
            ("<C-f>", (15, 0), 13, 0, 0),
            ("<C-b>", (3, 0), 1, 0, 0),
        ],
    ),
    // s2_scr: `:set so=0 scroll=2<CR>`
    (
        ":set so=0 scroll=2<CR>",
        &[
            ("<C-d>", (3, 0), 3, 0, 0),
            ("<C-d>", (4, 0), 4, 0, 0),
            ("<C-u>", (3, 0), 3, 0, 0),
            ("5<C-d>", (6, 0), 6, 0, 0),
            ("<C-d>", (9, 0), 9, 0, 0),
            ("<C-u>", (6, 0), 6, 0, 0),
        ],
    ),
    // s2_vis: `:set so=0<CR>`
    (
        ":set so=0<CR>",
        &[
            ("v<C-d>", (3, 20), 3, 0, 20),
            ("<C-d>", (6, 0), 5, 0, 0),
            ("<C-u>", (3, 20), 3, 0, 20),
            ("<Esc>", (3, 20), 3, 0, 20),
        ],
    ),
    // s2_nu: `:set so=0 nu<CR>`
    (
        ":set so=0 nu<CR>",
        &[
            ("<C-d>", (3, 16), 3, 0, 16),
            ("<C-d>", (6, 0), 5, 0, 0),
            ("<C-e>", (6, 0), 6, 0, 0),
            ("<C-e>", (7, 0), 7, 0, 0),
            ("<C-u>", (5, 0), 5, 0, 0),
            ("<C-y>", (5, 0), 4, 0, 0),
            ("<C-f>", (8, 0), 8, 0, 0),
            ("<C-b>", (8, 0), 4, 0, 0),
        ],
    ),
    // s2_smsnu: `:set so=0 sms nu<CR>`
    (
        ":set so=0 sms nu<CR>",
        &[
            ("<C-e>", (2, 0), 2, 0, 0),
            ("<C-e>", (3, 0), 3, 0, 0),
            ("<C-e>", (3, 16), 3, 16, 16),
            ("<C-e>", (3, 32), 3, 32, 32),
            ("<C-y>", (3, 32), 3, 16, 32),
            ("<C-d>", (6, 16), 6, 0, 16),
            ("<C-u>", (3, 32), 3, 16, 32),
            ("<C-f>", (6, 32), 6, 32, 32),
            ("<C-b>", (7, 1), 3, 16, 32),
        ],
    ),
    // s2_endsms: `:set so=0 sms<CR>`
    (
        ":set so=0 sms<CR>",
        &[
            ("G", (40, 0), 36, 20, 0),
            ("<C-e>", (40, 0), 36, 40, 0),
            ("<C-e>", (40, 0), 37, 0, 0),
            ("<C-e>", (40, 0), 38, 0, 0),
            ("<C-e>", (40, 0), 39, 0, 0),
            ("<C-e>", (40, 0), 39, 20, 0),
            ("<C-y>", (40, 0), 39, 0, 0),
            ("<C-y>", (40, 0), 38, 0, 0),
            ("<C-d>", (40, 0), 38, 0, 0),
            ("<C-f>", (40, 0), 40, 0, 0),
        ],
    ),
];

/// Where only the cursor's column differs, and why: nvim keeps a `CTRL-U`'s screen column (19) as the
/// wanted column on a 2-cell line, so the `20G` after it lands on the line's last char; ruse's core keeps
/// the column the cursor landed on (1). Known gap, see the PR.
const KNOWN_COL: &[&str] = &[
    ":set so=3<CR> <C-d><C-d><C-u><C-u>3<C-d><C-d><C-u>gg20G",
    ":set so=3<CR> <C-d><C-d><C-u><C-u>3<C-d><C-d><C-u>gg20G<C-u>",
];

#[test]
fn scroll_keys_count_screen_rows_like_nvim() {
    let text = probe();
    let mut bad = Vec::new();
    for (setup, steps) in CASES {
        let mut h = Headless::with_size(Profile::Vim, &text, 20, 10);
        h.keys(setup);
        let mut done = String::new();
        for &(keys, at, top, skipcol, _want) in *steps {
            h.keys(keys);
            done.push_str(keys);
            let view = &h.workspace().focused().view;
            let got = (h.cursor_row_col(), view.top() + 1, view.skipcol());
            let known = KNOWN_COL.contains(&format!("{setup} {done}").as_str());
            if got != (at, top, skipcol)
                && !(known && (got.0 .0, got.1, got.2) == (at.0, top, skipcol))
            {
                bad.push(format!(
                    "{setup} {done}: got {got:?}, nvim {:?}",
                    (at, top, skipcol)
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// The status line after `keys` in an 8-row window.
fn status(keys: &str) -> String {
    let mut h = Headless::with_size(Profile::Vim, &probe(), 20, 10);
    h.keys(keys);
    h.status().to_string()
}

/// nvim v0.12.6 (`nvim_exec2`, a 10-row window): `'scroll'` is the window's half height until set, a
/// count to `CTRL-D` sets it, 0 is the half again, more than the height or negative is `E49`.
#[test]
fn the_scroll_option_reads_sets_and_checks_like_nvim() {
    assert_eq!(status(":set scr?<CR>"), "  scroll=4");
    assert_eq!(status(":set scr=3<CR>:set scr?<CR>"), "  scroll=3");
    assert_eq!(
        status(":set scr=3<CR>:set scr=0<CR>:set scr?<CR>"),
        "  scroll=4"
    );
    assert_eq!(status(":set scr=8<CR>:set scr?<CR>"), "  scroll=8");
    assert_eq!(status(":set scr=9<CR>"), "E49: Invalid scroll size: scr=9");
    assert_eq!(
        status(":set scr=-1<CR>"),
        "E49: Invalid scroll size: scr=-1"
    );
    assert_eq!(status("2<C-d>:set scroll?<CR>"), "  scroll=2");
}

/// nvim v0.12.6's `:set` checks of the #616 options, and `'statuscolumn'`, which ruse leaves out.
#[test]
fn the_616_options_check_their_values_like_nvim() {
    assert_eq!(status(":set cul?<CR>"), "nocursorline");
    assert_eq!(status(":set cul cuc<CR>:set cuc?<CR>"), "  cursorcolumn");
    assert_eq!(status(":set culopt?<CR>"), "  cursorlineopt=both");
    assert_eq!(
        status(":set culopt=line,screenline<CR>"),
        "E474: Invalid argument: culopt=line,screenline"
    );
    assert_eq!(
        status(":set culopt=number,line<CR>:set culopt?<CR>"),
        "  cursorlineopt=number,line"
    );
    assert_eq!(
        status(":set cc=1,+2,-3<CR>:set cc?<CR>"),
        "  colorcolumn=1,+2,-3"
    );
    assert_eq!(
        status(":set cc=1,,2<CR>"),
        "E474: Invalid argument: cc=1,,2"
    );
    assert_eq!(
        status(":set fdc=auto:9<CR>:set fdc?<CR>"),
        "  foldcolumn=auto:9"
    );
    assert_eq!(status(":set fdc=10<CR>"), "E474: Invalid argument: fdc=10");
    assert_eq!(status(":set fcs?<CR>"), "  fillchars=");
    assert_eq!(
        status(":set fcs=eob:xy<CR>"),
        r#"E1511: Wrong number of characters for field "eob": fcs=eob:xy"#
    );
    assert_eq!(
        status(":set fcs=bad:x<CR>"),
        "E474: Invalid argument: fcs=bad:x"
    );
    // Global-local, as nvim: `:setlocal` gives the window its own value.
    assert_eq!(
        status(":setlocal fcs=eob:q<CR>:setglobal fcs?<CR>"),
        "  fillchars="
    );
    assert_eq!(
        status(":setlocal fcs=eob:q<CR>:set fcs?<CR>"),
        "  fillchars=eob:q"
    );
    assert_eq!(status(":set sms?<CR>"), "nosmoothscroll");
    // 'statuscolumn' is an expression ('%l', '%{...}' Vimscript): not supported (see the PR).
    assert_eq!(status(":set stc=%l<CR>"), "option not supported: stc=%l");
}

/// nvim v0.12.6: a 300-cell line (15 rows of 20) in the 8-row window shows the rows around the cursor
/// (nvim's `curs_columns` `w_skipcol`), with and without `'scrolloff'`.
#[test]
fn a_line_taller_than_the_window_shows_the_cursors_rows_like_nvim() {
    let text = format!("top\n{}\nend\n", "a".repeat(300));
    /// `(keys, (line, col), top line, skipped columns at so=0 and so=3)`.
    type TallStep = (&'static str, (usize, usize), usize, [usize; 2]);
    let steps: [TallStep; 9] = [
        ("j", (2, 0), 2, [0, 0]),
        ("$", (2, 299), 2, [140, 140]),
        ("0", (2, 0), 2, [0, 0]),
        ("150|", (2, 149), 2, [0, 60]),
        ("200|", (2, 199), 2, [40, 60]),
        ("k", (1, 2), 1, [0, 0]),
        ("j$", (2, 299), 2, [140, 140]),
        ("j", (3, 2), 3, [0, 0]),
        ("k", (2, 299), 2, [140, 140]),
    ];
    for (i, so) in ["0", "3"].iter().enumerate() {
        let mut h = Headless::with_size(Profile::Vim, &text, 20, 10);
        h.keys(&format!(":set so={so}<CR>"));
        for (keys, at, top, skip) in steps {
            h.keys(keys);
            let view = &h.workspace().focused().view;
            assert_eq!(
                (h.cursor_row_col(), view.top() + 1, view.skipcol()),
                (at, top, skip[i]),
                "so={so} after {keys}"
            );
        }
    }
}

/// #820: an image block below a line takes rows the scroll must count, as the painter and the caret do.
/// Every line of this Markdown buffer is an image with a 2-row block below it, so the line `n` lines under
/// the top is `3n` rows down. On an 80x24 terminal (22 text rows, `'scrolloff'` 5) the cursor must stay
/// within the window's rows less the scroll-off.
fn images() -> String {
    "![i](x.png)\n".repeat(40)
}

/// The rows from the top line to the cursor's line: three a line (the line and its block).
fn image_rows_to_cursor(h: &Headless) -> usize {
    3 * (h.cursor_row_col().0 - 1 - h.topline())
}

/// #820: blocks in view that leave the cursor inside the window change nothing (the second scroll pass
/// keeps the top).
#[test]
fn image_rows_in_view_keep_the_top_when_the_cursor_fits() {
    let mut h = Headless::vim_named(&images(), "img.md");
    h.keys("3j");
    assert_eq!(h.topline(), 0);
    assert_eq!(image_rows_to_cursor(&h), 9);
}

/// #820: blocks that push the cursor below the window scroll it back in. Counting lines alone, line 11 is
/// row 10 and needs no scroll; counting the blocks it is row 30, past the 22 rows. (Without the second
/// scroll pass the top stays 0.)
#[test]
fn image_rows_that_push_the_cursor_off_scroll_it_back() {
    let mut h = Headless::vim_named(&images(), "img.md");
    h.keys("10j");
    assert!(h.topline() > 0, "the top moved");
    // Then a far jump down and back, and one into the middle: the cursor's line and its block show whole.
    for keys in ["", "G", "gg", "20j"] {
        h.keys(keys);
        assert!(
            image_rows_to_cursor(&h) + 3 <= 22,
            "after {keys:?}: the cursor {} rows from the top, top {}",
            image_rows_to_cursor(&h),
            h.topline()
        );
    }
}

/// #1003: an unfocused window counts its buffer's image blocks too. The cursor on line 6 is 15 rows down
/// with its block: it fits the whole window, but `:split` leaves the old window about half the rows, so it
/// must scroll while unfocused. Counting lines alone it would stay at the top (5 rows); then focusing it
/// does not move it again. At `'scrolloff'` 3, which leaves the cursor's block whole in the first window.
#[test]
fn an_unfocused_window_counts_its_image_rows() {
    let mut h = Headless::vim_named(&images(), "img.md");
    h.keys(":set so=3<CR>5j");
    assert_eq!(h.topline(), 0);
    h.keys(":split<CR>");
    let ws = h.workspace();
    let other = (0..ws.window_count())
        .find(|&i| i != ws.focus())
        .expect("two windows");
    let p = ws.pane(other);
    let (top, line) = (p.view.top(), 5);
    assert!(top > 0, "the unfocused window scrolled");
    assert!(
        3 * (line - top) + 3 <= 10,
        "its cursor's line and block show whole: top {top}"
    );
    h.keys("<C-w>w");
    assert_eq!(h.topline(), top, "focusing it keeps the top");
}

/// #2071: the page and half-page keys count image rows as the frame does. nvim has no images; its nearest
/// kin is a line's `virt_lines`, which `CTRL-D` / `CTRL-U` / `CTRL-F` / `CTRL-B` count as rows. Ground
/// truth: nvim v0.12.7 `-u NONE` (`'scrolloff'` 0), 80x24 with `'laststatus'` 2 (22 text rows), 40
/// one-row lines each with two `virt_lines` below it; ruse's [`images`] buffer has the same rows.
/// `(keys, nvim's top line (0-based), its topfill, nvim's cursor line (1-based))`. A block shows whole
/// in ruse, so where nvim shows part of a line's block at the top (topfill > 0), ruse's top may be that
/// line, one above nvim's.
const IMAGE_PAGES: &[(&str, usize, usize, usize)] = &[
    ("<C-d>", 4, 0, 12),
    ("<C-d><C-d>", 19, 2, 23),
    ("<C-f>", 7, 1, 8),
    ("2<C-f>", 14, 2, 15),
    ("<C-f><C-b>", 0, 0, 8),
    ("G<C-u>", 28, 0, 29),
    ("G<C-b>", 26, 2, 33),
    ("<C-d>M", 4, 1, 8),
];

#[test]
fn page_keys_count_image_rows_like_nvim_virt_lines() {
    for &(keys, top, topfill, line) in IMAGE_PAGES {
        let mut h = Headless::vim_named(&images(), "img.md");
        h.keys(":set so=0<CR>");
        h.keys(keys);
        let got = h.topline();
        assert!(
            got == top || (topfill > 0 && got + 1 == top),
            "after {keys:?}: top {got}, nvim {top} (topfill {topfill})"
        );
        assert_eq!(
            h.cursor_row_col().0,
            line,
            "after {keys:?}: the cursor line"
        );
    }
}

/// #2113: `zz` / `zb` / `zt` count image rows as the frame does, over the same model as
/// [`IMAGE_PAGES`]: nvim v0.12.7 `-u NONE` (`'scrolloff'` 0), 80x24 with `'laststatus'` 2 (22 text rows),
/// 40 one-row lines each with two `virt_lines` below it. `(keys, nvim's top line (1-based), its topfill)`;
/// the cursor stays on the line the keys name. Where nvim shows part of a block at the top (topfill > 0),
/// ruse's top may be the line above nvim's.
const IMAGE_RECENTER: &[(&str, usize, usize, usize)] = &[
    ("20Gzz", 17, 1, 20),
    ("20Gzb", 14, 1, 20),
    ("20Gzt", 20, 0, 20),
    ("30Gzz", 27, 1, 30),
    ("30Gzb", 24, 1, 30),
    ("5Gzb", 1, 0, 5),
    ("Gzb", 34, 1, 40),
    ("Gzz", 37, 1, 40),
];

#[test]
fn recenter_keys_count_image_rows_like_nvim_virt_lines() {
    for &(keys, top, topfill, line) in IMAGE_RECENTER {
        let mut h = Headless::vim_named(&images(), "img.md");
        h.keys(":set so=0<CR>");
        h.keys(keys);
        let (got, want) = (h.topline(), top - 1);
        assert!(
            got == want || (topfill > 0 && got + 1 == want),
            "after {keys:?}: top {got}, nvim {want} (0-based, topfill {topfill})"
        );
        assert_eq!(
            h.cursor_row_col().0,
            line,
            "after {keys:?}: the cursor line"
        );
    }
}

/// `end` and thirty Markdown links that wrap to two rows at 30 columns but show `a`, one row, concealed.
fn concealed_links() -> String {
    std::iter::once("end\n".to_string())
        .chain((1..=30).map(|i| format!("[a](http://example.com/a/very/long/path/{i})\n")))
        .collect()
}

/// #2087: the scroll keys count a concealed line's rows as the paint lays it out. `CTRL-F` over the
/// links moves the window as over one-row lines (nvim: a page is the window less two rows), not half as
/// far as their unconcealed rows would. After every key the caret is on the cursor's line as painted:
/// its row shows that line, revealed (`[a](`), or `end`.
#[test]
fn scroll_keys_count_concealed_rows_as_painted() {
    let plain: String = std::iter::once("end\n".to_string())
        .chain((1..=30).map(|_| "a\n".to_string()))
        .collect();
    let mut a = Headless::vim_named_sized(&concealed_links(), "links.md", 30, 8);
    let mut b = Headless::vim_named_sized(&plain, "plain.txt", 30, 8);
    for h in [&mut a, &mut b] {
        h.keys(":set so=0<CR><C-f>");
    }
    assert_eq!(
        (a.topline(), a.cursor_row_col().0),
        (b.topline(), b.cursor_row_col().0),
        "CTRL-F: (top, cursor line) over concealed links vs one-row lines"
    );
    for keys in [
        "<C-f>",
        "<C-f><C-f>",
        "<C-f><C-b>",
        "<C-d>",
        "<C-d><C-u>",
        "5<C-e>",
        "3<C-y>",
        "L",
        "M",
        "G",
    ] {
        let mut h = Headless::vim_named_sized(&concealed_links(), "links.md", 30, 8);
        h.keys(":set so=0<CR>");
        h.keys(keys);
        let screen = h.screen();
        let caret_row: usize = screen
            .lines()
            .find_map(|l| l.strip_prefix("caret "))
            .and_then(|c| c.split(',').next())
            .and_then(|r| r.parse().ok())
            .expect("a caret line");
        let row = screen
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{caret_row:02}|")))
            .unwrap_or_default();
        let want = if h.cursor_row_col().0 == 1 {
            "end"
        } else {
            "[a]("
        };
        assert!(
            row.starts_with(want),
            "after {keys:?}: the caret's row {caret_row} shows {row:?}, not its line\n{screen}"
        );
    }
}

/// #2097 note: two windows on one Markdown buffer show disjoint ranges, and one paragraph spans both. The
/// paragraph's image is reported by each range the paragraph meets; it used to be reported twice, so the
/// lower window drew its block twice (`w49`, two blocks, then `w50`).
#[test]
fn an_image_in_a_paragraph_two_windows_share_has_one_block() {
    let mut text: String = (1..=60)
        .map(|i| {
            if i == 49 {
                "w49 ![pic](pic.png)\n".to_string()
            } else {
                format!("w{i}\n")
            }
        })
        .collect();
    text.push_str("\nend\n");
    let mut h = Headless::vim_named(&text, "img.md");
    // The upper window stays on `w1`..`w11`; the lower one shows `w49`, its block, then `w50`.
    h.keys(":split<CR>50Gzt");
    let screen = h.screen();
    let blocks = screen.lines().filter(|l| l.contains("🖼 pic")).count();
    assert_eq!(blocks, 1, "{screen}");
    let after = screen
        .lines()
        .skip_while(|l| !l.contains("🖼 pic"))
        .nth(2)
        .unwrap_or_default();
    assert!(after.ends_with("|w50"), "{screen}");
}

/// #2166: with 'smoothscroll', `zz` (nvim's `scroll_cursor_halfway` `do_sms` branch) and `zb`
/// (`scroll_cursor_bot`) put the cursor line to the row, the top line cut by skipped columns; `zt` drops
/// them when the top line changes. nvim v0.13.0, now the pin, headless on the probe buffer in the 20x8
/// window (v0.12.7's `move.c` takes the same branches), each case from a fresh buffer:
/// `(setup, keys, top line, skipped columns)`. Left out: `so=3 13Gzb` (nvim 12/0), where nvim's `zb`
/// itself recentres for 'scrolloff' (`scroll_cursor_bot` falls back to `scroll_cursor_halfway`) and
/// ruse's frame pass scrolls instead; and nosmoothscroll `11Gzz`, where v0.13.0 (9) keeps the
/// above/below counts across `scroll_cursor_halfway`'s loop and v0.12.7 (10, as ruse) does not (adopted
/// by D-088, to fix under #2332).
const SMS_RECENTER: &[(&str, &str, usize, usize)] = &[
    ("so=0", "10Gzz", 9, 0),
    ("so=0", "11Gzz", 9, 20),
    ("so=0", "12Gzz", 10, 0),
    ("so=0", "13Gzz", 12, 0),
    ("so=0", "14Gzz", 12, 20),
    ("so=0", "20Gzz", 18, 20),
    ("so=0", "11z.", 9, 20),
    ("so=0", "40Gzz", 39, 0),
    ("so=0", "2Gzz", 1, 0),
    ("so=0", "11Gzz12Gzz", 10, 0),
    ("so=0", "11Gzzzt", 11, 0),
    ("so=0", "11Gzb", 6, 40),
    ("so=0", "13Gzb", 9, 20),
    ("so=0", "14Gzb", 9, 40),
    ("so=0", "15Gzb", 12, 0),
    ("so=0", "11Gzzzb", 6, 40),
    ("so=3", "10Gzz", 9, 0),
    ("so=3", "11Gzz", 9, 20),
    ("so=3", "12Gzz", 10, 0),
    ("so=3", "14Gzz", 12, 20),
    ("so=3", "20Gzz", 18, 20),
    ("so=3", "11Gzz12Gzz", 10, 0),
    ("so=3", "11Gzb", 9, 0),
    ("so=3", "15Gzb", 13, 0),
    ("so=3", "11Gzt", 9, 20),
    ("so=3", "11Gzzzt", 9, 20),
    ("so=3", "11Gzzzb", 9, 0),
    ("so=0 nosmoothscroll", "12Gzz", 10, 0),
    ("so=0 nosmoothscroll", "13Gzb", 10, 0),
];

#[test]
fn recenter_under_smoothscroll_skips_columns_like_nvim() {
    sms_recenter_like_nvim(&probe(), SMS_RECENTER);
}

/// #2166: the line cut at the top is taller than the window (300 cells, 15 rows of 20): its skipped
/// columns count all its rows. nvim v0.13.0 as above: `(setup, keys, top line, skipped columns)`. Left
/// out, as `so=3 13Gzb` above: `so=3 4Gzb` (nvim 2/220).
const SMS_RECENTER_TALL: &[(&str, &str, usize, usize)] = &[
    ("so=0", "3Gzz", 2, 240),
    ("so=0", "4Gzz", 2, 260),
    ("so=0", "5Gzz", 2, 280),
    ("so=0", "3Gzb", 2, 160),
    ("so=0", "4Gzb", 2, 180),
    ("so=0", "6Gzb", 2, 220),
    ("so=3", "3Gzz", 2, 240),
    ("so=3", "4Gzz", 2, 260),
    ("so=3", "5Gzz", 2, 280),
    ("so=3", "3Gzb", 2, 160),
    ("so=3", "6Gzb", 2, 220),
];

#[test]
fn recenter_under_smoothscroll_cuts_a_tall_top_line_like_nvim() {
    let text = format!("top\n{}\nb\nc\nd\ne\n", "a".repeat(300));
    sms_recenter_like_nvim(&text, SMS_RECENTER_TALL);
}

/// Each `(setup, keys, top line, skipped columns)` from a fresh `text` in the 20x8 window.
fn sms_recenter_like_nvim(text: &str, cases: &[(&str, &str, usize, usize)]) {
    let mut bad = Vec::new();
    for &(setup, keys, top, skipcol) in cases {
        let mut h = Headless::with_size(Profile::Vim, text, 20, 10);
        h.keys(&format!(":set smoothscroll {setup}<CR>"));
        h.keys(keys);
        let view = &h.workspace().focused().view;
        let got = (view.top() + 1, view.skipcol());
        if got != (top, skipcol) {
            bad.push(format!(
                "{setup} {keys}: got {got:?}, nvim {:?}",
                (top, skipcol)
            ));
        }
    }
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}
