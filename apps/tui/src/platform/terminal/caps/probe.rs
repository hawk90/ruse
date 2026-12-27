//! Active, DA1-fenced capability probing (F-010 acceptance #1).
//!
//! The mechanism is neovim's (`src/nvim/tui/tui.c`), censused as the `term_mode` + `key_encoding`
//! surfaces: emit every capability query, then a **Primary Device Attributes** request (`CSI c`,
//! universally answered) as an ordering FENCE. The terminal answers queries in order, so once the
//! DA1 reply arrives every capability it supports has already replied — support is proven by reply
//! ORDER, with **no arbitrary per-capability timeout**. A query that drew no reply before the fence
//! is unsupported, not "unknown".
//!
//! This module is pure: [`query_batch`] builds the outbound bytes, [`ProbeParser`] folds an inbound
//! byte stream into a [`Ledger`] and reports when the fence is reached. The live drain that pushes
//! the bytes and reads the replies lives in `terminal::capabilities`: it reads until the fence, and its
//! one overall deadline only stops it waiting on a terminal that never answers DA1 (#777). A paste open
//! at the fence is read on to its end ([`ProbeParser::in_paste`], #1789). The
//! protocol logic is tested here against canned streams (see `tests/caps_probe.rs`).

use super::ledger::{
    CapValue, Capability, Confidence, Entry, GraphicsProtocol, KeyEncoding, Ledger, Source,
};
#[cfg(unix)]
use crate::platform::terminal::decode::Queries;

/// DEC private mode numbers we query via DECRQM (`CSI ? <n> $ p`), paired with the capability each
/// proves. Mouse is three cooperating modes; SGR-1006 is the one whose support gates the feature.
const DECRQM_MODES: &[(u16, Capability)] = &[
    (2004, Capability::BracketedPaste),
    (1006, Capability::SgrMouse),
    (2026, Capability::SynchronizedOutput),
    (2048, Capability::ResizeEvents),
    (1004, Capability::FocusEvents),
];

/// A query ruse sends the terminal: its bytes, the decoder window it needs while it is out, and a reply it
/// draws.
// `window` and `reply` are read by slice 2b's sink and, until then, by the decoder's P6 test.
#[cfg_attr(any(not(test), not(unix)), allow(dead_code))]
pub(crate) struct Query {
    pub(crate) ask: Vec<u8>,
    #[cfg(unix)]
    pub(crate) window: Queries,
    pub(crate) reply: Vec<u8>,
}

/// Every query ruse sends the terminal, in order (#2680). The decoder reads a reply only under its query's
/// window, and a control-string reply only when `decode::opens_reply` accepts its first byte (a digit, or
/// `G` after `ESC _`): a query added here whose reply starts otherwise (XTVERSION's `DCS > |`, DA3's
/// `DCS ! |`) fails the decoder's `p6_every_query_ruse_sends_draws_a_reply` until that arm widens.
/// Kitty graphics commands (`ui/image/graphics.rs`) are not queries: each carries `q=2`, which silences its
/// reply; a transmit's continuation chunks carry `m` alone, and whether kitty applies the first chunk's `q` to
/// the final reply is unverified.
pub(crate) fn queries() -> Vec<Query> {
    #[cfg(unix)]
    let csi = Queries {
        any: true,
        ..Queries::default()
    };
    let mut out: Vec<Query> = DECRQM_MODES
        .iter()
        .map(|(mode, _)| Query {
            ask: format!("\x1b[?{mode}$p").into_bytes(),
            #[cfg(unix)]
            window: csi,
            reply: format!("\x1b[?{mode};1$y").into_bytes(),
        })
        .collect();
    // The kitty progressive-enhancement query.
    out.push(Query {
        ask: b"\x1b[?u".to_vec(),
        #[cfg(unix)]
        window: csi,
        reply: b"\x1b[?1u".to_vec(),
    });
    // The DA1 fence: MUST be last.
    out.push(Query {
        ask: b"\x1b[c".to_vec(),
        #[cfg(unix)]
        window: csi,
        reply: b"\x1b[?62;22c".to_vec(),
    });
    out
}

/// The outbound probe, [`queries`] in order: a DECRQM query per mode, the kitty keyboard query (`CSI ? u`),
/// then the DA1 fence (`CSI c`). Exactly the `\x1b[?u\x1b[c` pairing neovim's `tui_query_kitty_keyboard`
/// emits, generalised over every mode. The trailing DA1 is what makes the read bounded without a timeout.
pub fn query_batch() -> Vec<u8> {
    queries().into_iter().flat_map(|q| q.ask).collect()
}

