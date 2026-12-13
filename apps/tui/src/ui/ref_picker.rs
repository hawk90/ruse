//! The LSP references picker overlay (F-014): list every reference the language server returned for the
//! symbol under the cursor, filter by a typed path/position/text query, and on Enter jump to the selected
//! location. A [`Picker`]`<(uri, line, character)>` whose payload is the raw LSP location; the accept
//! action (open-or-focus the file, then place the cursor) lives in `app::session`, reusing the goto path.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::ui::picker::{PickItem, Picker};

/// The largest file read from disk for a row's source line (#1019). A larger file's rows show no text.
const MAX_PREVIEW_FILE: u64 = 8 << 20;

/// The most characters of a source line a row keeps (#1019): a row is one screen line, and a minified
/// file's line can be megabytes long.
pub(crate) const MAX_PREVIEW_CHARS: usize = 200;

/// The source lines of one file a picker asked for: line number (0-based) → its preview text.
pub(crate) type Lines = HashMap<u32, String>;

/// Open a references picker over the LSP `Location`s (`(uri, line, character)`, LSP 0-based). Each row
/// shows `relpath:line:col: text` (1-based, human-facing), relativized to `root` when possible, where
/// `text` is the source line at the location, as nvim's `vim.lsp.buf.references()` gives each quickfix
/// entry the line as its text (#1019). The payload is the raw location so the caller can jump there.
/// Preserves the server's order (usually by file/position). A location whose URI is not a local file
/// (#1936) is left out: it cannot be jumped to.
///
/// The lines are gathered per file in one walk: `buffer_lines(path, wanted)` gives the `wanted` lines
/// (ascending) of the buffer holding `path` (see [`pick_lines`]), or `None` when no buffer holds it; the
/// file on disk is read then, and its bytes are dropped before the next file. Only the picked lines,
/// each at most [`MAX_PREVIEW_CHARS`] characters, outlive the walk.
pub(crate) fn open(
    locs: Vec<(String, u32, u32)>,
    root: &Path,
    mut buffer_lines: impl FnMut(&Path, &[u32]) -> Option<Lines>,
) -> Picker<(String, u32, u32)> {
    // Pass 1: the local locations, and the lines each file is asked for.
    let mut wanted: HashMap<PathBuf, BTreeSet<u32>> = HashMap::new();
    let located: Vec<(PathBuf, String, u32, u32)> = locs
        .into_iter()
        .filter_map(|(uri, line, col)| {
            let path = crate::lsp::uri_to_path(&uri)?;
            wanted.entry(path.clone()).or_default().insert(line);
            Some((path, uri, line, col))
        })
        .collect();
    // Pass 2: each file once, from its buffer or else from disk.
    let texts: HashMap<PathBuf, Lines> = wanted
        .into_iter()
        .map(|(path, lines)| {
            let lines: Vec<u32> = lines.into_iter().collect();
            let picked = buffer_lines(&path, &lines)
                .or_else(|| read_bounded(&path).map(|bytes| pick_lines(&bytes, &lines)))
                .unwrap_or_default();
            (path, picked)
        })
        .collect();
    let items = located
        .into_iter()
        .map(|(path, uri, line, col)| {
            let rel = path
                .strip_prefix(root)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| path.display().to_string());
            // Widened before the +1: a server may send any `u32`, and `u32::MAX + 1` would overflow (#1924).
            let mut display = format!("{}:{}:{}", rel, u64::from(line) + 1, u64::from(col) + 1);
            if let Some(text) = texts.get(&path).and_then(|t| t.get(&line)) {
                display.push_str(": ");
                display.push_str(text);
            }
            PickItem {
                search: display.clone(),
                display,
                payload: (uri, line, col),
            }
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

/// The preview text of each line in `wanted` (0-based, ascending) of `bytes`, in one walk that stops
/// after the last one wanted. A line past the end, or one with nothing to show, is left out.
pub(crate) fn pick_lines(bytes: &[u8], wanted: &[u32]) -> Lines {
    let mut out = Lines::new();
    let mut want = wanted.iter().copied().peekable();
    for (n, raw) in bytes.split(|&b| b == b'\n').enumerate() {
        let Some(&next) = want.peek() else {
            break;
        };
        if u32::try_from(n).ok() != Some(next) {
            continue;
        }
        want.next();
        if let Some(text) = preview(raw) {
            out.insert(next, text);
        }
    }
    out
}

/// One line's preview: without its `\r` and leading spaces and tabs (the quickfix window's `skipwhite`),
/// every control character shown as a space so the row stays one row, cut at [`MAX_PREVIEW_CHARS`].
/// `None` when nothing is left.
fn preview(raw: &[u8]) -> Option<String> {
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let start = raw
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(raw.len());
    // Only the bytes that can make the kept characters are decoded (a UTF-8 char is at most 4 bytes).
    let raw = &raw[start..raw.len().min(start + 4 * MAX_PREVIEW_CHARS)];
    let text: String = String::from_utf8_lossy(raw)
        .chars()
        .take(MAX_PREVIEW_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    (!text.is_empty()).then_some(text)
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
        let p = open(locs, root, |_, _| None);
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
        let rows: Vec<String> = open(locs, root, |_, _| None)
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
        let p = open(vec![(uri.clone(), u32::MAX, u32::MAX)], root, |_, _| None);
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
        // Only the leading spaces and tabs go; a trailing blank and a no-break space stay, and the escape
        // and the inner tab show as spaces.
        let buffer = "\t unsaved\x1b text\tend\u{a0} \n".as_bytes();
        let rows: Vec<String> = open(locs, dir, |p, lines| {
            (p == open_buf).then(|| pick_lines(buffer, lines))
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
                "open.rs:1:1: unsaved  text end\u{a0} ",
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
            |p, lines| {
                let text: &[u8] = if p.ends_with("a.rs") {
                    b"alpha"
                } else {
                    b"beta"
                };
                Some(pick_lines(text, lines))
            },
        );
        for c in "beta".chars() {
            p.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let rows: Vec<String> = p.rows().into_iter().map(|(r, _)| r).collect();
        assert_eq!(rows, vec!["b.rs:1:1: beta".to_string()]);
    }

    /// #1019, review: many references into one file ask for its lines once, in one walk, and keep only
    /// those lines, each cut at `MAX_PREVIEW_CHARS`, not the file.
    #[test]
    fn many_references_in_one_file_take_one_walk() {
        let mut text = String::new();
        for n in 0..20_000 {
            text.push_str(&format!("line {n}\n"));
        }
        // A minified line far longer than a row.
        text.push_str(&"x".repeat(1 << 20));
        text.push('\n');
        let uri = "file:///p/big.rs".to_string();
        let mut locs: Vec<_> = (0..20_000u32).rev().map(|n| (uri.clone(), n, 0)).collect();
        locs.push((uri.clone(), 20_000, 0));
        let mut calls = Vec::new();
        let p = open(locs, Path::new("/p"), |path, lines| {
            calls.push((
                path.to_path_buf(),
                lines.len(),
                lines.windows(2).all(|w| w[0] < w[1]),
            ));
            Some(pick_lines(text.as_bytes(), lines))
        });
        assert_eq!(calls, vec![(PathBuf::from("/p/big.rs"), 20_001, true)]);
        let rows: Vec<String> = p.rows().into_iter().map(|(r, _)| r).collect();
        assert_eq!(rows.len(), 20_001);
        assert_eq!(rows[0], "big.rs:20000:1: line 19999");
        assert_eq!(rows[19_999], "big.rs:1:1: line 0");
        let long = &rows[20_000];
        assert_eq!(
            long.strip_prefix("big.rs:20001:1: ")
                .map(|t| t.chars().count()),
            Some(MAX_PREVIEW_CHARS)
        );
    }

    /// `pick_lines` walks once and stops after the last line wanted; a line past the end is left out.
    #[test]
    fn pick_lines_takes_only_the_lines_wanted() {
        let lines = pick_lines(b"a\n  b\n\nc", &[1, 2, 3, 7]);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[&1], "b");
        assert_eq!(lines[&3], "c");
    }
}
