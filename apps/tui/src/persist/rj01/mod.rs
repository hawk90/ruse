//! The `RJ01` recovery-journal record format (RFC-0023 §2, D-064): encoding and replay, pure over bytes.
//!
//! A journal is a stream of self-describing records, each checksummed on its own so a torn tail is
//! detected and the intact prefix still replays:
//!
//! ```text
//! magic "RJ01" | schema_ver u16 | kind u8 | flags u8 | payload_len u32 | header_crc u32   (16 bytes)
//! payload (payload_len bytes)
//! payload_crc u32 | end_magic "rj01"                                                     (8 bytes)
//! ```
//!
//! All integers are little-endian. `header_crc` is CRC32C of the 12 bytes before it, `payload_crc` CRC32C of
//! the payload. `schema_ver` is `major << 8 | minor`: a newer minor only appends payload fields, which a
//! reader skips; a newer major stops replay at that record (INV-ADDITIVE). The first record is always a
//! [`Header`]; its base is either a [`Checkpoint`] record that follows, or a [`Base::Disk`] (the length and
//! SHA-256 of the disk text, for documents over [`LARGE_FILE`]). [`replay`] is the design doc's defensive
//! forward pass: it stops at the first bad record and never skips past one.
//!
//! Payloads (lengths are `u32` unless named `u64`):
//!
//! * Header: `pid u32`, `host bytes`, `start_ms u64`, `path bytes`, `format u8` ([`format_bits`]),
//!   `created_ms u64`, `base u8` (0 = a Checkpoint follows, 1 = disk: `len u64`, `sha256 [32]`);
//!   since 1.1 `format_ext u8` ([`format_ext_bits`]), since 1.2 `enc bytes` (the encoding's canonical name,
//!   RFC-0025 §7; empty for UTF-8 with invalid bytes kept, the only encoding before 1.2).
//! * Checkpoint: `node u64`, `revision u64`, `text` (`u64` length + bytes).
//! * Edit: `seq u64`, `base_revision u64`, `result_revision u64`, `origin u8`, `group_hint u8`,
//!   `timestamp_ms u64`, `kind u8` (0 = fresh: `node u64`, `parent u64`; 1 = navigate: `to_node u64`), then
//!   the forward and the inverse edit lists, each `count u32` and per edit `pos u64`, `del u64`, `ins bytes`;
//!   since 1.1 `origin_full u8`, the origin including values 1.0 has no code for (`origin` then holds the
//!   nearest 1.0 one).
//! * Meta: `tag u8`: 0 = save point (`saved_node u64`, `len u64`, `sha256 [32]`), 1 = file format
//!   (`format u8`, since 1.1 then `format_ext u8`, since 1.2 then `enc bytes`), 2 = rename (`path bytes`).
//! * Marker: `time_ms u64`, written after each fsync.

use std::io;

use ruse_core::text::change_log::{ChangeEntry, ChangeKind};
use ruse_core::text::edit::{Edit, EditList};
use ruse_core::text::transaction::{GroupHint, TransactionOrigin};
use ruse_core::BytePos;

use super::codec::FileEncoding;
use super::crc32;
use super::encoding::{Eol, FileFormat};

pub const MAGIC: [u8; 4] = *b"RJ01";
pub const END_MAGIC: [u8; 4] = *b"rj01";
pub const SCHEMA_MAJOR: u8 = 1;
/// 1.1 (#1286, #1326) appends the format extension byte to Header and Meta-format payloads and the full
/// origin to Edit payloads; a 1.0 record has neither, and reads with the 1.0 defaults. 1.2 (#1292, RFC-0025
/// §7) appends the encoding's name to Header and Meta-format payloads; an older record has none, which is
/// the default encoding.
pub const SCHEMA_MINOR: u8 = 2;
/// The `schema_ver` this build writes.
pub const SCHEMA: u16 = (SCHEMA_MAJOR as u16) << 8 | SCHEMA_MINOR as u16;
/// The fixed record header and trailer sizes.
pub const HEAD: usize = 16;
pub const TRAIL: usize = 8;
/// A document larger than this is journaled against its disk text ([`Base::Disk`]) instead of a full
/// Checkpoint (RFC-0023 §5, D-005's threshold).
pub const LARGE_FILE: usize = 32 << 20;

