//! #1650: a typeahead run ends with its batch. A key typed after the keys of an `i_CTRL-A`, a `:normal`
//! or a macro replay was not pending with them, so it never joins their run: `'.` lands on it. The oracle
//! corpus feeds every fixture as one batch and so cannot show this; the expected marks are nvim v0.12.6's
//! with the keys sent one per event-loop turn over RPC (`nvim_input`, as a person types them).

use ruse_tui::headless::Headless;

const TEXT: &str = "abc\ncd\n";

/// `'.` as (0-based line, byte column) after `keys` on [`TEXT`].
fn dot(keys: &str) -> (usize, usize) {
    let mut h = Headless::vim(TEXT);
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
