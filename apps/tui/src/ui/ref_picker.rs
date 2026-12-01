//! The LSP references picker overlay (F-014): list every reference the language server returned for the
//! symbol under the cursor, filter by a typed path/position query, and on Enter jump to the selected
//! location. A [`Picker`]`<(uri, line, character)>` whose payload is the raw LSP location; the accept
//! action (open-or-focus the file, then place the cursor) lives in `app::session`, reusing the goto path.

use std::path::Path;

use crate::ui::picker::{PickItem, Picker};

/// Open a references picker over the LSP `Location`s (`(uri, line, character)`, LSP 0-based). Each row
/// shows `relpath:line:col` (1-based, human-facing), relativized to `root` when possible; the payload is
/// the raw location so the caller can jump there. Preserves the server's order (usually by file/position).
/// A location whose URI is not a local file (#1936) is left out: it cannot be jumped to.
pub(crate) fn open(locs: Vec<(String, u32, u32)>, root: &Path) -> Picker<(String, u32, u32)> {
    let items = locs
        .into_iter()
        .filter_map(|(uri, line, col)| {
            let path = crate::lsp::uri_to_path(&uri)?;
            let rel = path
                .strip_prefix(root)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| path.display().to_string());
            // Widened before the +1: a server may send any `u32`, and `u32::MAX + 1` would overflow (#1924).
            let display = format!("{}:{}:{}", rel, u64::from(line) + 1, u64::from(col) + 1);
            Some(PickItem {
                search: display.clone(),
                display,
                payload: (uri, line, col),
            })
        })
        .collect();
    Picker::new(items)
}

#[cfg(test)]
mod ref_picker_tests {
    use super::*;

    #[test]
    fn rows_are_relative_one_based_positions() {
        let root = Path::new("/home/u/proj");
        let locs = vec![
            ("file:///home/u/proj/src/a.rs".to_string(), 0, 0),
            ("file:///home/u/proj/src/b.rs".to_string(), 41, 8),
        ];
        let p = open(locs, root);
        let rows: Vec<String> = p.rows().into_iter().map(|(r, _)| r).collect();
        assert_eq!(rows[0], "src/a.rs:1:1");
        assert_eq!(rows[1], "src/b.rs:42:9");
        // The payload keeps the raw LSP 0-based location for the jump.
        assert_eq!(
            p.selected(),
            Some(&("file:///home/u/proj/src/a.rs".to_string(), 0, 0))
        );
    }

    /// #1936: a location that is not a local file is left out of the picker, so it cannot be opened.
    #[test]
    fn non_local_locations_are_left_out() {
        let root = Path::new("/home/u/proj");
        let locs = vec![
            ("file://host/home/u/proj/a.rs".to_string(), 0, 0),
            ("http://a/b".to_string(), 0, 0),
            ("src/rel.rs".to_string(), 0, 0),
            ("file:///home/u/proj/src/b.rs".to_string(), 1, 2),
        ];
        let rows: Vec<String> = open(locs, root)
            .rows()
            .into_iter()
            .map(|(r, _)| r)
            .collect();
        assert_eq!(rows, vec!["src/b.rs:2:3".to_string()]);
    }

    /// #1924: the largest `u32` line and column a server can send build a row (1-based, one past
    /// `u32::MAX`) without overflowing, and the payload keeps the raw values.
    #[test]
    fn u32_max_line_and_column_build_a_row() {
        let root = Path::new("/home/u/proj");
        let uri = "file:///home/u/proj/a.rs".to_string();
        let p = open(vec![(uri.clone(), u32::MAX, u32::MAX)], root);
        let rows: Vec<String> = p.rows().into_iter().map(|(r, _)| r).collect();
        assert_eq!(rows, vec!["a.rs:4294967296:4294967296".to_string()]);
        assert_eq!(p.selected(), Some(&(uri, u32::MAX, u32::MAX)));
    }
}