/// Record kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Header = 1,
    Checkpoint = 2,
    Edit = 3,
    Meta = 4,
    Marker = 5,
}

impl Kind {
    fn from_u8(b: u8) -> Option<Kind> {
        Some(match b {
            1 => Kind::Header,
            2 => Kind::Checkpoint,
            3 => Kind::Edit,
            4 => Kind::Meta,
            5 => Kind::Marker,
            _ => return None,
        })
    }
}

/// Who wrote a journal: enough to tell a live second editor from a crash (#1193, RFC-0023 §7).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Owner {
    pub pid: u32,
    pub host: Vec<u8>,
    /// The writing process's start, Unix milliseconds (as the process measured it at startup).
    pub start_ms: u64,
}

/// What the edit records of a journal apply to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Base {
    /// A Checkpoint record follows the Header.
    Checkpoint,
    /// The disk file's text, decoded with the Header's format: its length and SHA-256.
    Disk { len: u64, sha256: [u8; 32] },
}

/// The first record of every journal.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Header {
    pub owner: Owner,
    /// The document's canonical absolute path (raw OS bytes); empty for an unnamed buffer.
    pub path: Vec<u8>,
    pub format: FileFormat,
    pub created_ms: u64,
    pub base: Base,
}

/// A Meta record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Meta {
    SavePoint {
        saved_node: u64,
        len: u64,
        sha256: [u8; 32],
    },
    Format(FileFormat),
    Rename(Vec<u8>),
}

/// The edit-record metadata the writer adds to a drained [`ChangeEntry`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EditMeta {
    /// The writer's own record sequence number (authoritative order).
    pub seq: u64,
    /// Wall clock, Unix milliseconds: display only, never used for ordering.
    pub timestamp_ms: u64,
}

/// One decoded Edit record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EditRecord {
    pub meta: EditMeta,
    pub base_revision: u64,
    pub result_revision: u64,
    pub origin: TransactionOrigin,
    pub group_hint: GroupHint,
    pub kind: ChangeKind,
    pub forward: EditList,
    pub inverse: EditList,
}

/// CRC32C (Castagnoli), its table built at compile time ([`crc32`]). Not cryptography: it detects torn
/// and corrupt records.
pub fn crc32c(bytes: &[u8]) -> u32 {
    static TABLE: [u32; 256] = crc32::table(crc32::CASTAGNOLI);
    crc32::finish(crc32::update(&TABLE, crc32::INIT, bytes))
}

/// The one-byte encoding of a [`FileFormat`]: bit 0 CRLF, bit 1 BOM, bit 2 final newline.
pub fn format_bits(f: FileFormat) -> u8 {
    u8::from(f.eol == Eol::Crlf) | u8::from(f.bom) << 1 | u8::from(f.final_newline) << 2
}

/// The 1.1 format extension byte (#1286): bit 0 `'endoffile'`, bit 1 `'binary'`, bit 2 `'fileformat'` mac.
/// The 1.0 byte cannot say mac, so [`format_bits`] writes it as LF there and a 1.0 reader gets unix.
pub fn format_ext_bits(f: FileFormat) -> u8 {
    u8::from(f.eof) | u8::from(f.binary) << 1 | u8::from(f.eol == Eol::Cr) << 2
}

/// A [`FileFormat`] from its 1.0 byte and, when the record has one, its 1.1 extension byte and 1.2 encoding.
/// Without the extension (a 1.0 record) `'endoffile'` and `'binary'` are off and the EOL is LF or CRLF;
/// without the encoding (1.0, 1.1) it is the default, which is what those builds read and wrote.
fn format_from_bits(b: u8, ext: Option<u8>, encoding: FileEncoding) -> FileFormat {
    let ext = ext.unwrap_or(0);
    FileFormat {
        eol: if ext & 4 != 0 {
            Eol::Cr
        } else if b & 1 != 0 {
            Eol::Crlf
        } else {
            Eol::Lf
        },
        bom: b & 2 != 0,
        final_newline: b & 4 != 0,
        eof: ext & 1 != 0,
        binary: ext & 2 != 0,
        encoding,
    }
}

