//! Kitty graphics-protocol lowering for inline images (F-031 slice 3b). PURE and terminal-free: it builds
//! the `APC _G` escape byte strings and reconciles on-screen placements against a frame; the render loop
//! (slice 3b-2b) does the file IO and writes the bytes. No `image` crate — Kitty decodes PNG itself
//! (`f=100`), so we hand it the file's raw bytes. See docs/design/rich-rendering.md §8.3-8.7.

use std::collections::HashMap;

/// Base64 (standard alphabet, padded) — the encoding Kitty payloads use. Hand-rolled to avoid a dep.
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(A[(n >> 18 & 63) as usize] as char);
        out.push(A[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            A[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            A[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// A resident image's id: a hash of its file, the file's version and its cell box ([`image_id`]).
pub type ImageId = u32;

/// The base64 chunk size Kitty accepts per `APC` (payload is split into `m=1` continuations).
const CHUNK: usize = 4096;

/// Where an image sits on screen, in CELLS — the unit the placement diff compares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placement {
    pub row: u16,
    pub col: u16,
    pub cols: u16,
    pub rows: u16,
}

/// One image block a frame shows: the file, the version of it that was measured, the id its placeholder
/// cells name ([`image_id`] of the three plus the box size) and where it sits.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImageBlock {
    pub path: String,
    /// The file's version (its length and modification time) when the frame read its dimensions.
    pub generation: u64,
    pub id: ImageId,
    pub at: Placement,
}

/// The `APC _G a=t` TRANSMIT command for a PNG image: `f=100` (PNG), `i=<id>`, base64 payload chunked at
/// [`CHUNK`] bytes with `m=1` on every chunk but the last. Kitty decodes the PNG itself.
pub fn transmit_png(id: ImageId, png: &[u8]) -> Vec<u8> {
    let payload = base64(png);
    let bytes = payload.as_bytes();
    let mut out = Vec::new();
    if bytes.is_empty() {
        return out;
    }
    let mut chunks = bytes.chunks(CHUNK).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        let more = if chunks.peek().is_some() { 1 } else { 0 };
        out.extend_from_slice(b"\x1b_G");
        if first {
            // Only the FIRST chunk carries the control keys; continuations carry `m` alone. `q=2`
            // suppresses the terminal's OK/error reply so it never lands in the editor's input stream.
            out.extend_from_slice(format!("a=t,f=100,i={id},q=2,m={more}").as_bytes());
            first = false;
        } else {
            out.extend_from_slice(format!("m={more}").as_bytes());
        }
        out.push(b';');
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// `a=d,d=I,i=<id>` — delete image `id`'s placements and free its data (uppercase `I`), for an image the
/// resident registry evicts (#2101).
pub fn delete_image(id: ImageId) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes()
}

/// `a=d,d=A` — delete ALL placements and free ALL images. Emitted on exit so no inline image is left
/// drawn on the terminal after the editor quits (F-031 slice 3b-2b cleanup).
pub fn delete_all() -> Vec<u8> {
    b"\x1b_Ga=d,d=A\x1b\\".to_vec()
}

/// Parse a PNG's pixel dimensions from its IHDR (`(width, height)`), or `None` if the bytes are not a PNG.
/// The 8-byte signature is followed by the IHDR chunk whose data starts at byte 16: width then height, big-
/// endian u32. Kitty needs no client decode, but we read the size to choose the block's cell height.
pub fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8] = &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
    if bytes.len() < 24 || &bytes[..8] != SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

/// The cell height (rows) to show an `img_w × img_h`-px image across `cols` cells, preserving aspect.
/// `cell_aspect` = cell width ÷ cell height (≈ 0.5 for a typical monospace cell). Clamped to `[1, max_rows]`.
pub fn fit_rows(img_w: u32, img_h: u32, cols: u16, cell_aspect: f32, max_rows: u16) -> u16 {
    if img_w == 0 || cols == 0 {
        return 1;
    }
    let rows = (f32::from(cols) * (img_h as f32 / img_w as f32) * cell_aspect).round();
    (rows as u16).clamp(1, max_rows)
}

/// The cell WIDTH (cols) to show an `img_w × img_h`-px image `rows` cells tall, preserving aspect —
/// the inverse of [`fit_rows`]. `cell_aspect` = cell width ÷ cell height (≈ 0.5). Clamped to `[1, max_cols]`.
/// Used to size an image to its natural aspect within the block (then centred) rather than stretching it.
pub fn fit_cols(img_w: u32, img_h: u32, rows: u16, cell_aspect: f32, max_cols: u16) -> u16 {
    if img_h == 0 || rows == 0 {
        return 1;
    }
    let cols = (f32::from(rows) / cell_aspect * (img_w as f32 / img_h as f32)).round();
    (cols as u16).clamp(1, max_cols)
}

/// Wrap a raw terminal escape in the tmux PASSTHROUGH envelope (`\x1bPtmux; … \x1b\\`) so tmux forwards it
/// to the OUTER terminal instead of swallowing it — every inner `\x1b` is doubled per the tmux contract.
/// Needed for Kitty graphics inside tmux (with `set -g allow-passthrough on`). F-031 slice 3b-2b.
pub fn wrap_tmux(escape: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(escape.len() + 10);
    out.extend_from_slice(b"\x1bPtmux;");
    for &b in escape {
        if b == 0x1b {
            out.push(0x1b);
        }
        out.push(b);
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// A stable image id from its source path, the file's version and the `cols x rows` cell box it is placed
/// in — a hash, so re-opening the same file at the same size reuses the Kitty id. The version (`generation`,
/// from the file's length and modification time) is part of it so a rewritten file gets a new id and is sent
/// again rather than showing the old pixels (#838). The size is part of it because a virtual placement has
/// one box: two windows of different widths, or a resize, show one image at two sizes, and each needs its
/// own placement for its placeholder cells to name (#1003). Masked to 24 bits (forced non-zero) so the id
/// fits exactly in a placeholder cell's fg RGB colour (F-031 slice 3b-2c Unicode placeholders), which passes
/// through tmux. Two blocks on screen whose hashes collide in 24 bits would show one image for both; with a
/// few dozen ids live the odds are around one in a hundred thousand, accepted rather than allocating ids.
pub fn image_id(path: &str, generation: u64, cols: u16, rows: u16) -> ImageId {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (path, generation, cols, rows).hash(&mut h);
    ((h.finish() as u32) & 0x00FF_FFFF) | 1
}

/// The image id encoded as an `(r, g, b)` foreground colour — how a Unicode placeholder cell names its
/// image (the terminal reads the id back from the cell colour). F-031 slice 3b-2c.
pub fn id_rgb(id: ImageId) -> (u8, u8, u8) {
    (
        ((id >> 16) & 0xff) as u8,
        ((id >> 8) & 0xff) as u8,
        (id & 0xff) as u8,
    )
}

/// The Unicode placeholder character (Kitty): a cell holding this + row/col diacritics displays the
/// matching slice of a virtually-placed image.
const PLACEHOLDER: char = '\u{10EEEE}';

/// The Kitty `rowcolumn-diacritics` table: index `i` (0-based) maps to the combining codepoint that encodes
/// the value `i`. A placeholder cell for image row `r`, column `c` is
/// `PLACEHOLDER + DIACRITICS[r] + DIACRITICS[c]`. This is upstream's table verbatim, all 297 entries in order:
/// <https://github.com/kovidgoyal/kitty/blob/057ce6618068f0ca1b43ed62c0ca1ab7d57a1347/gen/rowcolumn-diacritics.txt>
/// (file last changed in kitty commit a79dd399). A wrong entry places the wrong image slice in that cell, so
/// every index is load-bearing; the unit test pins the length, both ends and the sort order.
#[rustfmt::skip]
const DIACRITICS: &[char] = &[
    '\u{0305}','\u{030D}','\u{030E}','\u{0310}','\u{0312}','\u{033D}','\u{033E}','\u{033F}','\u{0346}','\u{034A}',
    '\u{034B}','\u{034C}','\u{0350}','\u{0351}','\u{0352}','\u{0357}','\u{035B}','\u{0363}','\u{0364}','\u{0365}',
    '\u{0366}','\u{0367}','\u{0368}','\u{0369}','\u{036A}','\u{036B}','\u{036C}','\u{036D}','\u{036E}','\u{036F}',
    '\u{0483}','\u{0484}','\u{0485}','\u{0486}','\u{0487}','\u{0592}','\u{0593}','\u{0594}','\u{0595}','\u{0597}',
    '\u{0598}','\u{0599}','\u{059C}','\u{059D}','\u{059E}','\u{059F}','\u{05A0}','\u{05A1}','\u{05A8}','\u{05A9}',
    '\u{05AB}','\u{05AC}','\u{05AF}','\u{05C4}','\u{0610}','\u{0611}','\u{0612}','\u{0613}','\u{0614}','\u{0615}',
    '\u{0616}','\u{0617}','\u{0657}','\u{0658}','\u{0659}','\u{065A}','\u{065B}','\u{065D}','\u{065E}','\u{06D6}',
    '\u{06D7}','\u{06D8}','\u{06D9}','\u{06DA}','\u{06DB}','\u{06DC}','\u{06DF}','\u{06E0}','\u{06E1}','\u{06E2}',
    '\u{06E4}','\u{06E7}','\u{06E8}','\u{06EB}','\u{06EC}','\u{0730}','\u{0732}','\u{0733}','\u{0735}','\u{0736}',
    '\u{073A}','\u{073D}','\u{073F}','\u{0740}','\u{0741}','\u{0743}','\u{0745}','\u{0747}','\u{0749}','\u{074A}',
    '\u{07EB}','\u{07EC}','\u{07ED}','\u{07EE}','\u{07EF}','\u{07F0}','\u{07F1}','\u{07F3}','\u{0816}','\u{0817}',
    '\u{0818}','\u{0819}','\u{081B}','\u{081C}','\u{081D}','\u{081E}','\u{081F}','\u{0820}','\u{0821}','\u{0822}',
    '\u{0823}','\u{0825}','\u{0826}','\u{0827}','\u{0829}','\u{082A}','\u{082B}','\u{082C}','\u{082D}','\u{0951}',
    '\u{0953}','\u{0954}','\u{0F82}','\u{0F83}','\u{0F86}','\u{0F87}','\u{135D}','\u{135E}','\u{135F}','\u{17DD}',
    '\u{193A}','\u{1A17}','\u{1A75}','\u{1A76}','\u{1A77}','\u{1A78}','\u{1A79}','\u{1A7A}','\u{1A7B}','\u{1A7C}',
    '\u{1B6B}','\u{1B6D}','\u{1B6E}','\u{1B6F}','\u{1B70}','\u{1B71}','\u{1B72}','\u{1B73}','\u{1CD0}','\u{1CD1}',
    '\u{1CD2}','\u{1CDA}','\u{1CDB}','\u{1CE0}','\u{1DC0}','\u{1DC1}','\u{1DC3}','\u{1DC4}','\u{1DC5}','\u{1DC6}',
    '\u{1DC7}','\u{1DC8}','\u{1DC9}','\u{1DCB}','\u{1DCC}','\u{1DD1}','\u{1DD2}','\u{1DD3}','\u{1DD4}','\u{1DD5}',
    '\u{1DD6}','\u{1DD7}','\u{1DD8}','\u{1DD9}','\u{1DDA}','\u{1DDB}','\u{1DDC}','\u{1DDD}','\u{1DDE}','\u{1DDF}',
    '\u{1DE0}','\u{1DE1}','\u{1DE2}','\u{1DE3}','\u{1DE4}','\u{1DE5}','\u{1DE6}','\u{1DFE}','\u{20D0}','\u{20D1}',
    '\u{20D4}','\u{20D5}','\u{20D6}','\u{20D7}','\u{20DB}','\u{20DC}','\u{20E1}','\u{20E7}','\u{20E9}','\u{20F0}',
    '\u{2CEF}','\u{2CF0}','\u{2CF1}','\u{2DE0}','\u{2DE1}','\u{2DE2}','\u{2DE3}','\u{2DE4}','\u{2DE5}','\u{2DE6}',
    '\u{2DE7}','\u{2DE8}','\u{2DE9}','\u{2DEA}','\u{2DEB}','\u{2DEC}','\u{2DED}','\u{2DEE}','\u{2DEF}','\u{2DF0}',
    '\u{2DF1}','\u{2DF2}','\u{2DF3}','\u{2DF4}','\u{2DF5}','\u{2DF6}','\u{2DF7}','\u{2DF8}','\u{2DF9}','\u{2DFA}',
    '\u{2DFB}','\u{2DFC}','\u{2DFD}','\u{2DFE}','\u{2DFF}','\u{A66F}','\u{A67C}','\u{A67D}','\u{A6F0}','\u{A6F1}',
    '\u{A8E0}','\u{A8E1}','\u{A8E2}','\u{A8E3}','\u{A8E4}','\u{A8E5}','\u{A8E6}','\u{A8E7}','\u{A8E8}','\u{A8E9}',
    '\u{A8EA}','\u{A8EB}','\u{A8EC}','\u{A8ED}','\u{A8EE}','\u{A8EF}','\u{A8F0}','\u{A8F1}','\u{AAB0}','\u{AAB2}',
    '\u{AAB3}','\u{AAB7}','\u{AAB8}','\u{AABE}','\u{AABF}','\u{AAC1}','\u{FE20}','\u{FE21}','\u{FE22}','\u{FE23}',
    '\u{FE24}','\u{FE25}','\u{FE26}','\u{10A0F}','\u{10A38}','\u{1D185}','\u{1D186}','\u{1D187}','\u{1D188}','\u{1D189}',
    '\u{1D1AA}','\u{1D1AB}','\u{1D1AC}','\u{1D1AD}','\u{1D242}','\u{1D243}','\u{1D244}',
];

/// The maximum image row/column a placeholder can encode (the diacritics table length).
pub const MAX_PLACEHOLDER: u16 = DIACRITICS.len() as u16;

/// A Unicode placeholder CELL for image `(row, col)`: the placeholder char plus the row and column
/// diacritics. Painted into the grid with `fg = id_rgb(id)`; the terminal composites the image slice there
/// (F-031 slice 3b-2c). `row`/`col` beyond the table are clamped to the last entry.
pub fn placeholder_cell(row: u16, col: u16) -> String {
    let d = |v: u16| DIACRITICS[(v as usize).min(DIACRITICS.len() - 1)];
    let mut s = String::with_capacity(12);
    s.push(PLACEHOLDER);
    s.push(d(row));
    s.push(d(col));
    s
}

/// The `a=p, U=1` VIRTUAL placement — display image `id` in a `cols × rows` cell box wherever its Unicode
/// placeholder cells are painted (NOT at the cursor). F-031 slice 3b-2c.
pub fn virtual_place(id: ImageId, cols: u16, rows: u16) -> Vec<u8> {
    format!("\x1b_Ga=p,U=1,i={id},c={cols},r={rows},q=2\x1b\\").into_bytes()
}

/// How many transmitted images the terminal keeps while none of them is on screen.
pub const MAX_RESIDENT: usize = 32;
/// How many bytes of transmitted image files the terminal keeps while they are off screen (64 MiB).
pub const MAX_RESIDENT_BYTES: usize = 64 << 20;

/// One transmitted image: the frame that last placed it and the size of the file sent.
#[derive(Clone, Copy, Debug)]
struct Sent {
    last: u64,
    bytes: usize,
}

/// The images transmitted to the terminal (#838, #2101), least recently placed first out. An image off
/// screen stays sent, so scrolling it out and back does not send it again, until the registry holds more
/// than its count or byte cap; then the least recently placed are freed with [`delete_image`]. An image
/// placed in the current frame is never freed.
#[derive(Debug)]
pub struct Resident {
    sent: HashMap<ImageId, Sent>,
    frame: u64,
    bytes: usize,
    max_count: usize,
    max_bytes: usize,
}

impl Default for Resident {
    fn default() -> Self {
        Resident::with_caps(MAX_RESIDENT, MAX_RESIDENT_BYTES)
    }
}

impl Resident {
    /// A registry that keeps at most `max_count` images and `max_bytes` bytes beyond those on screen.
    pub fn with_caps(max_count: usize, max_bytes: usize) -> Resident {
        Resident {
            sent: HashMap::new(),
            frame: 0,
            bytes: 0,
            max_count,
            max_bytes,
        }
    }

    /// Forget every image: the terminal's were deleted (suspend, exit).
    pub fn clear(&mut self) {
        self.sent.clear();
        self.bytes = 0;
    }

    /// Whether image `id` is transmitted.
    pub fn contains(&self, id: ImageId) -> bool {
        self.sent.contains_key(&id)
    }

    /// How many images are transmitted.
    pub fn len(&self) -> usize {
        self.sent.len()
    }

    /// Whether no image is transmitted.
    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }

    /// The ids to free, least recently placed first, until the registry is within its caps. Only images
    /// not placed in the current frame are candidates.
    fn evict(&mut self) -> Vec<ImageId> {
        let mut old: Vec<(u64, ImageId)> = self
            .sent
            .iter()
            .filter(|(_, s)| s.last < self.frame)
            .map(|(&id, s)| (s.last, id))
            .collect();
        old.sort_unstable();
        let mut freed = Vec::new();
        for (_, id) in old {
            if self.sent.len() <= self.max_count && self.bytes <= self.max_bytes {
                break;
            }
            if let Some(s) = self.sent.remove(&id) {
                self.bytes -= s.bytes;
                freed.push(id);
            }
        }
        freed
    }
}

/// The post-flush GRAPHICS PASS (§8.8, Unicode placeholders): TRANSMIT each visible image once and create
/// its `U=1` VIRTUAL placement — nothing is drawn at the cursor. The image is shown by the placeholder CELLS
/// `paint_pane` painted (which ride tmux's normal cell rendering, so pane offset + clipping are automatic).
/// `read_png(block)` returns the file's bytes when it is a usable image of the block's version (the caller
/// bounds + verifies PNG); a block that fails to load is skipped (its placeholder cells then reference no
/// image → a blank band) and tried again next frame. Then the images over the registry's caps are freed.
pub fn graphics_pass<W: std::io::Write>(
    out: &mut W,
    images: &[ImageBlock],
    resident: &mut Resident,
    tmux: bool,
    mut read_png: impl FnMut(&ImageBlock) -> Option<Vec<u8>>,
) -> std::io::Result<()> {
    // The transmit + virtual-placement APCs carry NO position, so they need the tmux passthrough envelope
    // (tmux would otherwise swallow them) but are sent once per image, not per frame.
    let apc = |bytes: Vec<u8>| if tmux { wrap_tmux(&bytes) } else { bytes };
    resident.frame += 1;
    let frame = resident.frame;
    for block in images {
        if let Some(sent) = resident.sent.get_mut(&block.id) {
            sent.last = frame; // already transmitted + virtually placed; the painted cells drive display
            continue;
        }
        if let Some(png) = read_png(block) {
            out.write_all(&apc(transmit_png(block.id, &png)))?;
            out.write_all(&apc(virtual_place(block.id, block.at.cols, block.at.rows)))?;
            resident.bytes += png.len();
            resident.sent.insert(
                block.id,
                Sent {
                    last: frame,
                    bytes: png.len(),
                },
            );
        }
    }
    for id in resident.evict() {
        out.write_all(&apc(delete_image(id)))?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block for `path` at version `generation`, placed in a `cols x rows` box at the origin.
    fn block(path: &str, generation: u64, cols: u16, rows: u16) -> ImageBlock {
        ImageBlock {
            path: path.into(),
            generation,
            id: image_id(path, generation, cols, rows),
            at: Placement {
                row: 0,
                col: 0,
                cols,
                rows,
            },
        }
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn transmit_wraps_apc_and_marks_continuations() {
        // A payload larger than one chunk splits into m=1 … m=0 across multiple APCs.
        let big = vec![0u8; CHUNK * 2]; // base64 is longer than the raw, so ≥3 chunks
        let out = transmit_png(7, &big);
        let s = String::from_utf8_lossy(&out);
        assert!(
            s.starts_with("\x1b_Ga=t,f=100,i=7,q=2,m=1;"),
            "first chunk carries the keys"
        );
        assert!(s.contains("\x1b_Gm=0;"), "the last chunk is marked m=0");
        assert!(s.ends_with("\x1b\\"), "each chunk is APC-terminated");
        assert!(!out.is_empty());
    }

    #[test]
    fn png_dimensions_reads_ihdr_and_rejects_non_png() {
        // Minimal PNG header: signature + IHDR length + "IHDR" + 4x4 dimensions.
        let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        png.extend_from_slice(&[0, 0, 0, 13]); // IHDR length
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&64u32.to_be_bytes()); // width
        png.extend_from_slice(&48u32.to_be_bytes()); // height
        assert_eq!(png_dimensions(&png), Some((64, 48)));
        assert_eq!(png_dimensions(b"not a png at all really"), None);
    }

    #[test]
    fn fit_rows_preserves_aspect_and_clamps() {
        // A 100x100 square across 10 cells, cells twice as tall as wide (aspect 0.5) -> 5 rows.
        assert_eq!(fit_rows(100, 100, 10, 0.5, 40), 5);
        // A wide banner is at least 1 row.
        assert_eq!(fit_rows(1000, 10, 10, 0.5, 40), 1);
        // Clamped to max_rows.
        assert_eq!(fit_rows(10, 1000, 10, 0.5, 40), 40);
    }

    #[test]
    fn graphics_pass_transmits_places_and_degrades_on_load_failure() {
        // A loadable image → transmit + a U=1 VIRTUAL placement (no cursor move / direct place).
        let mut resident = Resident::default();
        let mut buf = Vec::new();
        graphics_pass(
            &mut buf,
            &[block("ok.png", 0, 20, 8)],
            &mut resident,
            false,
            |_| Some(vec![1, 2, 3]),
        )
        .unwrap();
        let s = String::from_utf8_lossy(&buf);
        assert!(s.contains("\x1b_Ga=t"), "transmit emitted");
        assert!(s.contains("a=p,U=1"), "virtual placement emitted");
        assert!(resident.len() == 1, "image is now resident");
        // A failed load → no escapes, and the id is left retryable (not resident).
        let mut resident2 = Resident::default();
        let mut buf2 = Vec::new();
        graphics_pass(
            &mut buf2,
            &[block("bad.png", 0, 20, 8)],
            &mut resident2,
            false,
            |_| None,
        )
        .unwrap();
        assert!(buf2.is_empty(), "no escapes for an unloadable image");
        assert!(resident2.is_empty(), "failed load stays retryable");
    }

    #[test]
    fn placeholder_cell_and_id_encoding() {
        // A placeholder cell = U+10EEEE + row diacritic + col diacritic (3 chars).
        let c = placeholder_cell(0, 1);
        let chars: Vec<char> = c.chars().collect();
        assert_eq!(chars.len(), 3);
        assert_eq!(chars[0], '\u{10EEEE}');
        assert_eq!(chars[1], DIACRITICS[0]);
        assert_eq!(chars[2], DIACRITICS[1]);
        // The id round-trips through the fg RGB, and virtual_place carries U=1 + the box size.
        assert_eq!(id_rgb(0x0A0B0C), (0x0A, 0x0B, 0x0C));
        assert_eq!(
            virtual_place(9, 20, 8),
            b"\x1b_Ga=p,U=1,i=9,c=20,r=8,q=2\x1b\\"
        );
    }

    #[test]
    fn diacritics_table_matches_kitty_upstream() {
        // kitty gen/rowcolumn-diacritics.txt: 297 entries, sorted by codepoint, U+0305 .. U+1D244.
        assert_eq!(DIACRITICS.len(), 297);
        assert_eq!(MAX_PLACEHOLDER, 297);
        assert_eq!(DIACRITICS[0], '\u{0305}');
        assert_eq!(DIACRITICS[284], '\u{10A38}');
        assert_eq!(DIACRITICS[285], '\u{1D185}');
        assert_eq!(DIACRITICS[290], '\u{1D1AA}');
        assert_eq!(DIACRITICS[296], '\u{1D244}');
        assert!(
            DIACRITICS.windows(2).all(|w| w[0] < w[1]),
            "upstream is sorted"
        );
        // The last column a placement can use encodes as the table's last entry.
        assert!(placeholder_cell(0, 296).ends_with('\u{1D244}'));
    }

    #[test]
    fn wrap_tmux_doubles_inner_esc_and_envelopes() {
        // `\x1b_Gx\x1b\\` -> `\x1bPtmux;` + doubled ESCs + `\x1b\\`.
        let w = wrap_tmux(b"\x1b_Gx\x1b\\");
        assert_eq!(w, b"\x1bPtmux;\x1b\x1b_Gx\x1b\x1b\\\x1b\\");
    }

    #[test]
    fn graphics_pass_wraps_for_tmux() {
        let mut resident = Resident::default();
        let mut buf = Vec::new();
        graphics_pass(
            &mut buf,
            &[block("x.png", 0, 10, 4)],
            &mut resident,
            true,
            |_| Some(vec![1, 2, 3]),
        )
        .unwrap();
        // The transmit + virtual-placement APCs are wrapped so tmux forwards them to the outer terminal.
        assert!(
            buf.windows(7).any(|w| w == b"\x1bPtmux;"),
            "tmux envelope present"
        );
        // The virtual placement (U=1) is carried through (its bytes have no ESC, so they appear verbatim).
        assert!(
            buf.windows(3).any(|w| w == b"U=1"),
            "virtual placement carried"
        );
    }

    /// #1003: one image shown at two sizes (two windows of different widths, or a resize) gets one id per
    /// size, so each size is transmitted and placed once and its placeholder cells name its own placement.
    #[test]
    fn two_sizes_of_one_image_get_two_placements() {
        let (a, b) = (image_id("x.png", 0, 20, 8), image_id("x.png", 0, 10, 8));
        assert_ne!(a, b, "one id per size");
        assert_eq!(a, image_id("x.png", 0, 20, 8), "the same size keeps its id");
        assert_ne!(image_id("x.png", 0, 20, 8), image_id("x.png", 0, 20, 4));
        assert!(a & !0x00FF_FFFF == 0 && a != 0, "fits a placeholder colour");
        let mut resident = Resident::default();
        let mut buf = Vec::new();
        graphics_pass(
            &mut buf,
            &[block("x.png", 0, 20, 8), block("x.png", 0, 10, 8)],
            &mut resident,
            false,
            |_| Some(vec![1, 2, 3]),
        )
        .unwrap();
        let s = String::from_utf8_lossy(&buf);
        assert_eq!(s.matches("a=t").count(), 2, "each size transmitted");
        assert!(s.contains(&format!("a=p,U=1,i={a},c=20,r=8")));
        assert!(s.contains(&format!("a=p,U=1,i={b},c=10,r=8")));
        assert_eq!(resident.len(), 2);
    }

    /// One frame's graphics pass over `blocks`, every file loadable as `n` bytes; the escapes it wrote.
    fn pass(resident: &mut Resident, blocks: &[ImageBlock], n: usize) -> String {
        let mut buf = Vec::new();
        graphics_pass(&mut buf, blocks, resident, false, |_| Some(vec![0; n])).unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// #838: a rewritten file (a new length or modification time) is a new id, so it is sent again rather
    /// than leaving the old pixels on screen.
    #[test]
    fn a_rewritten_file_is_sent_again() {
        assert_ne!(image_id("x.png", 1, 20, 8), image_id("x.png", 2, 20, 8));
        let mut resident = Resident::default();
        assert!(pass(&mut resident, &[block("x.png", 1, 20, 8)], 3).contains("a=t"));
        assert_eq!(
            pass(&mut resident, &[block("x.png", 1, 20, 8)], 3),
            "",
            "unchanged: sent once"
        );
        let again = pass(&mut resident, &[block("x.png", 2, 20, 8)], 3);
        let new_id = image_id("x.png", 2, 20, 8);
        assert!(
            again.contains(&format!("a=t,f=100,i={new_id},")),
            "{again:?}"
        );
    }

    /// #2101: an image no frame places stays sent while the registry is within its cap, then the least
    /// recently placed is freed with `a=d,d=I,i=<id>`; one placed this frame is never freed, and a freed
    /// image placed again is sent again.
    #[test]
    fn images_off_screen_are_freed_past_the_cap() {
        let mut resident = Resident::with_caps(2, usize::MAX);
        let (a, b, c) = (
            block("a.png", 0, 10, 4),
            block("b.png", 0, 10, 4),
            block("c.png", 0, 10, 4),
        );
        pass(&mut resident, std::slice::from_ref(&a), 3);
        pass(&mut resident, std::slice::from_ref(&b), 3);
        assert_eq!(resident.len(), 2, "within the cap: both kept");
        // A third image: `a` was placed least recently and goes.
        let out = pass(&mut resident, std::slice::from_ref(&c), 3);
        assert!(
            out.ends_with(&format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", a.id)),
            "{out:?}"
        );
        assert!(!resident.contains(a.id) && resident.contains(b.id) && resident.contains(c.id));
        // Placing `a` again sends it again, and frees `b`, now the oldest.
        let out = pass(&mut resident, std::slice::from_ref(&a), 3);
        assert!(out.contains(&format!("a=t,f=100,i={},", a.id)));
        assert!(out.contains(&format!("a=d,d=I,i={},", b.id)));
        // Everything on screen stays, over the cap or not.
        let out = pass(&mut resident, &[a.clone(), b.clone(), c.clone()], 3);
        assert!(!out.contains("a=d"), "{out:?}");
        assert_eq!(resident.len(), 3);
    }

    /// The byte cap frees too: two 10-byte images under a 15-byte cap keep only the one on screen.
    #[test]
    fn images_off_screen_are_freed_past_the_byte_cap() {
        let mut resident = Resident::with_caps(usize::MAX, 15);
        let (a, b) = (block("a.png", 0, 10, 4), block("b.png", 0, 10, 4));
        pass(&mut resident, std::slice::from_ref(&a), 10);
        let out = pass(&mut resident, std::slice::from_ref(&b), 10);
        assert!(out.contains(&format!("a=d,d=I,i={},", a.id)), "{out:?}");
        assert_eq!(resident.len(), 1);
        resident.clear();
        assert!(resident.is_empty());
    }

    #[test]
    fn delete_image_frees_the_data() {
        assert_eq!(delete_image(5), b"\x1b_Ga=d,d=I,i=5,q=2\x1b\\");
    }
}
