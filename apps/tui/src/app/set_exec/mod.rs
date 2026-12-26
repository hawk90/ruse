//! Running a parsed `:set` / `:setlocal` / `:setglobal` line (#614) against the option values the
//! session and the core hold, and the provenance each value carries (`:verbose set opt?`).
//!
//! The grammar and the option table are `input/set_cmd.rs`; this module owns where each value lives:
//! the core's View options (`ic`, `scs`, `ts`, `sw`, `et`, `tw`, `sts`, `ai`, `si`, `ci`, `pi`, `sta`, `sr`,
//! local per View plus the Workspace's global copy), the session's render and write preferences (`hls`, `is`, `fixeol`, `so`), the input engine's
//! `'tildeop'`, and the window-local fold options (`fen`, `fdm`, `fdl`; RFC-0037 slice 3), which also act on
//! the focused View's folds.
//!
//! This file keeps the dispatch (`OptionHost::get` / `read` / `put`) and the `:set` line runner; each
//! option family's reader and installer lives in a child: [`values`] (core and window-local display
//! and fold options), [`display`], [`session_ui`], [`fold`], [`buffer_state`], [`write`], [`file_shape`],
//! [`scrollback`], and [`config`] (installing a config file's values).

mod buffer_state;
mod config;
mod display;
mod file_shape;
mod fold;
mod scrollback;
mod session_ui;
mod shell_opts;
mod values;
mod write;

use std::collections::HashMap;

use ruse_core::{Command, DocumentId, ExCmd, OptionLevel, Workspace};

use crate::input::options::set::{
    assign_value, listing, opt_def, show_one, AssignOp, Locality, Opt, OptDef, OptKind, OptVal,
    RawVal, SetArg, SetLine, SetScope, OPTIONS,
};
use crate::input::InputEngine;
use crate::ui::window::view::DisplayGlobals;

#[cfg(test)]
pub(crate) use config::config_key;
pub(crate) use config::{apply_config_keys, install_lang_keymap};
pub(crate) use scrollback::Scrollback;
use values::{core_option, core_value, set_window_value, window_value};

/// Where an option's value came from (CFG-PROV-001): what `:verbose set opt?` reports. An option with no
/// entry still has its default.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum OptSource {
    /// Typed (`:set`): nvim prints no `Last set from` line for it, and a config reload leaves it alone.
    Typed,
    /// A config file: its layer, the file and the 1-based line.
    Config {
        layer: &'static str,
        file: String,
        line: usize,
    },
}

/// The option values a `:set` line reads and writes, borrowed from the session for one command.
pub(crate) struct OptionHost<'a> {
    pub ws: &'a mut Workspace,
    pub recorded: &'a mut Vec<Command>,
    pub engine: &'a mut InputEngine,
    pub hlsearch_on: &'a mut bool,
    pub search_hl: &'a mut Option<String>,
    pub incsearch_on: &'a mut bool,
    pub scrolloff: &'a mut i64,
    pub folds: &'a mut HashMap<ruse_core::ViewId, Vec<crate::ui::window::folds::Fold>>,
    pub fold_rev: &'a mut HashMap<ruse_core::ViewId, crate::ui::window::folds::IndentKey>,
    pub sources: &'a mut HashMap<Opt, OptSource>,
    pub ui: &'a mut UiOptions,
    /// The buffers' files and `'readonly'` (#1211).
    pub files: &'a mut crate::app::dispatch::Files,
    pub readonly: &'a mut crate::app::dispatch::ReadOnly,
    /// The terminals: `'scrollback'` sizes theirs (#1847).
    pub terminals: &'a mut HashMap<DocumentId, crate::vterm::buffer::Terminal>,
    /// The focused window's text rows: `'scroll'` reads and checks against it (0 when unknown).
    pub win_height: usize,
    /// The screen's rows: `'cmdheight'` is clamped to leave the windows one (0 when unknown).
    pub screen_rows: u16,
}

/// ruse's default `'cmdheight'` (D-068): nvim's 1, the bar on its own row above one message row.
pub(crate) const CMDHEIGHT_DEFAULT: i64 = 1;