/// The 1.2 encoding field after a format: absent in an older record (the default encoding). A name this
/// build does not have fails the record (`None`), so a journal of a newer build never recovers a buffer
/// that would then be written in another encoding.
fn decode_encoding(c: &mut Cursor) -> Option<FileEncoding> {
    match c.optional_bytes() {
        None => Some(FileEncoding::default()),
        Some(name) => FileEncoding::from_canonical(name?),
    }
}

fn origin_u8(o: TransactionOrigin) -> u8 {
    match o {
        TransactionOrigin::UserInput => 0,
        TransactionOrigin::Macro => 1,
        TransactionOrigin::Plugin => 2,
        TransactionOrigin::Lsp => 3,
        TransactionOrigin::AiAgent => 4,
        TransactionOrigin::RemotePeer => 5,
        TransactionOrigin::Reload => 6,
    }
}

/// The 1.0 `origin` byte: an origin 1.0 has no code for is written as the nearest one, so a 1.0 reader
/// still replays the record. A reload is a change the user did not type, but it is not a plugin's either;
/// 1.0 had only user input for it (#1326).
fn origin_u8_v10(o: TransactionOrigin) -> u8 {
    match o {
        TransactionOrigin::Reload => origin_u8(TransactionOrigin::UserInput),
        o => origin_u8(o),
    }
}

fn origin_from(b: u8) -> Option<TransactionOrigin> {
    Some(match b {
        0 => TransactionOrigin::UserInput,
        1 => TransactionOrigin::Macro,
        2 => TransactionOrigin::Plugin,
        3 => TransactionOrigin::Lsp,
        4 => TransactionOrigin::AiAgent,
        5 => TransactionOrigin::RemotePeer,
        6 => TransactionOrigin::Reload,
        _ => return None,
    })
}

fn hint_u8(h: GroupHint) -> u8 {
    match h {
        GroupHint::Continue => 0,
        GroupHint::BreakBefore => 1,
        GroupHint::JoinPrev => 2,
    }
}

fn hint_from(b: u8) -> Option<GroupHint> {
    Some(match b {
        0 => GroupHint::Continue,
        1 => GroupHint::BreakBefore,
        2 => GroupHint::JoinPrev,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------------------
// Encoding

/// Appends one framed record to `out`: the payload is written in place by `body`, then the length and both
/// CRCs are filled in, so a large Checkpoint is copied once. A payload past `u32::MAX` bytes is refused and
/// `out` is left as it was (RFC-0023 §2).
fn frame(out: &mut Vec<u8>, kind: Kind, body: impl FnOnce(&mut Vec<u8>)) -> io::Result<()> {
    let start = out.len();
    out.extend_from_slice(&[0u8; HEAD]);
    body(out);
    let Ok(len) = u32::try_from(out.len() - start - HEAD) else {
        let len = out.len() - start - HEAD;
        out.truncate(start);
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("a journal record of {len} bytes is too large (4 GiB at most)"),
        ));
    };
    let h = &mut out[start..start + HEAD];
    h[..4].copy_from_slice(&MAGIC);
    h[4..6].copy_from_slice(&SCHEMA.to_le_bytes());
    h[6] = kind as u8;
    h[7] = 0;
    h[8..12].copy_from_slice(&len.to_le_bytes());
    let hcrc = crc32c(&h[..12]);
    h[12..16].copy_from_slice(&hcrc.to_le_bytes());
    let pcrc = crc32c(&out[start + HEAD..]);
    out.extend_from_slice(&pcrc.to_le_bytes());
    out.extend_from_slice(&END_MAGIC);
    Ok(())
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// A `u32`-length-prefixed byte string. The frame's own bound refuses a record this would overflow.
fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, u32::try_from(b.len()).unwrap_or(u32::MAX));
    out.extend_from_slice(b);
}

fn put_list(out: &mut Vec<u8>, list: &EditList) {
    put_u32(out, u32::try_from(list.edits().len()).unwrap_or(u32::MAX));
    for e in list.edits() {
        put_u64(out, e.pos.0 as u64);
        put_u64(out, e.del as u64);
        put_bytes(out, &e.ins);
    }
}

