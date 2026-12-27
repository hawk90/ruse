//! `'scrollback'` (#1847), as nvim 0.12.6 keeps it: a value per buffer plus a global one, though only a
//! terminal's value sizes anything. The terminal holds its own (its grid's limit); the file registry
//! holds the global value and the other buffers' local ones.
//!
//! nvim's rules (`nvim --clean`): the default is `-1` everywhere; a new terminal takes the global value,
//! 10000 when it is negative and 1 when it is 0; a value below 1 set on a live terminal is 1000000, and
//! `:set` writes that to the global value too; a lower value drops the oldest rows at once.

use std::collections::HashMap;

use ruse_core::{DocumentId, OptionLevel};

use super::OptionHost;
use crate::input::options::set::{OptVal, SCROLLBACK_MAX};

/// The rows a terminal keeps when `'scrollback'` is negative (nvim's documented default).
pub(crate) const SCROLLBACK_TERMINAL_DEFAULT: i64 = 10_000;

/// The global `'scrollback'` and the local values of buffers that are not terminals.
#[derive(Clone, Debug)]
pub(crate) struct Scrollback {
    pub global: i64,
    pub local: HashMap<DocumentId, i64>,
}

impl Default for Scrollback {
    fn default() -> Scrollback {
        Scrollback {
            global: -1,
            local: HashMap::new(),
        }
    }
}

impl Scrollback {
    /// The rows a new terminal keeps: the global value, 10000 when negative, at least 1.
    pub(crate) fn for_new_terminal(&self) -> usize {
        let n = if self.global < 0 {
            SCROLLBACK_TERMINAL_DEFAULT
        } else {
            self.global.max(1)
        };
        usize::try_from(n).unwrap_or(1)
    }
}

/// A value set on a live terminal: below 1 is nvim's maximum.
fn on_terminal(n: i64) -> i64 {
    if n < 1 {
        SCROLLBACK_MAX
    } else {
        n
    }
}

impl OptionHost<'_> {
    /// `'scrollback'`: the global value, or `buf`'s (a terminal's limit).
    pub(super) fn get_scrollback(&self, global: bool, buf: DocumentId) -> OptVal {
        let sb = &self.files.scrollback;
        if global {
            return OptVal::Num(sb.global);
        }
        OptVal::Num(match self.terminals.get(&buf) {
            Some(t) => i64::try_from(t.scrollback()).unwrap_or(SCROLLBACK_MAX),
            None => sb.local.get(&buf).copied().unwrap_or(sb.global),
        })
    }

    /// Set `'scrollback'` at `level` for `buf`; a terminal's lower limit drops its oldest rows now.
    pub(super) fn put_scrollback(&mut self, level: OptionLevel, val: &OptVal, buf: DocumentId) {
        let OptVal::Num(n) = *val else { return };
        let mut global = n;
        if level != OptionLevel::Global {
            if let Some(t) = self.terminals.get_mut(&buf) {
                global = on_terminal(n);
                t.set_scrollback(usize::try_from(global).unwrap_or(1));
            } else {
                self.files.scrollback.local.insert(buf, n);
            }
        }
        if level != OptionLevel::Local {
            self.files.scrollback.global = global;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// nvim: `:setglobal scbk=50` then `:terminal` keeps 50; `-1` is 10000; `0` is 1.
    #[test]
    fn a_new_terminal_takes_the_global_value() {
        let mut sb = Scrollback::default();
        assert_eq!(sb.for_new_terminal(), 10_000);
        sb.global = 50;
        assert_eq!(sb.for_new_terminal(), 50);
        sb.global = 0;
        assert_eq!(sb.for_new_terminal(), 1);
        assert_eq!(on_terminal(-1), 1_000_000);
        assert_eq!(on_terminal(0), 1_000_000);
        assert_eq!(on_terminal(7), 7);
    }
}