/// The session's own option values that no other owner holds (#1151).
#[derive(Clone, Debug)]
pub(crate) struct UiOptions {
    /// `'showmode'`: the status line names the mode.
    pub showmode: bool,
    /// `'verbose'`: above 0, `:set opt?` adds the `Last set from` line.
    pub verbose: i64,
    /// The global copies of the global and global-local display options (#615, #616).
    pub display: DisplayGlobals,
    /// `'messagesopt'` as set; its `history:` item sizes the `:messages` history (#1235).
    pub messagesopt: String,
    /// `'foldopen'` as set (#1141).
    pub foldopen: String,
    /// `render.conceal` (F-031): marked-up byte ranges are hidden off the caret line. A config key with
    /// no `:set` option: nvim's `'conceallevel'` is a window-local level (0-3) and ruse's switch is one
    /// on/off value for every window (window-local conceal options: #2088).
    pub conceal: bool,
    /// `'report'`: the line count a command's report needs to pass (#1276).
    pub report: i64,
    /// `'cmdheight'`: the message rows below the bar (RFC-0027 §1); 0 shares the bar's row.
    pub cmdheight: i64,
    /// `'more'`: output taller than the screen pauses at `-- More --` and is kept for `g<` (RFC-0027 §4).
    pub more: bool,
    /// `'undolevels'` as set, and the `editor.undo_max_bytes` budget: the undo bound every buffer keeps
    /// (RFC-0026 §1, #1290). The workspace holds the limits made of them.
    pub undolevels: i64,
    pub undo_max_bytes: i64,
    /// `'hidden'`, `'confirm'`, `'autowrite'`, `'autowriteall'`, `'autoread'` (#619).
    pub buffers: crate::app::abandon::BufferOptions,
    /// `lsp.completion.autotrigger` (#1018): a server trigger character typed in Insert mode requests
    /// completion. A config key with no `:set` option: nvim's is `vim.lsp.completion.enable`'s
    /// `autotrigger`, off by default.
    pub autotrigger: bool,
    pub ttimeout: bool,
    pub ttimeoutlen: i64,
}

/// `editor.undo_max_bytes`'s default (spec/config-schema.yaml): 256 MiB.
pub(crate) const UNDO_MAX_BYTES_DEFAULT: i64 = 256 << 20;

impl UiOptions {
    /// The undo bound `'undolevels'` and `editor.undo_max_bytes` give.
    pub(crate) fn undo_limits(&self) -> ruse_core::UndoLimits {
        ruse_core::UndoLimits::from_options(self.undolevels, self.undo_max_bytes)
    }

    /// The `:messages` history size `'messagesopt'` gives (its value was checked when it was set).
    pub(crate) fn message_history(&self) -> usize {
        crate::input::options::set::messagesopt_history(&self.messagesopt)
            .unwrap_or(crate::app::messages::HISTORY_DEFAULT)
    }

    /// `'messagesopt'` `wait:{n}` without `hit-enter` (RFC-0027 §5): how long output shows with no prompt.
    pub(crate) fn message_wait(&self) -> Option<std::time::Duration> {
        crate::input::options::set::messagesopt_wait(&self.messagesopt)
            .map(std::time::Duration::from_millis)
    }
}

impl Default for UiOptions {
    fn default() -> UiOptions {
        UiOptions {
            showmode: true,
            verbose: 0,
            display: DisplayGlobals::default(),
            messagesopt: crate::input::options::set::MESSAGESOPT.to_string(),
            foldopen: crate::input::options::set::FOLDOPEN.to_string(),
            conceal: true,
            report: crate::app::report::REPORT_DEFAULT,
            cmdheight: CMDHEIGHT_DEFAULT,
            more: true,
            undolevels: i64::from(ruse_core::UndoLimits::DEFAULT_LEVELS),
            undo_max_bytes: UNDO_MAX_BYTES_DEFAULT,
            buffers: crate::app::abandon::BufferOptions::default(),
            autotrigger: false,
            ttimeout: true,
            ttimeoutlen: 50,
        }
    }
}

