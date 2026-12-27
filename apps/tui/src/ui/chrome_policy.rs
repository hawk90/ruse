//! Which window chrome a profile draws (#2571): the one owner of the per-profile decision. The painter
//! (`ui::render::window`) knows no profile; [`crate::ui::window::view::WinView::resolve`] folds this policy
//! into the window's display, and the painter reads that.
//!
//! The Vim and Native profiles draw nvim's chrome (Native reuses the Vim text grammar, NAT-1). The Emacs
//! profile leaves out the chrome nvim draws by default that Emacs never draws, decided against Emacs 31.1
//! `emacs -nw -Q` in a terminal (20x8, tmux):
//!
//! - the skip marker: a window that starts inside its top line (a line taller than the window, `C-e` on it)
//!   shows `<<<` in nvim; Emacs starts the window at a screen row of the line
//!   and marks nothing (pixel scrolling is off by default; it scrolls by whole screen rows);
//! - the last-line marker: a last line that does not fit shows `@@@` (`'display'` `lastline` / `truncate`)
//!   or `@` rows (`""`) in nvim; Emacs shows as many of its rows as fit, unmarked;
//! - the end-of-buffer filler: the rows past the last line show `~` (`'fillchars'` `eob`) in nvim; Emacs
//!   leaves them empty.
//!
//! The policy is each profile's default, and a value the user set wins over it: a `'fillchars'` with `eob:`
//! draws its filler; a `'listchars'` `precedes` (with `'list'`) marks the skipped row, since nvim's default
//! has none; a `'display'` that was set draws its last-line marker. Under the Emacs profile only the first
//! two are reachable today, from config.toml (`render.fillchars`, `render.listchars`): `:` inserts text
//! there, `M-x` has no option command, and `'display'` has no config key. When an Emacs option path lands,
//! `:set display&` and `:set all&` must clear `DisplayGlobals::display_set` so the profile's default returns.
//!
//! Chrome the user turns on (`'number'`, `'list'`, `'showbreak'`, `'breakindent'`, `'cursorline'`,
//! `'colorcolumn'`, `'foldcolumn'`) is drawn in every profile; so are the sign column, which the language
//! servers' diagnostics fill (Emacs's Flymake marks them in its margin), folds and the window dividers.
//! What Emacs draws and ruse does not (the `\` and `$` continuation and truncation glyphs, the `|` divider
//! and a mode line per window) is recorded in `docs/parity/emacs.md` (EMACS-DISPLAY).

/// The chrome a profile draws where nvim's default draws it and the user set nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Chrome {
    /// `<<<` on the first row of a window that starts inside its top line.
    pub skip_marker: bool,
    /// `@@@` / `@` rows on a last line that does not fit (`'display'`).
    pub lastline_marker: bool,
    /// `'fillchars'` `eob` on the rows past the buffer's last line.
    pub eob_filler: bool,
}

impl Chrome {
    /// nvim's chrome: the Vim and Native profiles.
    pub(crate) const VIM: Chrome = Chrome {
        skip_marker: true,
        lastline_marker: true,
        eob_filler: true,
    };
    /// Emacs 31.1's: none of nvim's markers or fillers.
    pub(crate) const EMACS: Chrome = Chrome {
        skip_marker: false,
        lastline_marker: false,
        eob_filler: false,
    };

    /// The chrome of the session's profile.
    pub(crate) fn for_profile(emacs: bool) -> Chrome {
        if emacs {
            Chrome::EMACS
        } else {
            Chrome::VIM
        }
    }
}

impl Default for Chrome {
    fn default() -> Chrome {
        Chrome::VIM
    }
}

#[cfg(test)]
mod tests {
    use crate::headless::{Headless, Profile};

    /// The text rows of the frame `profile` paints after `keys` at `cols` x `rows`.
    fn frame(profile: Profile, text: &str, keys: &str, (cols, rows): (u16, u16)) -> Vec<String> {
        let mut h = Headless::with_size(profile, text, cols, rows);
        h.keys(keys);
        h.screen()
            .lines()
            .take(usize::from(rows))
            .map(|l| l.split_once('|').map_or("", |(_, t)| t).to_string())
            .collect()
    }