pub fn encode_header(out: &mut Vec<u8>, h: &Header) -> io::Result<()> {
    frame(out, Kind::Header, |o| {
        put_u32(o, h.owner.pid);
        put_bytes(o, &h.owner.host);
        put_u64(o, h.owner.start_ms);
        put_bytes(o, &h.path);
        o.push(format_bits(h.format));
        put_u64(o, h.created_ms);
        match h.base {
            Base::Checkpoint => o.push(0),
            Base::Disk { len, sha256 } => {
                o.push(1);
                put_u64(o, len);
                o.extend_from_slice(&sha256);
            }
        }
        o.push(format_ext_bits(h.format));
        put_bytes(o, h.format.encoding.name().as_bytes());
    })
}

pub fn encode_checkpoint(
    out: &mut Vec<u8>,
    node: u64,
    revision: u64,
    text: &[u8],
) -> io::Result<()> {
    frame(out, Kind::Checkpoint, |o| {
        put_u64(o, node);
        put_u64(o, revision);
        put_u64(o, text.len() as u64);
        o.extend_from_slice(text);
    })
}

/// One drained change as an Edit record.
pub fn encode_edit(out: &mut Vec<u8>, meta: EditMeta, e: &ChangeEntry) -> io::Result<()> {
    frame(out, Kind::Edit, |o| {
        put_u64(o, meta.seq);
        put_u64(o, e.base_revision.0);
        put_u64(o, e.result_revision.0);
        o.push(origin_u8_v10(e.origin));
        o.push(hint_u8(e.group_hint));
        put_u64(o, meta.timestamp_ms);
        match e.kind {
            ChangeKind::Fresh { node, parent } => {
                o.push(0);
                put_u64(o, node.0);
                put_u64(o, parent.0);
            }
            ChangeKind::Navigate { to_node } => {
                o.push(1);
                put_u64(o, to_node.0);
            }
        }
        put_list(o, &e.forward);
        put_list(o, &e.inverse);
        o.push(origin_u8(e.origin));
    })
}

pub fn encode_meta(out: &mut Vec<u8>, m: &Meta) -> io::Result<()> {
    frame(out, Kind::Meta, |o| match m {
        Meta::SavePoint {
            saved_node,
            len,
            sha256,
        } => {
            o.push(0);
            put_u64(o, *saved_node);
            put_u64(o, *len);
            o.extend_from_slice(sha256);
        }
        Meta::Format(f) => {
            o.push(1);
            o.push(format_bits(*f));
            o.push(format_ext_bits(*f));
            put_bytes(o, f.encoding.name().as_bytes());
        }
        Meta::Rename(p) => {
            o.push(2);
            put_bytes(o, p);
        }
    })
}

pub fn encode_marker(out: &mut Vec<u8>, time_ms: u64) -> io::Result<()> {
    frame(out, Kind::Marker, |o| put_u64(o, time_ms))
}

// ---------------------------------------------------------------------------------------------------------
// Decoding

fn le32(b: &[u8]) -> u32 {
    let mut a = [0u8; 4];
    a.copy_from_slice(&b[..4]);
    u32::from_le_bytes(a)
}

fn le64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_le_bytes(a)
}

/// A bounds-checked cursor over one payload: every read checks the remaining bytes first, so a crafted
/// length never allocates or reads past the record (RFC-0023 Security impact).
struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.i.checked_add(n)?;
        let s = self.b.get(self.i..end)?;
        self.i = end;
        Some(s)
    }
    /// A field a newer minor appended: `None` at the end of the payload (an older record), else the byte.
    fn optional_u8(&mut self) -> Option<u8> {
        if self.rest() == 0 {
            None
        } else {
            self.u8()
        }
    }

    /// A byte string a newer minor appended: `None` at the end of the payload, else `Some` of the field,
    /// itself `None` when it does not fit.
    fn optional_bytes(&mut self) -> Option<Option<&'a [u8]>> {
        if self.rest() == 0 {
            None
        } else {
            Some(self.bytes())
        }
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(le32)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8).map(le64)
    }
    fn usize64(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn sha(&mut self) -> Option<[u8; 32]> {
        self.take(32).map(|s| {
            let mut a = [0u8; 32];
            a.copy_from_slice(s);
            a
        })
    }
    fn rest(&self) -> usize {
        self.b.len() - self.i
    }
    fn list(&mut self) -> Option<EditList> {
        let n = self.u32()? as usize;
        // Each edit takes at least 20 bytes (two u64 and a u32 length), so a count the payload cannot hold
        // is refused before anything is reserved.
        if n > self.rest() / 20 {
            return None;
        }
        let mut edits = Vec::with_capacity(n);
        for _ in 0..n {
            let pos = self.usize64()?;
            let del = self.usize64()?;
            let ins = self.bytes()?.to_vec();
            edits.push(Edit::replace(BytePos(pos), del, ins));
        }
        EditList::new(edits).ok()
    }
}