/// What a `:set` line printed: the rows (`:set ts?`, listings) and the error that stopped it, if any.
#[derive(Default, Debug)]
pub(crate) struct SetOutcome {
    pub rows: Vec<String>,
    /// The rows are the option listing (`:set`, `:set all`), shown below the typed command line.
    pub listing: bool,
    pub error: Option<String>,
}

impl OptionHost<'_> {
    /// The value of `opt`: the global copy when `global`, else the focused window's.
    pub(crate) fn get(&self, opt: Opt, global: bool) -> OptVal {
        let opts = if global {
            self.ws.global_editing_options()
        } else {
            self.ws.focused().view.editing_options()
        };
        if let Some(v) = core_value(&opts, opt) {
            return v;
        }
        let win = if global {
            self.ws.window_defaults()
        } else {
            self.ws.focused().view.window_options()
        };
        if let Some(v) = window_value(win, opt) {
            return v;
        }
        let local = (!global).then(|| self.ws.focused().view.window_options());
        let buf = self.ws.focused_buffer();
        match opt {
            Opt::ShowBreak
            | Opt::ListChars
            | Opt::FillChars
            | Opt::Scroll
            | Opt::SideScrollOff
            | Opt::CpOptions
            | Opt::BreakAt
            | Opt::Display
            | Opt::SideScroll
            | Opt::ScrollJump
            | Opt::ScrollOff => self.get_display(opt, global, local),
            Opt::HlSearch
            | Opt::IncSearch
            | Opt::TildeOp
            | Opt::ShowMode
            | Opt::Verbose
            | Opt::MessageOptions
            | Opt::FoldOpen
            | Opt::Report
            | Opt::TTimeout
            | Opt::TTimeoutLen
            | Opt::CmdHeight
            | Opt::ShortMess
            | Opt::WildMode
            | Opt::WildMenu
            | Opt::WildChar
            | Opt::WildCharM
            | Opt::More
            | Opt::UndoLevels
            | Opt::UndoReload
            | Opt::History
            | Opt::VerboseFile => self.get_session_ui(opt),
            Opt::AutoRead
            | Opt::AutoWrite
            | Opt::AutoWriteAll
            | Opt::Confirm
            | Opt::Hidden
            | Opt::Modifiable
            | Opt::Modified
            | Opt::ReadOnly => self.get_buffer_state(opt, buf),
            Opt::FixEol
            | Opt::FileFormats
            | Opt::FileEncodings
            | Opt::SwapFile
            | Opt::UpdateCount
            | Opt::Directory
            | Opt::Backup
            | Opt::WriteBackup
            | Opt::Write
            | Opt::WriteAny
            | Opt::Fsync
            | Opt::BackupDir
            | Opt::BackupSkip
            | Opt::BackupExt
            | Opt::BackupCopy
            | Opt::PatchMode => self.get_write(opt, buf),
            Opt::FileEncoding if global => {
                OptVal::Text(self.files.write.fileencoding.name().into())
            }
            Opt::FileFormat
            | Opt::Binary
            | Opt::EndOfLine
            | Opt::EndOfFile
            | Opt::Bomb
            | Opt::FileEncoding => self.get_file_shape(opt, buf),
            Opt::Shell
            | Opt::ShellCmdFlag
            | Opt::ShellQuote
            | Opt::ShellXQuote
            | Opt::ShellXEscape
            | Opt::ShellRedir
            | Opt::ShellTemp => self.get_shell(opt),
            Opt::ScrollBack => self.get_scrollback(global, buf),
            _ => unreachable!("core options are read above"),
        }
    }

    /// The value `scope` shows: as [`OptionHost::get`], except that `:setlocal` on a global-local
    /// option shows the window's own value, `-1` when it has none (nvim).
    pub(crate) fn read(&self, opt: Opt, scope: SetScope) -> OptVal {
        if scope == SetScope::Local && opt_def(opt).locality == Locality::GlobalLocal {
            let o = self.ws.focused().view.window_options();
            return match opt {
                Opt::ShowBreak => OptVal::Text(o.showbreak.clone().unwrap_or_default().into()),
                Opt::ListChars => OptVal::Text(o.listchars.clone().unwrap_or_default().into()),
                Opt::FillChars => OptVal::Text(o.fillchars.clone().unwrap_or_default().into()),
                Opt::SideScrollOff => OptVal::Num(o.sidescrolloff.unwrap_or(-1)),
                _ => OptVal::Num(self.ws.focused().view.scrolloff_local().unwrap_or(-1)),
            };
        }
        self.get(opt, scope == SetScope::Global)
    }

    /// Write `val` into `opt` at `level`, then, for an option that changes display columns, forget the
    /// focused window's wanted column as nvim's `did_set_option` does (`w_set_curswant`, #2521): a `j`
    /// after `:set ts=2` aims at the caret's column under the new tabstop. The one write path of `:set`,
    /// `:setlocal`, `:setglobal`, `:set opt<` and the config. The trace gets the new column (`ex_want`),
    /// since a window option's write is not recorded.
    pub(crate) fn put(&mut self, opt: Opt, level: OptionLevel, val: OptVal) {
        self.put_value(opt, level, val);
        if crate::input::options::set::invalidates_curswant(opt) {
            if let Some(col) = self.ws.refresh_focused_curswant() {
                crate::app::dispatch::note_ex(ExCmd::Want(col), self.recorded);
            }
        }
    }

    /// Write `val` into `opt` at `level`: a core option or a window-local display option directly, any
    /// other option through the installer of the owner that holds it.
    fn put_value(&mut self, opt: Opt, level: OptionLevel, val: OptVal) {
        if let Some(core) = core_option(opt, &val) {
            let global = core.is_global();
            self.ws.set_option_in(core.clone(), level);
            // The trace replays the focused window, so it records a write that reaches it.
            if level != OptionLevel::Global || global {
                crate::app::dispatch::note_ex(ExCmd::Set(core), self.recorded);
            }
            return;
        }
        if matches!(opt, Opt::FoldMethod | Opt::FoldLevel | Opt::FoldEnable) {
            self.put_fold(opt, level, &val);
            return;
        }
        if window_value(self.ws.window_defaults(), opt).is_some() {
            self.ws
                .update_window_options(level, |o| set_window_value(o, opt, &val));
            return;
        }
        let on = matches!(val, OptVal::Bool(true));
        let buf = self.ws.focused_buffer();
        let text = match &val {
            OptVal::Text(t) => t.to_string(),
            _ => String::new(),
        };
        match opt {
            Opt::ShowBreak
            | Opt::ListChars
            | Opt::FillChars
            | Opt::SideScrollOff
            | Opt::CpOptions
            | Opt::BreakAt
            | Opt::Display
            | Opt::SideScroll
            | Opt::ScrollJump
            | Opt::Scroll
            | Opt::ScrollOff => self.put_display(opt, level, val, text),
            Opt::HlSearch
            | Opt::IncSearch
            | Opt::TildeOp
            | Opt::ShowMode
            | Opt::Verbose
            | Opt::MessageOptions
            | Opt::FoldOpen
            | Opt::Report
            | Opt::TTimeout
            | Opt::TTimeoutLen
            | Opt::CmdHeight
            | Opt::ShortMess
            | Opt::WildMode
            | Opt::WildMenu
            | Opt::WildChar
            | Opt::WildCharM
            | Opt::More
            | Opt::UndoLevels
            | Opt::UndoReload
            | Opt::History => self.put_session_ui(opt, val, on, text),
            Opt::AutoRead
            | Opt::AutoWrite
            | Opt::AutoWriteAll
            | Opt::Confirm
            | Opt::Hidden
            | Opt::Modifiable
            | Opt::Modified
            | Opt::ReadOnly => self.put_buffer_state(opt, level, on, buf),
            Opt::FixEol
            | Opt::FileFormats
            | Opt::FileEncodings
            | Opt::SwapFile
            | Opt::UpdateCount
            | Opt::Backup
            | Opt::WriteBackup
            | Opt::Write
            | Opt::WriteAny
            | Opt::Fsync
            | Opt::BackupDir
            | Opt::BackupSkip
            | Opt::BackupExt
            | Opt::BackupCopy
            | Opt::PatchMode => self.put_write(opt, level, val, on, text, buf),
            Opt::FileFormat
            | Opt::Binary
            | Opt::EndOfLine
            | Opt::EndOfFile
            | Opt::Bomb
            | Opt::FileEncoding => {
                self.put_file_shape(opt, level, val, on, buf);
            }
            Opt::Shell
            | Opt::ShellCmdFlag
            | Opt::ShellQuote
            | Opt::ShellXQuote
            | Opt::ShellXEscape
            | Opt::ShellRedir
            | Opt::ShellTemp => self.put_shell(opt, text, on),
            Opt::ScrollBack => self.put_scrollback(level, &val, buf),
            _ => {}
        }
    }

    /// The `Last set from` line `:verbose set opt?` adds when a config file set the value.
    fn last_set(&self, opt: Opt) -> Option<String> {
        match self.sources.get(&opt)? {
            OptSource::Typed => None,
            OptSource::Config { layer, file, line } => Some(format!(
                "\tLast set from {file} line {line} ({layer} config)"
            )),
        }
    }
}

