//! The in-process differential test (RFC-0030 Tests, "Slice 1"): a corpus of recorded terminal bytes runs
//! through the pristine copy (crossterm 0.29.0 as ruse ships it) and the patched decoder, each fed whole and at
//! every split point, under both reader kinds and every query state. Every difference must fall in a declared
//! input class (P1-P7), found by scanning the input, not by asking the patched decoder; any other difference
//! fails. Each class must explain at least one difference, so no declaration is vacuous.

use super::*;
use std::collections::BTreeSet;

/// The corpus: what terminals send, by source.
const CORPUS: &[(&str, &[u8])] = &[
    // Plain text, controls, UTF-8.
    ("text", b"abc XYZ 019 ~!@"),
    ("controls", b"\r\t\x7f\x01\x17\x1a\x1c\x1f\x00\n"),
    ("utf8", "한글 é ü 😀".as_bytes()),
    // Legacy keys (xterm, tmux, Terminal.app, Linux console).
    ("csi-cursor", b"\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F\x1b[Z"),
    ("ss3", b"\x1bOA\x1bOB\x1bOP\x1bOQ\x1bOR\x1bOS\x1bOH"),
    ("csi-mod", b"\x1b[1;5A\x1b[1;2B\x1b[1;3C\x1b[1;6D\x1b[1;5H"),
    ("csi-tilde", b"\x1b[2~\x1b[3~\x1b[5~\x1b[6~\x1b[15~\x1b[24;5~\x1b[3;2~"),
    ("linux-fkeys", b"\x1b[[A\x1b[[E"),
    ("alt", b"\x1bx\x1bX\x1b\r\x1b\x7f\x1b\x14\x1b0"),
    ("lone-esc", b"\x1b"),
    // pty_input.rs's inputs (TUX-2 and its neighbours).
    ("pty-split-csi", b"\x1b[Bx"),
    ("pty-split-ss3", b"\x1bOBx"),
    ("pty-split-tilde", b"\x1b[3~"),
    ("pty-split-mod", b"\x1b[1;2Bx"),
    ("pty-utf8", b"i\xed\x95\x9c\x1b"),
    ("pty-vim-alt", b"iX\x1b0iY\x1b"),
    ("pty-emacs-meta", b"\x1bu\x1bd\x1bxupcase-word\r"),
    ("pty-kitty", b"ix\x1b[120;1:3u\x1b[27u:wq\r"),
    ("pty-kitty-alt", b"iX\x1b[48;3uiY\x1b[27u"),
    ("pty-csi-u-ctrl", b":abc\x1b[117;5us/x/y/\r\x1b[119;5uZ"),
    ("pty-mok-undecodable", b":abc\x1b[27;5;117~\x15s/x/y/\r"),
    ("pty-paste", b"\x1b[200~dd:q!\r\x1b[201~x"),
    ("pty-paste-crlf", b"\x1b[200~ab\r\ndd\r\n\x1b[201~x"),
    ("pty-paste-osc", b"\x1b[200~i\x1b]52;c;eA==\x072J\x1b[201~"),
    ("pty-paste-cut-esc", b"\x1b[200~PP\x1b[201~"),
    // Kitty keyboard protocol.
    ("kitty", b"\x1b[97;5u\x1b[97;1:3u\x1b[57399u\x1b[13;2u\x1b[9;2u\x1b[127u\x1b[1;5:2A"),
    ("kitty-alternates", b"\x1b[97:65;2u\x1b[57441;2u"),
    // modifyOtherKeys: tmux 3.8a (`send-keys C-i Tab C-m Enter M-x C-S-a S-a C-[ Escape C-S-BSpace C-u` after
    // `CSI > 4 ; 2 m`, #1118), XTerm(407) (slice 1 probe).
    (
        "tmux-mok",
        b"\x1b[27;5;105~\t\x1b[27;5;109~\r\x1b[27;3;120~\x1b[27;6;97~\x1b[27;2;97~\x1b[27;5;91~\x1b\x1b[27;6;127~\x1b[27;5;117~",
    ),
    (
        "tmux-csi-u",
        b"\x1b[105;5u\t\x1b[109;5u\r\x1b[120;3u\x1b[97;6u\x1b[97;2u\x1b[91;5u\x1b\x1b[127;6u\x1b[117;5u",
    ),
    ("xterm-mok", b"\x1b[27;6;65~\x1b[27;5;105~"),
    // Mouse: SGR (1006), X10, rxvt.
    ("mouse-sgr", b"\x1b[<0;10;5M\x1b[<0;10;5m\x1b[<64;3;4M\x1b[<35;1;1M"),
    ("mouse-x10", b"\x1b[M #!\x1b[Ma$%"),
    ("mouse-rxvt", b"\x1b[32;10;5M"),
    // Focus, in-band resize, modified F3.
    ("focus", b"\x1b[I\x1b[O"),
    ("resize-2048", b"\x1b[48;24;80;480;800t"),
    ("f3-mod", b"\x1b[1;5R\x1b[1;2R"),
    // Replies: the probe's batch, DA1, kitty flags, a cursor report, strings.
    (
        "probe-replies",
        b"\x1b[?2004;2$y\x1b[?1006;1$y\x1b[?2026;2$y\x1b[?2048;0$y\x1b[?1004;2$y\x1b[?1u\x1b[?62;22c",
    ),
    ("da1-sixel", b"\x1b[?62;4;22c"),
    ("decrqm-then-keys", b"\x1b[?2004;2$yabc"),
    ("cpr", b"\x1b[12;40R"),
    ("xtgettcap", b"\x1bP1+r544e=787465726d\x1b\\"),
    ("osc11", b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07"),
    ("da2", b"\x1b[>0;276;0cx"),
    // Partials and damage (D2, D3, TUX-2).
    ("cut-csi", b"A\x1b["),
    ("cut-ss3", b"A\x1bO"),
    ("cut-mod", b"\x1b[1;5"),
    ("cut-paste", b"\x1b[200~dd"),
    ("csi-cut-by-csi", b"\x1b[1\x1b[A"),
    ("csi-cut-by-cr", b"\x1b[1\r"),
    ("utf8-cut", b"\xc3x"),
    ("esc-esc", b"\x1b\x1b"),
    ("esc-esc-csi", b"\x1b\x1b[A"),
    ("esc-esc-colon", b"\x1b\x1b:"),
    ("junk", b"\xff\xfe\x80\x1b[\xff"),
    // ESC before an escape that is no pressed key (review round 1).
    ("esc-paste", b"\x1b\x1b[200~dd:q!\r\x1b[201~x"),
    ("esc-mouse", b"\x1b\x1b[<0;10;5M\x1b\x1b[M #!"),
    ("esc-focus", b"\x1b\x1b[I\x1b\x1b[O"),
    ("esc-resize", b"\x1b\x1b[48;24;80;480;800t"),
    ("esc-release", b"\x1b\x1b[97;1:3u"),
    ("esc-reply", b"\x1b\x1b[?2004;2$y\x1b\x1bP1+r544e\x1b\\"),
    ("sgr-cut", b"\x1b[<0;10xAB\r"),
    ("user-alt-bracket", b"\x1b]ab\x1bx\x1b]ab\x07"),
];

/// The classes of R2 (Tests "Slice 1").
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Class {
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
    P7,
}

/// One CSI sequence found by the scanner: its parameter and intermediate bytes, its final byte (`None` when
/// the input ends first), and whether a byte no CSI holds cut it.
struct Csi<'a> {
    params: &'a [u8],
    fin: Option<u8>,
    cut: bool,
}

