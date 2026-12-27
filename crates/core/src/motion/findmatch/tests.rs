use super::*;

fn pct(src: &str, cur: usize) -> Option<usize> {
    percent(src.as_bytes(), cur)
}

#[test]
fn percent_follows_findmatchlimit() {
    assert_eq!(pct("(a \")\" b)", 0), Some(8));
    assert_eq!(pct("(a ')' b)", 0), Some(8));
    assert_eq!(pct("(a ; )\nb)", 0), Some(5));
    assert_eq!(pct("x = f(a, b);", 0), Some(10));
    assert_eq!(pct("#if A\nx\n#endif", 0), Some(8));
    assert_eq!(pct("/* a\nb */ x", 0), Some(8));
    assert_eq!(pct("abc", 0), None);
    {
        let _l = lisp_scope(true);
        assert_eq!(pct("(a ; )\nb)", 0), Some(8));
        assert_eq!(pct("(a #\\) b)", 0), Some(8));
    }
    // Without 'lisp' the `\)` is an escaped bracket, skipped all the same.
    assert_eq!(pct("(a #\\) b)", 0), Some(8));
}

/// #1548, nvim v0.12.6's answers (the `pct_inv_*` / `pct_comb_*` oracle fixtures): before a
/// bracket `check_prevcol` steps back by `utf_head_off`, which stops on a byte no valid char owns
/// and goes back over a cluster; before a `"` the backslashes are raw bytes.
#[test]
fn percent_counts_backslashes_as_nvim_on_invalid_utf8() {
    let p = |b: &[u8], cur: usize| percent(b, cur);
    // A backslash before a lone continuation byte does not escape the bracket after it.
    assert_eq!(p(b"( \\\x80) )", 0), Some(4));
    assert_eq!(p(b"( \\\\\x80) )", 0), Some(5));
    assert_eq!(p(b"( \\\\\\\x80) )", 0), Some(6));
    assert_eq!(p(b"( \\\x80\x80\x80\x80) )", 0), Some(7));
    // Nor does it add to the backslash right before the bracket: one backslash, escaped.
    assert_eq!(p(b"( \\\x80\\) )", 0), Some(7));
    assert_eq!(p(b"( \\\\\x80\\) )", 0), Some(8));
    assert_eq!(p(b"( \x80\\) )", 0), Some(6));
    assert_eq!(p(b"( \x80\\) )", 6), Some(0));
    assert_eq!(p(b"( \\\x80) )", 6), None);
    assert_eq!(p(b"( \\\x80( )", 6), Some(4));
    // A cut or lone lead byte is a cell of its own too.
    assert_eq!(p(b"( \\\xe4\x80) )", 0), Some(5));
    assert_eq!(p(b"( \\\xe4) )", 0), Some(4));
    assert_eq!(p(b"( \xe4\\) )", 0), Some(6));
    // Quotes: the backslashes before a `"` are raw bytes, whatever stands around them.
    assert_eq!(p(b"(a \"\x80)\" b)", 0), Some(9));
    assert_eq!(p(b"(a \"\xc3\\\"\" b)", 0), Some(10));
    assert_eq!(p(b"(a \"\xc3\\\"\" b)", 10), Some(0));
    assert_eq!(p(b"(a \"\\\x80\" ) b)", 0), Some(8));
    // The starting bracket's escape is counted the same way.
    assert_eq!(p(b"\\\x80\\( ) \\)", 3), Some(8));
    assert_eq!(p(b"\\\x80( ( ) )", 2), Some(8));
    // A combining mark after a backslash is part of it (one cluster): it escapes the bracket.
    assert_eq!(p("( \\\u{301}) )".as_bytes(), 0), Some(7));
    assert_eq!(p("( \\\u{301}\u{301}) )".as_bytes(), 0), Some(9));
    assert_eq!(p("( \\\u{301}) )".as_bytes(), 7), Some(0));
    assert_eq!(p("(a \"\\\u{301}\" ) b)".as_bytes(), 0), Some(9));
    assert_eq!(p("( \\\u{e9}) )".as_bytes(), 0), Some(5));
}
