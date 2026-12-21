//! `:e[!] [++ff] [+cmd] [file]`: opening a file, or re-reading the focused buffer's own file.

use std::path::Path;

use ruse_core::Workspace;

use super::opts::FileArgs;
use super::report::edit_message;
use crate::app::dispatch::{buffer_for_path, open_file_with, Files, Highlighters};
use crate::app::messages::{Msg, Status};
use crate::input::EditSpec;
use crate::persist;

/// Re-read the focused buffer's file from disk (`:e`, `:e!`, `:e %`), replacing its text; `++ff=` forces
/// the line ending it is read with. Returns the message to give.
pub(super) fn reload_focused_file(ws: &mut Workspace, files: &mut Files, args: FileArgs) -> Msg {
    let id = ws.focused_buffer();
    let Some(path) = files.get(&id).map(|bf| bf.path.clone()) else {
        return Msg::error("E32: No file name");
    };
    match persist::read_file(&path) {
        Ok(raw) => {
            persist::disk::saw(&path, &raw);
            persist::backup::visited(&path);
            // `++enc` is this read's only: the next `:e` detects again (nvim, RFC-0025 evidence 30).
            let read = crate::app::dispatch::read_with(&files.write, &raw, args, false);
            let fmt = read.fmt;
            let read_only = files.get(&id).is_some_and(|bf| bf.read_only);
            let msg = edit_message(
                &path.display().to_string(),
                &raw,
                &read.text,
                fmt,
                false,
                read_only || read.bad_changed,
                read.note,
                &files.shortmess,
            );
            // Under `'undoreload'` the re-read is an undo step `u` takes back (#2187), as nvim saves the
            // buffer for undo before it reads; past it the history goes with the old text.
            if files.undoreload.applies(ws.focused().doc.buffer_lines()) {
                ws.reload_focused_undoable(read.text);
            } else {
                ws.reload_focused(read.text);
            }
            // The changes were thrown away on purpose (`:e!`); a journal of them must not be offered on
            // the next start (#862). Neovim's swap file then holds the re-read text, which offers nothing.
            persist::journal::discard(Some(&path));
            // The path is unchanged, so the buffer keeps its file entry and its highlighter: the reload
            // continues the buffer's revisions (#687), and the highlighter reparses on a new revision
            // against the bytes it last saw, so it never shows the pre-reload text (#894).
            if let Some(bf) = files.get_mut(&id) {
                bf.fmt = fmt;
                bf.reloads = bf.reloads.saturating_add(1);
                bf.load = crate::app::dispatch::next_load();
                // `++bad` dropped or replaced bytes: 'readonly', as nvim, so a `:w` does not lose them.
                if read.bad_changed {
                    bf.read_only = true;
                }
            }
            msg
        }
        Err(e) => {
            crate::log::open_failed("reload", &path, &e);
            Msg::error(format!("E484: can't open {}: {e}", path.display()))
        }
    }
}

/// `:e[!] [++ff] [{file}]`: open `{file}` (a file that does not exist yet opens as a new, empty buffer), or
/// re-read the focused buffer's own file, which its unsaved changes block without `!` (`E37`). Returns
/// whether a buffer was opened or re-read, so a `+cmd` knows whether to run.
pub(crate) fn ex_edit(
    spec: &EditSpec,
    ws: &mut Workspace,
    files: &mut Files,
    highlighters: &mut Highlighters,
    status: &mut Status,
) -> bool {
    let args = match FileArgs::check(spec.opts) {
        Ok(args) => args,
        Err(e) => {
            status.error(e);
            return false;
        }
    };
    let focused = ws.focused_buffer();
    let own = spec
        .file
        .as_deref()
        .is_none_or(|f| buffer_for_path(files, Path::new(f)) == Some(focused));
    if !own {
        let file = spec.file.as_deref().expect("another file is named");
        let opened = open_file_with(file, ws, files, highlighters, args);
        status.give(opened.status);
        return opened.id.is_some();
    }
    if !files.contains_key(&focused) {
        status.error("E32: No file name");
        false
    } else if ws.focused().doc.is_modified() && !spec.bang {
        status.error("E37: No write since last change (add ! to override)");
        false
    } else {
        status.give(reload_focused_file(ws, files, args));
        !status.is_error()
    }
}

/// The Ex line a `:e +cmd` runs once the file is open: `+` alone is `$` (the last line), anything else
/// (`+5`, `+/pat`, `+set ts=8`) runs as typed.
pub(crate) fn plus_cmd_line(cmd: &str) -> String {
    if cmd.is_empty() {
        "$".into()
    } else {
        cmd.to_string()
    }
}

#[cfg(test)]
mod tests;
