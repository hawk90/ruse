//! `:sav[eas]` and `:wa[ll]`: writing the buffer under a new name, and every modified buffer.

use std::path::PathBuf;

use ruse_core::{DocumentId, Workspace};

use super::opts::{with_ff, with_write_opts, FileArgs};
use super::report::write_report;
use super::target::{adopt_file, check_other_target, write_own};
use super::write::ex_write;
use crate::app::dispatch::{buffer_for_path, Files, Highlighters};
use crate::app::messages::Status;
use crate::app::write_opts::write_file;
use crate::input::{FileOpts, WriteSpec, WriteTarget};
use crate::persist;

/// `:sav[eas][!] [++ff] {file}`: write the whole buffer to `{file}`, which becomes the buffer's file (its
/// name, highlighter and recovery journal follow it). Returns whether the write succeeded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ex_saveas(
    bang: bool,
    name: &str,
    opts: FileOpts,
    ws: &mut Workspace,
    files: &mut Files,
    highlighters: &mut Highlighters,
    status: &mut Status,
) -> bool {
    let args = match FileArgs::check(opts) {
        Ok(args) => args,
        Err(e) => {
            status.error(e);
            return false;
        }
    };
    let w = &files.write.clone();
    let id = ws.focused_buffer();
    if let Err(e) = w.check_write() {
        status.error(e);
        return false;
    }
    let target = PathBuf::from(name);
    let own = files.get(&id).map(|bf| (bf.path.clone(), bf.fmt));
    if buffer_for_path(files, &target) == Some(id) {
        // `:sav %` is a plain write.
        let spec = WriteSpec {
            range: None,
            bang,
            target: WriteTarget::File(None),
            opts,
            if_modified: false,
            quit: false,
        };
        return ex_write(&spec, ws, files, highlighters, status);
    }
    let new = match check_other_target(files, id, &target, name, bang, w.writeany) {
        Ok(new) => new,
        Err(e) => {
            status.error(e.to_string());
            return false;
        }
    };
    let base = own
        .as_ref()
        .map(|o| o.1)
        .or_else(|| w.nofile_fmt.get(&id).copied())
        .unwrap_or_else(|| w.new_format());
    let fmt = with_write_opts(base, args);
    let enc = match w.encode(ws.focused().doc.bytes(), fmt) {
        Ok(enc) => enc,
        Err(u) => {
            status.error(persist::fenc::e513(u));
            return false;
        }
    };
    let disk = &enc.disk;
    match write_file(w, &target, disk, bang) {
        Ok(written) => {
            persist::disk::saw(&target, disk);
            if let Some((old, _)) = &own {
                persist::journal::clear(Some(old)); // the changes are on disk under the new name
            }
            // `++enc` is this write's: `'fenc'` stays as it was (nvim).
            adopt_file(ws, files, highlighters, id, name, with_ff(base, args));
            ws.focused_doc_mut().mark_saved();
            persist::journal::clear(Some(&target));
            status.echo(
                write_report(name, new, &enc, false, fmt, &files.shortmess) + &written.note(),
            );
            true
        }
        Err(e) => {
            status.error(e.to_string());
            false
        }
    }
}

/// `:wa[ll]`: write every modified buffer that has a file (`skip` leaves some out: a terminal). A modified
/// buffer with no file is `E141`, and the others are still written, as in nvim. Returns whether every
/// modified buffer reached disk.
pub(crate) fn ex_write_all(
    ws: &mut Workspace,
    files: &Files,
    status: &mut Status,
    skip: impl Fn(DocumentId) -> bool,
) -> bool {
    let w = &files.write;
    if let Err(e) = w.check_write() {
        if ws.buffers().iter().any(|b| b.modified && !skip(b.id)) {
            status.error(e);
            return false;
        }
    }
    let mut error = None;
    let mut last = None;
    for b in ws.buffers() {
        if !b.modified || skip(b.id) {
            continue;
        }
        let Some(bf) = files.get(&b.id) else {
            error = Some(format!("E141: No file name for buffer {}", b.id.number()));
            continue;
        };
        if bf.read_only {
            error = Some(crate::app::dispatch::E45.to_string());
            continue;
        }
        let Some(text) = ws.document(b.id).map(|d| d.bytes().to_vec()) else {
            continue;
        };
        let enc = match w.encode(&text, bf.fmt) {
            Ok(enc) => enc,
            Err(u) => {
                error = Some(persist::fenc::e513(u));
                continue;
            }
        };
        match write_own(
            ws,
            b.id,
            &bf.path,
            &enc,
            true,
            false,
            bf.fmt,
            w,
            &files.shortmess,
        ) {
            Ok(msg) => last = Some(msg),
            Err(e) => error = Some(e.to_string()),
        }
    }
    match (error, last) {
        (Some(e), _) => {
            status.error(e.to_string());
            false
        }
        (None, Some(msg)) => {
            status.echo(msg);
            true
        }
        (None, None) => true,
    }
}
