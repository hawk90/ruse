//! The `[I` / `]I` listing rows: the buffer lines that contain the keyword under the cursor (`:help [I`),
//! shown through the pager below the file's name, as nvim prints them (RFC-0027 §4.3).
//!
//! Each row mirrors nvim v0.12.4's `[I` columns: `{idx:>3}: {lnum:>4} {text}` — the 1-based position in
//! the LIST, a colon, the 1-based line number, then the line text verbatim (indentation preserved).

/// Render one `[I` row: `{idx:>3}: {lnum:>4} {text}` (verified byte-for-byte against nvim v0.12.4). `idx`
/// is the 1-based position in the displayed list; `lnum` is the buffer line number; `text` is verbatim.
fn row(idx: usize, lnum: usize, text: &str) -> String {
    format!("{idx:>3}: {lnum:>4} {text}")
}

/// The rows for `(line_number, line_text)` matches (already resolved and ordered by the frontend via
/// `ruse_core::keyword_list`).
pub(crate) fn rows(matches: &[(usize, String)]) -> impl Iterator<Item = String> + '_ {
    matches
        .iter()
        .enumerate()
        .map(|(i, (lnum, text))| row(i + 1, *lnum, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_matches_nvim_column_layout() {
        // nvim `[I` prints `  1:    1 alpha foo beta` — idx right-aligned width 3, `: `, lnum width 4, ` `.
        assert_eq!(row(1, 1, "alpha foo beta"), "  1:    1 alpha foo beta");
        // Indentation of the matched line is preserved verbatim.
        assert_eq!(
            row(2, 2, "    indented foo here"),
            "  2:    2     indented foo here"
        );
        assert_eq!(row(4, 5, "theta foo iota"), "  4:    5 theta foo iota");
    }

    #[test]
    fn rows_number_each_match_in_list_order() {
        let got: Vec<String> = rows(&[(1, "foo a1".into()), (3, "foo c3".into())]).collect();
        assert_eq!(got, ["  1:    1 foo a1", "  2:    3 foo c3"]);
    }
}
