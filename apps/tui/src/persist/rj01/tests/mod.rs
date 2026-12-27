pub(super) mod compat;

use super::*;
use ruse_core::text::pos::Revision;
use ruse_core::text::undo::MonotonicSeq;

pub(crate) fn header(base: Base) -> Header {
    Header {
        owner: Owner {
            pid: 42,
            host: b"host".to_vec(),
            start_ms: 7,
        },
        path: b"/tmp/f.txt".to_vec(),
        format: FileFormat::default(),
        created_ms: 9,
        base,
    }
}

fn entry(base: u64, forward: Vec<Edit>, before: &[u8]) -> ChangeEntry {
    let forward = EditList::new(forward).unwrap();
    let inverse = forward.inverse(before);
    ChangeEntry {
        base_revision: Revision(base),
        result_revision: Revision(base + 1),
        origin: TransactionOrigin::UserInput,
        group_hint: GroupHint::Continue,
        forward: forward.into(),
        inverse: inverse.into(),
        kind: ChangeKind::Fresh {
            node: MonotonicSeq(base + 1),
            parent: MonotonicSeq(base),
        },
        cause: None,
    }
}

/// Header + Checkpoint "abc\n" + two edits + a Marker; returns the journal and the record offsets.
fn sample() -> (Vec<u8>, Vec<usize>) {
    let mut j = Vec::new();
    let mut ends = Vec::new();
    encode_header(&mut j, &header(Base::Checkpoint)).unwrap();
    ends.push(j.len());
    encode_checkpoint(&mut j, 0, 1, b"abc\n").unwrap();
    ends.push(j.len());
    let meta = |seq| EditMeta {
        seq,
        timestamp_ms: 1000 + seq,
    };
    encode_edit(
        &mut j,
        meta(1),
        &entry(1, vec![Edit::insert(BytePos(0), "x")], b"abc\n"),
    )
    .unwrap();
    ends.push(j.len());
    encode_edit(
        &mut j,
        meta(2),
        &entry(2, vec![Edit::delete(BytePos(3), 1)], b"xabc\n"),
    )
    .unwrap();
    ends.push(j.len());
    encode_marker(&mut j, 5000).unwrap();
    ends.push(j.len());
    (j, ends)
}

/// A change's cause (RFC-0040 R6) is session-local and never persisted (D-081): an edit record is the
/// same bytes whatever cause the entry carries, so the RJ01 format is unchanged by #949.
#[test]
fn an_edit_record_does_not_carry_the_cause() {
    let plain = entry(1, vec![Edit::insert(BytePos(0), "x")], b"abc\n");
    let mut caused = plain.clone();
    let mut seq = ruse_core::CauseSeq::new();
    let _ = seq.next_cause();
    caused.cause = Some(seq.next_cause());
    let meta = EditMeta {
        seq: 1,
        timestamp_ms: 1001,
    };
    let (mut a, mut b) = (Vec::new(), Vec::new());
    encode_edit(&mut a, meta, &plain).unwrap();
    encode_edit(&mut b, meta, &caused).unwrap();
    assert_eq!(a, b);
}

/// The gap buffer applies edit lists exactly as `EditList::apply_to` does.
#[test]
fn the_gap_buffer_applies_like_apply_to() {
    let mut want = b"0123456789".to_vec();
    let mut g = Gap::new(want.clone());
    let lists = [
        vec![
            Edit::insert(BytePos(10), "end"),
            Edit::insert(BytePos(0), "start"),
        ],
        vec![
            Edit::replace(BytePos(3), 4, "MID"),
            Edit::delete(BytePos(12), 2),
        ],
        vec![Edit::insert(BytePos(1), "x".repeat(300))],
        vec![Edit::delete(BytePos(0), 5)],
    ];
    for l in lists {
        let l = EditList::new(l).unwrap();
        assert!(l.check_bounds(g.len()).is_ok());
        want = l.apply_to(&want);
        g.apply(&l);
        assert_eq!(g.len(), want.len());
    }
    assert_eq!(g.into_vec(), want);
}

