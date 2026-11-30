//! Which encoding a read uses (RFC-0025 §3, #1673): `'fileencodings'` tried in order, or one forced by
//! `++enc`, then `++bad`, and what the read message says about it (`[converted]`, `[ILLEGAL BYTE in line N]`,
//! `[CONVERSION ERROR in line N]`, `[NOT converted]`). Pure: no IO.

use super::codec::{Bad, FileEncoding, Unencodable};
use super::encoding::{Eol, FileFormat};

/// ruse's `'fileencodings'` (config `files.fileencodings`): a BOM, then UTF-8. A deliberate divergence from
/// nvim's `ucs-bom,utf-8,default,latin1` (RFC-0025 §3): a file that is neither reads as UTF-8 with its invalid
/// bytes kept, not as Latin-1 mojibake.
pub const DEFAULT_FENCS: &str = "ucs-bom,utf-8";

/// The encoding `'fileencodings'` `fencs` reads `raw` in: the first entry that decodes it exactly. `ucs-bom`
/// takes the encoding the file's BOM names, `utf-8` (and `default`, ruse's `'encoding'`) a valid UTF-8 file,
/// and any other name a file it decodes exactly (no undecodable byte, and the text encodes back to the file,
/// so an unmodified buffer writes back its bytes, F-008). An unknown name is skipped. When every entry
/// fails, the default (empty) encoding: UTF-8 with the invalid bytes kept.
#[must_use]
pub fn detect(raw: &[u8], fencs: &str) -> FileEncoding {
    for entry in fencs.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let found = match entry.to_ascii_lowercase().as_str() {
            "ucs-bom" => FileEncoding::sniff_bom(raw),
            "default" => FileEncoding::from_name("utf-8").ok(),
            _ => FileEncoding::from_name(entry).ok(),
        };
        let Some(enc) = found.filter(|e| !e.name().is_empty()) else {
            continue;
        };
        let body = match enc.bom() {
            Some(b) if raw.starts_with(b) => &raw[b.len()..],
            _ => raw,
        };
        let exact = if enc.is_utf8() {
            std::str::from_utf8(body).is_ok()
        } else {
            enc.decode_exact(body).is_some()
        };
        if exact {
            return enc;
        }
    }
    FileEncoding::default()
}

/// The names in `fencs` that are not encodings ruse has (a `:set fencs=` or config warning, RFC-0025 §2.2).
#[must_use]
pub fn unknown(fencs: &str) -> Vec<&str> {
    fencs
        .split(',')
        .map(str::trim)
        .filter(|e| {
            !e.is_empty()
                && !e.eq_ignore_ascii_case("ucs-bom")
                && !e.eq_ignore_ascii_case("default")
                && FileEncoding::from_name(e).is_err()
        })
        .collect()
}

/// What a read message says about the file's encoding, as nvim's (RFC-0025 §3.1, §5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadNote {
    /// UTF-8 that decoded cleanly, or `'binary'`: nothing.
    Plain,
    /// Another encoding: `[converted]`.
    Converted,
    /// UTF-8 with a byte that is not: `[ILLEGAL BYTE in line N]`.
    Illegal(usize),
    /// Another encoding with a sequence it cannot read exactly: `[converted][CONVERSION ERROR in line N]`.
    ConversionError(usize),
    /// A forced ISO-2022-JP read the file does not decode exactly in: read as it is, `[NOT converted]`.
    NotConverted,
}

impl ReadNote {
    /// The note as the read message shows it (nvim's spelling), empty for [`ReadNote::Plain`].
    #[must_use]
    pub fn tag(self) -> String {
        match self {
            ReadNote::Plain => String::new(),
            ReadNote::Converted => "[converted]".into(),
            ReadNote::Illegal(n) => format!("[ILLEGAL BYTE in line {n}]"),
            ReadNote::ConversionError(n) => format!("[converted][CONVERSION ERROR in line {n}]"),
            ReadNote::NotConverted => "[NOT converted]".into(),
        }
    }
}

/// How a file is read: the session's `'fileformats'`, `'fileformat'` and `'fileencodings'`, `ruse -b`, and
/// the command's `++enc` and `++bad`.
#[derive(Clone, Copy, Debug)]
pub struct ReadOpts<'a> {
    pub ffs: &'a str,
    pub ff: Eol,
    pub fencs: &'a str,
    pub binary: bool,
    /// `++enc=`: this encoding and no other, with only its own BOM.
    pub enc: Option<FileEncoding>,
    pub bad: Bad,
}

