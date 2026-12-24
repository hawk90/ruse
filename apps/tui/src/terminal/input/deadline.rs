//! How long a held partial escape sequence waits for its tail before it is read as keys (RFC-0030 R3): the
//! one rule, pure. The session says which reader takes the next key and that profile's own setting
//! ([`Profile`], from `input.ttimeout`/`input.ttimeoutlen` under Vim and Native, `emacs.read_key_delay` and
//! `emacs.escape_sequence_timeout` under Emacs: TUX-002, each profile's keys and no other's); this module
//! adds the floors that do not depend on the profile, because they come from what the bytes can be.
//! [`super::reader`] runs the timer from the last byte; nothing here holds a clock.

use std::time::Duration;

use super::decode::{seq_start, Pending, Reader, ESC};

/// The deadline's floor where the partial cannot be a user's key (a reply in flight, any partial under the
/// kitty encoding, a prefix of a paste or mouse marker): nvim 0.13.0's 1 s for a reply in flight
/// (`tui/input.c:902`, "Like Vim 'osctimeoutlen'"), here applied to every partial no key starts.
pub(crate) const NOT_A_KEY: Duration = Duration::from_millis(1000);

/// The floor for a partial of two or more bytes (`ESC [`, `ESC O`, a longer CSI or SS3 prefix) under the
/// Emacs profile outside the editing keymap: nvim's `ttimeoutlen` default, fixed, so an arrow key split by a
/// slow link never reads as Esc (a cancel) and then `[B` (RFC-0030 R3, review round 4).
pub(crate) const LONGER_PARTIAL: Duration = Duration::from_millis(50);

/// The reader that takes the next key and its profile's deadline, as the session knows them before each wait.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Profile {
    /// The Vim and Native profiles, every reader: `input.ttimeoutlen`, zero when `input.ttimeout` is off
    /// (nvim's `nottimeout` resolves at once, `tui/input.c:901`).
    Vim { ttimeoutlen: Duration },
    /// The Emacs editing keymap (`feed_emacs` outside the minibuffer, `ESC` the meta prefix):
    /// `emacs.escape_sequence_timeout`, `None` for nil (the default): no timer, the partial waits for its tail
    /// as in Emacs's `read-key-sequence`.
    EmacsEditing { timeout: Option<Duration> },
    /// Every other reader under the Emacs profile (the `M-x` minibuffer, prompts, pickers, `--More--`,
    /// `:terminal` mode): `emacs.read_key_delay` for a lone `ESC`, as `read-key` waits.
    EmacsOther { read_key_delay: Duration },
}

impl Default for Profile {
    /// nvim's defaults (`ttimeout` on, `ttimeoutlen` 50): the reader before the session says otherwise (the
    /// recovery prompt).
    fn default() -> Self {
        Profile::Vim {
            ttimeoutlen: Duration::from_millis(50),
        }
    }
}

impl Profile {
    /// The decoder's reader kind (P7): only the Emacs editing keymap releases an `ESC` before an `ESC`.
    pub(crate) fn reader(self) -> Reader {
        match self {
            Profile::EmacsEditing { .. } => Reader::EmacsEditing,
            Profile::Vim { .. } | Profile::EmacsOther { .. } => Reader::Other,
        }
    }
}

/// The modes the guard turned on that decide what a partial can be (from the capability ledger, pinned).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Modes {
    /// The kitty keyboard encoding: Esc is `CSI 27 u` and Alt-`[` `CSI 91 ; 3 u`, so `ESC [ …` is always a
    /// sequence.
    pub(crate) kitty: bool,
    /// Bracketed paste (2004): `CSI 200 ~` opens a paste.
    pub(crate) paste: bool,
    /// Mouse reporting (1002/1003).
    pub(crate) mouse: bool,
    /// SGR mouse coordinates (1006): `CSI <` opens a report.
    pub(crate) sgr_mouse: bool,
    /// In-band resize reports (2048): `CSI 48 ; … t` is the source and SIGWINCH is ignored, as nvim.
    pub(crate) inband_resize: bool,
}