fn decode_header(c: &mut Cursor) -> Option<Header> {
    let pid = c.u32()?;
    let host = c.bytes()?.to_vec();
    let start_ms = c.u64()?;
    let path = c.bytes()?.to_vec();
    let format = c.u8()?;
    let created_ms = c.u64()?;
    let base = match c.u8()? {
        0 => Base::Checkpoint,
        1 => Base::Disk {
            len: c.u64()?,
            sha256: c.sha()?,
        },
        _ => return None,
    };
    let ext = c.optional_u8();
    let format = format_from_bits(format, ext, decode_encoding(c)?);
    Some(Header {
        owner: Owner {
            pid,
            host,
            start_ms,
        },
        path,
        format,
        created_ms,
        base,
    })
}

fn decode_edit(c: &mut Cursor) -> Option<EditRecord> {
    let seq = c.u64()?;
    let base_revision = c.u64()?;
    let result_revision = c.u64()?;
    let origin = origin_from(c.u8()?)?;
    let group_hint = hint_from(c.u8()?)?;
    let timestamp_ms = c.u64()?;
    use ruse_core::text::undo::MonotonicSeq;
    let kind = match c.u8()? {
        0 => ChangeKind::Fresh {
            node: MonotonicSeq(c.u64()?),
            parent: MonotonicSeq(c.u64()?),
        },
        1 => ChangeKind::Navigate {
            to_node: MonotonicSeq(c.u64()?),
        },
        _ => return None,
    };
    let forward = c.list()?;
    let inverse = c.list()?;
    // 1.1: the full origin follows; a 1.0 record ends here and keeps its 1.0 origin. A code this build does
    // not know (a newer minor's origin) also falls back to the 1.0 byte, which holds the nearest one.
    let origin = c.optional_u8().and_then(origin_from).unwrap_or(origin);
    Some(EditRecord {
        meta: EditMeta { seq, timestamp_ms },
        base_revision,
        result_revision,
        origin,
        group_hint,
        kind,
        forward,
        inverse,
    })
}

fn decode_meta(c: &mut Cursor) -> Option<Meta> {
    Some(match c.u8()? {
        0 => Meta::SavePoint {
            saved_node: c.u64()?,
            len: c.u64()?,
            sha256: c.sha()?,
        },
        1 => {
            let b = c.u8()?;
            let ext = c.optional_u8();
            Meta::Format(format_from_bits(b, ext, decode_encoding(c)?))
        }
        2 => Meta::Rename(c.bytes()?.to_vec()),
        _ => return None,
    })
}

/// A decoded record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Record {
    Header(Header),
    Checkpoint {
        node: u64,
        revision: u64,
        text: Vec<u8>,
    },
    Edit(EditRecord),
    Meta(Meta),
    Marker {
        time_ms: u64,
    },
    /// A record of a newer minor version whose kind this build does not know: skipped.
    Skipped,
}

/// Why reading a record at some offset stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stop {
    /// Fewer bytes than a header, a payload or a trailer: a torn write.
    Torn,
    /// A magic, CRC, end magic or payload that does not decode: corruption.
    Corrupt,
    /// A record of a newer major schema version: not readable by this build.
    NewerMajor(u8),
}