#[test]
fn crc32c_matches_the_check_value() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
}

#[test]
fn records_round_trip_and_replay() {
    let (j, ends) = sample();
    let r = replay(&j, None);
    assert_eq!(r.text.as_deref(), Some(&b"xab\n"[..]));
    assert_eq!(r.changes, 2);
    assert_eq!(r.last_marker_ms, Some(5000));
    // An unchanged undo step (an empty `Fresh` edit) after them is no change to count (#2515).
    let mut j2 = j.clone();
    encode_edit(
        &mut j2,
        EditMeta {
            seq: 3,
            timestamp_ms: 1003,
        },
        &entry(3, vec![], b"xab\n"),
    )
    .unwrap();
    let r2 = replay(&j2, None);
    assert_eq!(r2.changes, 2);
    assert_eq!(r2.text.as_deref(), Some(&b"xab\n"[..]));
    assert_eq!(r.last_change_ms, Some(1002));
    assert!(!r.lost_tail);
    assert_eq!(r.last_good, j.len());
    assert_eq!(r.header, Some(header(Base::Checkpoint)));
    // Every record decodes to what was written; the edit keeps its inverse.
    let (rec, _) = read_record(&j, ends[1]).unwrap();
    let Record::Edit(e) = rec else {
        panic!("{rec:?}")
    };
    assert_eq!(e.inverse.apply_to(&e.forward.apply_to(b"abc\n")), b"abc\n");
    assert_eq!(e.meta.seq, 1);
    assert_eq!(e.origin, TransactionOrigin::UserInput);
}

#[test]
fn meta_records_round_trip() {
    let mut j = Vec::new();
    encode_header(&mut j, &header(Base::Checkpoint)).unwrap();
    encode_checkpoint(&mut j, 0, 1, b"t").unwrap();
    let crlf = FileFormat {
        eol: Eol::Crlf,
        bom: true,
        final_newline: false,
        eof: false,
        binary: false,
        encoding: Default::default(),
    };
    let save = Meta::SavePoint {
        saved_node: 3,
        len: 1,
        sha256: sha256(b"t"),
    };
    for m in [
        save.clone(),
        Meta::Format(crlf),
        Meta::Rename(b"/new".to_vec()),
    ] {
        let at = j.len();
        encode_meta(&mut j, &m).unwrap();
        assert_eq!(read_record(&j, at).unwrap().0, Record::Meta(m));
    }
    let r = replay(&j, None);
    assert_eq!(r.format, Some(crlf));
    assert_eq!(r.saved, Some(save));
    assert_eq!(r.header.unwrap().path, b"/new");
    assert_eq!(r.text.as_deref(), Some(&b"t"[..]));
}

/// The torn-write guarantee at every byte: cutting the last record anywhere replays the record before.
#[test]
fn a_torn_last_record_at_every_offset_replays_the_prefix() {
    let (j, ends) = sample();
    let (before, last) = (ends[2], ends[3]); // the second edit
    let mut j = j[..last].to_vec();
    for cut in before..last {
        let r = replay(&j[..cut], None);
        assert_eq!(r.text.as_deref(), Some(&b"xabc\n"[..]), "cut at {cut}");
        assert_eq!(r.last_good, before, "cut at {cut}");
        assert_eq!(r.lost_tail, cut > before, "cut at {cut}");
    }
    j.truncate(last);
    assert_eq!(replay(&j, None).text.as_deref(), Some(&b"xab\n"[..]));
}

#[test]
fn a_corrupt_middle_record_stops_replay_there() {
    let (mut j, ends) = sample();
    j[ends[1] + HEAD + 3] ^= 0x40; // inside the first edit's payload
    let r = replay(&j, None);
    assert_eq!(r.text.as_deref(), Some(&b"abc\n"[..]));
    assert!(r.lost_tail);
    assert_eq!(r.last_good, ends[1]);
    assert_eq!(
        r.last_marker_ms, None,
        "nothing after the bad record is read"
    );
}

