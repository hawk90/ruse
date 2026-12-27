//! Image blocks and virtual lines (F-031). Split from `render.rs` (#1386).

use super::{graphics, highlight, screen, Rect};
use crate::ui::image::files::{ImageFault, ImageFormat, ImageInfo, ImageProbe};

/// The image's `(left_col, cols)` within the pane: sized to the image's natural aspect (from its pixel
/// dimensions) and CENTRED horizontally, rather than stretched to full width. Unknown dimensions fall back
/// to full width. Both painting and `collect_image` go through this so the placeholder cells and the virtual
/// placement agree. F-031 slice 3b-2c.
fn image_layout(rect: Rect, rows: u16, dims: Option<(u32, u32)>) -> (u16, u16) {
    let cols = match dims {
        Some((w, h)) => graphics::fit_cols(w, h, rows, 0.5, rect.w.min(graphics::MAX_PLACEHOLDER)),
        None => rect.w.min(graphics::MAX_PLACEHOLDER),
    };
    let left = rect.x + rect.w.saturating_sub(cols) / 2;
    (left, cols)
}

/// Record an image block's on-screen placement (F-031 slice 3b-2c) for the render loop's graphics pass —
/// only for a block that carries a `path` to an image a graphics terminal shows
/// ([`ImageInfo::shown_dims`]). Sized to the image's aspect and centred (see [`image_layout`]); its id is
/// the one [`paint_image_cells`] gives its cells.
pub(super) fn collect_image(
    out: &mut Vec<graphics::ImageBlock>,
    rect: Rect,
    disp_row: u16,
    vb: &highlight::VirtLine,
    probe: Option<&ImageProbe>,
) {
    // Nothing to show ⇒ the block paints a text band saying why, so record NO graphics placement (a
    // transmit would fail anyway) — keeps the graphics pass in sync with the cells.
    let Some(Ok(info)) = probe else { return };
    let (Some(dims), Some(path)) = (info.shown_dims(), &vb.path) else {
        return;
    };
    let (left, cols) = image_layout(rect, vb.height, Some(dims));
    out.push(graphics::ImageBlock {
        path: path.clone(),
        generation: info.generation,
        id: graphics::image_id(path, info.generation, cols, vb.height),
        at: graphics::Placement {
            row: rect.y + disp_row,
            col: left,
            cols,
            rows: vb.height,
        },
    });
}

/// Paint an image's Unicode PLACEHOLDER cells (F-031 slice 3b-2c): `rows × cols` cells, each holding the
/// placeholder char + row/col diacritics with `fg` = the image id encoded as RGB. The terminal composites
/// the image slice into each cell, so positioning rides the normal cell grid (correct inside a tmux pane).
/// Sized to the image's aspect and centred (see [`image_layout`]); `dims` is the shown size.
pub(super) fn paint_image_cells(
    cur: &mut screen::Screen,
    rect: Rect,
    disp_row: u16,
    rows: u16,
    path: &str,
    (info, dims): (ImageInfo, (u32, u32)),
) {
    let (left, cols) = image_layout(rect, rows, Some(dims));
    // The id of this version and size's placement, the one `collect_image` records for the graphics pass
    // (#838, #1003).
    let id = graphics::image_id(path, info.generation, cols, rows);
    let (r, g, b) = graphics::id_rgb(id);
    let style = screen::CellStyle {
        fg: crossterm::style::Color::Rgb { r, g, b },
        ..screen::CellStyle::default()
    };
    for ir in 0..rows {
        if disp_row + ir >= rect.h {
            break;
        }
        let srow = rect.y + disp_row + ir;
        for ic in 0..cols {
            cur.put_styled(srow, left + ic, &graphics::placeholder_cell(ir, ic), &style);
        }
    }
}

/// Whether a block's file was not found: its read says so, or it was not read (the graphics band's
/// reason for a block missing from the frame's map is "not found" too).
fn not_found(probe: Option<&ImageProbe>) -> bool {
    matches!(probe, None | Some(Err(ImageFault::Missing)))
}

/// What the bottom border of an image's placeholder says (#1005): its pixel size and format
/// (`640×480 PNG`), the format alone when the header gives no size, or why there is no image (#839)
/// followed by the path as written (#2121): `not found: x.png -> sub/x.png`. `None` for a block with no
/// file.
fn placeholder_note(
    vb: &highlight::VirtLine,
    probe: Option<&ImageProbe>,
) -> Option<(String, crossterm::style::Color)> {
    use crossterm::style::Color;
    match probe? {
        Ok(info) => Some((
            match info.dims {
                Some((w, h)) => format!("{w}\u{d7}{h} {}", info.format.name()),
                None => info.format.name().to_string(),
            },
            Color::DarkGrey,
        )),
        Err(fault) => Some((
            match vb.path_label(not_found(probe)) {
                Some(label) => format!("{}: {label}", fault.reason()),
                None => fault.reason().to_string(),
            },
            Color::Red,
        )),
    }
}