/// Decode the record at `raw[at..]`, returning it and the offset after it.
pub fn read_record(raw: &[u8], at: usize) -> Result<(Record, usize), Stop> {
    let rest = &raw[at.min(raw.len())..];
    if rest.len() < HEAD {
        return Err(Stop::Torn);
    }
    let h = &rest[..HEAD];
    if h[..4] != MAGIC {
        return Err(Stop::Corrupt);
    }
    if crc32c(&h[..12]) != le32(&h[12..16]) {
        return Err(Stop::Corrupt);
    }
    let ver = u16::from_le_bytes([h[4], h[5]]);
    let (major, minor) = ((ver >> 8) as u8, ver as u8);
    if major != SCHEMA_MAJOR {
        return Err(Stop::NewerMajor(major));
    }
    let len = le32(&h[8..12]) as usize;
    let Some(end) = HEAD.checked_add(len).and_then(|e| e.checked_add(TRAIL)) else {
        return Err(Stop::Torn);
    };
    if rest.len() < end {
        return Err(Stop::Torn);
    }
    let payload = &rest[HEAD..HEAD + len];
    let trail = &rest[HEAD + len..end];
    if crc32c(payload) != le32(&trail[..4]) || trail[4..] != END_MAGIC {
        return Err(Stop::Corrupt);
    }
    let newer_minor = minor > SCHEMA_MINOR;
    let mut c = Cursor { b: payload, i: 0 };
    let rec = match Kind::from_u8(h[6]) {
        None if newer_minor => Some(Record::Skipped),
        None => None,
        Some(Kind::Header) => decode_header(&mut c).map(Record::Header),
        Some(Kind::Checkpoint) => (|| {
            let node = c.u64()?;
            let revision = c.u64()?;
            let n = c.usize64()?;
            Some(Record::Checkpoint {
                node,
                revision,
                text: c.take(n)?.to_vec(),
            })
        })(),
        Some(Kind::Edit) => decode_edit(&mut c).map(Record::Edit),
        Some(Kind::Meta) => decode_meta(&mut c).map(Record::Meta),
        Some(Kind::Marker) => c.u64().map(|time_ms| Record::Marker { time_ms }),
    };
    match rec {
        // Trailing payload is a newer minor's appended fields, skipped; in this minor it is corruption.
        Some(r) if c.rest() == 0 || newer_minor || matches!(r, Record::Skipped) => {
            Ok((r, at + end))
        }
        _ => Err(Stop::Corrupt),
    }
}

// ---------------------------------------------------------------------------------------------------------
// Replay

/// Why a journal's text cannot be rebuilt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unreplayable {
    /// The journal was written by a newer major schema version (it is kept for that version).
    NewerMajor(u8),
    /// A [`Base::Disk`] journal whose disk text is not the one it began from: `changes` edits cannot be
    /// replayed onto other text (RFC-0023 §5).
    DiskChanged { changes: usize },
}

/// The result of [`replay`].
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Replay {
    /// The journal's Header, when its first record is an intact one.
    pub header: Option<Header>,
    /// The rebuilt text at the last intact record; `None` when there is none to give.
    pub text: Option<Vec<u8>>,
    /// Set when the text cannot be rebuilt.
    pub unreplayable: Option<Unreplayable>,
    /// Edit records since the base (the last Checkpoint, or the disk text).
    pub changes: usize,
    /// The timestamp of the last replayed edit, Unix milliseconds.
    pub last_change_ms: Option<u64>,
    /// The time of the last Marker (fsync point): what the journal is "recovered up to".
    pub last_marker_ms: Option<u64>,
    /// Bytes followed the last intact record: a torn or corrupt tail was dropped.
    pub lost_tail: bool,
    /// The offset after the last intact record: where the next append must go (the safe truncation point).
    pub last_good: usize,
    /// The latest file format (the Header's, or a later Meta's).
    pub format: Option<FileFormat>,
    /// The latest save point recorded.
    pub saved: Option<Meta>,
}

/// The replay's text: a gap buffer, so an edit costs the distance from the previous one rather than a
/// copy of the whole text. Typing edits one place after another, so a long session replays in one pass.
struct Gap {
    buf: Vec<u8>,
    /// The gap is `buf[start..end]`.
    start: usize,
    end: usize,
}

impl Gap {
    fn new(text: Vec<u8>) -> Gap {
        let n = text.len();
        Gap {
            buf: text,
            start: n,
            end: n,
        }
    }

    fn len(&self) -> usize {
        self.buf.len() - (self.end - self.start)
    }

    /// Put the gap at text offset `at`.
    fn move_to(&mut self, at: usize) {
        if at < self.start {
            let n = self.start - at;
            self.buf.copy_within(at..self.start, self.end - n);
            self.start = at;
            self.end -= n;
        } else if at > self.start {
            let n = at - self.start;
            self.buf.copy_within(self.end..self.end + n, self.start);
            self.start += n;
            self.end += n;
        }
    }