fn level(scope: SetScope) -> OptionLevel {
    match scope {
        SetScope::Both => OptionLevel::Both,
        SetScope::Local => OptionLevel::Local,
        SetScope::Global => OptionLevel::Global,
    }
}

/// Run a parsed `:set` line in order, stopping at the first error (nvim's `do_set`). `cols` is the
/// screen width a listing lays out in; `verbose` is the `:verbose` modifier.
pub(crate) fn run_set(
    line: &SetLine,
    host: &mut OptionHost<'_>,
    cols: usize,
    verbose: bool,
) -> SetOutcome {
    let mut out = SetOutcome::default();
    let global = line.scope == SetScope::Global;
    let lvl = level(line.scope);
    if line.args.is_empty() && line.error.is_none() {
        let items: Vec<(&OptDef, OptVal)> = OPTIONS
            .iter()
            .map(|d| (d, host.read(d.opt, line.scope)))
            // 'scroll' follows the window's height; it lists only as `:set all` shows it.
            .filter(|(d, v)| *v != host.default_value(d) && d.opt != Opt::Scroll)
            .collect();
        out.rows = listing(title(line.scope), &items, cols);
        out.listing = true;
        return out;
    }
    let mut notice = None;
    for (arg, text) in &line.args {
        match arg {
            SetArg::Show(opt) => {
                out.rows
                    .push(show_one(opt_def(*opt), host.read(*opt, line.scope)));
                if verbose || host.ui.verbose > 0 {
                    out.rows.extend(host.last_set(*opt));
                }
            }
            SetArg::Bool(opt, on) => write_typed(host, lvl, *opt, OptVal::Bool(*on)),
            SetArg::Toggle(opt) => {
                let on = matches!(host.get(*opt, global), OptVal::Bool(true));
                write_typed(host, lvl, *opt, OptVal::Bool(!on));
            }
            SetArg::Default { opt, vim } => {
                let def = opt_def(*opt);
                let v = if *vim {
                    host.default_value_vim(def)
                } else {
                    host.default_value(def)
                };
                write_typed(host, lvl, *opt, v);
            }
            SetArg::FromGlobal(opt) => {
                if matches!(
                    opt_def(*opt).locality,
                    Locality::Local | Locality::GlobalLocal
                ) {
                    let g = host.get(*opt, true);
                    host.put(*opt, OptionLevel::Local, g);
                    host.sources.insert(*opt, OptSource::Typed);
                }
            }
            SetArg::Assign { opt, op, val } => {
                match assign(host, line.scope, lvl, *opt, *op, val, text) {
                    Ok(Some(n)) => notice = Some(n),
                    Ok(None) => {}
                    Err(e) => {
                        out.error = Some(format!("{}: {text}", e.message()));
                        return out;
                    }
                }
            }
            SetArg::ShowAll => {
                let items: Vec<(&OptDef, OptVal)> = OPTIONS
                    .iter()
                    .map(|d| (d, host.read(d.opt, line.scope)))
                    .collect();
                out.rows.extend(listing(title(line.scope), &items, cols));
                out.listing = true;
            }
            SetArg::ResetAll => {
                for d in OPTIONS {
                    let v = host.default_value(d);
                    write_typed(host, lvl, d.opt, v);
                }
            }
            SetArg::Unsupported(_) => {
                notice = Some(format!("option not supported: {}", text.trim_end()));
            }
            SetArg::Ignored => {}
        }
    }
    out.error = line.error.clone();
    if out.error.is_none() && out.rows.is_empty() {
        out.rows.extend(notice);
    }
    out
}

