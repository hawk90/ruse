//! The one display-width model (F-002, #1251): how many screen cells a piece of a line takes.
//!
//! The renderer paints a line and the core counts virtual columns (`{count}|`, `gM`, the `j`/`k` wanted
//! column, blockwise Visual, `g CTRL-G`, `'textwidth'`), and both must agree on every cell. They do by calling
//! the functions here, which follow nvim v0.12.6 (`charsize.c`, `transchar`, `transchar_hex`):
//!
//! - a byte that belongs to no valid UTF-8 char is drawn `<xx>` (lowercase hex) and is
//!   [`INVALID_BYTE_CELLS`] wide;
//! - a C0 control and DEL are `^X` (two cells, `<xx>` under `'display'` `uhex`), a C1 control `<xx>`, and the
//!   format characters nvim does not print `<xxxx>` ([`unprintable`]);
//! - any other grapheme cluster takes its base char's width, at least one cell, with nvim's `'emoji'` rules:
//!   an emoji-like char from U+1F000 on and an emoji presentation sequence (`❤️`) are two cells
//!   ([`cluster_width`], [`char_cells`]); a zero-width cluster right after an invalid byte composes onto it and adds nothing.
//!
//! A `<Tab>` is the caller's: its width depends on the column it starts at and on `'list'`.
//!
//! **INV-WIDTH** (RFC-0049 slice 8, #2503): this module is the only code that asks `unicode-width`. Its
//! `width`/`width_cjk` methods are in `clippy.toml`'s `disallowed-methods`; [`char_cells`] and
//! [`zero_width`] carry the only exemptions, and one canary per banned path (`cells/canary.rs`) fails the
//! build if a path stops resolving. Every other width (the core's virtual columns, the screen's cells, the
//! terminal grid's glyphs, a menu's or a bar's label, an option's one-cell check) is computed from the
//! functions here.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

mod canary;

/// The cells a byte that is not UTF-8 takes: nvim draws it as `<xx>`.
pub const INVALID_BYTE_CELLS: usize = 4;

/// The characters nvim v0.12.6's `utf_printable` refuses above U+00FF (`mbyte.c` `nonprint`): format,
/// bidi-control and other invisible characters, shown as `<xxxx>`.
const NONPRINT: &[(u32, u32)] = &[
    (0x070f, 0x070f),
    (0x180b, 0x180e),
    (0x200b, 0x200f),
    (0x202a, 0x202e),
    (0x2060, 0x206f),
    (0xd800, 0xdfff),
    (0xfeff, 0xfeff),
    (0xfff9, 0xfffb),
    (0xfffe, 0xffff),
];

/// Whether `c` is a C0 control, DEL or a C1 control: a byte the terminal would act on (#1181).
#[must_use]
pub fn is_control(c: char) -> bool {
    let n = u32::from(c);
    n < 0x20 || (0x7f..0xa0).contains(&n)
}

/// How nvim v0.12.6 shows a char it does not print (`transchar`, #1181): `^X` for a C0 control and
/// `^?` for DEL (`<xx>` under `'display'` `uhex`), `<xx>` for a C1 control, `<xxxx>` for the format
/// characters nvim does not print. `None` for a printable char; a tab is the layout's.
#[must_use]
pub fn unprintable(c: char, uhex: bool) -> Option<String> {
    let n = u32::from(c);
    if n < 0x20 || n == 0x7f {
        return Some(if uhex {
            format!("<{n:02x}>")
        } else {
            format!("^{}", char::from_u32(n ^ 0x40).unwrap_or('?'))
        });
    }
    if (0x80..0xa0).contains(&n) {
        return Some(format!("<{n:02x}>"));
    }
    if n < NONPRINT[0].0 {
        return None;
    }
    NONPRINT
        .iter()
        .any(|&(a, b)| (a..=b).contains(&n))
        .then(|| format!("<{n:04x}>"))
}

