//! The session-UI family: search highlighting, the input engine's options and the message options.

use super::OptionHost;
use crate::input::options::set::{Opt, OptVal};

impl OptionHost<'_> {
    /// The value of a session-UI option.
    pub(super) fn get_session_ui(&self, opt: Opt) -> OptVal {
        match opt {
            Opt::HlSearch => OptVal::Bool(*self.hlsearch_on),
            Opt::IncSearch => OptVal::Bool(*self.incsearch_on),
            Opt::TildeOp => OptVal::Bool(self.engine.tildeop()),
            Opt::ShowMode => OptVal::Bool(self.ui.showmode),
            Opt::More => OptVal::Bool(self.ui.more),
            Opt::Verbose => OptVal::Num(self.ui.verbose),
            Opt::MessageOptions => OptVal::Text(self.ui.messagesopt.clone().into()),
            Opt::FoldOpen => OptVal::Text(self.ui.foldopen.clone().into()),
            Opt::Report => OptVal::Num(self.ui.report),
            Opt::TTimeout => OptVal::Bool(self.ui.ttimeout),
            Opt::TTimeoutLen => OptVal::Num(self.ui.ttimeoutlen),
            Opt::CmdHeight => OptVal::Num(self.ui.cmdheight),
            Opt::ShortMess => OptVal::Text(self.files.shortmess.value().to_string().into()),
            Opt::WildMode => OptVal::Text(self.engine.wild_options().mode().to_string().into()),
            Opt::WildMenu => OptVal::Bool(self.engine.wild_options().menu),
            Opt::WildChar => OptVal::Num(self.engine.wild_options().chr),
            Opt::WildCharM => OptVal::Num(self.engine.wild_options().chrm),
            Opt::UndoLevels => OptVal::Num(self.ui.undolevels),
            Opt::UndoReload => OptVal::Num(self.files.undoreload.0),
            Opt::History => {
                OptVal::Num(i64::try_from(self.engine.history_len()).unwrap_or(i64::MAX))
            }
            Opt::VerboseFile => OptVal::Text("".into()),
            _ => unreachable!(),
        }
    }

    /// The session's search, input-engine and message options.
    pub(super) fn put_session_ui(&mut self, opt: Opt, val: OptVal, on: bool, text: String) {
        match (opt, val) {
            (Opt::HlSearch, _) => {
                *self.hlsearch_on = on;
                if !on {
                    // Switching hlsearch off also clears the live highlight (Vim).
                    *self.search_hl = None;
                }
            }
            (Opt::IncSearch, _) => *self.incsearch_on = on,
            (Opt::TildeOp, _) => self.engine.set_tildeop(on),
            (Opt::ShowMode, _) => self.ui.showmode = on,
            (Opt::More, _) => self.ui.more = on,
            (Opt::Verbose, OptVal::Num(n)) => self.ui.verbose = n,
            (Opt::MessageOptions, _) => self.ui.messagesopt = text,
            (Opt::FoldOpen, _) => self.ui.foldopen = text,
            (Opt::Report, OptVal::Num(n)) => self.ui.report = n,
            (Opt::TTimeout, _) => self.ui.ttimeout = on,
            (Opt::TTimeoutLen, OptVal::Num(n)) => self.ui.ttimeoutlen = n,
            // nvim clamps a height that leaves the windows no row to `rows − 2` (`:set ch=30` reads 22).
            (Opt::CmdHeight, OptVal::Num(n)) if self.screen_rows >= 3 => {
                self.ui.cmdheight = n.min(i64::from(self.screen_rows - 2));
            }
            (Opt::CmdHeight, OptVal::Num(n)) => self.ui.cmdheight = n,
            // The command-line completion options live on the input engine (#613); `:set` has checked
            // the value.
            (Opt::WildMode, _) => {
                self.engine.wild_options_mut().set_mode(&text);
            }
            (Opt::WildMenu, _) => self.engine.wild_options_mut().menu = on,
            (Opt::WildChar, OptVal::Num(n)) => self.engine.wild_options_mut().chr = n,
            (Opt::WildCharM, OptVal::Num(n)) => self.engine.wild_options_mut().chrm = n,
            (Opt::ShortMess, _) => {
                self.files.shortmess = crate::app::shortmess::Shortmess::new(&text);
            }
            // Every buffer's undo bound; the states past it go at each buffer's next change (nvim).
            (Opt::UndoLevels, OptVal::Num(n)) => {
                self.ui.undolevels = n;
                self.ws.set_undo_limits(self.ui.undo_limits());
            }
            (Opt::UndoReload, OptVal::Num(n)) => self.files.undoreload.0 = n,
            (Opt::History, OptVal::Num(n)) => {
                self.engine.set_history_len(usize::try_from(n).unwrap_or(0));
            }
            _ => {}
        }
    }
}
