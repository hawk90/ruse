//! The grid's answers to the child's queries (#1780): device attributes, status and cursor reports, mode
//! reports and the default colours. Each answer comes from the grid's own state and a fixed ruse identity,
//! never from the outer terminal, and waits in a bounded queue until `Terminal` writes it to the PTY.
//!
//! Answered: DA1 (`CSI c`), DA2 (`CSI > c`), DSR 5 (`CSI 5 n`), CPR (`CSI 6 n`, relative to the scroll
//! region under DECOM), DECRQM (`CSI ? Ps $ p` and `CSI Ps $ p`, which knows IRM), and OSC 10/11 `?`. Not answered: DA3,
//! XTGETTCAP (the child's `TERM` is `xterm-256color`, #1804, but the grid keeps no terminfo entry to answer
//! from; libvterm does not answer it either), XTVERSION, DECRQSS and the kitty keyboard query (`CSI ? u`), which would claim a
//! key protocol the grid does not speak.

use super::Grid;

/// Reply bytes the queue holds at most. A reply that does not fit is dropped whole, so a child that floods
/// queries between two drains cannot grow memory, and no reply is ever cut in two.
pub(super) const REPLY_MAX: usize = 4096;

/// DA1: a VT100-class terminal (61) with ANSI colour (22). libvterm answers `?61;22;52c`; ruse leaves out
/// 52 because the grid does not act on OSC 52. VTE's `?65;1;9c` claims 132 columns and NRCS, which the grid
/// has neither of.
const DA1: &[u8] = b"\x1b[?61;22c";

/// The default foreground and background the grid paints, as OSC 10/11 report them. The grid paints default
/// cells in the outer terminal's own default colours, which ruse does not know without asking that terminal,
/// so it reports the dark defaults its UI already assumes: nvim's `Normal` (`NvimLightGrey2` on
/// `NvimDarkGrey2`). nvim's libvterm reports its own `Normal` the same way.
const DEFAULT_FG: (u8, u8, u8) = (0xe0, 0xe2, 0xea);
const DEFAULT_BG: (u8, u8, u8) = (0x14, 0x16, 0x1b);

/// DA2 `CSI > 0 ; V ; 0 c`: terminal type 0 (VT100, as DA1 says, and as libvterm answers) and ruse's
/// version as `major * 10000 + minor * 100 + patch`.
fn da2() -> Vec<u8> {
    let v: Vec<u32> = env!("CARGO_PKG_VERSION")
        .split(['.', '-'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    let version = v[0] * 10000 + v.get(1).unwrap_or(&0) * 100 + v.get(2).unwrap_or(&0);
    format!("\x1b[>0;{version};0c").into_bytes()
}

/// `rgb:rrrr/gggg/bbbb` for an 8-bit colour, each channel repeated to 16 bits as xterm reports it.
fn rgb(c: (u8, u8, u8)) -> String {
    let w = |x: u8| u16::from(x) * 0x101;
    format!("rgb:{:04x}/{:04x}/{:04x}", w(c.0), w(c.1), w(c.2))
}

/// The bounded reply queue.
#[derive(Default)]
pub(super) struct Replies(Vec<u8>);

impl Replies {
    fn push(&mut self, reply: &[u8]) {
        if self.0.len() + reply.len() <= REPLY_MAX {
            self.0.extend_from_slice(reply);
        }
    }

    pub(super) fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl Grid {
    /// Answer a CSI query; `true` when `(intermediates, action)` is one, answered or not.
    pub(super) fn answer_csi(&mut self, ps: &[u16], intermediates: &[u8], action: char) -> bool {
        let first = ps.first().copied().unwrap_or(0);
        match (intermediates, action) {
            (b"", 'c') if first == 0 => self.replies.push(DA1),
            (b">", 'c') if first == 0 => self.replies.push(&da2()),
            (b"", 'n') if first == 5 => self.replies.push(b"\x1b[0n"),
            (b"", 'n') if first == 6 => {
                let row = self.cy + 1 - if self.origin { self.scroll_top } else { 0 };
                let reply = format!("\x1b[{row};{}R", self.cx + 1);
                self.replies.push(reply.as_bytes());
            }
            (b"?$", 'p') => {
                let state = self.dec_mode(first);
                let reply = format!("\x1b[?{first};{state}$y");
                self.replies.push(reply.as_bytes());
            }
            // IRM is the only ANSI mode the grid tracks; any other (LNM, ...) is "not recognized". xterm
            // answers ANSI DECRQM the same way; libvterm does not answer it at all.
            (b"$", 'p') => {
                let state = match first {
                    4 if self.insert => 1,
                    4 => 2,
                    _ => 0,
                };
                self.replies
                    .push(format!("\x1b[{first};{state}$y").as_bytes());
            }
            (b"" | b">", 'c' | 'n') => {}
            _ => return false,
        }
        true
    }

    /// DECRQM's answer for DEC private mode `mode`: 1 set, 2 reset, 0 for a mode the grid does not track.
    fn dec_mode(&self, mode: u16) -> u8 {
        let set = match mode {
            1 => self.key_modes.app_cursor,
            5 => self.reverse_screen,
            6 => self.origin,
            7 => self.autowrap,
            25 => self.cursor_visible,
            47 | 1047 | 1049 => self.alt.is_some(),
            2004 => self.bracketed_paste,
            _ => return 0,
        };
        if set {
            1
        } else {
            2
        }
    }

    /// Answer an OSC 10/11 colour query (`OSC 10 ; ? BEL`) with the default colour, ended as the query was.
    /// One query per OSC: the chained `OSC 10 ; ? ; ?` gets no answer, as with libvterm.
    pub(super) fn answer_osc(&mut self, params: &[&[u8]], bell_terminated: bool) {
        let [code, b"?"] = params else { return };
        let color = match *code {
            b"10" => DEFAULT_FG,
            b"11" => DEFAULT_BG,
            _ => return,
        };
        let end = if bell_terminated { "\x07" } else { "\x1b\\" };
        let code = std::str::from_utf8(code).unwrap_or_default();
        let reply = format!("\x1b]{code};{}{end}", rgb(color));
        self.replies.push(reply.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_widens_each_channel_to_16_bits() {
        assert_eq!(rgb((0xff, 0x00, 0x1b)), "rgb:ffff/0000/1b1b");
    }

    #[test]
    fn da2_carries_the_crate_version() {
        let reply = String::from_utf8(da2()).unwrap();
        assert!(
            reply.starts_with("\x1b[>0;") && reply.ends_with(";0c"),
            "{reply:?}"
        );
    }

    /// #1779: an OSC cut at the cap is never answered, even when the cut leaves a query (`10;?;?`, which
    /// gets no answer whole, cut after `10;?`); the next whole OSC is answered again.
    #[test]
    fn an_osc_cut_at_the_cap_is_not_answered() {
        let bytes = b"\x1b]10;?;?\x07\x1b]11;?\x07";
        for cut in 0..=bytes.len() {
            let mut g = Grid::new(1, 4);
            let mut parser = super::super::ChunkParser::new();
            parser.osc_max = 4;
            parser.advance(&mut g, &bytes[..cut]);
            parser.advance(&mut g, &bytes[cut..]);
            assert_eq!(
                g.take_replies(),
                b"\x1b]11;rgb:1414/1616/1b1b\x07",
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn a_reply_that_does_not_fit_is_dropped_whole() {
        let mut q = Replies::default();
        q.push(&[b'x'; REPLY_MAX - 2]);
        q.push(b"abc");
        q.push(b"ab");
        assert_eq!(q.take().len(), REPLY_MAX);
        assert!(q.take().is_empty());
    }
}