/// The cells grapheme cluster `g` paints as when nvim would not print it raw: its unprintable chars
/// transcribed ([`unprintable`]), printable ones kept. `None` when `g` paints as itself. Only a cluster
/// that starts with an unprintable char, or holds a control anywhere, is transcribed: a zero-width joiner
/// inside an emoji sequence stays.
#[must_use]
pub fn transcribe(g: &str, uhex: bool) -> Option<String> {
    // The common case first: one printable ASCII byte (a layout asks for every grapheme of a line).
    if let [b] = g.as_bytes() {
        if (0x20..0x7f).contains(b) {
            return None;
        }
    }
    let first = g.chars().next()?;
    let head = unprintable(first, uhex);
    if head.is_none() && !g.chars().any(is_control) {
        return None;
    }
    let mut out = String::new();
    for (i, c) in g.chars().enumerate() {
        match unprintable(c, uhex) {
            Some(r) if i == 0 || is_control(c) => out.push_str(&r),
            _ => out.push(c),
        }
    }
    Some(out)
}

/// How nvim shows a byte that is not UTF-8: `<xx>`, lowercase hex (`transchar_hex`).
#[must_use]
pub fn invalid_byte_text(b: u8) -> String {
    format!("<{b:02x}>")
}

/// The `Extended_Pictographic` characters of Unicode 17.0 `emoji-data.txt`, assigned ones only: nvim
/// v0.12.7 reads the property through utf8proc, which gives a reserved code point none
/// (`strdisplaywidth()` of U+1F02C and U+1FC00 is 1).
const EXT_PICT: &[(u32, u32)] = &[
    (0x00a9, 0x00a9),
    (0x00ae, 0x00ae),
    (0x203c, 0x203c),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21a9, 0x21aa),
    (0x231a, 0x231b),
    (0x2328, 0x2328),
    (0x23cf, 0x23cf),
    (0x23e9, 0x23f3),
    (0x23f8, 0x23fa),
    (0x24c2, 0x24c2),
    (0x25aa, 0x25ab),
    (0x25b6, 0x25b6),
    (0x25c0, 0x25c0),
    (0x25fb, 0x25fe),
    (0x2600, 0x2604),
    (0x260e, 0x260e),
    (0x2611, 0x2611),
    (0x2614, 0x2615),
    (0x2618, 0x2618),
    (0x261d, 0x261d),
    (0x2620, 0x2620),
    (0x2622, 0x2623),
    (0x2626, 0x2626),
    (0x262a, 0x262a),
    (0x262e, 0x262f),
    (0x2638, 0x263a),
    (0x2640, 0x2640),
    (0x2642, 0x2642),
    (0x2648, 0x2653),
    (0x265f, 0x2660),
    (0x2663, 0x2663),
    (0x2665, 0x2666),
    (0x2668, 0x2668),
    (0x267b, 0x267b),
    (0x267e, 0x267f),
    (0x2692, 0x2697),
    (0x2699, 0x2699),
    (0x269b, 0x269c),
    (0x26a0, 0x26a1),
    (0x26a7, 0x26a7),
    (0x26aa, 0x26ab),
    (0x26b0, 0x26b1),
    (0x26bd, 0x26be),
    (0x26c4, 0x26c5),
    (0x26c8, 0x26c8),
    (0x26ce, 0x26cf),
    (0x26d1, 0x26d1),
    (0x26d3, 0x26d4),
    (0x26e9, 0x26ea),
    (0x26f0, 0x26f5),
    (0x26f7, 0x26fa),
    (0x26fd, 0x26fd),
    (0x2702, 0x2702),
    (0x2705, 0x2705),
    (0x2708, 0x270d),
    (0x270f, 0x270f),
    (0x2712, 0x2712),
    (0x2714, 0x2714),
    (0x2716, 0x2716),
    (0x271d, 0x271d),
    (0x2721, 0x2721),
    (0x2728, 0x2728),
    (0x2733, 0x2734),
    (0x2744, 0x2744),
    (0x2747, 0x2747),
    (0x274c, 0x274c),
    (0x274e, 0x274e),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2763, 0x2764),
    (0x2795, 0x2797),
    (0x27a1, 0x27a1),
    (0x27b0, 0x27b0),
    (0x27bf, 0x27bf),
    (0x2934, 0x2935),
    (0x2b05, 0x2b07),
    (0x2b1b, 0x2b1c),
    (0x2b50, 0x2b50),
    (0x2b55, 0x2b55),
    (0x3030, 0x3030),
    (0x303d, 0x303d),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1f004, 0x1f004),
    (0x1f0cf, 0x1f0cf),
    (0x1f170, 0x1f171),
    (0x1f17e, 0x1f17f),
    (0x1f18e, 0x1f18e),
    (0x1f191, 0x1f19a),
    (0x1f201, 0x1f202),
    (0x1f21a, 0x1f21a),
    (0x1f232, 0x1f23a),
    (0x1f250, 0x1f251),
    (0x1f300, 0x1f321),
    (0x1f324, 0x1f393),
    (0x1f396, 0x1f397),
    (0x1f399, 0x1f39b),
    (0x1f39e, 0x1f3f0),
    (0x1f3f3, 0x1f3f5),
    (0x1f3f7, 0x1f3fa),
    (0x1f400, 0x1f4fd),
    (0x1f4ff, 0x1f53d),
    (0x1f549, 0x1f54e),
    (0x1f550, 0x1f567),
    (0x1f56f, 0x1f570),
    (0x1f573, 0x1f57a),
    (0x1f587, 0x1f587),
    (0x1f58a, 0x1f58d),
    (0x1f590, 0x1f590),
    (0x1f595, 0x1f596),
    (0x1f5a4, 0x1f5a5),
    (0x1f5a8, 0x1f5a8),
    (0x1f5b1, 0x1f5b2),
    (0x1f5bc, 0x1f5bc),
    (0x1f5c2, 0x1f5c4),
    (0x1f5d1, 0x1f5d3),
    (0x1f5dc, 0x1f5de),
    (0x1f5e1, 0x1f5e1),
    (0x1f5e3, 0x1f5e3),
    (0x1f5e8, 0x1f5e8),
    (0x1f5ef, 0x1f5ef),
    (0x1f5f3, 0x1f5f3),
    (0x1f5fa, 0x1f64f),
    (0x1f680, 0x1f6c5),
    (0x1f6cb, 0x1f6d2),
    (0x1f6d5, 0x1f6d8),
    (0x1f6dc, 0x1f6e5),
    (0x1f6e9, 0x1f6e9),
    (0x1f6eb, 0x1f6ec),
    (0x1f6f0, 0x1f6f0),
    (0x1f6f3, 0x1f6fc),
    (0x1f7e0, 0x1f7eb),
    (0x1f7f0, 0x1f7f0),
    (0x1f90c, 0x1f93a),
    (0x1f93c, 0x1f945),
    (0x1f947, 0x1f9ff),
    (0x1fa70, 0x1fa7c),
    (0x1fa80, 0x1fa8a),
    (0x1fa8e, 0x1fac6),
    (0x1fac8, 0x1fac8),
    (0x1facd, 0x1fadc),
    (0x1fadf, 0x1faea),
    (0x1faef, 0x1faf8),
];

