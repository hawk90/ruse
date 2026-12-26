//! Per-buffer file identity ([`BufferFile`], the [`Files`] registry) and the `'readonly'` state.

use std::collections::HashMap;
use std::path::PathBuf;

use ruse_core::{DocumentId, Mode, Revision, Workspace};

use crate::app::messages::Status;
use crate::persist;

/// One file buffer's on-disk identity: its path and the detected encoding/line-ending to restore on save
/// (F-008). Held frontend-side (core is IO-free), keyed by [`DocumentId`] in a [`Files`] registry.
pub(crate) struct BufferFile {
    pub(crate) path: PathBuf,
    pub(crate) fmt: persist::encoding::FileFormat,
    /// Opened read-only from the recovery prompt while another session edits the file (Vim's
    /// `'readonly'`): a write to it without `!` is `E45`.
    pub(crate) read_only: bool,
    /// How many times `:e`/`:e!` re-read the file into the buffer: a re-read is new text from disk and a
    /// fresh undo history, which a trace cannot record (#690, [`crate::app::trace_check`]).
    pub(crate) reloads: u32,
    /// Read past the large-file threshold: the degraded profile ([`super::mark_large`]).
    pub(crate) large: bool,
    /// Vim's `'swapfile'` (#619): the buffer keeps a recovery journal (ruse's swap file, RFC-0023).
    pub(crate) swapfile: bool,
    /// When the file was last read into the buffer, as a stamp of [`next_load`]: a stopped language
    /// server starts again for a file loaded after it stopped, as nvim's `FileType` autocmd does
    /// (RFC-0046 R6c).
    pub(crate) load: u64,
}

impl BufferFile {
    /// Record a re-read of the file into the buffer (`:e`, `'autoread'`, `revert-buffer`, #2406): the
    /// format it was read with, one more reload (a trace cannot replay it), and a fresh load stamp.
    pub(crate) fn reread(&mut self, fmt: persist::encoding::FileFormat) {
        self.fmt = fmt;
        self.reloads = self.reloads.saturating_add(1);
        self.load = next_load();
    }
}