/// A file as a read gives it to a buffer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Read {
    pub fmt: FileFormat,
    /// The buffer's text (line-terminated, RFC-0024), with `++bad` applied.
    pub text: Vec<u8>,
    pub note: ReadNote,
    /// `++bad=drop` or `++bad={c}` changed bytes of the file: the buffer is made `'readonly'` (nvim), so a
    /// `:w` does not silently write the file without them.
    pub bad_changed: bool,
}

/// The shape of `raw` read under `o`, before a `++ff` / `++bin` adjusts it, and whether a forced encoding
/// had to be given up ([`ReadNote::NotConverted`]).
#[must_use]
pub fn format(raw: &[u8], o: &ReadOpts<'_>) -> (FileFormat, bool) {
    if o.binary {
        return (FileFormat::binary(raw), false);
    }
    let (enc, given_up) = match o.enc {
        Some(e) if !keeps_bytes(raw, e) => (FileEncoding::default(), true),
        Some(e) => (e, false),
        None => (detect(raw, o.fencs), false),
    };
    (FileFormat::detect_in(raw, o.ffs, o.ff, enc), given_up)
}

/// Whether `raw` read in `enc`, its undecodable bytes kept, encodes back to `raw` (F-008). It does not when
/// kept bytes run together into valid UTF-8, which a write then encodes as a character (an odd last byte of a
/// UTF-16 file, `E9 80 BB` kept by EUC-JP), or when a stateful encoding (ISO-2022-JP) has a sequence that does
/// not come back. Such a forced read is not converted at all (RFC-0025 §3.1, #1673).
fn keeps_bytes(raw: &[u8], enc: FileEncoding) -> bool {
    let body = match enc.bom() {
        Some(b) if raw.starts_with(b) => &raw[b.len()..],
        _ => raw,
    };
    let d = enc.decode(body);
    d.malformed.is_none() || enc.encode(&d.text).is_ok_and(|b| b.as_ref() == body)
}

/// Read `raw` under `o`: its shape (`adjust` applies `++ff` / `++bin`), its buffer text with `++bad` applied,
/// and the read message's note.
#[must_use]
pub fn read(raw: &[u8], o: &ReadOpts<'_>, adjust: impl FnOnce(FileFormat) -> FileFormat) -> Read {
    let (base, given_up) = format(raw, o);
    // A forced format (`++ff=`, `++bin`) reads the final newline anew (RFC-0024).
    let fmt = adjust(base).reading(raw);
    let note = match note(fmt, raw) {
        ReadNote::Plain | ReadNote::Illegal(_) if given_up => ReadNote::NotConverted,
        n => n,
    };
    // `++bad` applies to what a conversion could not decode: never under `'binary'` or to a file that was
    // not converted, whose bytes are kept as nvim keeps them.
    let bad_changed =
        o.bad != Bad::Keep && matches!(note, ReadNote::Illegal(_) | ReadNote::ConversionError(_));
    let text = if bad_changed {
        o.bad.apply(fmt.to_buffer(raw))
    } else {
        fmt.to_buffer(raw)
    };
    Read {
        fmt,
        text,
        note,
        bad_changed,
    }
}

/// What the read message says about `raw` read as `fmt`: the first line holding a byte the encoding could
/// not decode, counted in the decoded text.
#[must_use]
pub fn note(fmt: FileFormat, raw: &[u8]) -> ReadNote {
    if fmt.binary {
        return ReadNote::Plain;
    }
    let body = match fmt.encoding.bom() {
        Some(b) if fmt.bom && raw.starts_with(b) => &raw[b.len()..],
        _ => raw,
    };
    let converted = !fmt.encoding.is_utf8();
    match fmt.encoding.decode(body).malformed {
        None if converted => ReadNote::Converted,
        None => ReadNote::Plain,
        Some(at) => {
            let brk = if fmt.eol == Eol::Cr { b'\r' } else { b'\n' };
            let before = fmt.encoding.text(&body[..at]);
            let line = 1 + before.iter().filter(|&&b| b == brk).count();
            if converted {
                ReadNote::ConversionError(line)
            } else {
                ReadNote::Illegal(line)
            }
        }
    }
}

/// nvim's `E513` for a write whose text holds a character `'fenc'` cannot encode (RFC-0025 §4.1).
#[must_use]
pub fn e513(u: Unencodable) -> String {
    format!(
        "E513: Write error, conversion failed in line {} (make 'fenc' empty to override)",
        u.line
    )
}

#[cfg(test)]
mod tests;