/// Whether `c` is emoji-like as nvim's `prop_is_emojilike` reads it: `Extended_Pictographic` or a regional
/// indicator (the halves of a flag).
fn emojilike(c: char) -> bool {
    let n = u32::from(c);
    (0x1f1e6..=0x1f1ff).contains(&n)
        || EXT_PICT
            .binary_search_by(|&(a, b)| {
                if n < a {
                    std::cmp::Ordering::Greater
                } else if n > b {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
}

/// The cells printable char `c` takes on its own, as nvim v0.12.7's `utf_char2cells` counts them with
/// `'emoji'` on and `'ambiwidth'` single (#830): its terminal width (0 for a combining mark), and 2 for an
/// emoji-like char from U+1F000 on that is not East Asian ambiguous, which the terminal width may call 1
/// (U+1F3F3 `🏳`, a lone regional indicator `🇰`).
#[must_use]
#[inline]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WIDTH: the one width model's char table (East Asian width, nvim's emoji rule)"
)]
pub fn char_cells(c: char) -> usize {
    let w = UnicodeWidthChar::width(c).unwrap_or(0);
    if w == 1
        && u32::from(c) >= 0x1f000
        && UnicodeWidthChar::width_cjk(c) == Some(1)
        && emojilike(c)
    {
        return 2;
    }
    w
}

/// Whether `c` is a printable char of no width of its own (a combining mark, a zero-width joiner, VS16):
/// it rides on the glyph before it. A control char is not (it has no terminal width at all).
#[must_use]
#[inline]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-WIDTH: the one width model's zero-width test"
)]
pub fn zero_width(c: char) -> bool {
    UnicodeWidthChar::width(c) == Some(0)
}