    /// Make the gap at least `n` bytes wide (doubling the buffer, so growth is amortized).
    fn reserve(&mut self, n: usize) {
        let gap = self.end - self.start;
        if gap >= n {
            return;
        }
        let grow = (n - gap).max(self.buf.len()).max(64);
        let tail = self.buf.len() - self.end;
        self.buf.resize(self.buf.len() + grow, 0);
        let len = self.buf.len();
        self.buf.copy_within(self.end..self.end + tail, len - tail);
        self.end += grow;
    }

    /// Apply a checked, ascending edit list, last edit first so the earlier positions stay valid.
    fn apply(&mut self, list: &EditList) {
        for e in list.edits().iter().rev() {
            self.move_to(e.pos.0 + e.del);
            self.start -= e.del;
            self.reserve(e.ins.len());
            self.buf[self.start..self.start + e.ins.len()].copy_from_slice(&e.ins);
            self.start += e.ins.len();
        }
    }

    fn into_vec(mut self) -> Vec<u8> {
        self.buf.drain(self.start..self.end);
        self.buf
    }
}

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).into()
}

/// Replay a raw journal forward to its last intact record (design doc §2). `disk` is the document's disk
/// text decoded with the detected format; it is needed only by a [`Base::Disk`] journal, whose length and
/// hash it must match.
pub fn replay(raw: &[u8], disk: Option<&[u8]>) -> Replay {
    let mut r = Replay::default();
    let mut at = 0;
    let mut text: Option<Gap> = None;
    loop {
        if at >= raw.len() {
            break;
        }
        let (rec, next) = match read_record(raw, at) {
            Ok(x) => x,
            Err(Stop::NewerMajor(v)) if r.header.is_none() => {
                r.unreplayable = Some(Unreplayable::NewerMajor(v));
                break;
            }
            Err(_) => {
                r.lost_tail = true;
                break;
            }
        };
        let ok = match rec {
            Record::Header(h) if r.header.is_none() => {
                r.format = Some(h.format);
                if let Base::Disk { len, sha256: want } = h.base {
                    match disk {
                        Some(d) if d.len() as u64 == len && sha256(d) == want => {
                            text = Some(Gap::new(d.to_vec()));
                        }
                        _ => r.unreplayable = Some(Unreplayable::DiskChanged { changes: 0 }),
                    }
                }
                r.header = Some(h);
                true
            }
            // Anything before the Header, or a second Header, is not a journal this build wrote.
            _ if r.header.is_none() => false,
            Record::Header(_) => false,
            Record::Checkpoint { text: t, .. } => {
                text = Some(Gap::new(t));
                r.unreplayable = None;
                r.changes = 0;
                true
            }
            Record::Edit(e) => {
                // An operator's undo step that changed nothing (an empty `Fresh` edit, #2515) is no change
                // to count: the prompt says how many changes the text has.
                let unchanged = e.forward.is_empty() && matches!(e.kind, ChangeKind::Fresh { .. });
                r.changes += usize::from(!unchanged);
                r.last_change_ms = Some(e.meta.timestamp_ms);
                if let Some(Unreplayable::DiskChanged { changes }) = &mut r.unreplayable {
                    *changes += usize::from(!unchanged);
                    true
                } else if let Some(t) = text.as_mut() {
                    // An edit that does not fit the text is corruption, not something to apply.
                    if e.forward.check_bounds(t.len()).is_ok() {
                        t.apply(&e.forward);
                        true
                    } else {
                        false
                    }
                } else {
                    false // an edit with no base before it
                }
            }
            Record::Meta(m) => {
                match &m {
                    Meta::Format(f) => r.format = Some(*f),
                    Meta::SavePoint { .. } => r.saved = Some(m.clone()),
                    Meta::Rename(p) => {
                        if let Some(h) = r.header.as_mut() {
                            h.path.clone_from(p);
                        }
                    }
                }
                true
            }
            Record::Marker { time_ms } => {
                r.last_marker_ms = Some(time_ms);
                true
            }
            Record::Skipped => true,
        };
        if !ok {
            r.lost_tail = true;
            break;
        }
        at = next;
        r.last_good = at;
    }
    if r.unreplayable.is_none() {
        r.text = text.map(Gap::into_vec);
    }
    r
}

#[cfg(test)]
mod tests;
