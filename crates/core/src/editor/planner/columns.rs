//! `{count}|` and `{count}gM` resolved in display columns (#1251), in one walk of the line (#1643).
//! Split out of `planner/mod.rs`.

use super::super::{cluster_cells, range};
use crate::motion::{self, line_start};
use crate::{Command, EditorState, Motion};

/// `cmd` with a `{count}|` or `{count}gM` motion resolved in DISPLAY columns (nvim's `nv_pipe` / `nv_g_cmd`
/// `gM`: a `<Tab>` spans to its tabstop, a wide char two cells and a byte that is not UTF-8 its four-cell
/// `<ff>`, #1251), or `None` when it has neither. The motion layer counts clusters and knows no tabstop, so
/// the landing is found here and handed back as the `|` count that steps that many clusters onto it: `|`
/// lands on the char covering the column (the last char past the line end), `gM` on the one at `count`
/// percent of the line's cells.
///
/// With it comes the landing byte when the count can name it, which IS the resolved motion's
/// [`motion::target`]: the planner seeds its target memo with it, so the motion layer does not step the line
/// again (#1643).
pub(super) fn display_columns(st: &EditorState, cmd: &Command) -> Option<(Command, Option<usize>)> {
    let (count, m) = match cmd {
        Command::Move(n, m)
        | Command::Delete(n, m)
        | Command::Change(n, m)
        | Command::Yank(n, m) => (*n, *m),
        Command::OpForced { count, motion, .. } | Command::CaseMotion { count, motion, .. } => {
            (*count, *motion)
        }
        _ => return None,
    };
    if !matches!(m, Motion::Column | Motion::MidLine) {
        return None;
    }
    let b = st.bytes();
    let ts = st.view.indent.tabs();
    let ls = line_start(b, st.view.cursor);
    let n = count.max(1) as usize;
    let vcol = match m {
        Motion::Column => n - 1,
        // nvim takes a count over 100 as a bare `gM`.
        _ if n > 100 => range::line_cells(b, ls, ts) / 2,
        _ => range::line_cells(b, ls, ts).saturating_mul(n) / 100,
    };
    // The char covering `vcol`, or `None` past the line's last cell. Only the cells up to it are read, so
    // `5000|` on a huge line costs 5000 cells.
    // The line's end is found by the walk, not scanned for first: a huge line costs the cells crossed.
    // The same walk counts the chars before the landing (the `|` count the motion layer steps), so the line
    // is not walked a second time for it (#1643).
    let (mut i, mut v, mut last) = (ls, 0, ls);
    // The chars before `i`, and before `last` (the last char walked).
    let (mut chars, mut chars_to_last) = (0usize, 0usize);
    let mut hit = false;
    while i < b.len() && b[i] != b'\n' {
        // A cluster never crosses a line break, but `\r\n` would be one: bound a CR to itself.
        let bound = if b[i] == b'\r' { i + 1 } else { b.len() };
        // A printable ASCII char no mark follows is one cell and one char: `cluster_cells`'s own first case,
        // taken here without the call.
        let ascii = (0x20..0x7f).contains(&b[i]) && b.get(i + 1).is_none_or(|&n| n < 0x80);
        let (j, w) = if ascii {
            (i + 1, 1)
        } else {
            cluster_cells(b, i, bound, v, ts)
        };
        if vcol < v + w {
            hit = true;
            break;
        }
        last = i;
        chars_to_last = chars;
        chars += if ascii { 1 } else { chars_in(b, i, j) };
        i = j;
        v += w;
    }
    // Past the end Normal stops on the last char; Visual may go one past it (nvim's `coladvance`
    // `one_more`): `v10|` on `abc` takes the line break.
    let (steps, at) = if hit || st.view.mode.selection().is_some() {
        (chars, i)
    } else {
        (chars_to_last, last)
    };
    // A count that saturates no longer names the landing: leave the target to the motion layer.
    let (col, at) = match u32::try_from(steps + 1) {
        Ok(col) => (col, Some(at)),
        Err(_) => (u32::MAX, None),
    };
    let mut out = cmd.clone();
    match &mut out {
        Command::Move(n, m)
        | Command::Delete(n, m)
        | Command::Change(n, m)
        | Command::Yank(n, m) => {
            *n = col;
            *m = Motion::Column;
        }
        Command::OpForced { count, motion, .. } | Command::CaseMotion { count, motion, .. } => {
            *count = col;
            *motion = Motion::Column;
        }
        _ => {}
    }
    Some((out, at))
}

