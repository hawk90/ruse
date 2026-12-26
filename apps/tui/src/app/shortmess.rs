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
//! - `T`: a message given in place (`app::messages::Msg::in_place`: a Normal-mode command's line-count
//!   report, `10 fewer lines`, `10 lines yanked`, `--No lines in buffer--`, typed, repeated, from a macro or
//!   `:normal`; `g&`'s; the message `:e` and `:r` give for the file they read, and `gf` once it lands, #640) that does not fit its
//!   rows is cut in its middle with `...` (`10 fe...lines`), with no hit-enter prompt. A file message is cut
//!   at its start by `t` first, and `T` cuts what is left, so the read message shows `<…` by default and
//!   the middle cut only under `shm-=t` (nvim's `msg_trunc`; the renderer reads it, `ui::message::Shorten`,
//!   #2579). An Ex command line's own report, an error, the write message, CTRL-G, `g CTRL-G` and `ga` are
//!   not cut by `T` (nvim 0.13.0 in a terminal).
//!
//! The others (`o O s S A c C q` and the removed ones) have no effect: ruse gives none of their messages.
//! All of it was probed with `nvim --clean` in an 80x24 PTY (RFC-0027 E28–E45).

use ruse_core::BytePos;

/// A `'shortmess'` value, checked when it was set (`input::set_cmd::shortmess_check`, `E539`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shortmess(String);

impl Default for Shortmess {
    fn default() -> Shortmess {
        Shortmess(crate::input::options::set::SHORTMESS.to_string())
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
        use crate::input::options::set::shortmess_check as check;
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

    /// The text rows of the frame a headless session paints after `keys`, at `cols` x `rows` over twelve
    /// lines `line 1` .. `line 12`, with `set` first.
    fn frame_after(set: &str, keys: &str, (cols, rows): (u16, u16)) -> Vec<String> {
        use crate::headless::{Headless, Profile};
        let text: String = (1..=12).map(|i| format!("line {i}\n")).collect();
        let mut h = Headless::with_size(Profile::Vim, &text, cols, rows);
        if !set.is_empty() {
            h.set_options(set).expect("set");
        }
        h.keys(keys);
        h.screen()
            .lines()
            .take(usize::from(rows))
            .map(|l| l.split_once('|').map_or("", |(_, t)| t).to_string())
            .collect()
    }

    /// #2579, nvim 0.13.0 in tmux at 14x5 (`-u NONE`, `ls=3 noshowcmd noruler`): `10dd` shows
    /// `10 fe...lines` on the message row and keeps the windows (`line 11`, `line 12`, `~`); so do a
    /// Visual `d`, `:normal 10dd` and a yank. Under `shm-=T`, an Ex command line (`:1,10d`) and an error the
    /// message grows over the windows to the hit-enter prompt.
    #[test]
    fn big_t_cuts_a_normal_mode_message_in_its_middle() {
        const SIZE: (u16, u16) = (14, 5);
        let rows = frame_after("", "10dd", SIZE);
        assert_eq!(rows[..3], ["line 11", "line 12", "~"], "{rows:#?}");
        assert_eq!(rows[4], "10 fe...lines", "{rows:#?}");
        assert_eq!(frame_after("", "V9jd", SIZE)[4], "10 fe...lines");
        assert_eq!(
            frame_after("", ":normal 10dd<CR>", SIZE)[4],
            "10 fe...lines"
        );
        assert_eq!(frame_after("", "10yy", SIZE)[4], "10 li...anked");
        assert_eq!(frame_after("", "ggdG", SIZE)[4], "--No ...fer--");
        // `g&` runs `:%s//~/&` from a Normal-mode key: its report is given in place; `12&` is the typed
        // `:.,.+11&&` in nvim and asks for `<CR>`.
        let subst = ":%s/line/L/<CR><CR>u";
        assert_eq!(
            frame_after("", &format!("{subst}g&"), SIZE)[4],
            "12 su...lines"
        );
        let hit_enter = |rows: Vec<String>| rows[4] == "Press ENTER or";
        assert!(hit_enter(frame_after("", &format!("{subst}12&"), SIZE)));
        assert!(hit_enter(frame_after("shm-=T", "10dd", SIZE)));
        assert!(hit_enter(frame_after("", ":1,10d<CR>", SIZE)));
        assert!(hit_enter(frame_after("", "/zzz<CR>", SIZE)));
    }

    /// #2579, nvim 0.13.0 in tmux at 46x6 (a command line that fits one row), under `shm-=F`: `:e` and
    /// `:r` of `a_quite_long_directory_name_here/file.txt` (`x\ny\n`) show `<te_long_directory_name_here/
    /// file.txt" 2L, 4B` (45 cells). nvim's `msg_trunc` cuts a file message at its start under `t` first;
    /// `T` cuts what is left of a message given in place, so the start cut stands with or without `T`.
    /// Only `shm-=t` gives the middle cut (`"a_quite_long_directo...here/file.txt" 2L, 4B`); without
    /// both, the message grows to the hit-enter prompt. The write message is cut at its start too.
    #[test]
    fn t_cuts_the_read_message_first_and_big_t_what_is_left() {
        use crate::headless::{Headless, Profile};
        let dir = crate::TestDir::new("shm-big-t");
        let long = dir.join("a_quite_long_directory_name_here");
        std::fs::create_dir(&long).unwrap();
        std::fs::write(long.join("file.txt"), "x\ny\n").unwrap();
        let name = long.join("file.txt").display().to_string();
        let last_row = |set: &str, keys: &str| {
            let mut h = Headless::with_size(Profile::Vim, "line 1\nline 2\n", 46, 6);
            if !set.is_empty() {
                h.set_options(set).expect("set");
            }
            h.keys(keys);
            let screen = h.screen();
            let row = screen.lines().nth(5).unwrap_or_default();
            row.split_once('|').map_or("", |(_, t)| t).to_string()
        };
        let width = crate::ui::message::width;
        for keys in [format!(":e {name}<CR>"), format!(":r {name}<CR>")] {
            for set in ["shm-=F", "shm-=F shm-=T"] {
                let row = last_row(set, &keys);
                assert!(
                    row.starts_with('<') && row.ends_with("_here/file.txt\" 2L, 4B"),
                    "{keys} {set}: {row:?}"
                );
                assert_eq!(width(&row), 45, "{keys} {set}: {row:?}");
            }
            let row = last_row("shm-=F shm-=t", &keys);
            assert!(
                row.starts_with("\"/")
                    && row.contains("...")
                    && row.ends_with("here/file.txt\" 2L, 4B"),
                "{keys}: {row:?}"
            );
            assert_eq!(width(&row), 45, "{keys}: {row:?}");
            assert!(
                last_row("shm-=F shm-=tT", &keys).starts_with("Press ENTER"),
                "{keys}"
            );
        }
        // `:w` of a name too long for the row is still cut at its start (`t`).
        let out = long.join("w.txt").display().to_string();
        let row = last_row("", &format!(":w {out}<CR>"));
        assert!(
            row.starts_with('<') && row.ends_with("w.txt\" [New] 2L, 14B written"),
            "{row:?}"
        );
    }
}