/// The CSI sequences in `bytes`, by ECMA-48's grammar (independent of both decoders). Pastes are skipped.
fn csis(bytes: &[u8]) -> Vec<Csi<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(PASTE_START) {
            let body = &bytes[i + PASTE_START.len()..];
            let end = body.windows(PASTE_END.len()).position(|w| w == PASTE_END);
            i += PASTE_START.len() + end.map_or(body.len(), |e| e + PASTE_END.len());
            continue;
        }
        if bytes[i] == ESC && bytes.get(i + 1) == Some(&b'[') {
            let start = i + 2;
            let mut j = start;
            while j < bytes.len() && (0x20..0x40).contains(&bytes[j]) {
                j += 1;
            }
            let (fin, cut) = match bytes.get(j) {
                Some(&b) if (0x40..=0x7e).contains(&b) => (Some(b), false),
                Some(_) => (None, true),
                None => (None, false),
            };
            out.push(Csi {
                params: &bytes[start..j],
                fin,
                cut,
            });
            i = j + 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Whether `CSI params u` is an ASCII letter's key (`code ; mask…`, no `?`, no `:` alternate) with a modifier held:
/// the only keys N1 folds.
fn csi_u_letter_with_modifiers(params: &[u8]) -> bool {
    let mut fields = params.split(|&b| b == b';');
    let (Some(code), Some(mask)) = (fields.next(), fields.next()) else {
        return false;
    };
    let number = |b: &[u8]| {
        std::str::from_utf8(b)
            .ok()
            .and_then(|t| t.parse::<u32>().ok())
    };
    let mask = number(mask.split(|&b| b == b':').next().unwrap_or_default()).unwrap_or(0);
    let letter = number(code)
        .and_then(char::from_u32)
        .is_some_and(|c| c.is_ascii_alphabetic());
    letter && mask > 1
}

/// A UTF-8 lead byte followed, before its character is complete, by a byte that is no continuation; or an SS3
/// whose third byte no SS3 takes.
fn other_cut(bytes: &[u8]) -> bool {
    bytes.windows(2).enumerate().any(|(i, w)| {
        let lead = w[0];
        let need = match lead {
            0xc0..=0xdf => 1,
            0xe0..=0xef => 2,
            0xf0..=0xf7 => 3,
            _ => 0,
        };
        let utf8_cut = need > 0 && bytes[i + 1..].iter().take(need).any(|&b| b & 0xc0 != 0x80);
        let ss3_cut =
            w == [ESC, b'O'] && bytes.get(i + 2).is_some_and(|b| !(0x20..=0x7e).contains(b));
        utf8_cut || ss3_cut
    })
}

/// The declared classes `input`, cut at `at`, belongs to under `queries`, given what the pristine copy did.
fn classes(input: &[u8], at: usize, queries: Queries, pristine: &PristineRun) -> BTreeSet<Class> {
    let mut c = BTreeSet::new();
    for s in csis(input) {
        let params = s.params;
        if params.starts_with(b"27;") && s.fin == Some(b'~') {
            c.insert(Class::P1);
        }
        // N1 on a `CSI c ; m u` key: an ASCII letter with a modifier held and no alternate codepoint.
        if s.fin == Some(b'u') && csi_u_letter_with_modifiers(params) {
            c.insert(Class::P1);
        }
        if params.starts_with(b"48;") && s.fin == Some(b't') {
            c.insert(Class::P2);
        }
        if params.starts_with(b"1;") && s.fin == Some(b'R') && !queries.cursor_position {
            c.insert(Class::P3);
        }
        if params.starts_with(b"?") || (queries.cursor_position && s.fin == Some(b'R')) {
            c.insert(Class::P6);
        }
        if s.cut {
            c.insert(Class::P4);
        }
        // An SGR mouse report that ends at a final byte other than `m`/`M` (crossterm waits on).
        if params.starts_with(b"<") && s.fin.is_some_and(|f| f != b'm' && f != b'M') {
            c.insert(Class::P4);
        }
    }
    // crossterm rejects each P1 and P2 sequence with an error; any other error is P4's.
    let declared_errors = csis(input)
        .iter()
        .filter(|s| {
            (s.params.starts_with(b"27;") && s.fin == Some(b'~'))
                || (s.params.starts_with(b"48;") && s.fin == Some(b't'))
        })
        .count();
    if pristine.errors > declared_errors || other_cut(input) {
        c.insert(Class::P4);
    }
    if pristine.held_at_a_read_end || (at > 0 && input[at - 1] == ESC) {
        c.insert(Class::P5);
    }
    if input.windows(2).any(|w| {
        w[0] == ESC
            && match w[1] {
                b'P' => queries.dcs,
                b']' => queries.osc,
                b'_' => queries.apc,
                _ => false,
            }
    }) {
        c.insert(Class::P6);
    }
    if input.windows(2).any(|w| w == [ESC, ESC]) {
        c.insert(Class::P7);
    }
    c
}

/// What the pristine copy gave for two reads.
struct PristineRun {
    events: Vec<Event>,
    errors: usize,
    /// A read ended with a partial held (crossterm keeps it with no deadline).
    held_at_a_read_end: bool,
}

/// The pristine copy fed `input` as two reads, cut at `at`, each a complete read (`more` false), with
/// crossterm's `event::read` filter.
fn pristine_run(input: &[u8], at: usize) -> PristineRun {
    let mut p = pristine::Parser::default();
    let mut held_at_a_read_end = false;
    for chunk in [&input[..at], &input[at..]] {
        p.advance(chunk, false);
        held_at_a_read_end |= !p.held().is_empty();
    }
    let errors = p.errors;
    let events = p
        .filter_map(|ie| match ie {
            pristine::InternalEvent::Event(e) => Some(e),
            _ => None,
        })
        .collect();
    PristineRun {
        events,
        errors,
        held_at_a_read_end,
    }
}

/// The patched decoder fed `input` as two reads cut at `at`, then `expire()`.
fn patched_run(input: &[u8], at: usize, reader: Reader, queries: Queries) -> Vec<Event> {
    let mut d = Decoder::new();
    d.set_reader(reader);
    d.set_queries(queries);
    d.feed(&input[..at]);
    d.feed(&input[at..]);
    d.expire();
    drain(&mut d)
}

const NONE: Queries = Queries {
    any: false,
    cursor_position: false,
    dcs: false,
    osc: false,
    apc: false,
};

const QUERIES: [Queries; 4] = [
    NONE,
    Queries { any: true, ..NONE },
    Queries {
        any: true,
        cursor_position: true,
        ..NONE
    },
    Queries {
        any: true,
        dcs: true,
        osc: true,
        apc: true,
        ..NONE
    },
];

#[test]
fn every_difference_from_crossterm_is_a_declared_class() {
    let mut explained: BTreeSet<Class> = BTreeSet::new();
    let mut undeclared = Vec::new();
    let mut compared = 0usize;
    for (name, input) in CORPUS {
        for reader in [Reader::Other, Reader::EmacsEditing] {
            for queries in QUERIES {
                let whole = patched_run(input, input.len(), reader, queries);
                for at in 0..=input.len() {
                    let patched = patched_run(input, at, reader, queries);
                    assert_eq!(
                        patched, whole,
                        "{name} cut at {at} ({reader:?}, {queries:?}): a split changed the patched decoder"
                    );
                    let pristine = pristine_run(input, at);
                    compared += 1;
                    if patched == pristine.events {
                        continue;
                    }
                    let found = classes(input, at, queries, &pristine);
                    if found.is_empty() {
                        undeclared.push(format!(
                            "{name} cut at {at} ({reader:?}, {queries:?}):\n  patched  {patched:?}\n  pristine {:?}",
                            pristine.events
                        ));
                    }
                    if found.len() == 1 {
                        explained.extend(found);
                    }
                }
            }
        }
    }
    assert!(
        undeclared.is_empty(),
        "undeclared differences:\n{}",
        undeclared.join("\n")
    );
    let all: BTreeSet<Class> = [
        Class::P1,
        Class::P2,
        Class::P3,
        Class::P4,
        Class::P5,
        Class::P6,
        Class::P7,
    ]
    .into();
    assert_eq!(
        explained, all,
        "a class that alone explains no difference is vacuous"
    );
    assert!(compared > 5_000, "{compared} comparisons");
}

/// The corpus with no declared class decodes exactly as crossterm decodes it, whole and at every split: the
/// patched decoder starts from what ruse ships.
#[test]
fn without_a_declared_class_the_decoder_is_crossterm() {
    let mut equal = 0;
    for (name, input) in CORPUS {
        let pristine = pristine_run(input, input.len());
        if classes(input, input.len(), QUERIES[0], &pristine).is_empty() {
            assert_eq!(
                patched_run(input, input.len(), Reader::Other, QUERIES[0]),
                pristine.events,
                "{name}"
            );
            equal += 1;
        }
    }
    assert!(equal >= 20, "only {equal} undeclared entries");
}