/// Whether a U+FE0F (VS16) right after `base` makes it an emoji presentation two cells wide, as nvim's
/// `utf_ptr2cells` does: a one-cell emoji-like char that is not ASCII (`❤️`, `©️`; a keycap's `1️⃣` stays one
/// cell).
#[must_use]
pub fn vs16_widens(base: char) -> bool {
    !base.is_ascii() && char_cells(base) == 1 && emojilike(base)
}

/// The display width, in terminal columns, of the grapheme cluster `g`: its base char's [`char_cells`],
/// floored at 1 for any non-empty cluster so a cluster always occupies at least one cell, and 2 for an emoji
/// presentation sequence ([`vs16_widens`]). 0 for an empty one. nvim v0.12.7 (`strdisplaywidth()`): `❤️` 2,
/// `❤︎` 1, `🇰🇷` 2, `1️⃣` 1, `👨‍👩‍👧` 2, `👍🏽` 2.
#[must_use]
pub fn cluster_width(g: &str) -> usize {
    let mut chars = g.chars();
    match chars.next() {
        None => 0,
        Some(base) if chars.next() == Some('\u{fe0f}') && vs16_widens(base) => 2,
        Some(base) => char_cells(base).max(1),
    }
}

/// The cells grapheme cluster `g` (not a tab) takes on the screen: its transcription's when nvim does not
/// print it raw ([`transcribe`]: `^A`, `<85>`, `<200b>`), else [`cluster_width`]. `after_invalid` is whether
/// a byte that is not UTF-8 comes right before it: a zero-width cluster there (a combining mark) composes
/// onto that byte's `<xx>`, as nvim counts it, and takes no cell.
#[must_use]
pub fn text_cells(g: &str, after_invalid: bool, uhex: bool) -> usize {
    if let [b] = g.as_bytes() {
        if (0x20..0x7f).contains(b) {
            return 1;
        }
    }
    if let Some(t) = transcribe(g, uhex) {
        return t.graphemes(true).map(cluster_width).sum();
    }
    if after_invalid && g.chars().next().is_some_and(zero_width) {
        return 0;
    }
    cluster_width(g)
}

/// The cells the text `s` (no tab) takes on the screen: the sum of its grapheme clusters' [`text_cells`].
/// The width a frontend menu, listing or popup measures a label with, so its columns match what the
/// screen paints and what nvim's `strdisplaywidth()` counts (#2067): a keycap `1️⃣` is one cell, `❤️` two.
#[must_use]
pub fn str_cells(s: &str, uhex: bool) -> usize {
    s.graphemes(true).map(|g| text_cells(g, false, uhex)).sum()
}

/// One display unit of a line: a grapheme cluster of a valid UTF-8 run, or one byte that belongs to no valid
/// char.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph<'a> {
    Text(&'a str),
    Byte(u8),
}

impl Glyph<'_> {
    /// Its length in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Glyph::Text(s) => s.len(),
            Glyph::Byte(_) => 1,
        }
    }

    /// Whether it is empty (never, for a glyph of [`glyphs`]).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The glyphs of `line` with their byte offsets: the grapheme clusters of each valid UTF-8 run, segmented as
/// if the run stood alone, and each byte that belongs to no valid char on its own, as the core's motions
/// count cells (#1232).
pub fn glyphs(line: &[u8]) -> impl Iterator<Item = (usize, Glyph<'_>)> {
    let base = line.as_ptr() as usize;
    line.utf8_chunks().flat_map(move |chunk| {
        let valid = chunk.valid();
        let at = valid.as_ptr() as usize - base;
        let bad = chunk.invalid();
        let bad_at = bad.as_ptr() as usize - base;
        valid
            .grapheme_indices(true)
            .map(move |(i, g)| (at + i, Glyph::Text(g)))
            .chain(
                bad.iter()
                    .enumerate()
                    .map(move |(i, &b)| (bad_at + i, Glyph::Byte(b))),
            )
    })
}

