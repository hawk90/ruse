//! #1650: a typeahead run ends with its batch. A key typed after the keys of an `i_CTRL-A`, a `:normal`
//! or a macro replay was not pending with them, so it never joins their run: `'.` lands on it. The oracle
//! corpus feeds every fixture as one batch and so cannot show this; the expected marks are nvim v0.12.6's
//! with the keys sent one per event-loop turn over RPC (`nvim_input`, as a person types them).

use ruse_tui::headless::Headless;

const TEXT: &str = "abc\ncd\n";

/// `'.` as (0-based line, byte column) after `keys` on [`TEXT`].
fn dot(keys: &str) -> (usize, usize) {
    dot_on(TEXT, keys)
}

/// `'.` as (0-based line, byte column) after `keys`, typed one by one, on `text`.
fn dot_on(text: &str, keys: &str) -> (usize, usize) {
    let mut h = Headless::vim(text);
    h.keys(keys);
    let b = h.bytes();
    let at = h
        .workspace()
        .focused()
        .view
        .last_change()
        .expect("'. set")
        .0;
    let line = b[..at].iter().filter(|&&c| c == b'\n').count();
    let ls = b[..at]
        .iter()
        .rposition(|&c| c == b'\n')
        .map_or(0, |i| i + 1);
    (line, at - ls)
}

fn text_after(keys: &str) -> String {
    let mut h = Headless::vim(TEXT);
    h.keys(keys);
    h.text()
}

#[test]
fn a_char_typed_after_ctrl_a_is_not_in_its_run() {
    // nvim: "cdxyz", '. on z (2:4); a leaked run would leave it on x.
    assert_eq!(text_after("ixy<Esc>jA<C-a>z<Esc>"), "xyabc\ncdxyz\n");
    assert_eq!(dot("ixy<Esc>jA<C-a>z<Esc>"), (1, 4));
}

#[test]
fn a_char_typed_after_a_normal_from_insert_is_not_in_its_run() {
    // `i_CTRL-O :normal axy` returns to Insert; nvim: "abcxyz", '. on z (1:5).
    assert_eq!(text_after("A<C-o>:normal axy<CR>z<Esc>"), "abcxyz\ncd\n");
    assert_eq!(dot("A<C-o>:normal axy<CR>z<Esc>"), (0, 5));
}

#[test]
fn a_char_typed_after_a_macro_that_ends_in_insert_is_not_in_its_run() {
    // `@a` of "Axy" (yanked from the first line) ends in Insert after "xy"; nvim: "cdxyz", '. on z (2:4).
    let mut h = Headless::vim("Axy\ncd\n");
    h.keys("\"ay$j@az<Esc>");
    assert_eq!(h.text(), "Axy\ncdxyz\n");
    let at = h
        .workspace()
        .focused()
        .view
        .last_change()
        .expect("'. set")
        .0;
    assert_eq!(at, "Axy\ncdxy".len());
}

#[test]
fn a_char_typed_after_a_failed_normal_is_not_in_its_run() {
    // `:normal axy^OfQ` fails at `fQ`, and the typed z is not in the "xy" run: '. is on z. (nvim resumes
    // Insert on the "y", giving "abcxzy" with '. at 1:4; ruse resumes after it, a separate difference of
    // where Insert resumes, so only the mark is checked against the char ruse typed.)
    let keys = "A<C-o>:normal axy<C-v><C-o>fQ<CR>z<Esc>";
    let text = text_after(keys);
    let z = text.find('z').expect("z typed");
    assert_eq!(dot(keys), (0, z));
}

/// #2168: nvim stuffs a counted insert's repeats (`start_redo_ins`) even when its keys were typed one by
/// one, so each repeat is typeahead and `'.` ends on the last repeat's first char, where a plain insert
/// typed key by key leaves it on its last char. Expected marks: nvim with the keys sent one per RPC call
/// (probed on nvim v0.13.0; the fixture capture waits on the oracle repin, #2208).
#[test]
fn a_counted_insert_leaves_dot_on_its_last_repeat_s_first_char() {
    let cases: &[(&str, &str, (usize, usize))] = &[
        ("x\n", "iab<Esc>", (0, 1)),
        ("x\n", "3iab<Esc>", (0, 4)),
        ("cd\n", "2Axy<Esc>", (0, 4)),
        ("cd\n", "3axy<Esc>", (0, 5)),
        ("cd\n", "2Ixy<Esc>", (0, 2)),
        ("cd\n", "3oxy<Esc>", (3, 0)),
        ("cd\n", "3Oxy<Esc>", (2, 0)),
        ("cd\n", "l2ix<CR>yz<Esc>", (2, 0)),
        // `0` is special to `insertchar` (`ISSPECIAL`): it ends the run, so `'.` is on the `b` after it.
        ("cd\n", "l2ia0b<Esc>", (0, 6)),
        // A backspace's `'.` is where it deleted.
        ("cd\n", "l2iabc<BS><Esc>", (0, 5)),
        // A `2.` stuffs its first insert and its one repeat each after an `<Esc>`: two runs.
        ("cd\n", "ixy<Esc>02.", (0, 2)),
    ];
    for &(text, keys, want) in cases {
        assert_eq!(dot_on(text, keys), want, "{keys} on {text:?}");
    }
}

