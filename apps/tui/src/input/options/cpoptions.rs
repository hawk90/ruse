//! `'cpoptions'` (#1151, #2573): the one owner of the value. ruse behaves as nvim's default flags say
//! (`aABceFs_`, each a different command's Vi-compatible choice: the alternate file of `:r`/`:w`, `:w` naming
//! a buffer, `;` after `t`, …) and implements one flag beyond them:
//!
//! - `n`: a wrapped line's later rows take the number column's cells, so `'showbreak'` and the text start at
//!   the window's left edge (past the fold and sign columns) and those rows are the number column wider than
//!   the first (nvim's `win_col_off2`, `CPO_NUMCOL`). Read by [`crate::ui::window::view::WinView::resolve`].
//!
//! A value is taken when it holds every default flag and nothing but `n` beside them; any other value would
//! change a command ruse does not switch, so `:set` refuses it with "option not supported" (nvim takes
//! every flag of `CPO_VI`). Every reader asks [`Cpoptions::has`]; none parses the string itself.

/// nvim's default `'cpoptions'`: the flags ruse always behaves as.
pub const DEFAULT: &str = "aABceFs_";

/// The flags ruse implements beyond [`DEFAULT`].
const EXTRA: &str = "n";

/// A `'cpoptions'` value ruse implements ([`Cpoptions::parse`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cpoptions(String);

impl Default for Cpoptions {
    fn default() -> Cpoptions {
        Cpoptions(DEFAULT.to_string())
    }
}

impl Cpoptions {
    /// `value` when ruse implements it: every [`DEFAULT`] flag, and no flag but `n` beside them. `None`
    /// otherwise (`:set` says "option not supported").
    pub(crate) fn parse(value: &str) -> Option<Cpoptions> {
        let complete = DEFAULT.chars().all(|f| value.contains(f));
        let known = value
            .chars()
            .all(|f| DEFAULT.contains(f) || EXTRA.contains(f));
        (complete && known).then(|| Cpoptions(value.to_string()))
    }

    /// The value as set (`:set cpo?`).
    pub(crate) fn value(&self) -> &str {
        &self.0
    }

    /// Whether flag `flag` is in the value.
    pub(crate) fn has(&self, flag: char) -> bool {
        self.0.contains(flag)
    }
}

#[cfg(test)]
mod tests {
    use super::{Cpoptions, DEFAULT};

    /// #2573: the default and `n` beside it, in any order, are taken; a missing default flag or another
    /// flag is not (each would change a command ruse does not switch).
    #[test]
    fn the_default_and_n_are_taken_and_nothing_else() {
        assert!(Cpoptions::parse(DEFAULT).is_some_and(|c| !c.has('n')));
        assert!(Cpoptions::parse("aABceFs_n").is_some_and(|c| c.has('n')));
        assert!(Cpoptions::parse("naABceFs_").is_some_and(|c| c.has('n') && c.has('a')));
        assert_eq!(Cpoptions::parse("aABceFs_n").unwrap().value(), "aABceFs_n");
        assert!(Cpoptions::parse("aABceFs").is_none(), "`_` removed");
        assert!(Cpoptions::parse("n").is_none());
        assert!(Cpoptions::parse("aABceFs_Z").is_none());
        assert!(Cpoptions::parse("aABceFs_nZ").is_none());
        assert!(Cpoptions::parse("").is_none());
        assert_eq!(Cpoptions::default().value(), DEFAULT);
    }
}
