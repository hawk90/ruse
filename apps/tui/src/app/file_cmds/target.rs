//! The write targets the `:w` family, `:sav` and `:wa` share: the target checks and their errors, the
//! range and format a write resolves to, the durable write to a buffer's own file, a `:w >>` append and
//! adopting a file as the buffer's.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use ruse_core::{DocumentId, SubRange, Workspace};

use super::report::write_report;
use crate::app::dispatch::{
    attach_file, buffer_for_path, line_count, resolve_normal_range, Files, Highlighters,
};
use crate::app::shortmess::Shortmess;
use crate::app::write_opts::{write_file, WriteOptions};
use crate::persist;
use crate::persist::encoding::FileFormat;

/// Why a write could not be made. `Display` is the status line: nvim's message where it has one.
#[derive(Debug)]
pub(super) enum FileError {
    /// The durable write itself failed (`write failed: …`, `E505`, `E514`, `E667`).
    Write(persist::atomic::SaveError),
    /// `E139`: another buffer holds the target file.
    LoadedElsewhere,
    /// `E17` (no `!`; `shown` is the absolute path) or `E502` (with `!`; the name as typed).
    Directory { shown: String, bang: bool },
    /// `E13`: the target exists and there is no `!`.
    Exists,
    /// The file changed on disk since ruse read or saved it, and there is no `!` (RFC-0023 §8, #938).
    ChangedOnDisk,
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileError::Write(e) => write!(f, "{e}"),
            FileError::LoadedElsewhere => f.write_str("E139: File is loaded in another buffer"),
            FileError::Directory { shown, bang: true } => {
                write!(f, "E502: \"{shown}\" is a directory")
            }
            FileError::Directory { shown, bang: false } => {
                write!(f, "E17: \"{shown}\" is a directory")
            }
            FileError::Exists => f.write_str("E13: File exists (add ! to override)"),
            FileError::ChangedOnDisk => f.write_str(persist::disk::CHANGED_SINCE_READ),
        }
    }
}

/// Whether `range` covers every line of the focused buffer (`:1,$w` writes the whole buffer, so it marks it
/// saved and needs no `!` on its own file, as in Vim).
pub(super) fn covers_whole(ws: &Workspace, range: SubRange) -> bool {
    let total = line_count(ws.focused().doc.bytes());
    resolve_normal_range(ws, range) == (1, total)
}

/// Whether `range` includes the focused buffer's last line, so its text ends as the file does (RFC-0024 §3:
/// a range that stops earlier is whole lines, each with its newline).
pub(crate) fn reaches_last_line(ws: &Workspace, range: SubRange) -> bool {
    resolve_normal_range(ws, range).1 >= line_count(ws.focused().doc.bytes())
}

/// The format a write of buffer `id` uses: its file's, else the one `:w` would give a buffer with no file.
pub(crate) fn buffer_format(files: &Files, id: DocumentId) -> FileFormat {
    files
        .get(&id)
        .map(|bf| bf.fmt)
        .or_else(|| files.write.nofile_fmt.get(&id).copied())
        .unwrap_or_else(|| files.write.new_format())
}

/// Write `disk` to the buffer `id`'s own file and mark it saved; the status is the write report. `force`
/// (`:w!`) writes a read-only file.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_own(
    ws: &mut Workspace,
    id: DocumentId,
    path: &Path,
    enc: &crate::app::write_opts::Encoded,
    mark_saved: bool,
    force: bool,
    fmt: FileFormat,
    w: &WriteOptions,
    shm: &Shortmess,
) -> Result<String, FileError> {
    let disk = &enc.disk[..];
    // A file changed by another program since ruse read or saved it is not overwritten without `!`.
    if !force && persist::disk::conflicts(path) {
        return Err(FileError::ChangedOnDisk);
    }
    match write_file(w, path, disk, force) {
        Ok(written) => {
            persist::disk::saw(path, disk);
            if mark_saved {
                if let Some(mut doc) = ws.document_mut(id) {
                    doc.mark_saved();
                }
                persist::journal::clear(Some(path)); // saved bytes are durable — nothing to recover
            }
            crate::observe::log::save(path, disk.len());
            Ok(
                write_report(&path.display().to_string(), false, enc, false, fmt, shm)
                    + &written.note(),
            )
        }
        Err(e) => {
            // Expected external failure (§7): surface it in the status bar, log once, keep the buffer.
            crate::observe::log::save_failed(path, &e);
            Err(FileError::Write(e))
        }
    }
}

/// Why a write to a file other than the buffer's own cannot start, as nvim reports it: `E139` when another
/// buffer holds it, `E17`/`E502` for a directory, `E13` for an existing file without `!`. `Ok(new)` says
/// whether the file does not exist yet.
pub(super) fn check_other_target(
    files: &Files,
    id: DocumentId,
    target: &Path,
    name: &str,
    bang: bool,
    writeany: bool,
) -> Result<bool, FileError> {
    if buffer_for_path(files, target).is_some_and(|other| other != id) {
        return Err(FileError::LoadedElsewhere);
    }
    match fs::metadata(target) {
        Ok(m) if m.is_dir() && bang => Err(FileError::Directory {
            shown: name.to_string(),
            bang,
        }),
        Ok(m) if m.is_dir() => {
            let abs = std::path::absolute(target).unwrap_or_else(|_| target.to_path_buf());
            Err(FileError::Directory {
                shown: abs.display().to_string(),
                bang,
            })
        }
        // `'writeany'` writes over an existing file without `!` (nvim: not a read-only one, E505).
        Ok(_) if !bang && !writeany => Err(FileError::Exists),
        Ok(_) => Ok(false),
        // A dangling symlink or unreadable entry still exists for `E13`.
        Err(_) if fs::symlink_metadata(target).is_ok() && !bang && !writeany => {
            Err(FileError::Exists)
        }
        Err(_) => Ok(true),
    }
}

/// Make `path` the focused buffer's file: its name, file identity and highlighter (`:sav`, and `:w {file}`
/// from a buffer with no file, `:file {name}`).
pub(crate) fn adopt_file(
    ws: &mut Workspace,
    files: &mut Files,
    highlighters: &mut Highlighters,
    id: DocumentId,
    name: &str,
    fmt: FileFormat,
) {
    ws.set_focused_buffer_name(name);
    attach_file(files, highlighters, id, PathBuf::from(name), fmt);
    let len = ws.document(id).map_or(0, |d| d.len());
    crate::app::dispatch::mark_large(files, highlighters, id, len);
}

/// Whether a `:w`-family file argument names the buffer `id`'s own file `own`: no argument, the name it is
/// open under, or another spelling of the same file (`:w ./f.txt`).
pub(super) fn names_own(
    files: &Files,
    id: DocumentId,
    name: Option<&str>,
    own: Option<&Path>,
) -> bool {
    let Some(own) = own else {
        return false;
    };
    let Some(n) = name else {
        return true;
    };
    let canon = |p: &Path| fs::canonicalize(p).ok();
    buffer_for_path(files, Path::new(n)) == Some(id)
        || canon(Path::new(n)).is_some_and(|c| Some(c) == canon(own))
}

/// Append `bytes` to the existing regular file `path` and sync it (`:w >>`). A missing file is an error, as
/// in nvim (`E212`), and so is a FIFO or device.
pub(super) fn append_to(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "is not a regular file",
        ));
    }
    let mut f = fs::OpenOptions::new().append(true).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}