/// Where the last glyph of `line` (a line without its newline) starts, as [`glyphs`] splits it; `None` when
/// the line is empty. Reads only the end of the line.
#[must_use]
pub fn last_glyph(line: &[u8]) -> Option<usize> {
    (!line.is_empty()).then(|| crate::motion::prev_grapheme(line, line.len()))
}

/// The cells glyph `g` (not a tab) takes, `prev_invalid` being whether the glyph before it is a
/// [`Glyph::Byte`] (see [`text_cells`]).
#[must_use]
pub fn glyph_cells(g: Glyph<'_>, prev_invalid: bool, uhex: bool) -> usize {
    match g {
        Glyph::Text(s) => text_cells(s, prev_invalid, uhex),
        Glyph::Byte(_) => INVALID_BYTE_CELLS,
    }
}

/// The most stops a `'vartabstop'` / `'varsofttabstop'` list holds in ruse (nvim sets no limit).
pub const MAX_VAR_STOPS: usize = 64;
/// The widest tab stop nvim accepts (`TABSTOP_MAX`).
pub const MAX_STOP: usize = 9999;

/// A `'vartabstop'` / `'varsofttabstop'` list (#1163): the widths of the successive tab stops, the last
/// one repeating; empty when the option is unset. Parsed as nvim's `tabstop_set` does.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct VarStops {
    n: u8,
    stops: [u16; MAX_VAR_STOPS],
}

impl Default for VarStops {
    fn default() -> Self {
        VarStops::NONE
    }
}

impl VarStops {
    /// No stops (the option unset).
    pub const NONE: VarStops = VarStops {
        n: 0,
        stops: [0; MAX_VAR_STOPS],
    };

    /// Parse an option value: comma-separated widths `1..=`[`MAX_STOP`] (`""` and `"0"` mean unset).
    /// `None` for anything else, which nvim refuses with `E474`.
    #[must_use]
    pub fn parse(s: &str) -> Option<VarStops> {
        if s.is_empty() || s == "0" {
            return Some(VarStops::NONE);
        }
        let mut out = VarStops::NONE;
        for part in s.split(',') {
            if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let n: usize = part.parse().ok()?;
            if n == 0 || n > MAX_STOP || usize::from(out.n) == MAX_VAR_STOPS {
                return None;
            }
            out.stops[usize::from(out.n)] = u16::try_from(n).ok()?;
            out.n += 1;
        }
        Some(out)
    }

    /// The number of stops (`tabstop_count`).
    #[must_use]
    pub fn count(&self) -> usize {
        usize::from(self.n)
    }

    /// Whether the list is empty (the option unset).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// The stop widths.
    #[must_use]
    pub fn stops(&self) -> &[u16] {
        &self.stops[..self.count()]
    }

    /// The sum of the first `k` stop widths (`get_vts_sum`).
    #[must_use]
    pub fn sum(&self, k: usize) -> usize {
        let s = self.stops();
        let inside: usize = s.iter().take(k).map(|&w| usize::from(w)).sum();
        inside + k.saturating_sub(s.len()) * usize::from(*s.last().unwrap_or(&0))
    }
}

/// How a line's cells are counted (#1640): its tab stops and whether `'display'` holds `uhex`, which shows a
/// control char as `<xx>` (4 cells) rather than `^X` (2). Every core virtual-column computation takes one, so
/// the core counts the cells the renderer paints; a View's comes from [`crate::View::cell_rules`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct CellRules {
    /// The tab stops (`'tabstop'`, `'vartabstop'`).
    pub tabs: Tabs,
    /// `'display'` `uhex`.
    pub uhex: bool,
}

impl CellRules {
    /// `tabs` with `uhex`.
    #[must_use]
    pub const fn new(tabs: Tabs, uhex: bool) -> CellRules {
        CellRules { tabs, uhex }
    }

    /// A stop every `ts` columns and no `uhex`: the tests' rules.
    #[cfg(test)]
    pub(crate) const fn plain(ts: usize) -> CellRules {
        CellRules::new(Tabs::uniform(ts), false)
    }

    /// The cells grapheme cluster `g` (not a tab) takes under these rules ([`text_cells`]).
    #[must_use]
    pub fn text_cells(self, g: &str, after_invalid: bool) -> usize {
        text_cells(g, after_invalid, self.uhex)
    }
}

