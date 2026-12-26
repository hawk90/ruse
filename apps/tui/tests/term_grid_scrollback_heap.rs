//! A full scrollback of short lines costs its text, not the screen's width (#1853). This binary counts
//! live heap bytes with a wrapping global allocator (as `term_grid_osc_bound.rs` does), so it holds this
//! one test only: a parallel test would allocate into the same count.

#![cfg(unix)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ruse_tui::vterm::grid::{ChunkParser, Grid, SCROLLBACK_DEFAULT};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded to `System` unchanged; the count is a side table.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(new_size, Ordering::Relaxed);
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// The live heap a 24-row grid `cols` wide holds once `SCROLLBACK_DEFAULT` lines of `line NNNNN` (10
/// cells) scrolled into its scrollback.
fn scrollback_heap(cols: u16) -> usize {
    let before = LIVE.load(Ordering::Relaxed);
    let mut grid = Grid::new(24, cols);
    let mut parser = ChunkParser::new();
    let mut out = Vec::new();
    for n in 0..SCROLLBACK_DEFAULT + 24 {
        out.extend_from_slice(format!("line {n:05}\r\n").as_bytes());
    }
    parser.advance(&mut grid, &out);
    drop(out);
    assert_eq!(grid.scrollback_len(), SCROLLBACK_DEFAULT);
    LIVE.load(Ordering::Relaxed).saturating_sub(before)
}

/// 10000 rows of 10 written cells: the cells kept are the written ones, so 80 and 200 columns cost the
/// same, under 64 bytes of cells and text a written cell plus the deque's handles.
#[test]
fn a_full_scrollback_of_short_lines_costs_its_text() {
    let narrow = scrollback_heap(80);
    let wide = scrollback_heap(200);
    eprintln!("scrollback heap: 80 cols {narrow} bytes, 200 cols {wide} bytes");
    let bound = SCROLLBACK_DEFAULT * (10 * 64 + 64);
    assert!(narrow <= bound, "80 columns: {narrow} bytes > {bound}");
    assert!(wide <= bound, "200 columns: {wide} bytes > {bound}");
}
