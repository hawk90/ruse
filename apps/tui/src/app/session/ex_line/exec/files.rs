//! The file and buffer Ex commands (#1500): `:saveas`, `:bd`, the `:w` family, `:file`, `:cd`,
//! `:find`/`:sfind`, `:drop`, `:e`, and `:savetrace`. The ones that open a file return the `+cmd`
//! to run once the dispatch has let go of the session's fields.

use ruse_core::{Command, SplitDir};

use crate::app::dispatch::quit_window;
use crate::app::session::commands::info_status;
// `Trace` comes through the session's own imports; this module is its only user.
use crate::app::session::{Editing, Session, Trace};
use crate::input::{EditSpec, FileOpts, WriteSpec, WriteTarget};

/// Write a trace to `path`. On unix the file is owner-only, as RFC-0012 asks, since a trace holds register
/// and clipboard text (#1938): a new file is created `0600`, an existing one is set to `0600`, a symlink
/// at `path` is refused (`O_NOFOLLOW`) and so is anything but a regular file, checked on the opened
/// descriptor before it is truncated. `O_NONBLOCK` keeps the open from waiting on a FIFO. Elsewhere it is
/// a plain write.
fn write_trace_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = f.metadata()?;
        if !meta.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        if meta.permissions().mode() & 0o777 != 0o600 {
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.set_len(0)?;
        f.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

/// The error of a `:cd` in a session that may not move the process's working directory (a headless one).
pub(crate) const CD_PINNED: &str =
    "ruse: this session does not change the working directory (headless: it is the process's)";

impl Session {
    /// `:savetrace`.
    pub(in crate::app::session) fn ex_save_trace(&mut self, p: String) {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            initial,
            start_options,
            start_registers,
            trace_watch,
            ..
        } = self;
        let trace =
            Trace::record_with_options(initial, start_options, start_registers, recorded.to_vec());
        // A trace that would not replay to this document is not written (#690). The trace holds
        // register contents and pasted clipboard text as well as the edits (RFC-0020 R6, Security
        // impact), so the message says so.
        let checked = crate::app::trace_check::check(&trace, initial, ws, files, trace_watch)
            .map_err(|r| r.to_string());
        match checked.and_then(|()| {
            write_trace_file(std::path::Path::new(&p), trace.to_text().as_bytes())
                .map_err(|e| format!("trace save failed: {e}"))
        }) {
            Ok(()) => status.info(format!(
                "trace saved: {p} ({} commands; includes registers and clipboard text)",
                recorded.len()
            )),
            Err(e) => status.error(e),
        }
    }

    /// `:saveas`.
    pub(in crate::app::session) fn ex_saveas(&mut self, bang: bool, file: String, opts: FileOpts) {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            highlighters,
            alt_file,
            ..
        } = self;
        let id = ws.focused_buffer();
        let old = files.get(&id).map(|bf| bf.path.display().to_string());
        let ok =
            crate::app::file_cmds::ex_saveas(bang, &file, opts, ws, files, highlighters, status);
        // The buffer's old name becomes the alternate file (Vim's 'cpoptions' `A`, #610).
        let renamed = files.get(&id).map(|bf| bf.path.display().to_string());
        if let Some(old) = old.filter(|o| ok && Some(o) != renamed.as_ref()) {
            *alt_file = Some(crate::app::session::ex_line::alt_file::AltFile::new(
                ws, old,
            ));
        }
    }

    /// `:bd` deletes the focused buffer; the lifecycle drain drops its `files`/highlighter entries. Guards
    /// unsaved changes with E89 unless `!` forces it.
    pub(in crate::app::session) fn ex_bdelete(&mut self, force: bool) {
        let Session {
            ed: Editing { ws, status, .. },
            ..
        } = self;
        let id = ws.focused_buffer();
        if !force && ws.focused().doc.is_modified() {
            status.error("E89: No write since last change (add ! to override)");
        } else {
            // Its file entry, highlighter and journal go with the lifecycle drain (RFC-0040 R3).
            ws.remove_buffer(id);
            status.info(format!("buffer {} deleted", id.number()));
        }
    }

    /// The `:w` family (#610). `:wq`/`:x` close the window only after a successful write (#842): no
    /// file, or a failed write, keeps it open; `!` also lets the focused buffer's changes go.
    pub(in crate::app::session) fn ex_write(&mut self, spec: WriteSpec) {
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    quit,
                    status,
                    ..
                },
            highlighters,
            alt_file,
            ..
        } = self;
        let id = ws.focused_buffer();
        let had_file = files.contains_key(&id);
        let ok = crate::app::file_cmds::ex_write(&spec, ws, files, highlighters, status);
        // Writing a buffer that has a file to another name makes that name the alternate file
        // (Vim's 'cpoptions' `A`, #610).
        if let (true, true, WriteTarget::File(Some(name))) = (ok, had_file, &spec.target) {
            let other = crate::app::dispatch::buffer_for_path(files, std::path::Path::new(name));
            if other != Some(id) {
                *alt_file = Some(crate::app::session::ex_line::alt_file::AltFile::new(
                    ws,
                    name.clone(),
                ));
            }
        }
        if ok && spec.quit {
            quit_window(ws, status, quit, spec.bang);
        }
    }

    /// `:file` (#610): show the file information, rename the buffer, or remove its name. The old name
    /// becomes the alternate file.
    pub(in crate::app::session) fn ex_file(&mut self, cmd: crate::input::FileCmd) {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            highlighters,
            alt_file,
            readonly,
            ..
        } = self;
        let id = ws.focused_buffer();
        let old = files.get(&id).map(|bf| bf.path.display().to_string());
        match cmd {
            crate::input::FileCmd::Info => {
                let read_only = readonly.get(files, id);
                let shm = &files.shortmess;
                if let Some(msg) = info_status(&Command::FileInfo, ws, true, shm, read_only) {
                    status.give(msg);
                }
            }
            // The name is expanded with the other file arguments above.
            crate::input::FileCmd::Rename(name) => {
                let fmt = files.get(&id).map(|bf| bf.fmt).unwrap_or_default();
                crate::app::file_cmds::adopt_file(ws, files, highlighters, id, &name, fmt);
                if let Some(old) = old.filter(|o| *o != name) {
                    *alt_file = Some(crate::app::session::ex_line::alt_file::AltFile::new(
                        ws, old,
                    ));
                }
            }
            crate::input::FileCmd::Clear => {
                files.remove(&id);
                highlighters.remove(&id);
                ws.clear_focused_buffer_name();
                if let Some(old) = old {
                    *alt_file = Some(crate::app::session::ex_line::alt_file::AltFile::new(
                        ws, old,
                    ));
                }
            }
        }
    }

    /// The directory is expanded with the other file arguments above. A pinned session
    /// ([`Session::cwd_pinned`]) moves nothing: it reports [`CD_PINNED`] and records the target.
    pub(in crate::app::session) fn ex_cd(&mut self, dir: Option<String>) {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            prev_dir,
            cwd_pinned,
            refused_cd,
            ..
        } = self;
        match crate::app::session::ex_line::dirs::cd_target(dir.as_deref(), prev_dir.as_deref()) {
            Ok(target) => {
                // The one owner of a pinned `:cd`: the working directory is the process's, which every
                // other test of a test binary (or the fuzzer's process) shares, so a headless session
                // never moves it. It reports an error, the path any key driver can take; the harness
                // decides whether that is a test's mistake (`Headless`, #2551 merge gate).
                if *cwd_pinned {
                    status.error(CD_PINNED);
                    *refused_cd = Some(target);
                    return;
                }
                let shown = dir.as_deref().unwrap_or("~");
                match crate::app::session::ex_line::dirs::change_dir(&target, shown, ws, files) {
                    Ok(old) => *prev_dir = old,
                    Err(e) => status.error(e.to_string()),
                }
            }
            Err(e) => status.error(e.to_string()),
        }
    }

    /// `:sp[lit] {file}` / `:vs[plit] {file}` (#2098): split the focused window (the new one starts with
    /// its folds, RFC-0037), then edit `{file}` in the new window, as nvim's `do_exedit` does. The current
    /// buffer's own file (or no file, only a `+cmd`) is not re-read: the new window shows the buffer as it
    /// is. When the edit fails the new window closes again. `area` is the last frame's text area, which
    /// the split must fit (#837). Returns the `+cmd` to run in the new window.
    pub(in crate::app::session) fn ex_split_edit(
        &mut self,
        vertical: bool,
        spec: EditSpec,
        area: (u16, u16),
    ) -> Option<String> {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            highlighters,
            folds,
            fold_anchors,
            fold_rev,
            ..
        } = self;
        let dir = if vertical {
            SplitDir::Vertical
        } else {
            SplitDir::Horizontal
        };
        // With no room for the new window, nvim stops with E36 and edits nothing (#837).
        let mut vf = crate::app::session::view_folds::ViewFolds {
            folds,
            anchors: fold_anchors,
            rev: fold_rev,
        };
        if vf.split(ws, dir, area).is_none() {
            status.error(crate::app::session::view_folds::E36);
            return None;
        }
        let focused = ws.focused_buffer();
        let own = spec.file.as_deref().is_none_or(|f| {
            crate::app::dispatch::buffer_for_path(files, std::path::Path::new(f)) == Some(focused)
        });
        if own {
            status.echo(if vertical {
                "window vsplit"
            } else {
                "window split"
            });
        } else if !crate::app::file_cmds::ex_edit(&spec, ws, files, highlighters, status) {
            ws.close_focused(); // nvim: "Editing the file failed. If the window was split, close it."
            return None;
        }
        spec.cmd
            .as_deref()
            .map(crate::app::file_cmds::plus_cmd_line)
    }

    /// `:find` / `:sfind` (#610): edit the file found in `'path'` (`.,,`), in a new window for `:sf`.
    /// `area` is the last frame's text area (`(cols, text_rows)`), which a split must fit (#837).
    pub(in crate::app::session) fn ex_find(
        &mut self,
        split: bool,
        spec: EditSpec,
        area: (u16, u16),
    ) -> Option<String> {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            highlighters,
            folds,
            fold_anchors,
            fold_rev,
            ..
        } = self;
        let mut then_run = None;
        let name = spec.file.clone().unwrap_or_default();
        let current = files.get(&ws.focused_buffer()).map(|bf| bf.path.clone());
        match crate::app::session::ex_line::dirs::find_in_path(&name, current.as_deref()) {
            Some(found) => {
                let mut vf = crate::app::session::view_folds::ViewFolds {
                    folds,
                    anchors: fold_anchors,
                    rev: fold_rev,
                };
                if split {
                    // The new window starts with the current one's folds (RFC-0037); with no room
                    // for it, `:sfind` stops with E36 and edits nothing (nvim).
                    if vf.split(ws, SplitDir::Horizontal, area).is_none() {
                        status.error(crate::app::session::view_folds::E36);
                        return None;
                    }
                }
                let spec = EditSpec {
                    file: Some(found),
                    ..spec
                };
                // `:find` of the focused buffer's own file re-reads it (#2077).
                if vf.edit_reloading(ws, files, |ws, files| {
                    crate::app::file_cmds::ex_edit(&spec, ws, files, highlighters, status)
                }) {
                    then_run = spec
                        .cmd
                        .as_deref()
                        .map(crate::app::file_cmds::plus_cmd_line);
                }
            }
            None => status.error(format!("E345: Can't find file \"{name}\" in path")),
        }
        then_run
    }

    /// `:drop {file}` (#610): go to a window that shows the file, or edit it here.
    pub(in crate::app::session) fn ex_drop(&mut self, spec: EditSpec) -> Option<String> {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            highlighters,
            ..
        } = self;
        let mut then_run = None;
        let name = spec.file.clone().unwrap_or_default();
        let shown = crate::app::dispatch::buffer_for_path(files, std::path::Path::new(&name))
            .and_then(|id| (0..ws.window_count()).find(|&i| ws.pane(i).doc.id() == id));
        let opened = match shown {
            Some(i) => {
                ws.focus_window(i);
                true
            }
            None => crate::app::file_cmds::ex_edit(&spec, ws, files, highlighters, status),
        };
        if opened {
            then_run = spec
                .cmd
                .as_deref()
                .map(crate::app::file_cmds::plus_cmd_line);
        }
        then_run
    }

    /// `:e[!] [++ff] [+cmd] [{file}]` (F-007, #610): open a file into a buffer (shared with the file
    /// picker), or re-read the focused buffer's own file, which unsaved changes block (`E37`) without `!`.
    /// A `+cmd` runs once the file is open (after this dispatch, which holds the session's fields).
    /// A re-read drops every window's folds on the buffer, as nvim (#2077).
    pub(in crate::app::session) fn ex_edit(&mut self, spec: EditSpec) -> Option<String> {
        let Session {
            ed: Editing {
                ws, files, status, ..
            },
            highlighters,
            folds,
            fold_anchors,
            fold_rev,
            ..
        } = self;
        let mut then_run = None;
        let mut vf = crate::app::session::view_folds::ViewFolds {
            folds,
            anchors: fold_anchors,
            rev: fold_rev,
        };
        if vf.edit_reloading(ws, files, |ws, files| {
            crate::app::file_cmds::ex_edit(&spec, ws, files, highlighters, status)
        }) {
            then_run = spec
                .cmd
                .as_deref()
                .map(crate::app::file_cmds::plus_cmd_line);
        }
        then_run
    }
}