/// How long the partial the decoder holds (`pending`, its `held` bytes) waits after its last byte; `None` for
/// no deadline (nothing held that a deadline resolves, or the Emacs editing keymap's nil).
pub(crate) fn wait(
    profile: Profile,
    pending: Pending,
    held: &[u8],
    modes: Modes,
) -> Option<Duration> {
    if !matches!(pending, Pending::Escape | Pending::Reply) {
        // Nothing held, half a UTF-8 character (ruse waits for the rest, `a_utf8_char_split_across_reads_is_
        // one_char`) or a paste (one event): no deadline.
        return None;
    }
    let seq = seq_start(held);
    let lone = seq == [ESC];
    let base = match profile {
        Profile::Vim { ttimeoutlen } => Some(ttimeoutlen),
        Profile::EmacsEditing { timeout } => timeout,
        Profile::EmacsOther { read_key_delay } if lone => Some(read_key_delay),
        Profile::EmacsOther { read_key_delay } => Some(read_key_delay.max(LONGER_PARTIAL)),
    }?;
    let not_a_key = pending == Pending::Reply || modes.kitty || marker_prefix(seq, modes);
    Some(if not_a_key { base.max(NOT_A_KEY) } else { base })
}

/// `seq` (the held bytes behind any `ESC`s that only add Alt, #2680 item 3) is longer than `ESC [` and a
/// prefix of the opener of a mode ruse turned on: `CSI 200 ~` (2004), `CSI <` (1006), `CSI M` only when
/// 1006 is off. Focus reports (`CSI I`/`CSI O`) are complete at three bytes, so they have no longer prefix.
fn marker_prefix(seq: &[u8], modes: Modes) -> bool {
    if seq.len() <= 2 || !seq.starts_with(b"\x1b[") {
        return false;
    }
    (modes.paste && b"\x1b[200~".starts_with(seq))
        || (modes.sgr_mouse && seq.starts_with(b"\x1b[<"))
        || (modes.mouse && !modes.sgr_mouse && seq.starts_with(b"\x1b[M"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn vim(ms: u64) -> Profile {
        Profile::Vim {
            ttimeoutlen: MS(ms),
        }
    }

    const LEGACY: Modes = Modes {
        kitty: false,
        paste: true,
        mouse: true,
        sgr_mouse: true,
        inband_resize: false,
    };

    #[test]
    fn vim_and_native_wait_ttimeoutlen_for_every_partial() {
        for held in [&b"\x1b"[..], b"\x1b[", b"\x1bO", b"\x1b[1;", b"\x1b\x1b"] {
            assert_eq!(
                wait(vim(50), Pending::Escape, held, LEGACY),
                Some(MS(50)),
                "{held:?}"
            );
            assert_eq!(
                wait(vim(0), Pending::Escape, held, LEGACY),
                Some(MS(0)),
                "{held:?}"
            );
        }
    }

    #[test]
    fn nothing_held_a_utf8_tail_or_a_paste_has_no_deadline() {
        for (p, held) in [
            (Pending::None, &b""[..]),
            (Pending::Utf8, b"\xed"),
            (Pending::Paste, b"\x1b[200~ab"),
        ] {
            assert_eq!(wait(vim(50), p, held, LEGACY), None, "{p:?}");
        }
    }

    #[test]
    fn the_emacs_editing_keymap_holds_unless_its_own_key_bounds_it() {
        let nil = Profile::EmacsEditing { timeout: None };
        assert_eq!(wait(nil, Pending::Escape, b"\x1b", LEGACY), None);
        assert_eq!(wait(nil, Pending::Escape, b"\x1b[", LEGACY), None);
        let bounded = Profile::EmacsEditing {
            timeout: Some(MS(100)),
        };
        assert_eq!(
            wait(bounded, Pending::Escape, b"\x1b", LEGACY),
            Some(MS(100))
        );
    }

    /// R3 round 4: under Emacs outside the editing keymap a lone ESC takes `emacs.read_key_delay`, a partial
    /// of two or more bytes at least 50 ms; `ESC ESC` is a lone ESC behind an Alt.
    #[test]
    fn emacs_other_readers_take_read_key_delay_and_a_floor_for_longer_partials() {
        let other = Profile::EmacsOther {
            read_key_delay: MS(10),
        };
        assert_eq!(wait(other, Pending::Escape, b"\x1b", LEGACY), Some(MS(10)));
        assert_eq!(
            wait(other, Pending::Escape, b"\x1b\x1b", LEGACY),
            Some(MS(10))
        );
        for held in [&b"\x1b["[..], b"\x1bO", b"\x1b[1;", b"\x1b\x1b["] {
            assert_eq!(
                wait(other, Pending::Escape, held, LEGACY),
                Some(MS(50)),
                "{held:?}"
            );
        }
        let slow = Profile::EmacsOther {
            read_key_delay: MS(80),
        };
        assert_eq!(wait(slow, Pending::Escape, b"\x1b[", LEGACY), Some(MS(80)));
    }

    #[test]
    fn a_reply_or_any_partial_under_kitty_waits_at_least_a_second() {
        assert_eq!(
            wait(vim(50), Pending::Reply, b"\x1b[?6", LEGACY),
            Some(NOT_A_KEY)
        );
        let kitty = Modes {
            kitty: true,
            ..LEGACY
        };
        assert_eq!(
            wait(vim(50), Pending::Escape, b"\x1b[", kitty),
            Some(NOT_A_KEY)
        );
        assert_eq!(
            wait(vim(0), Pending::Escape, b"\x1b", kitty),
            Some(NOT_A_KEY)
        );
        assert_eq!(
            wait(vim(3000), Pending::Escape, b"\x1b", kitty),
            Some(MS(3000))
        );
        // A floor raises a deadline; it never gives the editing keymap's nil one.
        let nil = Profile::EmacsEditing { timeout: None };
        assert_eq!(wait(nil, Pending::Escape, b"\x1b[", kitty), None);
    }

    /// A prefix of a marker of a mode ruse turned on waits a second, also behind a leading `ESC` (#2680 item
    /// 3: `ESC ESC [ 2 0` is a paste opener behind an Alt, not Alt-Esc, `[`, `2`, `0`).
    #[test]
    fn a_marker_prefix_waits_a_second_behind_a_leading_esc_too() {
        for held in [
            &b"\x1b[2"[..],
            b"\x1b[20",
            b"\x1b[200",
            b"\x1b[<",
            b"\x1b[<0;1",
        ] {
            assert_eq!(
                wait(vim(50), Pending::Escape, held, LEGACY),
                Some(NOT_A_KEY),
                "{held:?}"
            );
            let escaped = [b"\x1b".as_slice(), held].concat();
            assert_eq!(
                wait(vim(50), Pending::Escape, &escaped, LEGACY),
                Some(NOT_A_KEY),
                "{escaped:?}"
            );
        }
        // Not a marker: `ESC [` itself (it is Alt-`[` as well), another CSI, a mode ruse did not turn on.
        for held in [&b"\x1b["[..], b"\x1b[1", b"\x1b[3", b"\x1b[21", b"\x1b[M"] {
            assert_eq!(
                wait(vim(50), Pending::Escape, held, LEGACY),
                Some(MS(50)),
                "{held:?}"
            );
        }
        let off = Modes::default();
        for held in [&b"\x1b[2"[..], b"\x1b[<"] {
            assert_eq!(
                wait(vim(50), Pending::Escape, held, off),
                Some(MS(50)),
                "{held:?}"
            );
        }
        // `CSI M` (X10) is a marker only while mouse reporting is on without SGR coordinates.
        let x10 = Modes {
            mouse: true,
            ..Modes::default()
        };
        assert_eq!(
            wait(vim(50), Pending::Escape, b"\x1b[M", x10),
            Some(NOT_A_KEY)
        );
    }

    #[test]
    fn only_the_emacs_editing_keymap_is_the_emacs_reader() {
        assert_eq!(vim(50).reader(), Reader::Other);
        assert_eq!(
            Profile::EmacsOther {
                read_key_delay: MS(10)
            }
            .reader(),
            Reader::Other
        );
        assert_eq!(
            Profile::EmacsEditing { timeout: None }.reader(),
            Reader::EmacsEditing
        );
    }
}