/// Where the probe stands after the bytes fed so far.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProbeState {
    /// The DA1 reply has not arrived yet — keep reading.
    Awaiting,
    /// The DA1 fence replied; probing is complete and the ledger is final.
    Fenced,
}

/// What one complete CSI sequence read during the probe was.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    /// The DA1 reply: the fence.
    Fence,
    /// Another reply to a query of the batch.
    Answer,
    /// No reply of ours: a key the user typed (an arrow key is `CSI A`).
    NotOurs,
}

/// At most this many typed bytes outside a bracketed paste are kept across the probe; more typeahead
/// than this is dropped.
const MAX_TYPED: usize = 4096;

/// At most this many bytes inside bracketed pastes are kept across the probe (#1789). A memory bound only,
/// far above any paste a person makes, so a paste is not cut at [`MAX_TYPED`]. Past it the rest of the
/// paste is read and dropped, so none of it reaches the editor as keys.
const MAX_PASTE: usize = 64 << 20;

/// The bracketed-paste start and end codes after their `ESC [` (`CSI 200 ~`, `CSI 201 ~`).
const PASTE_START: &[u8] = b"200~";
const PASTE_END: &[u8] = b"201~";

/// Incrementally folds terminal replies into a [`Ledger`]. Handles CSI sequences split across reads.
/// Every byte that is not part of a reply is kept, in order, as input the user typed meanwhile
/// ([`ProbeParser::take_typed`], #1013).
#[derive(Default)]
pub struct ProbeParser {
    /// Bytes of an in-progress escape sequence, or leftover partial input between `feed` calls.
    pending: Vec<u8>,
    fenced: bool,
    /// The bytes that were not a reply: keys typed before or during the probe, or after its fence.
    typed: Vec<u8>,
    /// Inside a bracketed paste: its start code was kept and its end code has not come yet (#1789).
    in_paste: bool,
    /// The bytes kept outside a paste and inside one, for their caps ([`MAX_TYPED`], [`MAX_PASTE`]).
    kept_keys: usize,
    kept_paste: usize,
}

impl ProbeParser {
    pub fn new() -> Self {
        ProbeParser::default()
    }

    /// True once the DA1 fence has been seen.
    pub fn is_fenced(&self) -> bool {
        self.fenced
    }

    /// True while the input ends inside a bracketed paste: its start code came and its end code has not
    /// yet (#1789). The probe's drain then reads on, past the fence, until the paste ends.
    pub fn in_paste(&self) -> bool {
        self.in_paste
    }

    /// The input the user typed while the probe read the terminal, in order, with the replies taken
    /// out — for the event loop to read as keys. Call once the probe is over: an escape sequence still
    /// incomplete then is input too (a lone `Esc`).
    pub fn take_typed(&mut self) -> Vec<u8> {
        let rest = std::mem::take(&mut self.pending);
        self.keep_typed(&rest);
        std::mem::take(&mut self.typed)
    }

    /// Keep `bytes` of typed input, all inside or all outside a paste as [`Self::in_paste`] says, within
    /// that side's cap.
    fn keep_typed(&mut self, bytes: &[u8]) {
        let (kept, cap) = if self.in_paste {
            (&mut self.kept_paste, MAX_PASTE)
        } else {
            (&mut self.kept_keys, MAX_TYPED)
        };
        let n = bytes.len().min(cap.saturating_sub(*kept));
        *kept += n;
        self.typed.extend_from_slice(&bytes[..n]);
    }

    /// Keep `seq`, a complete CSI sequence (`ESC [ … final`) that is no reply. A paste's start and end
    /// codes are kept past any cap, so a kept paste is closed and none of its text decodes as keys.
    fn keep_csi(&mut self, seq: &[u8]) {
        match &seq[2..] {
            PASTE_START if !self.in_paste => {
                self.typed.extend_from_slice(seq);
                self.in_paste = true;
            }
            PASTE_END if self.in_paste => {
                self.typed.extend_from_slice(seq);
                self.in_paste = false;
            }
            _ => self.keep_typed(seq),
        }
    }

