//! Character sets (#1802): G0 and G1 each hold ASCII or the DEC special graphics (line-drawing) set, and
//! SO / SI pick which one prints. `ESC ( F` designates G0 and `ESC ) F` G1; final `0` is the DEC special
//! graphics set and any other final (`B` and the national sets the grid does not draw) is ASCII.

/// One designated character set.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Charset {
    #[default]
    Ascii,
    DecSpecial,
}

/// The DEC special graphics set for 0x60..=0x7E, as libvterm maps it (nvim 0.12.6 `:terminal`). 0x5F
/// (VT100 "blank") stays `_` there, as in libvterm.
const DEC_SPECIAL: [char; 31] = [
    '\u{25c6}', '\u{2592}', '\u{2409}', '\u{240c}', '\u{240d}', '\u{240a}', '\u{b0}', '\u{b1}',
    '\u{2424}', '\u{240b}', '\u{2518}', '\u{2510}', '\u{250c}', '\u{2514}', '\u{253c}', '\u{23ba}',
    '\u{23bb}', '\u{2500}', '\u{23bc}', '\u{23bd}', '\u{251c}', '\u{2524}', '\u{2534}', '\u{252c}',
    '\u{2502}', '\u{2a7d}', '\u{2a7e}', '\u{3c0}', '\u{2260}', '\u{a3}', '\u{b7}',
];

/// G0, G1 and the shift state (SO selects G1, SI G0). The default is ASCII in both, G0 selected.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Charsets {
    g: [Charset; 2],
    shifted: bool,
}

impl Charsets {
    /// `ESC <intermediate> <final>`: designate G0 (`(`) or G1 (`)`); `false` for another intermediate.
    pub(super) fn designate(&mut self, intermediates: &[u8], final_byte: u8) -> bool {
        let slot = match intermediates {
            b"(" => 0,
            b")" => 1,
            _ => return false,
        };
        self.g[slot] = if final_byte == b'0' {
            Charset::DecSpecial
        } else {
            Charset::Ascii
        };
        true
    }

    /// SO (`true`, G1) or SI (`false`, G0).
    pub(super) fn shift(&mut self, g1: bool) {
        self.shifted = g1;
    }

    /// The char `c` prints as in the selected set. Only 0x60..=0x7E change.
    pub(super) fn map(&self, c: char) -> char {
        match (self.g[usize::from(self.shifted)], c) {
            (Charset::DecSpecial, '\u{60}'..='\u{7e}') => DEC_SPECIAL[c as usize - 0x60],
            _ => c,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dec_special_maps_the_line_drawing_letters() {
        let mut cs = Charsets::default();
        assert_eq!(cs.map('q'), 'q');
        assert!(cs.designate(b"(", b'0'));
        assert_eq!(cs.map('q'), '\u{2500}');
        assert_eq!(cs.map('~'), '\u{b7}');
        assert_eq!(cs.map('_'), '_');
        assert_eq!(cs.map('A'), 'A');
        cs.shift(true);
        assert_eq!(cs.map('q'), 'q', "G1 is still ASCII");
        assert!(!cs.designate(b"*", b'0'), "G2 is not designated");
    }
}