    fn words(n: usize) -> String {
        (0..n)
            .map(|i| format!("w{i:02}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    const SIZE: (u16, u16) = (20, 8);

    /// Emacs 31.1 `-nw -Q` at 20x8: `C-n C-e` onto a line taller than the window starts the window at a
    /// screen row of it with no marker; nvim marks that row `<<<` (`j$`).
    #[test]
    fn only_the_vim_profile_marks_a_window_that_starts_inside_its_line() {
        let tall = format!("short\n{}\nafter\n", words(60));
        let vim = frame(Profile::Vim, &tall, "j$", SIZE);
        assert_eq!(vim[0], "<<< w31 w32 w33 w34", "{vim:#?}");
        let emacs = frame(Profile::Emacs, &tall, "<C-n><C-e>", SIZE);
        assert_eq!(emacs[0], "w30 w31 w32 w33 w34", "{emacs:#?}");
        // The same rows below the marker in both.
        assert_eq!(vim[1..6], emacs[1..6]);
    }

    /// Emacs leaves the rows past the last line empty; nvim fills them with `~`.
    #[test]
    fn only_the_vim_profile_fills_the_rows_past_the_end() {
        let vim = frame(Profile::Vim, "a\nb\n", "", SIZE);
        assert_eq!(vim[..6], ["a", "b", "~", "~", "~", "~"], "{vim:#?}");
        let emacs = frame(Profile::Emacs, "a\nb\n", "", SIZE);
        assert_eq!(emacs[..6], ["a", "b", "", "", "", ""], "{emacs:#?}");
    }

    /// Emacs shows the rows of a last line that fit, unmarked; nvim ends them with `@@@`
    /// (`'display'` `lastline`).
    #[test]
    fn only_the_vim_profile_marks_a_last_line_that_does_not_fit() {
        let last = format!("l1\nl2\nl3\n{}\nafter\n", words(30));
        let vim = frame(Profile::Vim, &last, "", SIZE);
        assert_eq!(vim[5], "w10 w11 w12 w13 w@@@", "{vim:#?}");
        let emacs = frame(Profile::Emacs, &last, "", SIZE);
        assert_eq!(
            emacs[3..6],
            [
                "w00 w01 w02 w03 w04",
                "w05 w06 w07 w08 w09",
                "w10 w11 w12 w13 w14"
            ],
            "{emacs:#?}"
        );
    }

    /// The policy is the profile's: Vim and Native draw nvim's chrome, Emacs none of it.
    #[test]
    fn the_policy_follows_the_profile() {
        assert_eq!(super::Chrome::for_profile(false), super::Chrome::VIM);
        assert_eq!(super::Chrome::for_profile(true), super::Chrome::EMACS);
        let native = frame(Profile::Native, "a\n", "", SIZE);
        assert_eq!(native[1], "~", "{native:#?}");
    }

    /// An explicit value wins over the Emacs profile's chrome (`:set` here; a config file sets the same
    /// option): `fcs=eob:~` draws `~`, `display=truncate` draws `@@@`, `list lcs=precedes:<` marks the
    /// skipped row.
    #[test]
    fn a_value_the_user_set_wins_over_the_emacs_chrome() {
        let set = |opts: &str, text: &str, keys: &str| {
            let mut h = Headless::with_size(Profile::Emacs, text, SIZE.0, SIZE.1);
            h.set_options(opts).expect("set");
            h.keys(keys);
            h.screen()
                .lines()
                .take(usize::from(SIZE.1))
                .map(|l| l.split_once('|').map_or("", |(_, t)| t).to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(set("fcs=eob:~", "a\n", "")[1], "~");
        let last = format!("l1\nl2\nl3\n{}\nafter\n", words(30));
        assert_eq!(set("display=truncate", &last, "")[5], "@@@");
        let tall = format!("short\n{}\nafter\n", words(60));
        let rows = set("list lcs=precedes:<", &tall, "<C-n><C-e>");
        assert!(
            rows[0].starts_with('<') && !rows[0].starts_with("<<<"),
            "{rows:#?}"
        );
    }
}