    /// Fold a chunk of terminal output into `ledger`. Recognises three CSI replies; everything else
    /// is input the user typed and is kept for [`ProbeParser::take_typed`]:
    ///   * DECRQM report `CSI ? <mode> ; <state> $ y` — state != 0 means the mode is recognised.
    ///   * kitty report  `CSI ? <flags> u`            — the kitty keyboard protocol is present.
    ///   * DA1 report    `CSI ? <params> c`           — the fence; probing is done.
    pub fn feed(&mut self, bytes: &[u8], ledger: &mut Ledger) -> ProbeState {
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(bytes);
        let mut i = 0;
        while i < pending.len() {
            // Seek the next CSI introducer (ESC '['); anything else is typed input.
            if pending[i] != 0x1b {
                let run = pending[i..]
                    .iter()
                    .position(|&b| b == 0x1b)
                    .map_or(pending.len(), |n| i + n);
                self.keep_typed(&pending[i..run]);
                i = run;
                continue;
            }
            match pending.get(i + 1) {
                None => break, // ESC at the tail — wait for more bytes.
                Some(&b'[') => {}
                Some(_) => {
                    self.keep_typed(b"\x1b"); // `Esc` or an Alt chord, not a reply
                    i += 1;
                    continue;
                }
            }
            // Collect the parameter/intermediate bytes up to the FINAL byte (0x40..=0x7e).
            let mut j = i + 2;
            while j < pending.len() && !(0x40..=0x7e).contains(&pending[j]) {
                j += 1;
            }
            if j == pending.len() {
                break; // Incomplete sequence — keep it in `pending` for the next feed.
            }
            let seq = &pending[i + 2..=j]; // params.. + final byte
            match Self::classify(seq, ledger) {
                Reply::Fence => self.fenced = true,
                Reply::Answer => {}
                Reply::NotOurs => self.keep_csi(&pending[i..=j]),
            }
            i = j + 1;
        }
        // Drop everything we have consumed or skipped; keep only a trailing partial sequence.
        pending.drain(..i);
        self.pending = pending;
        if self.fenced {
            ProbeState::Fenced
        } else {
            ProbeState::Awaiting
        }
    }

    /// Classify one complete CSI body (`<params><final>`), update the ledger, and say what it was.
    /// Static (no `&mut self`) so the caller can hold an immutable slice of `pending` while calling it.
    fn classify(seq: &[u8], ledger: &mut Ledger) -> Reply {
        let (&final_byte, params) = match seq.split_last() {
            Some(x) => x,
            None => return Reply::NotOurs,
        };
        match final_byte {
            b'c' if params.first() == Some(&b'?') => {
                // DA1 reply (`CSI ? <attrs> c`). The fence — nothing more will come. A `4` among the
                // attributes advertises SIXEL graphics (F-031 slice 3b / D-053). That is evidence FOR
                // Sixel, not against Kitty: it only climbs the ladder, so a terminal already believed to
                // speak Kitty keeps Kitty (#1004).
                let attrs = &params[1..]; // after the leading '?'
                if attrs.split(|&b| b == b';').any(|p| parse_u16(p) == Some(4)) {
                    ledger.offer_graphics(
                        GraphicsProtocol::Sixel,
                        Source::Probed,
                        Confidence::Confirmed,
                    );
                }
                Reply::Fence
            }
            b'u' if params.first() == Some(&b'?') => {
                // Kitty keyboard reply (`CSI ? <flags> u`). Its mere arrival proves support.
                ledger.record(
                    Capability::KeyEncoding,
                    Entry {
                        value: CapValue::Encoding(KeyEncoding::Kitty),
                        source: Source::Probed,
                        confidence: Confidence::Confirmed,
                    },
                );
                Reply::Answer
            }
            b'y' => {
                // DECRQM report `CSI ? <mode> ; <state> $ y`. `$` is the byte before `y`.
                if params.last() != Some(&b'$') || params.first() != Some(&b'?') {
                    return Reply::NotOurs;
                }
                let inner = &params[1..params.len() - 1]; // between '?' and '$'
                let mut halves = inner.split(|&b| b == b';');
                let mode = halves.next().and_then(parse_u16);
                let state = halves.next().and_then(parse_u16);
                if let (Some(mode), Some(state)) = (mode, state) {
                    if let Some((_, cap)) = DECRQM_MODES.iter().find(|(m, _)| *m == mode) {
                        // state 0 = not recognised (unsupported); 1..=4 = recognised (supported,
                        // whatever its current on/off setting).
                        let supported = state != 0;
                        ledger.record(
                            *cap,
                            Entry {
                                value: CapValue::Bool(supported),
                                source: Source::Probed,
                                confidence: Confidence::Confirmed,
                            },
                        );
                    }
                }
                Reply::Answer
            }
            _ => Reply::NotOurs,
        }
    }
}

