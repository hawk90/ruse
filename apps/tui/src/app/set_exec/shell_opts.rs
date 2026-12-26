//! The shell family (#628, #1815): `'shell'`, `'shellcmdflag'`, the quoting options, `'shellredir'` and
//! `'shelltemp'`, held by the file registry beside the write options, since every shell-out and
//! `:terminal` reads them from there.

use super::{OptSource, OptionHost};
use crate::input::options::set::{Opt, OptVal};

impl OptionHost<'_> {
    /// The value of a shell option.
    pub(super) fn get_shell(&self, opt: Opt) -> OptVal {
        let sh = &self.files.shell;
        let text = match opt {
            Opt::ShellTemp => return OptVal::Bool(sh.temp),
            Opt::Shell => &sh.program,
            Opt::ShellCmdFlag => &sh.cmdflag,
            Opt::ShellQuote => &sh.quote,
            Opt::ShellXQuote => &sh.xquote,
            Opt::ShellXEscape => &sh.xescape,
            Opt::ShellRedir => &sh.redir,
            _ => unreachable!(),
        };
        OptVal::Text(text.clone().into())
    }

    /// Set a shell option. An empty `'shell'` is kept as nvim keeps it; running anything then fails (E91).
    /// Setting `'shell'` leaves `'shellredir'` alone, as in nvim, where only startup derives it.
    pub(super) fn put_shell(&mut self, opt: Opt, text: String, on: bool) {
        let sh = &mut self.files.shell;
        match opt {
            Opt::Shell => sh.program = text,
            Opt::ShellCmdFlag => sh.cmdflag = text,
            Opt::ShellQuote => sh.quote = text,
            Opt::ShellXQuote => sh.xquote = text,
            Opt::ShellXEscape => sh.xescape = text,
            Opt::ShellRedir => sh.redir = text,
            Opt::ShellTemp => sh.temp = on,
            _ => {}
        }
    }

    /// Once a config is installed, give `'shellredir'` the default of the `'shell'` it set, as nvim derives
    /// it after its startup files (#1815): unless `'shellredir'` was set itself, by the config or `:set`.
    /// A `'shell'` typed with `:set` does not move it.
    pub(super) fn derive_shellredir(&mut self) {
        let set = |o| self.sources.contains_key(&o);
        let typed_shell = self.sources.get(&Opt::Shell) == Some(&OptSource::Typed);
        if !set(Opt::ShellRedir) && !typed_shell {
            self.files.shell.derive_redir();
        }
    }
}
