//! The fold family: `'foldmethod'`, `'foldlevel'` and `'foldenable'`, window-local options on each View
//! (RFC-0037 slice 3, D-078, #2078). Their values live in the core's `WindowOptions` with the display
//! options; this module adds what a write does to the focused View's folds.

use ruse_core::OptionLevel;

use super::values::set_window_value;
use super::OptionHost;
use crate::input::options::set::{Opt, OptVal};
use crate::input::FoldMethod;

impl OptionHost<'_> {
    /// Write a fold option at `level`, then act on the focused View's folds when its own value changed
    /// (`:setglobal` only sets what new windows start with). Switching the method keeps the folds and
    /// recomputes them next frame (Vim keeps them); a level or enable change re-applies at once.
    pub(super) fn put_fold(&mut self, opt: Opt, level: OptionLevel, val: &OptVal) {
        self.ws
            .update_window_options(level, |o| set_window_value(o, opt, val));
        if level == OptionLevel::Global {
            return;
        }
        let vid = self.ws.focused_view();
        match opt {
            Opt::FoldMethod => {
                // Folds an indent method made stay as manual ones, at their depths.
                if self.fold_method() == FoldMethod::Manual {
                    if let Some(fv) = self.folds.get_mut(&vid) {
                        crate::ui::window::folds::renest(fv);
                    }
                }
                // This View recomputes under the new method when it is next reconciled.
                self.fold_rev.remove(&vid);
            }
            Opt::FoldLevel => self.reapply_folds(true),
            Opt::FoldEnable => self.reapply_folds(false),
            _ => {}
        }
    }

    fn fold_method(&self) -> FoldMethod {
        crate::ui::window::folds::method(self.ws.focused().view.window_options())
    }

    /// Close the focused View's folds deeper than its 'foldlevel' (all of them open with
    /// 'nofoldenable'). Manual folds take a new 'foldlevel' too (nvim's `newFoldLevel`), but not a
    /// 'foldenable' change, which would lose the state each one was left in.
    fn reapply_folds(&mut self, level_changed: bool) {
        if self.fold_method() != FoldMethod::Indent && !level_changed {
            return;
        }
        let close = crate::ui::window::folds::close_level(self.ws.focused().view.window_options());
        if let Some(fv) = self.folds.get_mut(&self.ws.focused_view()) {
            crate::ui::window::folds::apply_foldlevel(fv, close);
        }
    }
}