fn parse_u16(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }
    let mut n: u16 = 0;
    for &b in bytes {
        let d = b.checked_sub(b'0').filter(|d| *d <= 9)?;
        n = n.checked_mul(10)?.checked_add(u16::from(d))?;
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn da1_attribute_4_records_sixel_graphics() {
        // A DA1 reply advertising sixel (attribute `4`): `CSI ? 62 ; 4 ; 22 c` (F-031 slice 3b / D-053).
        let mut l = Ledger::with_defaults();
        let mut p = ProbeParser::new();
        assert_eq!(p.feed(b"\x1b[?62;4;22c", &mut l), ProbeState::Fenced);
        assert_eq!(l.graphics(), GraphicsProtocol::Sixel);
    }

    #[test]
    fn da1_without_attribute_4_leaves_graphics_none() {
        let mut l = Ledger::with_defaults();
        let mut p = ProbeParser::new();
        assert_eq!(p.feed(b"\x1b[?62;22c", &mut l), ProbeState::Fenced);
        assert_eq!(l.graphics(), GraphicsProtocol::None);
    }

    #[test]
    fn da1_sixel_does_not_demote_a_kitty_terminal() {
        // A terminal the env names as Kitty-capable (`TERM=xterm-kitty`, or Ghostty / WezTerm by name) whose
        // DA1 also lists attribute 4 keeps Kitty, the only protocol the session draws (#1004).
        let mut l = Ledger::with_defaults();
        crate::platform::terminal::caps::seed_env(&mut l, "xterm-kitty", "", "");
        let mut p = ProbeParser::new();
        assert_eq!(p.feed(b"\x1b[?62;4;22c", &mut l), ProbeState::Fenced);
        assert_eq!(l.graphics(), GraphicsProtocol::Kitty);
        // An iTerm2 hint is below Sixel on the ladder, so the probed Sixel replaces it.
        let mut l = Ledger::with_defaults();
        crate::platform::terminal::caps::seed_env(&mut l, "xterm-256color", "", "iTerm.app");
        assert_eq!(l.graphics(), GraphicsProtocol::ITerm2);
        ProbeParser::new().feed(b"\x1b[?62;4c", &mut l);
        assert_eq!(l.graphics(), GraphicsProtocol::Sixel);
        assert_eq!(
            l.get(Capability::InlineGraphics).map(|e| e.source),
            Some(Source::Probed)
        );
    }

    fn paste(body: &[u8]) -> Vec<u8> {
        [&b"\x1b[200~"[..], body, b"\x1b[201~"].concat()
    }

    /// #1789: a paste is not cut at the 4 KiB cap on typed keys, and the keys around it still are capped.
    #[test]
    fn a_paste_over_the_typeahead_cap_is_kept_whole() {
        let mut l = Ledger::with_defaults();
        let mut p = ProbeParser::new();
        let body = b"dd:q!\r".repeat(2 * MAX_TYPED / 6);
        let mut input = b"ab".to_vec();
        input.extend_from_slice(&paste(&body));
        input.extend_from_slice(&[b'k'; MAX_TYPED]);
        // Cut across reads, the DA1 reply among them.
        let (one, two) = input.split_at(3000);
        p.feed(one, &mut l);
        assert!(p.in_paste());
        p.feed(b"\x1b[?62c", &mut l);
        assert!(p.in_paste(), "the fence does not close the paste");
        p.feed(two, &mut l);
        assert!(p.is_fenced() && !p.in_paste());
        let mut want = b"ab".to_vec();
        want.extend_from_slice(&paste(&body));
        want.extend_from_slice(&[b'k'; MAX_TYPED - 2]);
        assert_eq!(p.take_typed(), want);
    }

    /// Past [`MAX_PASTE`] the paste text is dropped, but its end code is kept, so what follows is keys.
    #[test]
    fn a_paste_past_its_memory_bound_is_still_closed() {
        let mut l = Ledger::with_defaults();
        let mut p = ProbeParser::new();
        let mut input = b"\x1b[200~".to_vec();
        input.resize(input.len() + MAX_PASTE + 10, b'd');
        input.extend_from_slice(b"\x1b[201~x");
        p.feed(&input, &mut l);
        assert!(!p.in_paste());
        let typed = p.take_typed();
        assert_eq!(typed.len(), 6 + MAX_PASTE + 6 + 1);
        assert!(typed.ends_with(b"d\x1b[201~x"));
    }

    /// A stray end code outside a paste, or a start code inside one, is input like any other CSI.
    #[test]
    fn only_a_start_code_opens_a_paste_and_only_an_end_code_closes_it() {
        let mut l = Ledger::with_defaults();
        let mut p = ProbeParser::new();
        p.feed(b"\x1b[201~", &mut l);
        assert!(!p.in_paste());
        p.feed(b"\x1b[200~a\x1b[200~", &mut l);
        assert!(p.in_paste());
        p.feed(b"\x1b[201~", &mut l);
        assert!(!p.in_paste());
    }
}