/// Write `val` into `opt` at `lvl` as typed (`:set`): a config reload leaves it alone.
fn write_typed(host: &mut OptionHost<'_>, lvl: OptionLevel, opt: Opt, val: OptVal) {
    host.put(opt, lvl, val);
    host.sources.insert(opt, OptSource::Typed);
}

/// One `opt=val` (`+=`, `-=`, `^=`) argument of a `:set` line at `scope`: `Ok(None)` once the value is
/// written at `lvl`, `Ok(Some(notice))` when ruse does not support the value, `Err` with the error that
/// stops the line (the caller shows it with the argument text).
fn assign(
    host: &mut OptionHost<'_>,
    scope: SetScope,
    lvl: OptionLevel,
    opt: Opt,
    op: AssignOp,
    val: &RawVal,
    text: &str,
) -> Result<Option<String>, crate::input::options::set::ValueError> {
    let def = opt_def(opt);
    let value = assign_value(def, host.read(opt, scope), op, val);
    // 'scroll' above the window's height is nvim's E49.
    let value = match value {
        Ok(OptVal::Num(n))
            if opt == Opt::Scroll
                && host.win_height > 0
                && usize::try_from(n).unwrap_or(usize::MAX) > host.win_height =>
        {
            Err(crate::input::options::set::ValueError::Message(
                "E49: Invalid scroll size".into(),
            ))
        }
        // nvim: `'backupext'` and `'patchmode'` may not be equal (E589).
        Ok(OptVal::Text(t))
            if (opt == Opt::BackupExt && *t == host.files.write.patchmode)
                || (opt == Opt::PatchMode && *t == host.files.write.backupext) =>
        {
            Err(crate::input::options::set::ValueError::Message(
                "E589: 'backupext' and 'patchmode' are equal".into(),
            ))
        }
        Ok(OptVal::Text(t)) if opt == Opt::FileEncoding => fenc_value(host, scope, &t),
        v => v,
    };
    match value {
        Ok(OptVal::Str(s)) if !supported(def, s) => {
            Ok(Some(format!("option not supported: {}", text.trim_end())))
        }
        Ok(OptVal::Text(t)) if !text_supported(opt, &t) => {
            Ok(Some(format!("option not supported: {}", text.trim_end())))
        }
        Ok(v) => {
            // nvim keeps any `'fencs'`; ruse keeps it too, and says which names a read will skip (RFC-0025
            // §2.2).
            let unknown = match (&v, opt) {
                (OptVal::Text(t), Opt::FileEncodings) => {
                    crate::persist::fenc::unknown(t).join(", ")
                }
                _ => String::new(),
            };
            write_typed(host, lvl, opt, v);
            Ok((!unknown.is_empty())
                .then(|| format!("fileencodings: unknown encoding skipped: {unknown}")))
        }
        Err(e) => Err(e),
    }
}

