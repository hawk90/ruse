//! The Ex file commands (#610): the `:w` family (`:[range]w[!] [file]`, `:w >>`, `:w !cmd`, `:up`, `:wq`,
//! `:x`), `:sav`, `:wa` and `:e[!] [++ff] [+cmd] [file]`. Every replacing write goes through
//! [`persist::atomic::write`](crate::persist::atomic::write) (temp file, fsync, rename, directory fsync; in
//! place for a hard-linked file or one a rename would strip; a FIFO or device is refused, #907; a read-only
//! file needs `!`, E505); only `:w >>` appends, as Vim does. Errors carry nvim's E-numbers so a `|` chain
//! stops on them.
//!
//! Split by command family (#2036): `opts` (`++opt` arguments), `report` (file messages), `target`
//! (write targets and the durable write the commands share), `write` (the `:w` family), `save` (`:sav`,
//! `:wa`) and `edit` (`:e`).

mod edit;
mod opts;
mod report;
mod save;
mod target;
mod write;

pub(crate) use edit::{ex_edit, plus_cmd_line};
pub(crate) use opts::{bad_opt, enc_opt, with_ff};
pub(crate) use report::{edit_message, write_report};
pub(crate) use save::{ex_saveas, ex_write_all};
pub(crate) use target::{adopt_file, buffer_format, reaches_last_line};
pub(crate) use write::ex_write;
