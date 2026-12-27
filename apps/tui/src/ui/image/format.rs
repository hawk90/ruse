//! What an image file is, from its first bytes (#839, #1005): the format by its magic number and the pixel
//! size from its header. No decode: ruse sends a PNG's bytes to Kitty as they are, and names every other
//! format so the placeholder can say what it is and why it is not shown.

/// An image format ruse recognises.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    WebP,
    Bmp,
    Svg,
}

impl ImageFormat {
    /// The name the placeholder shows.
    pub fn name(self) -> &'static str {
        match self {
            ImageFormat::Png => "PNG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Gif => "GIF",
            ImageFormat::WebP => "WebP",
            ImageFormat::Bmp => "BMP",
            ImageFormat::Svg => "SVG",
        }
    }
}

/// The format of `bytes`, read from `path`, by its magic number; SVG, a text format, by a leading `<svg`
/// or `<?xml` or by the `.svg` extension. `None` when it is none of them.
pub fn sniff(path: &str, bytes: &[u8]) -> Option<ImageFormat> {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
    if bytes.starts_with(PNG) {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::WebP)
    } else if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else if is_svg(path, bytes) {
        Some(ImageFormat::Svg)
    } else {
        None
    }
}

fn is_svg(path: &str, bytes: &[u8]) -> bool {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(text.len());
    let text = &text[start..];
    text.starts_with(b"<svg")
        || text.starts_with(b"<?xml")
        || std::path::Path::new(path)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// The `(width, height)` in pixels a `format` header in `bytes` gives, or `None` when the header is cut
/// short, says zero, or (SVG) has no pixel size.
pub fn dimensions(format: ImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    let dims = match format {
        ImageFormat::Png => crate::ui::image::graphics::png_dimensions(bytes),
        ImageFormat::Jpeg => jpeg_dimensions(bytes),
        ImageFormat::Gif => {
            let le = |i: usize| u32::from(u16::from_le_bytes([bytes[i], bytes[i + 1]]));
            (bytes.len() >= 10).then(|| (le(6), le(8)))
        }
        ImageFormat::WebP => webp_dimensions(bytes),
        ImageFormat::Bmp => bmp_dimensions(bytes),
        ImageFormat::Svg => None,
    };
    dims.filter(|&(w, h)| w > 0 && h > 0)
}

/// A JPEG's size from its first start-of-frame segment: the segments are walked from the SOI marker by
/// their lengths; SOF0-SOF15 except DHT (C4), JPG (C8) and DAC (CC) carry height then width.
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let be = |i: usize| -> Option<u32> {
        Some(u32::from(u16::from_be_bytes([
            *bytes.get(i)?,
            *bytes.get(i + 1)?,
        ])))
    };
    let mut i = 2;
    loop {
        // Fill bytes (FF FF ...) may precede a marker.
        while bytes.get(i) == Some(&0xFF) && bytes.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        if *bytes.get(i)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(i + 1)?;
        match marker {
            // Standalone markers carry no length.
            0x01 | 0xD0..=0xD7 => i += 2,
            0xD9 | 0xDA => return None,
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some((be(i + 7)?, be(i + 5)?));
            }
            _ => i += 2 + usize::try_from(be(i + 2)?).ok()?,
        }
    }
}

/// A WebP's canvas size: lossy (`VP8 `), lossless (`VP8L`) or extended (`VP8X`).
fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let b = |i: usize| bytes.get(i).copied().map(u32::from);
    match bytes.get(12..16)? {
        b"VP8 " => {
            // The frame tag (3 bytes) and the start code 9D 01 2A, then 14-bit width and height.
            if bytes.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let w = (b(26)? | b(27)? << 8) & 0x3FFF;
            let h = (b(28)? | b(29)? << 8) & 0x3FFF;
            Some((w, h))
        }
        b"VP8L" => {
            if b(20)? != 0x2F {
                return None;
            }
            let v = b(21)? | b(22)? << 8 | b(23)? << 16 | b(24)? << 24;
            Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => {
            let w = b(24)? | b(25)? << 8 | b(26)? << 16;
            let h = b(27)? | b(28)? << 8 | b(29)? << 16;
            Some((w + 1, h + 1))
        }
        _ => None,
    }
}

