use crate::headless::Headless;

/// A completion menu that opens while the engine waits for an argument (a server's reply landing after
/// `CTRL-V`) does not take the key the engine waits for: `CTRL-V CTRL-N` inserts a literal `^N`, as with
/// no menu, and the menu's keys work again after it.
#[test]
fn the_popup_does_not_take_the_key_a_vim_insert_prefix_waits_for() {
    let mut h = Headless::vim("x\n");
    h.keys("i<C-v>");
    h.offer_snippet("wrap", "wrap");
    h.keys("<C-n><Esc>");
    assert_eq!(h.text(), "\u{e}x\n");
}

/// The Emacs `C-u` argument is the engine's: `C-u C-n` with a menu open is `next-line` four times, and
/// the argument does not outlive it.
#[test]
fn the_popup_does_not_take_the_key_after_an_emacs_argument() {
    let mut h = Headless::emacs("a\nb\nc\nd\ne\nf\ng\n");
    h.keys("<C-u>");
    h.offer_snippet("wrap", "wrap");
    h.keys("<C-n>");
    assert_eq!(h.cursor(), "a\nb\nc\nd\n".len());
    h.keys("<C-f>");
    assert_eq!(h.cursor(), "a\nb\nc\nd\n".len() + 1);
}