/// The `'fileencoding'` value `name` sets (RFC-0025 §2.2, §4.2): the canonical name of a row of the encoding
/// table, as nvim folds `LATIN1` to `latin1`; E474 for a name the table lacks (nvim takes any and hands it to
/// iconv, which ruse does not have); E21 in a `'nomodifiable'` buffer, unless `:setglobal` (nvim, probed for
/// #1673), since the option changes the buffer's file.
fn fenc_value(
    host: &OptionHost<'_>,
    scope: SetScope,
    name: &str,
) -> Result<OptVal, crate::input::options::set::ValueError> {
    use crate::input::options::set::ValueError;
    let enc =
        crate::persist::codec::FileEncoding::from_name(name).map_err(|_| ValueError::Invalid)?;
    if scope != SetScope::Global && matches!(host.get(Opt::Modifiable, false), OptVal::Bool(false))
    {
        return Err(ValueError::Message(ruse_core::E21.into()));
    }
    Ok(OptVal::Text(enc.name().into()))
}

/// `'directory'`'s value: the recovery journal directory (`$XDG_STATE_HOME/ruse/journal`), with nvim's `//`
/// (the journal names its file after the whole path); empty without a state directory.
fn journal_dir() -> String {
    crate::persist::journal::current()
        .map(|j| format!("{}//", j.dir().display()))
        .unwrap_or_default()
}