/// The chars ([`motion::next_boundary`] steps) in the cluster `[i, j)`: what the motion layer's `|` counts.
/// A cluster is one byte, valid UTF-8 (each lead byte starts a char) or, failing that, stepped char by char.
fn chars_in(b: &[u8], i: usize, j: usize) -> usize {
    if j == i + 1 {
        return 1;
    }
    if std::str::from_utf8(&b[i..j]).is_ok() {
        return b[i..j].iter().filter(|&&c| c & 0xC0 != 0x80).count();
    }
    let (mut k, mut n) = (i, 0);
    while k < j {
        k = motion::next_boundary(b, k);
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    //! The one walk resolves the same `|` count as the separate char walk it replaced (#1251's), over
    //! lines mixing tabs, wide chars, combining marks, ZWJ sequences, controls, CR and bytes that are
    //! not UTF-8.

    use super::display_columns;
    use crate::command::{Command, SelectKind};
    use crate::editor::{apply_command, cluster_cells, EditorState};
    use crate::motion::{self, line_start, Motion};
    use proptest::prelude::*;

    /// The `|` count #1251 resolved: walk the cells to `vcol`, then step the chars from the line start to the
    /// landing one by one.
    fn two_walks(st: &EditorState, vcol: usize) -> u32 {
        let b = st.bytes();
        let ts = st.view.indent.tabs();
        let ls = line_start(b, st.view.cursor);
        let (mut i, mut v, mut last) = (ls, 0, ls);
        let mut hit = None;
        while i < b.len() && b[i] != b'\n' {
            let bound = if b[i] == b'\r' { i + 1 } else { b.len() };
            let (j, w) = cluster_cells(b, i, bound, v, ts);
            if vcol < v + w {
                hit = Some(i);
                break;
            }
            last = i;
            i = j;
            v += w;
        }
        let at = match hit {
            Some(at) => at,
            None if st.view.mode.selection().is_some() => i,
            None => last,
        };
        let mut steps = 0usize;
        let mut i = ls;
        while i < at {
            i = motion::next_boundary(b, i);
            steps += 1;
        }
        u32::try_from(steps + 1).unwrap()
    }

    const PIECES: &[&[u8]] = &[
        b"a",
        b"xyz",
        b"\t",
        b"\r",
        b"\x01",
        "\u{301}".as_bytes(),
        "e\u{301}".as_bytes(),
        "가".as_bytes(),
        "漢".as_bytes(),
        "\u{200b}".as_bytes(),
        "\u{85}".as_bytes(),
        "👩\u{200d}💻".as_bytes(),
        "🇰🇷".as_bytes(),
        b"\xff",
        b"\x80",
        b"\xea\xb0",
        b"\xe0\x80",
    ];

    fn line() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(0..PIECES.len(), 0..24).prop_map(|ix| {
            let mut b: Vec<u8> = ix.iter().flat_map(|&k| PIECES[k].iter().copied()).collect();
            b.push(b'\n');
            b
        })
    }

    proptest! {
        /// The `|` count is #1251's, and the landing handed to the planner's memo is that count's
        /// `motion::target`, for `{count}|`, `{count}gM` and an operator over them.
        #[test]
        fn one_walk_matches_two(
            b in line(),
            count in 1u32..160,
            visual in any::<bool>(),
            mid in any::<bool>(),
            op in any::<bool>(),
        ) {
            let mut st = EditorState::new(b);
            if visual {
                apply_command(&mut st, &Command::EnterVisual { kind: SelectKind::Charwise });
            }
            let m = if mid { Motion::MidLine } else { Motion::Column };
            let cmd = if op { Command::Delete(count, m) } else { Command::Move(count, m) };
            let (out, at) = display_columns(&st, &cmd).expect("a column motion resolves");
            let n = match out {
                Command::Move(n, Motion::Column) | Command::Delete(n, Motion::Column) => n,
                other => panic!("{cmd:?} resolved to {other:?}"),
            };
            let vcol = if mid {
                // `gM`'s column, as `display_columns` takes it.
                let cells = crate::editor::range::line_cells(st.bytes(), 0, st.view.indent.tabs());
                if count > 100 { cells / 2 } else { cells * count as usize / 100 }
            } else {
                count as usize - 1
            };
            prop_assert_eq!(n, two_walks(&st, vcol));
            prop_assert_eq!(at, Some(motion::target(st.bytes(), st.view.cursor, Motion::Column, n)));
        }
    }
}