/// A BMP's size from its DIB header: the 12-byte OS/2 header has 16-bit fields, the later ones signed
/// 32-bit (a negative height is a top-down bitmap).
fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let header = u32::from_le_bytes(bytes.get(14..18)?.try_into().ok()?);
    if header == 12 {
        let w = u16::from_le_bytes(bytes.get(18..20)?.try_into().ok()?);
        let h = u16::from_le_bytes(bytes.get(20..22)?.try_into().ok()?);
        return Some((u32::from(w), u32::from(h)));
    }
    let w = i32::from_le_bytes(bytes.get(18..22)?.try_into().ok()?);
    let h = i32::from_le_bytes(bytes.get(22..26)?.try_into().ok()?);
    Some((w.unsigned_abs(), h.unsigned_abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 13,
        ];
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b
    }

    /// A JPEG: SOI, an APP0 segment to skip, then SOF0 with 480 rows and 640 columns.
    fn jpeg() -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB];
        b.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x03]);
        b
    }

    #[test]
    fn formats_are_sniffed_by_their_magic_numbers() {
        assert_eq!(sniff("a", &png(1, 1)), Some(ImageFormat::Png));
        assert_eq!(
            sniff("a.png", &jpeg()),
            Some(ImageFormat::Jpeg),
            "content wins"
        );
        assert_eq!(
            sniff("a", b"GIF89a\x02\x00\x03\x00"),
            Some(ImageFormat::Gif)
        );
        assert_eq!(sniff("a", b"RIFF\0\0\0\0WEBPVP8 "), Some(ImageFormat::WebP));
        assert_eq!(
            sniff(
                "a",
                &[
                    b'B', b'M', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 0, 0, 0, 2, 0, 0, 0, 3, 0,
                    0, 0
                ]
            ),
            Some(ImageFormat::Bmp)
        );
        assert_eq!(sniff("a", b"\n  <svg xmlns=...>"), Some(ImageFormat::Svg));
        assert_eq!(sniff("logo.SVG", b"anything"), Some(ImageFormat::Svg));
        assert_eq!(sniff("a.png", b"not an image"), None);
        assert_eq!(sniff("a", b""), None);
    }

    #[test]
    fn headers_give_the_pixel_size() {
        assert_eq!(dimensions(ImageFormat::Png, &png(64, 48)), Some((64, 48)));
        assert_eq!(dimensions(ImageFormat::Jpeg, &jpeg()), Some((640, 480)));
        assert_eq!(
            dimensions(ImageFormat::Gif, b"GIF89a\x02\x01\x03\x00"),
            Some((258, 3))
        );
        // Lossy: frame tag, start code, 14-bit sizes.
        let mut vp8 = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0".to_vec();
        vp8.extend_from_slice(&[0, 0, 0, 0x9D, 0x01, 0x2A, 0x40, 0x01, 0xF0, 0x00]);
        assert_eq!(dimensions(ImageFormat::WebP, &vp8), Some((320, 240)));
        // Lossless: 0x2F, then (w-1) and (h-1) in 14 bits each: 100x50.
        let v: u32 = 99 | (49 << 14);
        let mut vp8l = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2F".to_vec();
        vp8l.extend_from_slice(&v.to_le_bytes());
        assert_eq!(dimensions(ImageFormat::WebP, &vp8l), Some((100, 50)));
        // Extended: 24-bit (w-1), (h-1) at 24 and 27.
        let mut vp8x = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
        vp8x.extend_from_slice(&[0xFF, 0x03, 0x00, 0x00, 0x02, 0x00]);
        assert_eq!(dimensions(ImageFormat::WebP, &vp8x), Some((1024, 513)));
        // BMP: a 40-byte DIB header, a top-down (negative) height.
        let mut bmp = vec![b'B', b'M', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 0, 0, 0];
        bmp.extend_from_slice(&7i32.to_le_bytes());
        bmp.extend_from_slice(&(-5i32).to_le_bytes());
        assert_eq!(dimensions(ImageFormat::Bmp, &bmp), Some((7, 5)));
        assert_eq!(dimensions(ImageFormat::Svg, b"<svg width='3'>"), None);
    }

    #[test]
    fn a_cut_or_zero_header_has_no_size() {
        assert_eq!(dimensions(ImageFormat::Jpeg, &jpeg()[..12]), None);
        assert_eq!(
            dimensions(ImageFormat::Jpeg, &[0xFF, 0xD8, 0xFF, 0xD9]),
            None
        );
        assert_eq!(
            dimensions(ImageFormat::Gif, b"GIF89a\x00\x00\x03\x00"),
            None
        );
        assert_eq!(dimensions(ImageFormat::Gif, b"GIF89a"), None);
        assert_eq!(dimensions(ImageFormat::WebP, b"RIFF\0\0\0\0WEBPVP8 "), None);
        assert_eq!(dimensions(ImageFormat::Bmp, b"BM"), None);
    }
}