fn set_version(j: &mut [u8], at: usize, ver: u16) {
    j[at + 4..at + 6].copy_from_slice(&ver.to_le_bytes());
    let crc = crc32c(&j[at..at + 12]);
    j[at + 12..at + 16].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn an_unknown_major_version_stops_replay() {
    let (mut j, ends) = sample();
    set_version(&mut j, 0, 2 << 8);
    let r = replay(&j, None);
    assert_eq!(r.unreplayable, Some(Unreplayable::NewerMajor(2)));
    assert_eq!(r.text, None);
    // Mid-stream, replay stops at that record and keeps the prefix.
    let (mut j, _) = sample();
    set_version(&mut j, ends[2], 2 << 8);
    let r = replay(&j, None);
    assert_eq!(r.text.as_deref(), Some(&b"xabc\n"[..]));
    assert!(r.lost_tail);
}

/// A newer minor version appends payload fields; this reader skips them, and skips a kind it does not
/// know. In the current minor, trailing payload is corruption.
#[test]
fn a_newer_minor_version_with_extra_payload_is_read() {
    let mut j = Vec::new();
    encode_header(&mut j, &header(Base::Checkpoint)).unwrap();
    encode_checkpoint(&mut j, 0, 1, b"base").unwrap();
    let mark = j.len();
    // A Marker with 4 extra payload bytes, then a record of an unknown kind 9.
    frame(&mut j, Kind::Marker, |o| {
        put_u64(o, 77);
        o.extend_from_slice(b"more");
    })
    .unwrap();
    let unknown = j.len();
    frame(&mut j, Kind::Marker, |o| o.extend_from_slice(b"new kind")).unwrap();
    j[unknown + 6] = 9;
    set_version(&mut j, unknown, SCHEMA + 1); // header CRC recomputed over the new kind too
    let current = replay(&j, None);
    assert!(current.lost_tail, "extra payload in this minor is corrupt");
    assert_eq!(current.last_good, mark);
    set_version(&mut j, mark, SCHEMA + 1);
    let r = replay(&j, None);
    assert!(!r.lost_tail, "{r:?}");
    assert_eq!(r.last_marker_ms, Some(77));
    assert_eq!(r.last_good, j.len());
    assert_eq!(r.text.as_deref(), Some(&b"base"[..]));
}

/// `'fileformat'` mac with `'endoffile'` and `'binary'`: everything the 1.0 format byte could not say.
fn mac_eof_binary() -> FileFormat {
    FileFormat {
        eol: Eol::Cr,
        bom: false,
        final_newline: false,
        eof: true,
        binary: true,
        encoding: Default::default(),
    }
}

/// The record at `at` re-framed as schema 1.0 wrote it: `drop` appended payload bytes removed, the
/// length, version and both CRCs recomputed.
fn as_v10(j: &[u8], at: usize, drop: usize) -> Vec<u8> {
    as_version(j, at, drop, 0x0100)
}

/// The bytes 1.1 and 1.2 append to a Header or Meta-format payload of the default encoding: the
/// `format_ext` byte and the empty `enc` name.
const V11_FORMAT: usize = 1 + 4;
const V12_FORMAT: usize = 4;

/// [`as_v10`] for schema `ver`.
fn as_version(j: &[u8], at: usize, drop: usize, ver: u16) -> Vec<u8> {
    let len = le32(&j[at + 8..at + 12]) as usize;
    let payload = &j[at + HEAD..at + HEAD + len - drop];
    let mut h = j[at..at + HEAD].to_vec();
    h[4..6].copy_from_slice(&ver.to_le_bytes());
    h[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    let crc = crc32c(&h[..12]);
    h[12..16].copy_from_slice(&crc.to_le_bytes());
    h.extend_from_slice(payload);
    h.extend_from_slice(&crc32c(payload).to_le_bytes());
    h.extend_from_slice(&END_MAGIC);
    h
}

#[test]
fn schema_1_1_keeps_endoffile_binary_mac_and_a_reload_origin() {
    // #1286, #1326: what 1.0 dropped on recovery now comes back.
    let mut j = Vec::new();
    let mut h = header(Base::Checkpoint);
    h.format = mac_eof_binary();
    encode_header(&mut j, &h).unwrap();
    encode_checkpoint(&mut j, 0, 1, b"abc\r").unwrap();
    let meta_at = j.len();
    encode_meta(&mut j, &Meta::Format(mac_eof_binary())).unwrap();
    let edit_at = j.len();
    let mut e = entry(1, vec![Edit::insert(BytePos(0), "x")], b"abc\r");
    e.origin = TransactionOrigin::Reload;
    encode_edit(
        &mut j,
        EditMeta {
            seq: 1,
            timestamp_ms: 1,
        },
        &e,
    )
    .unwrap();
    assert_eq!(read_record(&j, 0).unwrap().0, Record::Header(h));
    assert_eq!(
        read_record(&j, meta_at).unwrap().0,
        Record::Meta(Meta::Format(mac_eof_binary()))
    );
    let Record::Edit(rec) = read_record(&j, edit_at).unwrap().0 else {
        panic!()
    };
    assert_eq!(rec.origin, TransactionOrigin::Reload);
    let r = replay(&j, None);
    assert_eq!(r.format, Some(mac_eof_binary()));
    assert_eq!(r.text.as_deref(), Some(&b"xabc\r"[..]));
}

#[test]
fn a_1_0_record_reads_with_the_1_0_defaults() {
    // A journal an older ruse wrote: no format extension, no full origin.
    let mut j = Vec::new();
    let mut h = header(Base::Checkpoint);
    h.format = mac_eof_binary();
    encode_header(&mut j, &h).unwrap();
    let v10 = as_v10(&j, 0, V11_FORMAT);
    let Record::Header(old) = read_record(&v10, 0).unwrap().0 else {
        panic!()
    };
    let lf = FileFormat {
        eol: Eol::Lf,
        bom: false,
        final_newline: false,
        eof: false,
        binary: false,
        encoding: Default::default(),
    };
    assert_eq!(old.format, lf, "1.0 drops endoffile, binary and mac");
    let mut e = entry(1, vec![Edit::insert(BytePos(0), "x")], b"a");
    e.origin = TransactionOrigin::Reload;
    let mut ej = Vec::new();
    encode_edit(
        &mut ej,
        EditMeta {
            seq: 1,
            timestamp_ms: 1,
        },
        &e,
    )
    .unwrap();
    let Record::Edit(old) = read_record(&as_v10(&ej, 0, 1), 0).unwrap().0 else {
        panic!()
    };
    assert_eq!(
        old.origin,
        TransactionOrigin::UserInput,
        "1.0 had no reload origin"
    );
}

#[test]
fn a_1_1_record_is_the_1_0_record_plus_appended_bytes() {
    // Every 1.1 record kind that gained a field, with the field removed, is a valid record that reads
    // with the 1.0 meaning; with it, a 1.0 reader skips it as a newer minor's
    // (a_newer_minor_version_with_extra_payload_is_read). So 1.1 changes no 1.0 byte (INV-ADDITIVE).
    let lf = FileFormat {
        eol: Eol::Lf,
        bom: false,
        final_newline: false,
        eof: false,
        binary: false,
        encoding: Default::default(),
    };
    let disk = Base::Disk {
        len: 9,
        sha256: sha256(b"disk text"),
    };
    for base in [Base::Checkpoint, disk] {
        let mut h = header(base);
        h.format = mac_eof_binary();
        let mut j = Vec::new();
        encode_header(&mut j, &h).unwrap();
        let Record::Header(old) = read_record(&as_v10(&j, 0, V11_FORMAT), 0).unwrap().0 else {
            panic!()
        };
        assert_eq!((old.format, old.base), (lf, base));
    }
    let mut j = Vec::new();
    encode_meta(&mut j, &Meta::Format(mac_eof_binary())).unwrap();
    assert_eq!(
        read_record(&as_v10(&j, 0, V11_FORMAT), 0).unwrap().0,
        Record::Meta(Meta::Format(lf))
    );
    // An origin this build does not know (a newer minor's) falls back to the 1.0 byte.
    let mut e = entry(1, vec![Edit::insert(BytePos(0), "x")], b"a");
    e.origin = TransactionOrigin::Macro;
    let mut j = Vec::new();
    encode_edit(
        &mut j,
        EditMeta {
            seq: 1,
            timestamp_ms: 1,
        },
        &e,
    )
    .unwrap();
    let len = le32(&j[8..12]) as usize;
    j[HEAD + len - 1] = 200;
    let crc = crc32c(&j[HEAD..HEAD + len]);
    j[HEAD + len..HEAD + len + 4].copy_from_slice(&crc.to_le_bytes());
    let Record::Edit(rec) = read_record(&j, 0).unwrap().0 else {
        panic!()
    };
    assert_eq!(rec.origin, TransactionOrigin::Macro);
}

#[test]
fn a_1_0_reader_still_replays_a_1_1_record() {
    // The 1.0 fields of a 1.1 record say only what 1.0 can: the nearest origin, LF for mac. A 1.0
    // reader skips the appended bytes as a newer minor's (a_newer_minor_version_with_extra_payload_is_read).
    assert_eq!(
        origin_u8_v10(TransactionOrigin::Reload),
        origin_u8(TransactionOrigin::UserInput)
    );
    assert_eq!(
        format_bits(mac_eof_binary()) & 1,
        0,
        "mac is not CRLF in the 1.0 byte"
    );
    for o in [
        TransactionOrigin::UserInput,
        TransactionOrigin::Macro,
        TransactionOrigin::Plugin,
        TransactionOrigin::Lsp,
        TransactionOrigin::AiAgent,
        TransactionOrigin::RemotePeer,
    ] {
        assert_eq!(origin_u8_v10(o), origin_u8(o), "{o:?} keeps its 1.0 code");
    }
}

fn in_encoding(name: &str) -> FileFormat {
    FileFormat {
        encoding: FileEncoding::from_name(name).unwrap(),
        ..mac_eof_binary()
    }
}

/// RFC-0025 §7: the Header and a format Meta carry the encoding's canonical name, and replay gives the
/// last one recorded, which a recovery restores.
#[test]
fn schema_1_2_records_the_encoding() {
    let mut j = Vec::new();
    let mut h = header(Base::Checkpoint);
    h.format = in_encoding("latin1");
    encode_header(&mut j, &h).unwrap();
    encode_checkpoint(&mut j, 0, 1, "café\n".as_bytes()).unwrap();
    assert_eq!(read_record(&j, 0).unwrap().0, Record::Header(h));
    assert_eq!(replay(&j, None).format, Some(in_encoding("latin1")));
    let at = j.len();
    encode_meta(&mut j, &Meta::Format(in_encoding("UTF16LE"))).unwrap();
    let (rec, _) = read_record(&j, at).unwrap();
    assert_eq!(rec, Record::Meta(Meta::Format(in_encoding("utf-16le"))));
    let r = replay(&j, None);
    assert_eq!(r.format.unwrap().encoding.name(), "utf-16le");
    assert_eq!(r.text.as_deref(), Some("café\n".as_bytes()));
    // The field is the name after `format_ext`: length, then the bytes.
    let len = le32(&j[at + 8..at + 12]) as usize;
    assert_eq!(
        &j[at + HEAD + len - 12..at + HEAD + len],
        b"\x08\0\0\0utf-16le"
    );
}

/// A 1.0 or 1.1 record has no encoding: it reads as the default, UTF-8 with invalid bytes kept, which
/// is what those builds read and wrote, so the recovered buffer writes back the same bytes.
#[test]
fn a_1_1_record_reads_with_the_default_encoding() {
    for base in [
        Base::Checkpoint,
        Base::Disk {
            len: 4,
            sha256: sha256(b"disk"),
        },
    ] {
        let mut h = header(base);
        h.format = in_encoding("latin1");
        let mut j = Vec::new();
        encode_header(&mut j, &h).unwrap();
        let v11 = as_version(&j, 0, 4 + "latin1".len(), 0x0101);
        let Record::Header(old) = read_record(&v11, 0).unwrap().0 else {
            panic!()
        };
        assert_eq!((old.format, old.base), (mac_eof_binary(), base));
    }
    let mut j = Vec::new();
    encode_meta(&mut j, &Meta::Format(in_encoding("sjis"))).unwrap();
    assert_eq!(
        read_record(&as_version(&j, 0, 4 + "sjis".len(), 0x0101), 0)
            .unwrap()
            .0,
        Record::Meta(Meta::Format(mac_eof_binary()))
    );
}

/// 1.2 changes no 1.1 byte (INV-ADDITIVE): a 1.2 record of the default encoding is the 1.1 record plus
/// an empty name, and a whole journal re-framed as 1.1 or 1.0 replays to the same text.
#[test]
fn a_1_2_record_is_the_1_1_record_plus_appended_bytes() {
    let mut j = Vec::new();
    encode_header(&mut j, &header(Base::Checkpoint)).unwrap();
    let len = le32(&j[8..12]) as usize;
    assert_eq!(&j[HEAD + len - V12_FORMAT..HEAD + len], &[0u8; 4]);
    let v11 = as_version(&j, 0, V12_FORMAT, 0x0101);
    assert_eq!(
        read_record(&v11, 0).unwrap().0,
        Record::Header(header(Base::Checkpoint))
    );
    // A 1.1 reader skips the field as a newer minor's: this build reading it as minor+1 does the same.
    let mut newer = j.clone();
    set_version(&mut newer, 0, SCHEMA + 1);
    assert_eq!(
        read_record(&newer, 0).unwrap().0,
        Record::Header(header(Base::Checkpoint))
    );

    // Old journals recover byte-exact: every record of the sample re-framed by the older writer.
    let (j, ends) = sample();
    let starts: Vec<usize> = std::iter::once(0).chain(ends.iter().copied()).collect();
    for (ver, header_drop, edit_drop) in [(0x0101u16, V12_FORMAT, 0), (0x0100, V11_FORMAT, 1)] {
        let mut old = Vec::new();
        for w in starts.windows(2) {
            let drop = match w[0] {
                0 => header_drop,
                at if j[at + 6] == Kind::Edit as u8 => edit_drop,
                _ => 0,
            };
            old.extend_from_slice(&as_version(&j, w[0], drop, ver));
        }
        let r = replay(&old, None);
        assert_eq!(r.text.as_deref(), Some(&b"xab\n"[..]), "{ver:#x}");
        assert!(!r.lost_tail, "{ver:#x}");
        assert_eq!(r.format.unwrap().encoding, FileEncoding::default());
    }
}

/// An encoding name this build does not have (a newer build's) fails its record: a Header so, and the
/// journal is not offered; a Meta so, and replay stops before it. Nothing is recovered to be written in
/// another encoding.
#[test]
fn an_unknown_encoding_name_fails_its_record() {
    let mut j = Vec::new();
    frame(&mut j, Kind::Meta, |o| {
        o.push(1);
        o.push(format_bits(FileFormat::default()));
        o.push(0);
        put_bytes(o, b"klingon");
    })
    .unwrap();
    assert_eq!(read_record(&j, 0).unwrap_err(), Stop::Corrupt);
    let (mut s, ends) = sample();
    s.truncate(ends[1]); // the Header and the Checkpoint
    s.extend_from_slice(&j);
    let r = replay(&s, None);
    assert_eq!(r.text.as_deref(), Some(&b"abc\n"[..]));
    assert!(r.lost_tail);
    assert_eq!(r.format, Some(FileFormat::default()));
}

#[test]
fn a_disk_base_replays_onto_the_matching_disk_text_only() {
    let disk = b"large disk text\n";
    let mut j = Vec::new();
    encode_header(
        &mut j,
        &header(Base::Disk {
            len: disk.len() as u64,
            sha256: sha256(disk),
        }),
    )
    .unwrap();
    let e = entry(1, vec![Edit::insert(BytePos(0), "+")], disk);
    encode_edit(
        &mut j,
        EditMeta {
            seq: 1,
            timestamp_ms: 1,
        },
        &e,
    )
    .unwrap();
    let r = replay(&j, Some(disk));
    assert_eq!(r.text.as_deref(), Some(&b"+large disk text\n"[..]));
    // A changed disk file refuses: no text, and the edit count to report.
    let r = replay(&j, Some(b"large disk TEXT\n"));
    assert_eq!(r.text, None);
    assert_eq!(
        r.unreplayable,
        Some(Unreplayable::DiskChanged { changes: 1 })
    );
    assert_eq!(replay(&j, None).text, None);
}

#[test]
fn junk_and_empty_journals_give_nothing() {
    assert_eq!(replay(b"", None).text, None);
    assert!(!replay(b"", None).lost_tail);
    let r = replay(&[0u8; 64], None);
    assert_eq!((r.text, r.lost_tail), (None, true));
    // An edit with no base, or a record before the Header, is not replayed.
    let (j, ends) = sample();
    assert_eq!(replay(&j[ends[0]..], None).text, None);
}

/// A crafted length never allocates: a Checkpoint whose text length exceeds its payload is corrupt, and
/// a header claiming a payload larger than the file is a torn tail.
#[test]
fn crafted_lengths_are_refused_before_allocating() {
    let mut j = Vec::new();
    encode_header(&mut j, &header(Base::Checkpoint)).unwrap();
    let at = j.len();
    encode_checkpoint(&mut j, 0, 0, b"x").unwrap();
    // Claim an 8 EiB checkpoint text inside an intact record: the length check refuses it.
    let text_len_at = at + HEAD + 16;
    j[text_len_at..text_len_at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    let pl = u32::from_le_bytes(j[at + 8..at + 12].try_into().unwrap()) as usize;
    let crc = crc32c(&j[at + HEAD..at + HEAD + pl]);
    j[at + HEAD + pl..at + HEAD + pl + 4].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(read_record(&j, at).unwrap_err(), Stop::Corrupt);
    let mut h = j[..HEAD].to_vec();
    h[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    let crc = crc32c(&h[..12]);
    h[12..16].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(read_record(&h, 0).unwrap_err(), Stop::Torn);
}

#[test]
fn an_edit_count_the_payload_cannot_hold_is_refused() {
    let mut j = Vec::new();
    frame(&mut j, Kind::Edit, |o| {
        for _ in 0..3 {
            put_u64(o, 1);
        }
        o.extend_from_slice(&[0, 0]);
        put_u64(o, 1);
        o.push(1);
        put_u64(o, 1);
        put_u32(o, u32::MAX); // four billion edits in a few bytes
    })
    .unwrap();
    assert_eq!(read_record(&j, 0).unwrap_err(), Stop::Corrupt);
}

mod fuzz {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(crate::test_cases(256))]

        /// Arbitrary bytes, and any single flipped byte of a real journal, never panic replay, and a
        /// flipped journal replays one of the texts the journal passed through, or none.
        #[test]
        fn replay_never_panics_and_never_invents_text(
            raw in proptest::collection::vec(any::<u8>(), 0..256),
            at in any::<proptest::sample::Index>(),
            xor in 1u8..=255,
        ) {
            let _ = replay(&raw, Some(&raw));
            let mut j = MAGIC.to_vec();
            j.extend_from_slice(&raw);
            let _ = replay(&j, None);
            let (mut j, _) = sample();
            let i = at.index(j.len());
            j[i] ^= xor;
            let got = replay(&j, None).text;
            let ok = [None, Some(&b"abc\n"[..]), Some(&b"xabc\n"[..]), Some(&b"xab\n"[..])];
            prop_assert!(ok.contains(&got.as_deref()), "{:?}", got);
        }
    }
}