/// The tab stops a line is laid out with (#1163): `'tabstop'` and, when set, `'vartabstop'`, which then
/// wins. Every width and column computation that meets a `<Tab>` goes through this, as nvim's goes
/// through `tabstop_padding` and friends (`indent.c`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Tabs {
    ts: usize,
    vts: VarStops,
}

impl From<usize> for Tabs {
    fn from(ts: usize) -> Tabs {
        Tabs::uniform(ts)
    }
}

impl Tabs {
    /// A stop every `ts` columns.
    #[must_use]
    pub const fn uniform(ts: usize) -> Tabs {
        Tabs {
            ts: if ts == 0 { 1 } else { ts },
            vts: VarStops::NONE,
        }
    }

    /// `'tabstop'` `ts` with `'vartabstop'` `vts`.
    #[must_use]
    pub fn new(ts: usize, vts: VarStops) -> Tabs {
        Tabs { ts: ts.max(1), vts }
    }

    /// `'tabstop'`.
    #[must_use]
    pub fn tabstop(&self) -> usize {
        self.ts
    }

    /// `'vartabstop'`.
    #[must_use]
    pub fn var(&self) -> &VarStops {
        &self.vts
    }

    /// The cells a `<Tab>` starting at virtual column `col` takes (`tabstop_padding`).
    #[must_use]
    pub fn padding(&self, col: usize) -> usize {
        padding(col, self.ts, &self.vts)
    }

    /// The width of the tab interval holding `col`, or (`left`) the one before it (`tabstop_at`).
    #[must_use]
    pub fn interval_width(&self, col: usize, left: bool) -> usize {
        let s = self.vts.stops();
        if s.is_empty() {
            return self.ts;
        }
        let mut tabcol = 0usize;
        for (t, &w) in s.iter().enumerate() {
            tabcol += usize::from(w);
            if tabcol > col {
                return if left && t == 0 {
                    col
                } else if left {
                    usize::from(s[t - 1])
                } else {
                    usize::from(w)
                };
            }
        }
        usize::from(s[s.len() - 1])
    }

    /// The column the tab interval holding `col` starts at (`tabstop_start`).
    #[must_use]
    pub fn start_col(&self, col: usize) -> usize {
        start_col(col, self.ts, &self.vts)
    }

    /// The tabs and spaces that fill the columns `[from, to)` (`tabstop_fromto`).
    #[must_use]
    pub fn fromto(&self, from_col: usize, to_col: usize) -> (usize, usize) {
        let (from, to) = (from_col, to_col);
        let spaces = to.saturating_sub(from);
        let s = self.vts.stops();
        if s.is_empty() {
            let ts = self.ts;
            let initspc = ts - from % ts;
            let (mut tabs, mut sp) = (0, spaces);
            if sp >= initspc {
                sp -= initspc;
                tabs += 1;
            }
            return (tabs + sp / ts, sp % ts);
        }
        let mut tabcol = 0usize;
        let mut t = 0usize;
        let mut pad = None;
        while t < s.len() {
            tabcol += usize::from(s[t]);
            if tabcol > from {
                pad = Some(tabcol - from);
                break;
            }
            t += 1;
        }
        let last = usize::from(s[s.len() - 1]);
        let pad = pad.unwrap_or_else(|| last - (from - tabcol) % last);
        if spaces < pad {
            return (0, spaces);
        }
        let (mut tabs, mut sp) = (1usize, spaces - pad);
        while sp != 0 {
            t += 1;
            if t >= s.len() {
                break;
            }
            let w = usize::from(s[t]);
            if sp < w {
                return (tabs, sp);
            }
            tabs += 1;
            sp -= w;
        }
        (tabs + sp / last, sp % last)
    }

    /// The leading whitespace that spans `cols` columns from column 0: tabs then spaces (`noexpandtab`).
    #[must_use]
    pub fn fill(&self, cols: usize) -> Vec<u8> {
        let (t, s) = self.fromto(0, cols);
        let mut v = vec![b'\t'; t];
        v.extend(std::iter::repeat_n(b' ', s));
        v
    }
}

