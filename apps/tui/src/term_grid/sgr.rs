//! The SGR pen (`CSI … m`): attributes (bold, dim, italic, underline, blink, reverse, conceal; #1844) and the
//! 16, 256 and truecolor colours, in the `;` and the `:` (ITU T.416) forms (#779, #1742).

use crossterm::style::Color;

use super::Grid;
use crate::screen::CellStyle;

impl Grid {
    /// Apply an SGR. `groups` holds one slice per `;`-separated parameter; a slice longer than one carries
    /// `:` subparameters (ITU T.416). A colon group is one self-contained attribute (`38:2::R:G:B`, `38:5:N`,
    /// `4:3`), so its subparameters must never be read as SGR codes of their own (#779); the legacy `;` form
    /// of 38/48 instead spends the parameters that follow it.
    pub(super) fn apply_sgr(&mut self, groups: &[&[u16]]) {
        if groups.is_empty() {
            self.style = CellStyle::default();
            return;
        }
        let mut i = 0;
        while i < groups.len() {
            let group = groups[i];
            let code = group.first().copied().unwrap_or(0);
            if group.len() > 1 {
                match code {
                    // `4:0` is "no underline"; `4:1`..`4:5` (single/double/curly/dotted/dashed) all draw as the
                    // cell model's one underline.
                    4 => self.style.underline = group[1] != 0,
                    38 => self.style.fg = colon_color(group).unwrap_or(self.style.fg),
                    48 => self.style.bg = colon_color(group).unwrap_or(self.style.bg),
                    _ => {} // 58 (underline colour) has no cell field; other subparameters are ignored
                }
                i += 1;
                continue;
            }
            match code {
                0 => self.style = CellStyle::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => self.style.underline = true,
                5 => self.style.blink = true,
                7 => self.style.reverse = true,
                8 => self.style.conceal = true,
                // 22 is "normal intensity": neither bold nor dim (ECMA-48, libvterm).
                22 => (self.style.bold, self.style.dim) = (false, false),
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                25 => self.style.blink = false,
                27 => self.style.reverse = false,
                28 => self.style.conceal = false,
                30..=37 => self.style.fg = Color::AnsiValue((code - 30) as u8),
                39 => self.style.fg = Color::Reset,
                40..=47 => self.style.bg = Color::AnsiValue((code - 40) as u8),
                49 => self.style.bg = Color::Reset,
                90..=97 => self.style.fg = Color::AnsiValue((code - 90 + 8) as u8),
                100..=107 => self.style.bg = Color::AnsiValue((code - 100 + 8) as u8),
                // 58 is the underline colour (VTE, kitty): it takes its parameters as 38/48 do, so they are
                // not read as SGR codes of their own (#1742); the cell model has no field for the colour.
                38 | 48 | 58 => {
                    let ps: Vec<u16> = groups[i..]
                        .iter()
                        .map(|g| g.first().copied().unwrap_or(0))
                        .collect();
                    let (color, adv) = ext_color(&ps);
                    match code {
                        38 => self.style.fg = color,
                        48 => self.style.bg = color,
                        _ => {}
                    }
                    i += adv;
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
    }
}

/// Parse a legacy `;`-form extended-colour SGR at `ps[0] == 38|48|58`: `;5;n` → 256-colour, `;2;r;g;b` →
/// truecolor. Returns the colour and how many params it consumed (so the SGR loop can skip them), tolerating
/// short/garbled sequences. The `:` form is parsed by [`colon_color`].
fn ext_color(ps: &[u16]) -> (Color, usize) {
    match ps.get(1).copied() {
        Some(5) => (
            Color::AnsiValue(ps.get(2).copied().unwrap_or(0) as u8),
            3.min(ps.len()),
        ),
        Some(2) => (
            Color::Rgb {
                r: ps.get(2).copied().unwrap_or(0) as u8,
                g: ps.get(3).copied().unwrap_or(0) as u8,
                b: ps.get(4).copied().unwrap_or(0) as u8,
            },
            5.min(ps.len()),
        ),
        _ => (Color::Reset, 1),
    }
}

/// Parse a `:`-form extended colour: `group == [38|48, 5, n]` or `[38|48, 2, (colorspace,) r, g, b]`. The
/// colour-space id is optional in practice (`38:2::R:G:B` per T.416, `38:2:R:G:B` as many programs emit it);
/// six or more elements mean it is present. `None` for an unknown or truncated form (the colour is kept).
fn colon_color(group: &[u16]) -> Option<Color> {
    match group.get(1).copied()? {
        5 => Some(Color::AnsiValue(*group.get(2)? as u8)),
        2 => {
            let rgb = if group.len() >= 6 {
                &group[3..6]
            } else {
                group.get(2..5)?
            };
            Some(Color::Rgb {
                r: rgb[0] as u8,
                g: rgb[1] as u8,
                b: rgb[2] as u8,
            })
        }
        _ => None,
    }
}