/// Paint an image PLACEHOLDER block (F-031 slice 3a, #1005): `vb.height` rows from display row `disp_row`
/// within `rect`, clipped to the pane — a box whose top border carries `🖼 alt` and whose bottom border
/// carries the image's size and format, or why there is none and the path (`probe`, the block file's
/// read). The plain terminal's block is 2 rows, both borders; a taller block has side borders between.
/// This is the degrade placeholder rung; a graphics-capable terminal shows the pixels instead
/// (INV-CAP-DEGRADE).
pub(super) fn paint_virt_block(
    cur: &mut screen::Screen,
    rect: Rect,
    disp_row: u16,
    vb: &highlight::VirtLine,
    probe: Option<&ImageProbe>,
) {
    use crossterm::style::Color;
    let (x0, x1) = (rect.x, rect.x + rect.w);
    let last = vb.height.saturating_sub(1);
    let note = placeholder_note(vb, probe);
    for r in 0..vb.height {
        let disp = disp_row + r;
        if disp >= rect.h {
            break;
        }
        let srow = rect.y + disp;
        if r == 0 {
            let label = format!("\u{1f5bc} {}", vb.label); // 🖼 alt
            border_row(
                cur,
                srow,
                (x0, x1),
                ("\u{256d}", "\u{256e}"), // ╭ ╮
                Some((label.as_str(), Color::DarkGrey)),
            );
        } else if r == last {
            border_row(
                cur,
                srow,
                (x0, x1),
                ("\u{2570}", "\u{256f}"), // ╰ ╯
                note.as_ref().map(|(t, c)| (t.as_str(), *c)),
            );
        } else if x1 > x0 {
            cur.put(srow, x0, "\u{2502}", Color::DarkGrey, false); // │
            cur.put(srow, x1 - 1, "\u{2502}", Color::DarkGrey, false);
        }
    }
}

/// One border row of a placeholder box across columns `x0..x1`: the left corner, `─`, then ` text ` when
/// there is one, `─` to the right corner. The text stops before a cluster that would cover the corner.
fn border_row(
    cur: &mut screen::Screen,
    srow: u16,
    (x0, x1): (u16, u16),
    (left, right): (&str, &str),
    text: Option<(&str, crossterm::style::Color)>,
) {
    use crossterm::style::Color;
    if x1 <= x0 {
        return;
    }
    let end = x1 - 1; // the right corner's column
    cur.put(srow, x0, left, Color::DarkGrey, false);
    if end == x0 {
        return;
    }
    let mut col = x0 + 1;
    if let Some((text, color)) = text {
        if col < end {
            col = cur.put(srow, col, "\u{2500}", Color::DarkGrey, false);
        }
        if col < end {
            col = cur.put(srow, col, " ", Color::DarkGrey, false);
        }
        col = put_clipped(cur, srow, col, end, text, color);
        if col < end {
            col = cur.put(srow, col, " ", Color::DarkGrey, false);
        }
    }
    while col < end {
        col = cur.put(srow, col, "\u{2500}", Color::DarkGrey, false); // ─
    }
    cur.put(srow, end, right, Color::DarkGrey, false);
}

/// Put `text` from `col`, stopping before a cluster that would reach `end` or past it; the column after.
fn put_clipped(
    cur: &mut screen::Screen,
    srow: u16,
    mut col: u16,
    end: u16,
    text: &str,
    color: crossterm::style::Color,
) -> u16 {
    use unicode_segmentation::UnicodeSegmentation;
    for gph in text.graphemes(true) {
        if col + screen::cluster_width(gph) > end {
            break;
        }
        col = cur.put(srow, col, gph, color, false);
    }
    col
}

/// Why a graphics terminal shows no image for a block (#839): the file's fault, a format it cannot send
/// (only PNG goes to Kitty undecoded), or a PNG whose header is not readable.
fn graphics_reason(probe: Option<&ImageProbe>) -> String {
    match probe {
        None => ImageFault::Missing.reason().to_string(),
        Some(Err(fault)) => fault.reason().to_string(),
        Some(Ok(info)) if info.format == ImageFormat::Png => "not a valid PNG".to_string(),
        Some(Ok(info)) => format!("{} not supported, PNG only", info.format.name()),
    }
}

/// Paint the "no image" band (F-031) on a graphics terminal: `[image: <path> (<reason>)]` in red on the
/// first row (the reason from [`graphics_reason`], #839), blank rows below, filling `vb.height` rows from
/// `disp_row`, so a broken link or an unsupported format is legible rather than a silent empty band. The
/// path is the one written in the document, plus where ruse looked for a missing file
/// ([`highlight::VirtLine::path_label`], #2121).
pub(super) fn paint_image_fault(
    cur: &mut screen::Screen,
    rect: Rect,
    disp_row: u16,
    vb: &highlight::VirtLine,
    probe: Option<&ImageProbe>,
) {
    use crossterm::style::Color;
    if vb.height == 0 || disp_row >= rect.h {
        return;
    }
    let path = vb.path_label(not_found(probe)).unwrap_or_default();
    let label = format!("[image: {path} ({})]", graphics_reason(probe));
    // Rows below the label stay blank (already cleared by the frame).
    put_clipped(
        cur,
        rect.y + disp_row,
        rect.x,
        rect.x + rect.w,
        &label,
        Color::Red,
    );
}