/// `tabstop_padding` for `'tabstop'` (or `'softtabstop'`) `ts` and the stops `vts`.
#[must_use]
pub fn padding(col: usize, ts: usize, vts: &VarStops) -> usize {
    let s = vts.stops();
    if s.is_empty() {
        let ts = if ts == 0 { 8 } else { ts };
        return ts - col % ts;
    }
    let mut tabcol = 0usize;
    for &w in s {
        tabcol += usize::from(w);
        if tabcol > col {
            return tabcol - col;
        }
    }
    let last = usize::from(s[s.len() - 1]);
    last - (col - tabcol) % last
}

/// `tabstop_start` for `ts` (or `'softtabstop'`) and the stops `vts`.
#[must_use]
pub fn start_col(col: usize, ts: usize, vts: &VarStops) -> usize {
    let s = vts.stops();
    if s.is_empty() {
        let ts = ts.max(1);
        return col - col % ts;
    }
    let mut tabcol = 0usize;
    for &w in s {
        tabcol += usize::from(w);
        if tabcol > col {
            return tabcol - usize::from(w);
        }
    }
    let last = usize::from(s[s.len() - 1]);
    let excess = tabcol % last;
    col - (col - excess) % last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(s: &str) -> Tabs {
        Tabs::new(8, VarStops::parse(s).expect("valid"))
    }

    /// #2067: nvim v0.12.7 `strdisplaywidth()`: `1️⃣` 1, `❤️` 2, `가나` 4, `a^A` 3, `🇰🇷` 2.
    #[test]
    fn str_cells_follows_strdisplaywidth() {
        assert_eq!(str_cells("1\u{fe0f}\u{20e3}", false), 1);
        assert_eq!(str_cells("\u{2764}\u{fe0f}", false), 2);
        assert_eq!(str_cells("가나", false), 4);
        assert_eq!(str_cells("a\u{1}", false), 3);
        assert_eq!(str_cells("a\u{1}", true), 5, "uhex: <01>");
        assert_eq!(str_cells("\u{1f1f0}\u{1f1f7}", false), 2);
        assert_eq!(str_cells("", false), 0);
    }

    /// #1163: nvim's `tabstop_padding`, `tabstop_at`, `tabstop_start`, `tabstop_fromto`.
    #[test]
    fn var_tab_stops_follow_nvim() {
        let t = tabs("4,8");
        assert_eq!(
            (t.padding(0), t.padding(3), t.padding(4), t.padding(12)),
            (4, 1, 8, 8)
        );
        assert_eq!((t.padding(13), t.padding(20)), (7, 8));
        assert_eq!(
            (
                t.interval_width(0, false),
                t.interval_width(4, false),
                t.interval_width(30, false)
            ),
            (4, 8, 8)
        );
        assert_eq!(
            (t.interval_width(4, true), t.interval_width(2, true)),
            (4, 2)
        );
        assert_eq!(
            (t.start_col(3), t.start_col(5), t.start_col(13)),
            (0, 4, 12)
        );
        assert_eq!(t.fromto(0, 8), (1, 4));
        assert_eq!(t.fromto(0, 12), (2, 0));
        assert_eq!(t.fromto(5, 21), (2, 1));
        assert_eq!(tabs("3,8").fill(12), b"\t\t ".to_vec());
        assert_eq!(Tabs::uniform(4).fromto(2, 9), (2, 1));
        let v = VarStops::parse("2,6").expect("valid");
        assert_eq!((v.sum(0), v.sum(2), v.sum(4)), (0, 8, 20));
        assert_eq!(VarStops::parse(""), Some(VarStops::NONE));
        assert_eq!(VarStops::parse("0"), Some(VarStops::NONE));
        for bad in ["4,0", "a", "4,", ",4", "4,,8", "-1", "10000"] {
            assert_eq!(VarStops::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn widths_match_nvim() {
        // Probed in nvim 0.12.6 with `virtcol()` on each byte.
        assert_eq!(glyph_cells(Glyph::Byte(0xff), false, false), 4);
        assert_eq!(text_cells("\u{1}", false, false), 2, "^A");
        assert_eq!(text_cells("\u{1}", false, true), 4, "<01> under uhex");
        assert_eq!(text_cells("\u{7f}", false, false), 2, "^?");
        assert_eq!(text_cells("\u{85}", false, false), 4, "<85>");
        assert_eq!(text_cells("\u{feff}", false, false), 6, "<feff>");
        assert_eq!(text_cells("\u{a0}", false, false), 1);
        assert_eq!(text_cells("中", false, false), 2);
        assert_eq!(
            text_cells("\u{301}", false, false),
            1,
            "a lone mark shows on a cell"
        );
        assert_eq!(
            text_cells("\u{301}", true, false),
            0,
            "a mark after <ff> composes onto it"
        );
        assert_eq!(text_cells("e\u{301}", true, false), 1);
    }

    /// #830: emoji clusters, probed in nvim v0.12.7 with `strdisplaywidth()` (and `virtcol()` of the char
    /// after each, which agrees).
    #[test]
    fn emoji_widths_match_nvim() {
        let cases: &[(&str, &str, usize)] = &[
            ("heart", "\u{2764}", 1),
            ("heart VS16", "\u{2764}\u{fe0f}", 2),
            ("heart VS15", "\u{2764}\u{fe0e}", 1),
            ("grin", "\u{1f600}", 2),
            ("grin VS15", "\u{1f600}\u{fe0e}", 2),
            ("grin VS16", "\u{1f600}\u{fe0f}", 2),
            ("flag KR", "\u{1f1f0}\u{1f1f7}", 2),
            ("lone regional indicator", "\u{1f1f0}", 2),
            ("keycap 1", "1\u{fe0f}\u{20e3}", 1),
            ("keycap # without VS16", "#\u{20e3}", 1),
            ("digit VS16", "1\u{fe0f}", 1),
            ("ascii VS16", "a\u{fe0f}", 1),
            (
                "ZWJ family",
                "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
                2,
            ),
            ("thumbs up, skin tone", "\u{1f44d}\u{1f3fd}", 2),
            ("lone skin tone", "\u{1f3fd}", 2),
            ("rainbow flag", "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}", 2),
            ("white flag", "\u{1f3f3}", 2),
            ("copyright", "\u{a9}", 1),
            ("copyright VS16", "\u{a9}\u{fe0f}", 2),
            ("trade mark VS16", "\u{2122}\u{fe0f}", 2),
            ("umbrella VS15", "\u{2614}\u{fe0e}", 2),
            ("arrow VS16", "\u{2194}\u{fe0f}", 2),
            ("sun VS16", "\u{2600}\u{fe0f}", 2),
            ("CJK VS16", "\u{4e00}\u{fe0f}", 2),
            (
                "eye in speech bubble",
                "\u{1f441}\u{fe0f}\u{200d}\u{1f5e8}\u{fe0f}",
                2,
            ),
            ("thermometer", "\u{1f321}", 2),
            ("not emoji-like", "\u{1f322}", 1),
            ("ambiguous A button", "\u{1f170}", 1),
            ("ambiguous A button VS16", "\u{1f170}\u{fe0f}", 2),
            ("reserved", "\u{1fc00}", 1),
        ];
        for &(name, g, cells) in cases {
            assert_eq!(g.graphemes(true).count(), 1, "{name} is one cluster");
            assert_eq!(cluster_width(g), cells, "{name}");
            assert_eq!(text_cells(g, false, false), cells, "{name}");
        }
        // Three regional indicators are a flag and a lone half: 4 cells.
        let three = "\u{1f1f0}\u{1f1f7}\u{1f1fa}";
        assert_eq!(three.graphemes(true).map(cluster_width).sum::<usize>(), 4);
    }

    #[test]
    fn ext_pict_is_sorted_and_disjoint() {
        assert!(EXT_PICT.windows(2).all(|w| w[0].1 < w[1].0));
        assert!(EXT_PICT.iter().all(|&(a, b)| a <= b));
    }

    #[test]
    fn glyphs_split_invalid_bytes_and_keep_clusters() {
        let line = b"e\xcc\x81\xff\xea\xb0a";
        let got: Vec<_> = glyphs(line).collect();
        assert_eq!(
            got,
            vec![
                (0, Glyph::Text("e\u{301}")),
                (3, Glyph::Byte(0xff)),
                (4, Glyph::Byte(0xea)),
                (5, Glyph::Byte(0xb0)),
                (6, Glyph::Text("a")),
            ]
        );
        assert_eq!(invalid_byte_text(0xff), "<ff>");
    }
}