/// #2168: an `i_CTRL-R` stuffs the register's text, so it goes in by runs of its own: `'.` is on the first
/// char of its last run of plain chars, or on the special char (a tab, a newline, a multibyte char) that
/// ends it. A redo (a count's repeats, `.`, `i_CTRL-A`) re-types the text the `<C-r>` put in, not the
/// `<C-r>`, so there that text is in the run of the chars around it: `'.` is on the last repeat's first
/// char. Expected marks: nvim with the keys sent one per RPC call, or, for `:normal`, all at once (probed
/// on nvim v0.13.0; the fixture capture waits on the oracle repin, #2208).
#[test]
fn a_ctrl_r_text_goes_in_by_runs_and_a_redo_retypes_it() {
    // Registers, yanked from the lines below `cd`: x "XY", l "XY\n" (linewise), t "P<Tab>Q", m "XéY".
    let text = "cd\nXY\nP\tQ\nXéY\n";
    let regs = "j\"xy$\"lyyj\"ty$j\"my$gg";
    let cases: &[(&str, (usize, usize))] = &[
        // Typed one by one, no count.
        ("lia<C-r>x<Esc>", (0, 2)),
        ("lia<C-r>xb<Esc>", (0, 4)),
        ("lia<C-r>t<Esc>", (0, 4)),
        ("lia<C-r>tb<Esc>", (0, 5)),
        ("lia<C-r>l<Esc>", (0, 4)),
        ("lia<C-r>m<Esc>", (0, 5)),
        // All pending at once: the `b` joins the register text's run.
        (":normal lia<C-v><C-r>xb<CR>", (0, 2)),
        (":normal lia<C-v><C-r>tb<CR>", (0, 4)),
        // A count's repeats.
        ("l3ia<C-r>9b<Esc>", (0, 5)),
        ("l300ia<C-r>9b<Esc>", (0, 599)),
        ("l2ia<C-r>xb<Esc>", (0, 5)),
        ("l2ia<C-r>tb<Esc>", (0, 9)),
        ("l2ia<C-r>mb<Esc>", (0, 11)),
        ("l2ia<C-r>lb<Esc>", (2, 0)),
        ("l2ia<C-r>=1+2<CR>b<Esc>", (0, 4)),
        // `.`, a counted `.` and `i_CTRL-A`.
        ("lia<C-r>xb<Esc>0.", (0, 0)),
        ("lia<C-r>xb<Esc>02.", (0, 4)),
        ("ia<C-r>xb<Esc>A<C-a><Esc>", (0, 6)),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|&(keys, _)| (keys, dot_on(text, &format!("{regs}{keys}"))))
        .collect();
    let want: Vec<_> = cases.iter().map(|&(keys, want)| (keys, want)).collect();
    assert_eq!(got, want);

    // A charwise `-` (the small delete `j0d$` leaves) is put, not stuffed: `'.` is on the put's start, its
    // text takes no run, and in a redo the `<C-r>-` is a key that ends the run before it.
    let dash: &[(&str, &str, (usize, usize))] = &[
        ("cd\nP\tQ\n", "lia<C-r>-<Esc>", (0, 2)),
        ("cd\nXYZ\n", "l2ia<C-r>-<Esc>", (0, 6)),
        ("cd\nXYZ\n", "l2ia<C-r>-b<Esc>", (0, 10)),
        ("cd\nXYZ\n", "lia<C-r>-b<Esc>0.", (0, 4)),
    ];
    let got: Vec<_> = dash
        .iter()
        .map(|&(text, keys, _)| (keys, dot_on(text, &format!("j0d$gg{keys}"))))
        .collect();
    let want: Vec<_> = dash.iter().map(|&(_, keys, want)| (keys, want)).collect();
    assert_eq!(got, want);
}
