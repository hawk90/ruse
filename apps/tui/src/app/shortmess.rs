//! `'shortmess'` (RFC-0027 §2, D-068): the flags that shorten or drop a message ruse gives. Every nvim
//! v0.12.6 flag is accepted (`ACFIOSTWacfilmnoqrstwx`, the removed `f i n x` too); any other character is
//! `E539`. The flags with an effect are the ones naming a message ruse gives:
//!
//! - `l`: `3L, 12B` for `3 lines, 12 bytes` in a file message; `m`: `[+]` for `[Modified]`; `r`: `[RO]`
//!   for `[readonly]`; `w`: `[w]` / `[a]` for `written` / `appended`; `a`: all of `l m r w`.
//! - `W`: no `written` / `[w]` (nor `appended`) after a write; `F`: no file info when a file is edited or a
//!   buffer entered (`:e`, `:b`, CTRL-^, the startup file); `t`: a file message too long for the message
//!   area is cut at its start with `<` instead of waiting for `<CR>` (the renderer reads it).
//! - `I`: no startup line (`ruse — :q to quit`), which plays the part of nvim's intro screen.
//!
//! The others (`o O s S A c C q T` and the removed ones) have no effect: ruse gives none of their messages.
//! All of it was probed with `nvim --clean` in an 80x24 PTY (RFC-0027 E28–E45).

use ruse_core::BytePos;

/// A `'shortmess'` value, checked when it was set (`input::set_cmd::shortmess_check`, `E539`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shortmess(String);

impl Default for Shortmess {
    fn default() -> Shortmess {
        Shortmess(crate::input::set_cmd::SHORTMESS.to_string())
    }
}

impl Shortmess {
    /// The value `value`, which `shortmess_check` passed.
    pub(crate) fn new(value: &str) -> Shortmess {
        Shortmess(value.to_string())
    }

    pub(crate) fn value(&self) -> &str {
        &self.0
    }

    /// Whether `flag` is in effect: in the value, or one of `l m r w` under `a` (nvim's `shortmess()`).
    pub(crate) fn has(&self, flag: char) -> bool {
        self.0.contains(flag) || ("lmrw".contains(flag) && self.0.contains('a'))
    }

    /// The size part of a file message: `3L, 12B`, or `3 lines, 12 bytes` without `l` (`1 line, 1 byte`).
    pub(crate) fn lines_bytes(&self, lines: usize, bytes: usize) -> String {
        if self.has('l') {
            return format!("{lines}L, {bytes}B");
        }
        let l = if lines == 1 { "line" } else { "lines" };
        let b = if bytes == 1 { "byte" } else { "bytes" };
        format!("{lines} {l}, {bytes} {b}")
    }

    /// What follows the size of a write message: ` written` / ` appended`, ` [w]` / ` [a]` with `w`, and
    /// nothing with `W`.
    pub(crate) fn write_verb(&self, append: bool) -> &'static str {
        match (self.has('W'), self.has('w'), append) {
            (true, _, _) => "",
            (false, true, false) => " [w]",
            (false, true, true) => " [a]",
            (false, false, false) => " written",
            (false, false, true) => " appended",
        }
    }

    /// The `[readonly]` tag of a file message (`[RO]` with `r`), empty for a writable buffer.
    pub(crate) fn readonly_tag(&self, read_only: bool) -> &'static str {
        match (read_only, self.has('r')) {
            (false, _) => "",
            (true, true) => "[RO]",
            (true, false) => "[readonly]",
        }
    }

    /// CTRL-G's file info (nvim's `fileinfo`): `"f.txt" [Modified][readonly] 3 lines --33%--`, with `[+]`
    /// under `m` and `[RO]` under `r`. It is also the message for entering a buffer that is already
    /// loaded (`:b`, `:e #`) without `F`.
    pub(crate) fn file_info(
        &self,
        name: Option<&str>,
        modified: bool,
        read_only: bool,
        bytes: &[u8],
        cursor: BytePos,
    ) -> String {
        // The core gives the name, the line count and the position; the tags between them are the flags'.
        let plain = ruse_core::file_info(name, false, bytes, cursor);
        let quoted = format!("\"{}\"", name.unwrap_or("[No Name]"));
        let rest = plain.strip_prefix(&quoted).unwrap_or(&plain);
        let modflag = match (modified, self.has('m')) {
            (false, _) => "",
            (true, true) => "[+]",
            (true, false) => "[Modified]",
        };
        let tags = format!("{modflag}{}", self.readonly_tag(read_only));
        if tags.is_empty() {
            plain
        } else {
            format!("{quoted} {tags}{rest}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_nvim_flag_is_taken_and_any_other_char_is_e539() {
        use crate::input::set_cmd::shortmess_check as check;
        assert!(check("lmrwaoOstTWAIcqFSCfinx").is_ok());
        assert!(check("").is_ok());
        assert_eq!(
            check("lz").unwrap_err().to_string(),
            "E539: Illegal character <z>"
        );
        assert_eq!(
            check("X").unwrap_err().to_string(),
            "E539: Illegal character <X>"
        );
        assert_eq!(
            check(",").unwrap_err().to_string(),
            "E539: Illegal character <,>"
        );
    }

    #[test]
    fn a_stands_for_l_m_r_w() {
        let a = Shortmess::new("a");
        assert!(a.has('l') && a.has('m') && a.has('r') && a.has('w'));
        assert!(!a.has('W') && !a.has('F'));
    }

    /// nvim v0.12.6 in a PTY: `:w` of a 3-line, 12-byte file under each flag set.
    #[test]
    fn the_write_message_parts_follow_nvim() {
        let shm = Shortmess::default();
        assert_eq!(shm.lines_bytes(3, 12), "3L, 12B");
        assert_eq!(shm.write_verb(false), " written");
        assert_eq!(shm.write_verb(true), " appended");
        let none = Shortmess::new("");
        assert_eq!(none.lines_bytes(3, 12), "3 lines, 12 bytes");
        assert_eq!(none.lines_bytes(1, 1), "1 line, 1 byte");
        assert_eq!(Shortmess::new("w").write_verb(false), " [w]");
        assert_eq!(Shortmess::new("w").write_verb(true), " [a]");
        assert_eq!(Shortmess::new("wW").write_verb(true), "");
    }

    /// nvim v0.12.6: CTRL-G after `x` in `f.txt`, and in the read-only `ro.txt`.
    #[test]
    fn file_info_tags_follow_m_and_r() {
        let b = b"abc\ndef\nghi\n";
        let shm = Shortmess::default();
        assert_eq!(
            shm.file_info(Some("f.txt"), true, false, b, BytePos(0)),
            "\"f.txt\" [Modified] 3 lines --33%--"
        );
        assert_eq!(
            Shortmess::new("m").file_info(Some("f.txt"), true, false, b, BytePos(0)),
            "\"f.txt\" [+] 3 lines --33%--"
        );
        assert_eq!(
            shm.file_info(Some("ro.txt"), true, true, b, BytePos(0)),
            "\"ro.txt\" [Modified][readonly] 3 lines --33%--"
        );
        assert_eq!(
            Shortmess::new("a").file_info(Some("ro.txt"), true, true, b, BytePos(0)),
            "\"ro.txt\" [+][RO] 3 lines --33%--"
        );
        assert_eq!(
            shm.file_info(None, false, true, b"", BytePos(0)),
            "\"[No Name]\" [readonly] --No lines in buffer--"
        );
        assert_eq!(
            shm.file_info(Some("f.txt"), false, false, b, BytePos(0)),
            "\"f.txt\" 3 lines --33%--"
        );
    }
}
