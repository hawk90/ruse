//! RFC-0030 R3: how long a held partial waits; pure.

use std::time::Duration;

use super::decode::{seq_start, Pending, Reader, ESC};

/// The deadline's floor where the partial cannot be a user's key (a reply in flight, any partial under the
/// kitty encoding, a prefix of a paste or mouse marker): nvim 0.13.0's 1 s for a reply in flight
/// (`tui/input.c:902`, "Like Vim 'osctimeoutlen'"), here applied to every partial no key starts.
pub(crate) const NOT_A_KEY: Duration = Duration::from_millis(1000);

/// The floor for a partial of two or more bytes (`ESC [`, `ESC O`, a longer CSI or SS3 prefix) under the
/// Emacs profile outside the editing keymap: nvim's `ttimeoutlen` default, fixed, so an arrow key split by a
/// slow link never reads as Esc (a cancel) and then `[B` (RFC-0030 R3).
pub(crate) const LONGER_PARTIAL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Profile {
    Vim { ttimeoutlen: Duration },
    EmacsEditing { timeout: Option<Duration> },
    EmacsOther { read_key_delay: Duration },
}

impl Default for Profile {
    fn default() -> Self {
        Profile::Vim {
            ttimeoutlen: Duration::from_millis(50),
        }
    }
}

impl Profile {
    pub(crate) fn reader(self) -> Reader {
        match self {
            Profile::EmacsEditing { .. } => Reader::EmacsEditing,
            Profile::Vim { .. } | Profile::EmacsOther { .. } => Reader::Other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Modes {
    pub(crate) kitty: bool,
    pub(crate) paste: bool,
    pub(crate) mouse: bool,
    pub(crate) sgr_mouse: bool,
    pub(crate) inband_resize: bool,
}

pub(crate) fn wait(
    profile: Profile,
    pending: Pending,
    held: &[u8],
    modes: Modes,
) -> Option<Duration> {
    if !matches!(pending, Pending::Escape | Pending::Reply) {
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
        let nil = Profile::EmacsEditing { timeout: None };
        assert_eq!(wait(nil, Pending::Escape, b"\x1b[", kitty), None);
    }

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
        let x10 = Modes {
            mouse: true,
            ..Modes::default()
        };
        assert_eq!(
            wait(vim(50), Pending::Escape, b"\x1b[M", x10),
            Some(NOT_A_KEY)
        );
    }

    /// #2680 item 3, through the decoder: every cut of a paste opener behind a leading `ESC` (`ESC ESC [ 2 0`) is
    /// held whole, and waits the floor under each profile whose reader holds it.
    #[test]
    fn a_cut_paste_opener_behind_an_esc_waits_a_second_through_the_decoder() {
        use super::super::decode::Decoder;
        let other = Profile::EmacsOther {
            read_key_delay: MS(10),
        };
        for profile in [vim(50), other] {
            for cut in 4..b"\x1b\x1b[200~".len() {
                let opener = &b"\x1b\x1b[200~"[..cut];
                let mut d = Decoder::new();
                d.set_reader(profile.reader());
                d.feed(opener);
                assert_eq!(d.held(), opener, "{profile:?} {opener:?}");
                assert_eq!(
                    wait(profile, d.pending(), d.held(), LEGACY),
                    Some(NOT_A_KEY),
                    "{profile:?} {opener:?}"
                );
            }
        }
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
