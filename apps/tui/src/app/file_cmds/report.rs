//! The file messages: the write report (`"f.txt" [New] 3L, 6B written`) and the edit message, worded as
//! `'shortmess'` says.

use crate::app::dispatch::line_count;
use crate::app::messages::Msg;
use crate::app::shortmess::Shortmess;
use crate::persist;
use crate::persist::encoding::{Eol, FileFormat};

/// The Vim write report: `"f.txt" [New] 3L, 6B written` (`appended` for `:w >>`), with `[noeol]` when the
/// text has no final newline (ruse keeps a missing one, so it is never a silent surprise), worded as
/// `'shortmess'` says (`l`, `w`, `W`). A write in another encoding than UTF-8 starts with nvim's
/// `[converted]` (`"f" [converted][New][dos]`, probed for #1673). The size is [`Encoded::bytes`], the text
/// before the encoding conversion, as nvim counts it (#2843).
///
/// [`Encoded::bytes`]: crate::app::write_opts::Encoded::bytes
pub(crate) fn write_report(
    name: &str,
    new: bool,
    written: &crate::app::write_opts::Encoded,
    append: bool,
    fmt: FileFormat,
    shm: &Shortmess,
) -> String {
    let (source, bytes) = (&written.source[..], written.bytes);
    let mut tags = String::new();
    if !fmt.binary && !fmt.encoding.is_utf8() {
        tags.push_str("[converted]");
    }
    if new {
        tags.push_str("[New]");
    }
    // nvim counts the emptied buffer as no lines (`0L, 0B`), though it shows one empty line.
    let lines = if source.is_empty() {
        0
    } else {
        line_count(source)
    };
    file_message(name, &tags, written.noeol, "", fmt, lines, bytes, shm) + shm.write_verb(append)
}

/// The message for editing a file (nvim's `readfile`, probed with `'shortmess'` `-=F`): `"f.txt"
/// [readonly][noeol][converted][dos] 2L, 4B` for the `raw` bytes read into `buffer`, `note` being what the
/// read's encoding says (RFC-0025 §5, the order probed for #1673), `"g.txt" [New]` for a file that does not
/// exist yet. Under `F` (the default) there is none: the line is cleared.
#[allow(clippy::too_many_arguments)]
pub(crate) fn edit_message(
    name: &str,
    raw: &[u8],
    buffer: &[u8],
    fmt: FileFormat,
    new: bool,
    read_only: bool,
    note: persist::fenc::ReadNote,
    shm: &Shortmess,
) -> Msg {
    if shm.has('F') {
        return Msg::echo("");
    }
    let ro = shm.readonly_tag(read_only);
    // nvim's `readfile` gives it in place (`msg_scroll` off): `'shortmess'` `t` cuts it at its start first,
    // then `T` cuts what is left in its middle (#2579).
    if new {
        return Msg::echo(format!("\"{name}\" [New]")).in_place();
    }
    let lines = if raw.is_empty() {
        0
    } else {
        line_count(buffer)
    };
    let noeol = !fmt.binary && !fmt.final_newline;
    // nvim counts a converted file's bytes after the conversion, before the line endings are taken off
    // (`"f" [converted] 2 lines, 13 bytes` for Latin-1 `café\nnaïve\n`, probed for #1673); a BOM counts as
    // its bytes in the file.
    let bytes = if fmt.binary || fmt.encoding.is_utf8() {
        raw.len()
    } else {
        let bom = fmt.encoding.bom().filter(|b| fmt.bom && raw.starts_with(b));
        let skip = bom.map_or(0, <[u8]>::len);
        skip + fmt.encoding.text(&raw[skip..]).len()
    };
    Msg::echo(file_message(
        name,
        ro,
        noeol,
        &note.tag(),
        fmt,
        lines,
        bytes,
        shm,
    ))
    .in_place()
}

/// A file message without its verb: `"f.txt" [New][noeol][converted][dos] 3L, 12B`. `tags` go first
/// (`[New]`, `[readonly]`; a write's `[converted]`), then nvim's `[noeol]`, a read's encoding `note`
/// (`[converted]`, `[ILLEGAL BYTE in line N]`, …) and the fileformat (`msg_add_fileformat`), all after one
/// blank; a binary file has no fileformat. The size is worded as `'shortmess'` `l` says; no `'shortmess'`
/// flag shortens the encoding tags (nvim v0.12.6, probed).
#[allow(clippy::too_many_arguments)]
pub(super) fn file_message(
    name: &str,
    tags: &str,
    noeol: bool,
    note: &str,
    fmt: FileFormat,
    lines: usize,
    bytes: usize,
    shm: &Shortmess,
) -> String {
    let mut tags = tags.to_string();
    if noeol {
        tags.push_str("[noeol]");
    }
    tags.push_str(note);
    if !fmt.binary && fmt.eol != Eol::Lf {
        tags.push_str(&format!("[{}]", fmt.eol.name()));
    }
    let tags = if tags.is_empty() {
        tags
    } else {
        format!(" {tags}")
    };
    format!("\"{name}\"{tags} {}", shm.lines_bytes(lines, bytes))
}
