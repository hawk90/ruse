//! The shell family (#628): `'shell'` and `'shellcmdflag'`, held by the file registry beside the write
//! options, since every shell-out and `:terminal` reads them from there.

use super::OptionHost;
use crate::input::set_cmd::{Opt, OptVal};

impl OptionHost<'_> {
    /// The value of a shell option.
    pub(super) fn get_shell(&self, opt: Opt) -> OptVal {
        match opt {
            Opt::Shell => OptVal::Text(self.files.shell.program.clone().into()),
            Opt::ShellCmdFlag => OptVal::Text(self.files.shell.cmdflag.clone().into()),
            _ => unreachable!(),
        }
    }

    /// Set a shell option. An empty `'shell'` is kept as nvim keeps it; running anything then fails (E91).
    pub(super) fn put_shell(&mut self, opt: Opt, text: String) {
        match opt {
            Opt::Shell => self.files.shell.program = text,
            Opt::ShellCmdFlag => self.files.shell.cmdflag = text,
            _ => {}
        }
    }
}
