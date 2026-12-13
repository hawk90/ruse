//! The LSP references picker overlay (F-014): list every reference the language server returned for the
//! symbol under the cursor, filter by a typed path/position/text query, and on Enter jump to the selected
//! location. A [`Picker`]`<(uri, line, character)>` whose payload is the raw LSP location; the accept
//! action (open-or-focus the file, then place the cursor) lives in `app::session`, reusing the goto path.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::ui::picker::{PickItem, Picker};

/// The largest file read from disk for a row's source line (#1019). A larger file's rows show no text.
const MAX_PREVIEW_FILE: u64 = 8 << 20;

/// Open a references picker over the LSP `Location`s (`(uri, line, character)`, LSP 0-based). Each row
/// shows `relpath:line:col: text` (1-based, human-facing), relativized to `root` when possible, where
/// `text` is the source line at the location, as nvim's `vim.lsp.buf.references()` gives each quickfix
/// entry the line as its text (#1019). The line comes from `buffer_text` (the bytes of the buffer holding
/// the file, when one is open), else from the file on disk; leading blanks are dropped as the quickfix
/// window drops them. The payload is the raw location so the caller can jump there. Preserves the
/// server's order (usually by file/position). A location whose URI is not a local file (#1936) is left
/// out: it cannot be jumped to.
pub(crate) fn open(
    locs: Vec<(String, u32, u32)>,
    root: &Path,
    mut buffer_text: impl FnMut(&Path) -> Option<Vec<u8>>,
) -> Picker<(String, u32, u32)> {
    // Each file is read once, however many references it holds.
    let mut texts: HashMap<PathBuf, Option<Vec<u8>>> = HashMap::new();
    let items = locs
        .into_iter()
        .filter_map(|(uri, line, col)| {
            let path = crate::lsp::uri_to_path(&uri)?;
            let rel = path
                .strip_prefix(root)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| path.display().to_string());
            // Widened before the +1: a server may send any `u32`, and `u32::MAX + 1` would overflow (#1924).
            let mut display = format!("{}:{}:{}", rel, u64::from(line) + 1, u64::from(col) + 1);
            let bytes = texts
                .entry(path.clone())
                .or_insert_with(|| buffer_text(&path).or_else(|| read_bounded(&path)));
            if let Some(text) = bytes.as_deref().and_then(|b| source_line(b, line)) {
                display.push_str(": ");
                display.push_str(&text);
            }
            Some(PickItem {
                search: display.clone(),
                display,
                payload: (uri, line, col),
            })
        })
        .collect();
    Picker::new(items)
}

/// The text of `path` for a preview: a regular file of at most [`MAX_PREVIEW_FILE`] bytes. A FIFO, a
/// device or a directory is never read (a FIFO would block the editor), nor a file that cannot be.
fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_PREVIEW_FILE {
        return None;
    }
    let mut bytes = Vec::new();
    // `take` bounds a file that grew since the `metadata` call.
    std::fs::File::open(path)
        .ok()?
        .take(MAX_PREVIEW_FILE)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

/// Line `line` (0-based) of `bytes`, without its line break and leading blanks, every control character
/// shown as a space so a row stays one row. `None` past the end, or when nothing is left.
fn source_line(bytes: &[u8], line: u32) -> Option<String> {
    let raw = bytes
        .split(|&b| b == b'\n')
        .nth(usize::try_from(line).ok()?)?;
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let text: String = String::from_utf8_lossy(raw)
        .trim_start()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_string())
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
        let p = open(locs, root, |_| None);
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
        let rows: Vec<String> = open(locs, root, |_| None)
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
        let p = open(vec![(uri.clone(), u32::MAX, u32::MAX)], root, |_| None);
        let rows: Vec<String> = p.rows().into_iter().map(|(r, _)| r).collect();
        assert_eq!(rows, vec!["a.rs:4294967296:4294967296".to_string()]);
        assert_eq!(p.selected(), Some(&(uri, u32::MAX, u32::MAX)));
    }

    /// #1019: each row carries the source line at the location, from the open buffer when there is one,
    /// else from the file on disk, with its leading blanks dropped (nvim's quickfix text). A line past
    /// the end, a blank line, and a file that cannot be read show the position alone.
    #[test]
    fn rows_carry_the_source_line() {
        let tmp = crate::TestDir::new("ref-preview");
        let dir: &Path = &tmp;
        std::fs::create_dir(dir.join("sub")).unwrap();
        let disk = dir.join("disk.rs");
        std::fs::write(&disk, "fn a() {}\r\n    let x = a();\r\n\n").unwrap();
        let open_buf = dir.join("open.rs");
        // The buffer's text wins over the file's.
        std::fs::write(&open_buf, "on disk\n").unwrap();
        let uri = |p: &Path| format!("file://{}", p.display());
        let locs = vec![
            (uri(&disk), 1, 12),
            (uri(&disk), 0, 3),
            (uri(&disk), 2, 0),
            (uri(&disk), 9, 0),
            (uri(&open_buf), 0, 0),
            (uri(&dir.join("missing.rs")), 0, 0),
            // A directory is not read.
            (uri(&dir.join("sub")), 0, 0),
        ];
        let rows: Vec<String> = open(locs, dir, |p| {
            (p == open_buf).then(|| b"\tunsaved\x1b text\n".to_vec())
        })
        .rows()
        .into_iter()
        .map(|(r, _)| r)
        .collect();
        assert_eq!(
            rows,
            vec![
                "disk.rs:2:13: let x = a();",
                "disk.rs:1:4: fn a() {}",
                "disk.rs:3:1",
                "disk.rs:10:1",
                "open.rs:1:1: unsaved  text",
                "missing.rs:1:1",
                "sub:1:1",
            ]
        );
    }

    /// #1019: the query filters on the line text too.
    #[test]
    fn the_query_matches_the_source_line() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut p = open(
            vec![
                ("file:///p/a.rs".to_string(), 0, 0),
                ("file:///p/b.rs".to_string(), 0, 0),
            ],
            Path::new("/p"),
            |p| {
                Some(if p.ends_with("a.rs") {
                    b"alpha".to_vec()
                } else {
                    b"beta".to_vec()
                })
            },
        );
        for c in "beta".chars() {
            p.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let rows: Vec<String> = p.rows().into_iter().map(|(r, _)| r).collect();
        assert_eq!(rows, vec!["b.rs:1:1: beta".to_string()]);
    }
}