/// ruse's default of `def`: the table's, except for the options whose default depends on the environment
/// (`'backupdir'` names the state directory, `'backupskip'` the temp directories).
pub(crate) fn default_of(def: &OptDef) -> OptVal {
    match def.opt {
        Opt::BackupDir => OptVal::Text(crate::persist::backup::default_backupdir().into()),
        Opt::Directory => OptVal::Text(journal_dir().into()),
        Opt::BackupSkip => OptVal::Text(crate::persist::backup::default_backupskip().into()),
        Opt::Shell => OptVal::Text(crate::platform::shell::default_program().into()),
        Opt::ShellRedir => OptVal::Text(
            crate::platform::shell::default_redir(&crate::platform::shell::default_program())
                .into(),
        ),
        _ => def.default.clone(),
    }
}

/// nvim's default of `def` (`opt&vim`), environment-dependent as [`default_of`].
fn vim_default_of(def: &OptDef) -> OptVal {
    match def.opt {
        Opt::BackupDir | Opt::BackupSkip | Opt::Directory | Opt::Shell | Opt::ShellRedir => {
            default_of(def)
        }
        _ => def.vim_default.clone(),
    }
}

impl OptionHost<'_> {
    /// What `:set {opt}&` restores: [`default_of`], except `'shellredir'`, whose default is what startup
    /// derived from the `'shell'` a config set (#1815; nvim gives `srr&` and `srr&vim` that value too).
    pub(crate) fn default_value(&self, def: &OptDef) -> OptVal {
        match def.opt {
            Opt::ShellRedir => OptVal::Text(self.files.shell.redir_default.clone().into()),
            _ => default_of(def),
        }
    }

    /// What `:set {opt}&vim` restores: [`vim_default_of`], `'shellredir'` as [`OptionHost::default_value`].
    pub(crate) fn default_value_vim(&self, def: &OptDef) -> OptVal {
        match def.opt {
            Opt::ShellRedir => self.default_value(def),
            _ => vim_default_of(def),
        }
    }
}

fn supported(def: &OptDef, value: &str) -> bool {
    match def.kind {
        OptKind::Str { supported, .. } => supported.contains(&value),
        _ => true,
    }
}

/// Whether ruse implements the string value `t` of `opt`: `'cpoptions'` as its owner takes it (nvim's
/// default flags and `n`, #2573) and `'verbosefile'` only empty (#1151; see `input/set_cmd.rs`).
fn text_supported(opt: Opt, t: &str) -> bool {
    match opt {
        Opt::CpOptions => crate::input::options::cpoptions::Cpoptions::parse(t).is_some(),
        Opt::VerboseFile => t.is_empty(),
        // The journal directory is where the next session looks for unsaved work: it is not moved (#619).
        Opt::Directory => t == journal_dir(),
        // `'breakindentopt'` `list:` is not drawn (#615).
        Opt::BreakIndentOptions => {
            crate::ui::line_layout::parse_briopt(t).is_ok_and(|o| o.list == 0)
        }
        _ => true,
    }
}

fn title(scope: SetScope) -> &'static str {
    match scope {
        SetScope::Both => "--- Options ---",
        SetScope::Local => "--- Local option values ---",
        SetScope::Global => "--- Global option values ---",
    }
}