/// The session's count of files read into buffers (RFC-0046 R6c's load hook).
static LOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The stamp of a file read into a buffer now: every load path stamps its [`BufferFile::load`] with it.
pub(crate) fn next_load() -> u64 {
    LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// The stamp of the last load (0 before any).
pub(crate) fn last_load() -> u64 {
    LOADS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Neovim's message for a write to a `'readonly'` buffer without `!`.
pub(crate) const E45: &str = "E45: 'readonly' option is set (add ! to override)";

/// Neovim's warning on the first change to a `'readonly'` buffer.
pub(crate) const W10: &str = "W10: Warning: Changing a readonly file";

/// The `'readonly'` state that is not a file buffer's own [`BufferFile::read_only`] (#1211): the flag of a
/// buffer without a file, which buffers gave W10 since `'readonly'` was last set (nvim's `b_did_warn`),
/// and `ruse -R` (nvim's readonly mode, which makes every file the session opens read-only).
#[derive(Default, Debug)]
pub(crate) struct ReadOnly {
    /// `ruse -R`: every file buffer starts read-only, until a `:set noro`.
    pub(crate) mode: bool,
    /// The file buffers the readonly mode already made read-only, so a `:setlocal noro` sticks.
    seen: std::collections::HashSet<DocumentId>,
    nofile: std::collections::HashSet<DocumentId>,
    warned: std::collections::HashSet<DocumentId>,
}

impl ReadOnly {
    /// Whether buffer `id` is `'readonly'`.
    pub(crate) fn get(&self, files: &Files, id: DocumentId) -> bool {
        files
            .get(&id)
            .map_or_else(|| self.nofile.contains(&id), |bf| bf.read_only)
    }

    /// Whether buffer `id` is `'readonly'` now or will be at the next [`ReadOnly::follow`]: a file buffer
    /// opened since in readonly mode (`ruse -R`) is read-only already for a change made before then (an
    /// LSP edit that opened it, #2418).
    pub(crate) fn is(&self, files: &Files, id: DocumentId) -> bool {
        self.get(files, id) || (self.mode && files.get(&id).is_some() && !self.seen.contains(&id))
    }

    /// Set or reset `'readonly'` on buffer `id`. Setting it lets the next change warn again (nvim).
    pub(crate) fn set(&mut self, files: &mut Files, id: DocumentId, on: bool) {
        match files.get_mut(&id) {
            Some(bf) => bf.read_only = on,
            None if on => {
                self.nofile.insert(id);
            }
            None => {
                self.nofile.remove(&id);
            }
        }
        if on {
            self.warned.remove(&id);
        }
    }

    /// Forget wiped buffer `id` (RFC-0040 R3).
    pub(crate) fn forget(&mut self, id: DocumentId) {
        self.seen.remove(&id);
        self.nofile.remove(&id);
        self.warned.remove(&id);
    }

    /// Every buffer this state names (the lifecycle walker, RFC-0040 R3).
    pub(crate) fn buffer_ids(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.seen
            .iter()
            .chain(&self.nofile)
            .chain(&self.warned)
            .copied()
    }

    /// A change to buffer `id` made other than by a key (an LSP workspace edit, #2418, D-093), which was
    /// `modified` before it: whether it gives W10, by the rule [`ReadOnly::watch`] applies to a key's change
    /// (`'readonly'`, also by `ruse -R` for a buffer opened since, unmodified, not warned yet). Marks it
    /// warned.
    pub(crate) fn warns_on_change(
        &mut self,
        files: &Files,
        id: DocumentId,
        modified: bool,
    ) -> bool {
        let warns = self.is(files, id) && !modified && !self.warned.contains(&id);
        if warns {
            self.warned.insert(id);
        }
        warns
    }

    /// In readonly mode, make every file buffer not seen yet read-only.
    pub(crate) fn follow(&mut self, files: &mut Files) {
        if !self.mode {
            return;
        }
        for (id, bf) in files.iter_mut() {
            if self.seen.insert(*id) {
                bf.read_only = true;
            }
        }
    }

    /// What a key may warn about: the focused buffer and its revision when it is read-only, unmodified,
    /// and has not warned yet, else `None`.
    pub(crate) fn watch(&self, ws: &Workspace, files: &Files) -> Option<(DocumentId, Revision)> {
        let id = ws.focused_buffer();
        let doc = ws.focused().doc;
        (self.get(files, id) && !doc.is_modified() && !self.warned.contains(&id))
            .then(|| (id, doc.revision()))
    }

    /// After a key: W10 when the watched buffer changed, or Insert or Replace mode began on it (nvim warns
    /// as Insert mode starts, before a character is typed).
    pub(crate) fn warn(
        &mut self,
        watched: Option<(DocumentId, Revision)>,
        ws: &Workspace,
        status: &mut Status,
    ) {
        let Some((id, rev)) = watched else { return };
        let changed = ws.document(id).is_some_and(|d| d.revision() != rev);
        let inserting = ws.focused_buffer() == id
            && matches!(
                ws.focused().view.mode(),
                Mode::Insert | Mode::Replace | Mode::VirtualReplace
            );
        // Not when the key's change already warned ([`ReadOnly::warns_on_change`]: a code action it picked).
        if (changed || inserting) && self.warned.insert(id) {
            status.warn(W10);
        }
    }
}

/// The per-buffer file registry: which buffers have a file on disk (a scratch `:enew` buffer has none, so
/// `:w` on it declines). Replaces the old single `path`/`fmt`/`file_buf` triple (F-007 multi-buffer). It also
/// carries how files are written ([`WriteOptions`], #619), so every write path reads one policy.
#[derive(Default)]
pub(crate) struct Files {
    map: HashMap<DocumentId, BufferFile>,
    /// The session's write options: `'backup'` and the rest, or the Emacs profile's variables.
    pub(crate) write: crate::app::write_opts::WriteOptions,
    /// `'shell'` and `'shellcmdflag'` (#628): what `:!`, `:r !`, `:w !`, the filters and `:terminal` run.
    pub(crate) shell: crate::platform::shell::Shell,
    /// `'scrollback'` (#1847): the global value a new `:terminal` takes, and other buffers' own.
    pub(crate) scrollback: crate::app::set_exec::Scrollback,
    /// `'shortmess'` (RFC-0027 §2): how the file messages are worded and whether they are given.
    pub(crate) shortmess: crate::app::shortmess::Shortmess,
    /// `'undoreload'` (#2187): how many lines a buffer `:e!` keeps undoable may have.
    pub(crate) undoreload: UndoReload,
}

/// `'undoreload'` (#2187): `:e!` of a buffer with at most this many lines keeps the re-read as an undo
/// step, as nvim's `do_ecmd`; negative always does, 0 never. 10000 as nvim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UndoReload(pub(crate) i64);

impl Default for UndoReload {
    fn default() -> UndoReload {
        UndoReload(10_000)
    }
}

impl UndoReload {
    /// Whether `:e!` of a buffer of `lines` lines is an undo step.
    pub(crate) fn applies(self, lines: usize) -> bool {
        self.0 < 0 || i64::try_from(lines).is_ok_and(|n| n <= self.0)
    }
}

impl Files {
    pub(crate) fn new() -> Files {
        Files::default()
    }

    /// Forget wiped buffer `id` everywhere the registry keys it (RFC-0040 R3): its file entry, which it
    /// returns, the format of a buffer without a file and its own `'scrollback'`.
    pub(crate) fn forget(&mut self, id: DocumentId) -> Option<BufferFile> {
        self.write.nofile_fmt.remove(&id);
        self.scrollback.local.remove(&id);
        self.map.remove(&id)
    }

    /// Every buffer the registry keys anything by (the lifecycle walker, RFC-0040 R3).
    pub(crate) fn buffer_ids(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.map
            .keys()
            .chain(self.write.nofile_fmt.keys())
            .chain(self.scrollback.local.keys())
            .copied()
    }
}

impl std::ops::Deref for Files {
    type Target = HashMap<DocumentId, BufferFile>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl std::ops::DerefMut for Files {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2406: a re-read takes the new format, counts one more reload (saturating) and a later load stamp.
    #[test]
    fn a_reread_records_the_format_the_count_and_a_new_stamp() {
        let mut bf = BufferFile {
            path: PathBuf::from("/nonexistent-ruse-reread/a.txt"),
            fmt: persist::encoding::FileFormat::detect(b"a\n"),
            read_only: false,
            reloads: 0,
            large: false,
            swapfile: true,
            load: next_load(),
        };
        let crlf = persist::encoding::FileFormat::detect(b"a\r\nb\r\n");
        assert_ne!(bf.fmt, crlf);
        let before = bf.load;
        bf.reread(crlf);
        assert_eq!(bf.fmt, crlf);
        assert_eq!(bf.reloads, 1);
        assert!(bf.load > before, "a later stamp");
        bf.reloads = u32::MAX;
        bf.reread(crlf);
        assert_eq!(bf.reloads, u32::MAX, "the count saturates");
    }
}
