//! The display tests: `:set opt?` and `:set all` against nvim. Split from `set_cmd.rs` (#1388).

use crate::input::options::set::*;

#[test]
fn show_and_listing_match_nvim() {
    assert_eq!(
        show_one(opt_def(Opt::TabStop), OptVal::Num(8)),
        "  tabstop=8"
    );
    assert_eq!(
        show_one(opt_def(Opt::IgnoreCase), OptVal::Bool(true)),
        "  ignorecase"
    );
    assert_eq!(
        show_one(opt_def(Opt::IgnoreCase), OptVal::Bool(false)),
        "noignorecase"
    );
    // nvim's `:set` with ic, so=100, ts=4, sw=4, tw=2147483647 (and its own `scroll=11`) on 80 columns:
    // "  ignorecase          scrolloff=100       tabstop=4" / "  scroll=11           shiftwidth=4" /
    // "  textwidth=2147483647": short entries fill 20-cell columns top to bottom, a long one gets its
    // own row. Without `scroll` the four short ones fit one row.
    let mut items = vec![
        (opt_def(Opt::IgnoreCase), OptVal::Bool(true)),
        (opt_def(Opt::ScrollOff), OptVal::Num(100)),
        (opt_def(Opt::ShiftWidth), OptVal::Num(4)),
        (opt_def(Opt::TabStop), OptVal::Num(4)),
        (opt_def(Opt::TextWidth), OptVal::Num(2_147_483_647)),
    ];
    assert_eq!(
        listing("--- Options ---", &items, 80),
        [
            "--- Options ---",
            "  ignorecase          scrolloff=100       shiftwidth=4        tabstop=4",
            "  textwidth=2147483647",
        ]
    );
    items.insert(2, (opt_def(Opt::FoldLevel), OptVal::Num(1)));
    assert_eq!(
        listing("--- Options ---", &items, 80)[1..3],
        [
            "  ignorecase          foldlevel=1         tabstop=4",
            "  scrolloff=100       shiftwidth=4",
        ]
    );
}

/// An entry is measured and padded in screen cells, not bytes (#2503). nvim v0.13.0 on 80 columns with
/// `sbr=↪↪↪` keeps `showbreak=↪↪↪` (13 cells, 19 bytes) in a 20-cell column with the next entry at column 40;
/// with seven `é` (17 cells) it still fits, with eight (18) it gets a row of its own.
#[test]
fn a_listing_measures_entries_in_cells() {
    let sbr = |s: &str| (opt_def(Opt::ShowBreak), OptVal::Text(s.to_owned().into()));
    let items = [
        (opt_def(Opt::IgnoreCase), OptVal::Bool(true)),
        sbr("\u{21aa}\u{21aa}\u{21aa}"),
        (opt_def(Opt::TabStop), OptVal::Num(4)),
    ];
    assert_eq!(
        listing("--- Options ---", &items, 80)[1],
        "  ignorecase          showbreak=\u{21aa}\u{21aa}\u{21aa}       tabstop=4"
    );
    let seven = [
        sbr(&"\u{e9}".repeat(7)),
        (opt_def(Opt::TabStop), OptVal::Num(4)),
    ];
    assert_eq!(
        listing("t", &seven, 80)[1],
        format!("  showbreak={}   tabstop=4", "\u{e9}".repeat(7))
    );
    let eight = [
        sbr(&"\u{e9}".repeat(8)),
        (opt_def(Opt::TabStop), OptVal::Num(4)),
    ];
    assert_eq!(
        listing("t", &eight, 80)[1..],
        [
            "  tabstop=4".to_string(),
            format!("  showbreak={}", "\u{e9}".repeat(8))
        ]
    );
}
