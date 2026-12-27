//! Where `:put!` and the print commands start a line (#609).

use ruse_core::LineAddr;

/// `:put!` puts above the addressed line: after the line before it.
pub(crate) fn put_above(addr: LineAddr) -> LineAddr {
    match addr {
        LineAddr::Line(n) => LineAddr::Line(n.saturating_sub(1)),
        LineAddr::Current => LineAddr::CurrentOffset(-1),
        LineAddr::CurrentOffset(d) => LineAddr::CurrentOffset(d - 1),
        LineAddr::Last => LineAddr::LastOffset(-1),
        LineAddr::LastOffset(d) => LineAddr::LastOffset(d - 1),
    }
}

/// The byte offset where 1-based line `line` of `bytes` starts (the end for a line past the last).
pub(crate) fn line_start(bytes: &[u8], line: usize) -> usize {
    bytes
        .split_inclusive(|&b| b == b'\n')
        .take(line.saturating_sub(1))
        .map(<[u8]>::len)
        .sum::<usize>()
        .min(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_above_is_after_the_line_before() {
        assert_eq!(put_above(LineAddr::Line(2)), LineAddr::Line(1));
        assert_eq!(put_above(LineAddr::Line(0)), LineAddr::Line(0));
        assert_eq!(put_above(LineAddr::Current), LineAddr::CurrentOffset(-1));
        assert_eq!(put_above(LineAddr::Last), LineAddr::LastOffset(-1));
    }

    #[test]
    fn line_starts() {
        assert_eq!(line_start(b"ab\ncd\n", 1), 0);
        assert_eq!(line_start(b"ab\ncd\n", 2), 3);
        assert_eq!(line_start(b"ab\ncd\n", 9), 6);
    }
}
