//! LSP resource operations (RFC-0048, D-090): the preflight that checks a `WorkspaceEdit` with a create,
//! rename or delete entry whole, in order, against a virtual view of the file system, before anything is
//! touched (R3). Slice 1: the plan runs and every such edit is still declined, with the plan's reason when a
//! check fails; no capability is advertised, nothing is created, moved or removed.
//!
//! The planner reads the file system only through an [`FsProbe`] (as `lsp/roots.rs` does), so tests fake
//! the tree and a remote agent can run it where the files are (R11).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ruse_core::Workspace;

use super::workspace_edit::{holder, version_matches, FILE_OPS_EDIT, FILE_OPS_REASON};
use super::LspCoordinator;
use crate::app::dispatch::Files;
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp::{self, protocol::Change};
use crate::trust::{PlacedPath, Unplaced};

/// The most entries a directory delete may remove (R3, Q3: refused above; an unmeasured default).
pub(super) const DIR_DELETE_CAP: usize = 10_000;
/// The most names read from one directory to find an entry's spelling when the name sent is not listed
/// as is (`View::respell`); a larger directory declines such a name.
pub(super) const SPELL_LIST_CAP: usize = 100_000;

/// What a path's final component is, not following a symbolic link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    File,
    Dir,
    Link,
}

/// The file system as the planner sees it.
pub(crate) trait FsProbe {
    /// The canonical form of `path`, `None` when it cannot be resolved.
    fn canonicalize(&self, path: &Path) -> Option<PathBuf>;
    /// What is at `path` (`lstat`), `None` when nothing is.
    fn entry(&self, path: &Path) -> Option<Entry>;
    /// Whether `a` and `b` name the same file (device and inode).
    fn same_file(&self, a: &Path, b: &Path) -> bool;
    /// The names in directory `dir`, at most `cap + 1` of them; `None` when it cannot be listed.
    fn list_dir(&self, dir: &Path, cap: usize) -> Option<Vec<OsString>>;
}

/// The local file system.
pub(crate) struct LocalFs;

impl FsProbe for LocalFs {
    fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }

    fn entry(&self, path: &Path) -> Option<Entry> {
        let t = std::fs::symlink_metadata(path).ok()?.file_type();
        Some(if t.is_symlink() {
            Entry::Link
        } else if t.is_dir() {
            Entry::Dir
        } else {
            Entry::File
        })
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
                (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            self.canonicalize(a).is_some() && self.canonicalize(a) == self.canonicalize(b)
        }
    }

    fn list_dir(&self, dir: &Path, cap: usize) -> Option<Vec<OsString>> {
        let mut names = Vec::new();
        for e in std::fs::read_dir(dir).ok()? {
            names.push(e.ok()?.file_name());
            if names.len() > cap {
                break;
            }
        }
        Some(names)
    }
}

/// An open buffer as the planner sees it: the location of its file and whether it has unsaved changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Buf {
    pub(super) loc: PathBuf,
    pub(super) modified: bool,
}

/// Why a change declines the edit (R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    NotLocal,
    NotPlain,
    Outside,
    Root,
    Protected,
    Link,
    Exists,
    Missing,
    Modified,
    Unwritten,
    NotEmpty,
    TooMany,
    Unlisted,
    Stale,
    WillNotExist,
    NoParent,
    ParentNotDir,
    IsDir,
    KindMismatch,
    IntoItself,
    Invalid,
    CaseConflict,
    Unspelled,
    /// A text entry that cannot be read ([`Change::Malformed`], #2418).
    Malformed,
    /// A text entry's file could not be opened into a buffer (a read error, a recovery journal kept).
    Unopenable,
    /// A text entry's buffer is `'nomodifiable'`.
    NotModifiable,
    /// A text entry's buffer is `'readonly'`.
    ReadOnly,
    /// A text entry's edits would not apply to its buffer: reversed, overlapping, splitting a character,
    /// or past the batch bounds ([`ruse_core::batch_applies`]).
    Refused,
}

impl Cause {
    fn text(self) -> String {
        match self {
            Cause::NotLocal => "is not a file on the local file system".into(),
            Cause::NotPlain => "names `.` or `..` under a directory that does not exist".into(),
            Cause::Outside => "is outside the trusted workspace".into(),
            Cause::Root => "would move or remove a trusted root or a directory holding one".into(),
            Cause::Protected => "is in a dependency's source".into(),
            Cause::Link => "is, or passes through, a symbolic link".into(),
            Cause::NoParent => "edits a file whose directory does not exist".into(),
            Cause::Exists => "meets an existing file, and no option says what to do".into(),
            Cause::Missing => "names a file that does not exist".into(),
            Cause::Modified => "would delete or overwrite a buffer with unsaved changes".into(),
            Cause::Unwritten => "meets a buffer whose file is not written".into(),
            Cause::NotEmpty => "deletes a directory that is not empty without `recursive`".into(),
            Cause::TooMany => format!("deletes more than {DIR_DELETE_CAP} entries"),
            Cause::Unlisted => "deletes a directory that cannot be listed".into(),
            Cause::Stale => "edits a document that changed since the edit was computed".into(),
            Cause::WillNotExist => "edits a file that will not exist when it runs".into(),
            Cause::ParentNotDir => "needs a directory where a file is".into(),
            Cause::IsDir => "meets a directory where a file is expected".into(),
            Cause::KindMismatch => {
                "replaces a file with a directory or a directory with a file".into()
            }
            Cause::IntoItself => "would move a file or directory onto or into itself".into(),
            Cause::Invalid => "is not a create, rename or delete this client knows".into(),
            Cause::CaseConflict => {
                "names a new directory beside one an earlier change creates or moves (they might be one entry)".into()
            }
            Cause::Unspelled => {
                "names an existing entry by a spelling its directory does not list".into()
            }
            Cause::Malformed => "is not a well-formed text edit".into(),
            Cause::Unopenable => "names a file that could not be opened".into(),
            Cause::NotModifiable => "edits a buffer that is not 'modifiable'".into(),
            Cause::ReadOnly => "edits a 'readonly' buffer".into(),
            Cause::Refused => {
                "has edits that overlap, run backwards, split a character or are too large".into()
            }
        }
    }
}

/// The first change that declines an edit: its index, what it does and why (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(super) index: usize,
    pub(super) change: String,
    pub(super) cause: Cause,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "change {} ({}) {}",
            self.index,
            self.change,
            self.cause.text()
        )
    }
}

/// What a change may touch, and how a path is shown.
pub(super) struct Planner<'a> {
    pub(super) probe: &'a dyn FsProbe,
    /// The canonical working directory and trusted roots.
    pub(super) roots: Vec<PathBuf>,
    pub(super) protected: &'a lsp::libraries::Protected,
    /// The working directory, to show paths under it relative to it.
    pub(super) cwd: &'a Path,
    /// Whether a text change at `version` still matches the document at a location (#1927).
    pub(super) fresh: &'a dyn Fn(&Path, i64) -> bool,
}

/// One location's state in the overlay.
#[derive(Clone, Debug)]
enum Node {
    Absent,
    /// Present: what it is, and the disk path backing it (`None` for one the edit creates).
    Present {
        kind: Entry,
        backing: Option<PathBuf>,
    },
}

/// The virtual view (R3): the disk as probed now, under an overlay of what earlier changes of the same edit
/// create, move or remove, and the open buffers as those changes leave them.
struct View<'a> {
    probe: &'a dyn FsProbe,
    nodes: BTreeMap<PathBuf, Node>,
    bufs: Vec<Buf>,
}

impl View<'_> {
    /// What is at `loc` and the disk path backing it: the innermost overlay node at or above it decides.
    fn lookup(&self, loc: &Path) -> (Option<Entry>, Option<PathBuf>) {
        for anc in loc.ancestors() {
            let Some(node) = self.nodes.get(anc) else {
                continue;
            };
            return match node {
                Node::Absent => (None, None),
                Node::Present { kind, backing } if anc == loc => (Some(*kind), backing.clone()),
                Node::Present {
                    backing: Some(b), ..
                } => {
                    // Under a directory moved earlier in the edit: `loc` was placed by plain names (its
                    // new name is not on disk yet), so the backing path's components are read here, one by
                    // one, without following a link: one met before the last is reported as a link at
                    // `loc`, as the disk placement would have followed it.
                    let mut disk = b.clone();
                    let rel: Vec<_> = loc
                        .strip_prefix(anc)
                        .map_or_else(|_| Vec::new(), |r| r.components().collect());
                    for (i, c) in rel.iter().enumerate() {
                        disk.push(c);
                        let kind = self.probe.entry(&disk);
                        match kind {
                            _ if i + 1 == rel.len() => return (kind, Some(disk)),
                            Some(Entry::Dir) => {}
                            Some(Entry::Link) => return (kind, Some(disk)),
                            // Under a file, or under nothing: nothing is there.
                            _ => return (None, Some(disk)),
                        }
                    }
                    (self.probe.entry(&disk), Some(disk))
                }
                Node::Present { backing: None, .. } => (None, None),
            };
        }
        (self.probe.entry(loc), Some(loc.to_path_buf()))
    }

    fn kind(&self, loc: &Path) -> Option<Entry> {
        self.lookup(loc).0
    }

    /// The entries directly in directory `dir`; `None` when its disk backing cannot be listed.
    fn children(&self, dir: &Path, cap: usize) -> Option<Vec<PathBuf>> {
        let (_, backing) = self.lookup(dir);
        let mut names = BTreeSet::new();
        if let Some(b) = backing.filter(|b| self.probe.entry(b) == Some(Entry::Dir)) {
            names.extend(self.probe.list_dir(&b, cap)?);
        }
        names.extend(
            self.nodes
                .keys()
                .filter(|p| p.parent() == Some(dir))
                .filter_map(|p| p.file_name().map(ToOwned::to_owned)),
        );
        Some(
            names
                .into_iter()
                .map(|n| dir.join(n))
                .filter(|c| self.kind(c).is_some())
                .collect(),
        )
    }

    /// How many entries lie under directory `dir`, at any depth, not following links; `TooMany` past `cap`.
    fn count(&self, dir: &Path, cap: usize) -> Result<usize, Cause> {
        let mut n = 0;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for c in self.children(&d, cap).ok_or(Cause::Unlisted)? {
                n += 1;
                if n > cap {
                    return Err(Cause::TooMany);
                }
                if self.kind(&c) == Some(Entry::Dir) {
                    stack.push(c);
                }
            }
        }
        Ok(n)
    }

    /// Whether an ancestor of `loc` (not `loc` itself) might be, under another spelling, a directory an
    /// earlier change of the edit creates or moves (H1 through spelling: `b` for a directory renamed to
    /// `B`, NFD jamo for an NFC Hangul name, `=` + U+0338 for `≠`): the overlay is keyed by bytes, and a
    /// link inside a moved directory would be followed unseen. No name is folded, so no file system's
    /// equivalences need knowing. Walking from the root, each component either exists (on disk, where the
    /// OS applies its own folding, or through the overlay) or matches an overlay node byte for byte, until
    /// the first that does neither. Its parent is then known exactly, and if that parent has a planned
    /// child directory (created or moved) other than it, the two might be one entry: declined. A missing
    /// component under a parent with no planned child directory can alias nothing planned, since whatever
    /// exists was found. A missing leaf is not checked: a clash of two planned files can only fail as
    /// `EEXIST`, which the execution's `O_EXCL` recheck meets.
    /// `loc` must be respelled ([`View::respell`]).
    fn spelling_conflict(&self, loc: &Path) -> bool {
        let mut cur = PathBuf::new();
        let mut parts = loc.components().peekable();
        while let Some(c) = parts.next() {
            let next = cur.join(c);
            let known = self.nodes.contains_key(&next) || self.kind(&next).is_some();
            if known {
                cur = next;
                continue;
            }
            // The first missing component: a leaf is not checked.
            if parts.peek().is_none() {
                return false;
            }
            return self.nodes.iter().any(|(p, n)| {
                p.parent() == Some(cur.as_path())
                    && *p != next
                    && matches!(
                        n,
                        Node::Present {
                            kind: Entry::Dir,
                            ..
                        }
                    )
            });
        }
        false
    }

    /// `loc` with every component strictly inside a root that the view finds spelled as its directory
    /// lists it. An exact overlay key stays. One found on disk (directly, or through a moved directory's
    /// backing), where `lstat` may fold as the file system does, is looked up in its directory's listing:
    /// the name as sent if listed, else the listed name that is the same file (device and inode), so
    /// `B/SUB` becomes `B/sub` when the directory moved to `B` holds `sub`. No name is folded and
    /// `canonicalize` is not asked (it keeps the queried spelling on some file systems, Linux casefold
    /// directories among them). `None` when a found entry is not listed under any name, or its directory
    /// cannot be listed or lists more than [`SPELL_LIST_CAP`] names without the one sent: declined.
    /// Invariant: every location the planner keys, compares or walks carries, for each component that
    /// exists, the listed spelling or an exact overlay key; so a node planned under a moved directory
    /// (`rename c → B/SUB/c`) is keyed by the real name (`B/sub/c`), and the spelling rule sees one
    /// spelling. A missing component keeps the name as sent.
    fn respell(&self, loc: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
        let mut out = PathBuf::new();
        for c in loc.components() {
            let next = out.join(c);
            let checked = matches!(c, std::path::Component::Normal(_))
                && roots.iter().any(|r| next.starts_with(r) && next != *r)
                && !self.nodes.contains_key(&next);
            if checked {
                if let (Some(_), Some(disk)) = self.lookup(&next) {
                    out.push(self.listed_name(&disk)?);
                    continue;
                }
            }
            out = next;
        }
        Some(out)
    }

    /// The name `disk` (an existing entry) has in its directory's listing; see [`View::respell`].
    fn listed_name(&self, disk: &Path) -> Option<OsString> {
        let (dir, name) = (disk.parent()?, disk.file_name()?);
        let names = self.probe.list_dir(dir, SPELL_LIST_CAP)?;
        if names.iter().any(|n| n == name) {
            return Some(name.to_os_string());
        }
        if names.len() > SPELL_LIST_CAP {
            return None;
        }
        names
            .into_iter()
            .find(|n| self.probe.same_file(&dir.join(n), disk))
    }

    /// Drop every node strictly under `loc`.
    fn clear_under(&mut self, loc: &Path) {
        self.nodes.retain(|p, _| p == loc || !p.starts_with(loc));
    }

    /// The nearest ancestor of absent `loc` that exists must be a directory; the missing ones are created.
    fn make_parents(&mut self, loc: &Path) -> Result<(), Cause> {
        let mut missing = Vec::new();
        for anc in loc.ancestors().skip(1) {
            match self.kind(anc) {
                None => missing.push(anc.to_path_buf()),
                Some(Entry::Dir) => break,
                Some(_) => return Err(Cause::ParentNotDir),
            }
        }
        for dir in missing {
            self.nodes.insert(
                dir,
                Node::Present {
                    kind: Entry::Dir,
                    backing: None,
                },
            );
        }
        Ok(())
    }

    fn bufs_at_or_under<'b>(&'b self, loc: &'b Path) -> impl Iterator<Item = &'b Buf> + 'b {
        self.bufs.iter().filter(move |b| b.loc.starts_with(loc))
    }

    /// Wipe the clean buffers at or under `loc` (the caller has declined any modified one).
    fn wipe(&mut self, loc: &Path) {
        self.bufs.retain(|b| !b.loc.starts_with(loc));
    }
}

/// A resource operation's endpoint, placed: its location (canonical, the final component in its on-disk
/// case when it exists), the location by the name the server sent, and what the view has there.
struct Endpoint {
    loc: PlacedPath,
    named: PathBuf,
    kind: Option<Entry>,
}

impl Planner<'_> {
    /// Check `changes` whole, in order (R3), with the open `bufs`: the first change that fails declines
    /// the edit. On success, the resource operations as the status names them.
    pub(super) fn plan(&self, changes: &[Change], bufs: Vec<Buf>) -> Result<Vec<String>, Refusal> {
        let mut view = View {
            probe: self.probe,
            nodes: BTreeMap::new(),
            bufs,
        };
        let mut ops = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            self.step(change, &mut view).map_err(|cause| Refusal {
                index,
                change: self.describe(change),
                cause,
            })?;
            if change.is_resource() {
                ops.push(self.describe(change));
            }
        }
        Ok(ops)
    }

    fn step(&self, change: &Change, view: &mut View<'_>) -> Result<(), Cause> {
        match change {
            // An entry with no edits changes nothing, as on the text path (#2418).
            Change::Text((_, edits)) if edits.is_empty() => Ok(()),
            Change::Text((target, _)) => self.text(&target.uri, target.version, view),
            Change::Malformed { .. } => Err(Cause::Malformed),
            Change::Create {
                uri,
                overwrite,
                ignore_if_exists,
            } => self.create(uri, *overwrite, *ignore_if_exists, view),
            Change::Rename {
                old,
                new,
                overwrite,
                ignore_if_exists,
            } => self.rename(old, new, *overwrite, *ignore_if_exists, view),
            Change::Delete {
                uri,
                recursive,
                ignore_if_not_exists,
            } => self.delete(uri, *recursive, *ignore_if_not_exists, view),
            Change::Invalid { .. } => Err(Cause::Invalid),
        }
    }

    fn canon(&self) -> impl Fn(&Path) -> Option<PathBuf> + '_ {
        |p| self.probe.canonicalize(p)
    }

    /// R3.3: strictly inside the working directory or a trusted root, and neither a root nor an ancestor
    /// of one.
    fn inside(&self, loc: &Path) -> Result<(), Cause> {
        if !self.roots.iter().any(|r| loc.starts_with(r)) {
            return Err(Cause::Outside);
        }
        if self.roots.iter().any(|r| r.starts_with(loc)) {
            return Err(Cause::Root);
        }
        Ok(())
    }

    /// R3.1-R3.5 for a resource operation's `uri`; `whole`: the change moves or removes what is there, so
    /// no protected location may lie under it either.
    fn endpoint(&self, uri: &str, whole: bool, view: &View<'_>) -> Result<Endpoint, Cause> {
        let path = lsp::uri_to_path(uri).ok_or(Cause::NotLocal)?;
        let canon = self.canon();
        let beside = PlacedPath::beside(&path, &canon).map_err(unplaced)?;
        // The directories respelled as they are (`View::respell`), the final name as the server sent it.
        let named = match (beside.as_path().parent(), beside.as_path().file_name()) {
            (Some(dir), Some(name)) => view
                .respell(dir, &self.roots)
                .ok_or(Cause::Unspelled)?
                .join(name),
            _ => beside.as_path().to_path_buf(),
        };
        let kind = view.kind(&named);
        if kind == Some(Entry::Link) {
            return Err(Cause::Link);
        }
        // An existing entry is placed by its own spelling: on a case-insensitive file system that is the
        // case on disk, so a case variant of a protected path or a buffer's file still matches (R10).
        let spelled = match kind {
            Some(_) => view.respell(&named, &self.roots).ok_or(Cause::Unspelled)?,
            None => named.clone(),
        };
        let loc = PlacedPath::resolve(&spelled, &canon).map_err(unplaced)?;
        self.inside(loc.as_path())?;
        if self.protected.holds_placed(&loc) || (whole && self.protected.under(&loc)) {
            return Err(Cause::Protected);
        }
        if view.spelling_conflict(loc.as_path()) {
            return Err(Cause::CaseConflict);
        }
        Ok(Endpoint { loc, named, kind })
    }

    /// A text change: today's per-entry checks (`workspace_edit::text_target_in`: local, inside, not
    /// protected, no dangling link, an existing directory), made here over the probe and the overlay, not
    /// by calling it (it reads the real disk and knows no earlier change of the edit). The parity test
    /// `the_planner_refuses_every_text_target_the_text_path_refuses` holds the two in agreement.
    fn text(&self, uri: &str, version: Option<i64>, view: &mut View<'_>) -> Result<(), Cause> {
        let path = lsp::uri_to_path(uri).ok_or(Cause::NotLocal)?;
        let canon = self.canon();
        let loc = PlacedPath::resolve(&path, &canon).map_err(unplaced)?;
        let spelled = view
            .respell(loc.as_path(), &self.roots)
            .ok_or(Cause::Unspelled)?;
        let loc = PlacedPath::resolve(&spelled, &canon).map_err(unplaced)?;
        self.inside(loc.as_path())?;
        if self.protected.holds_placed(&loc) {
            return Err(Cause::Protected);
        }
        let loc = loc.as_path();
        if view.spelling_conflict(loc) {
            return Err(Cause::CaseConflict);
        }
        if version.is_some_and(|v| !(self.fresh)(loc, v)) {
            return Err(Cause::Stale);
        }
        match view.kind(loc) {
            Some(Entry::Dir) => return Err(Cause::IsDir),
            // A link that did not resolve (a dangling one, refused by `file_in_roots` too, #1933), or one
            // inside a directory moved earlier in the edit.
            Some(Entry::Link) => return Err(Cause::Link),
            Some(Entry::File) => {}
            None if !view.bufs.iter().any(|b| b.loc == loc) => return Err(Cause::WillNotExist),
            // An unwritten buffer's file: its directory must exist when the text runs, as
            // `file_in_roots` requires of an absent file.
            None if loc
                .parent()
                .is_some_and(|d| view.kind(d) != Some(Entry::Dir)) =>
            {
                return Err(Cause::NoParent)
            }
            None => {}
        }
        // Its buffer is modified once the text applies, so a later delete or overwrite of it declines.
        match view.bufs.iter_mut().find(|b| b.loc == loc) {
            Some(b) => b.modified = true,
            None => view.bufs.push(Buf {
                loc: loc.to_path_buf(),
                modified: true,
            }),
        }
        Ok(())
    }

    fn create(
        &self,
        uri: &str,
        overwrite: bool,
        ignore_if_exists: bool,
        view: &mut View<'_>,
    ) -> Result<(), Cause> {
        let Endpoint { loc, kind, .. } = self.endpoint(uri, false, view)?;
        let loc = loc.as_path();
        match kind {
            None => {
                // Two buffers never name one path: one already on the absent file is unwritten.
                if let Some(b) = view.bufs.iter().find(|b| b.loc == loc) {
                    return Err(if b.modified {
                        Cause::Modified
                    } else {
                        Cause::Unwritten
                    });
                }
                view.make_parents(loc)?;
            }
            // `overwrite` wins over `ignoreIfExists` (LSP 3.17).
            Some(kind) if overwrite => {
                if kind != Entry::File {
                    return Err(Cause::IsDir);
                }
                if view.bufs.iter().any(|b| b.loc == loc && b.modified) {
                    return Err(Cause::Modified);
                }
            }
            Some(_) if ignore_if_exists => return Ok(()),
            Some(_) => return Err(Cause::Exists),
        }
        view.clear_under(loc);
        view.nodes.insert(
            loc.to_path_buf(),
            Node::Present {
                kind: Entry::File,
                backing: None,
            },
        );
        Ok(())
    }

    fn rename(
        &self,
        old: &str,
        new: &str,
        overwrite: bool,
        ignore_if_exists: bool,
        view: &mut View<'_>,
    ) -> Result<(), Cause> {
        let from = self.endpoint(old, true, view)?;
        let to = self.endpoint(new, false, view)?;
        let Some(kind) = from.kind else {
            return Err(Cause::Missing);
        };
        let (src, dst) = (from.loc.as_path(), to.loc.as_path());
        // The same file under a name that differs in case (or, on APFS, in Unicode normalization): not a
        // conflict (R10). A hard link (the same inode under another name) is an existing target.
        let case_only = to.kind.is_some()
            && from.named.parent() == to.named.parent()
            && from.named != to.named
            && (src == dst
                || (same_name_ignoring_case(&from.named, &to.named)
                    && self.probe.same_file(src, dst)));
        // It stays where it is by its canonical location, which later changes of the edit name it by, so
        // the overlay and its buffers are unchanged.
        if case_only {
            return Ok(());
        }
        if dst.starts_with(src) {
            return Err(Cause::IntoItself);
        }
        match to.kind {
            None => {
                if let Some(b) = view.bufs_at_or_under(dst).next() {
                    return Err(if b.modified {
                        Cause::Modified
                    } else {
                        Cause::Unwritten
                    });
                }
                view.make_parents(dst)?;
            }
            Some(target) if overwrite => {
                match (kind, target) {
                    (Entry::File, Entry::File) => {}
                    (Entry::Dir, Entry::Dir) if view.count(dst, DIR_DELETE_CAP)? == 0 => {}
                    (Entry::Dir, Entry::Dir) => return Err(Cause::NotEmpty),
                    _ => return Err(Cause::KindMismatch),
                }
                if view.bufs_at_or_under(dst).any(|b| b.modified) {
                    return Err(Cause::Modified);
                }
                view.wipe(dst);
            }
            Some(_) if ignore_if_exists => return Ok(()),
            Some(_) => return Err(Cause::Exists),
        }
        let (_, backing) = view.lookup(src);
        // What earlier changes placed under the source moves with it.
        let moved: Vec<(PathBuf, Node)> = view
            .nodes
            .iter()
            .filter(|(p, _)| p.starts_with(src) && p.as_path() != src)
            .map(|(p, n)| (dst.join(p.strip_prefix(src).unwrap_or(p)), n.clone()))
            .collect();
        view.clear_under(src);
        view.nodes.insert(src.to_path_buf(), Node::Absent);
        view.clear_under(dst);
        view.nodes
            .insert(dst.to_path_buf(), Node::Present { kind, backing });
        view.nodes.extend(moved);
        for b in view.bufs.iter_mut().filter(|b| b.loc.starts_with(src)) {
            b.loc = dst.join(b.loc.strip_prefix(src).unwrap_or(&b.loc));
        }
        Ok(())
    }

    fn delete(
        &self,
        uri: &str,
        recursive: bool,
        ignore_if_not_exists: bool,
        view: &mut View<'_>,
    ) -> Result<(), Cause> {
        let Endpoint { loc, kind, .. } = self.endpoint(uri, true, view)?;
        let loc = loc.as_path();
        match kind {
            None if ignore_if_not_exists => return Ok(()),
            None => return Err(Cause::Missing),
            Some(Entry::Dir) => {
                let n = view.count(loc, DIR_DELETE_CAP)?;
                if n > 0 && !recursive {
                    return Err(Cause::NotEmpty);
                }
            }
            Some(_) => {}
        }
        if view.bufs_at_or_under(loc).any(|b| b.modified) {
            return Err(Cause::Modified);
        }
        view.wipe(loc);
        view.clear_under(loc);
        view.nodes.insert(loc.to_path_buf(), Node::Absent);
        Ok(())
    }

    /// A change as the status names it: `create src/m.rs`, `rename src/a.rs → src/b.rs`, `delete src/d`,
    /// `edit src/lib.rs`, or the unknown kind.
    fn describe(&self, change: &Change) -> String {
        match change {
            Change::Text((t, _)) => format!("edit {}", self.show(&t.uri)),
            Change::Create { uri, .. } => format!("create {}", self.show(uri)),
            Change::Rename { old, new, .. } => {
                format!("rename {} → {}", self.show(old), self.show(new))
            }
            Change::Delete { uri, .. } => format!("delete {}", self.show(uri)),
            Change::Invalid { kind } => kind.clone(),
            Change::Malformed { uri: Some(uri) } => format!("edit {}", self.show(uri)),
            Change::Malformed { uri: None } => "edit with no document".into(),
        }
    }

    fn show(&self, uri: &str) -> String {
        show(uri, self.cwd, self.probe)
    }
}

/// A URI as a path relative to the working directory `cwd` when under it, else the path, else the URI.
pub(super) fn show(uri: &str, cwd: &Path, probe: &dyn FsProbe) -> String {
    let Some(path) = lsp::uri_to_path(uri) else {
        return uri.to_string();
    };
    let cwd_canon = probe.canonicalize(cwd);
    let rel = [Some(cwd), cwd_canon.as_deref()]
        .into_iter()
        .flatten()
        .find_map(|c| path.strip_prefix(c).ok())
        .filter(|rel| !rel.as_os_str().is_empty())
        .map(|rel| rel.display().to_string());
    rel.unwrap_or_else(|| path.display().to_string())
}

fn unplaced(u: Unplaced) -> Cause {
    match u {
        Unplaced::NotPlain => Cause::NotPlain,
        Unplaced::Unresolved => Cause::Outside,
    }
}

/// Whether two paths' final names are equal ignoring case, for the case-only rename test; a name that is
/// not UTF-8 equals none.
fn same_name_ignoring_case(a: &Path, b: &Path) -> bool {
    let lower = |p: &Path| Some(p.file_name()?.to_str()?.to_lowercase());
    matches!((lower(a), lower(b)), (Some(a), Some(b)) if a == b)
}

impl LspCoordinator {
    /// Decline a `WorkspaceEdit` with resource operations (RFC-0048 slice 1: none is applied yet), after
    /// planning it (R3) against the local file system and the open buffers: the status names the change
    /// that fails and why (`lsp.edit_refused`), or, when every check passes, the operations it would make.
    /// Returns the reply for a server `workspace/applyEdit` (the callers that answer no request drop it).
    pub(super) fn decline_resource_ops(
        &self,
        changes: &[Change],
        ws: &Workspace,
        files: &Files,
        status: &mut Status,
    ) -> lsp::Opaque {
        let scope = self.edit_scope();
        let probe = LocalFs;
        let canon = |p: &Path| probe.canonicalize(p);
        let bufs = files
            .iter()
            .filter_map(|(id, bf)| {
                let doc = ws.document(*id)?;
                let path = self.cwd.join(&bf.path);
                let loc = PlacedPath::resolve(&path, &canon).ok()?;
                Some(Buf {
                    loc: loc.as_path().to_path_buf(),
                    modified: doc.is_modified(),
                })
            })
            .collect();
        let fresh = |loc: &Path, v: i64| version_matches(&holder(scope.lsp_docs, loc), ws, v);
        let planner = Planner {
            probe: &probe,
            roots: scope
                .roots
                .iter()
                .filter(|r| r.is_absolute())
                .filter_map(|r| canon(r))
                .collect(),
            protected: scope.protected,
            cwd: &self.cwd,
            fresh: &fresh,
        };
        match planner.plan(changes, bufs) {
            Err(refusal) => {
                let reason = refusal.to_string();
                status.give(Msg::coded(
                    Kind::Warning,
                    format!("declined a server edit: {reason}"),
                    crate::codes::LSP_EDIT_REFUSED,
                ));
                lsp::protocol::apply_edit_failed(&reason, refusal.index)
            }
            Ok(ops) => {
                status.give(Msg::coded(
                    Kind::Warning,
                    format!("{FILE_OPS_EDIT} ({})", ops.join("; ")),
                    crate::codes::LSP_EDIT_REFUSED,
                ));
                lsp::protocol::apply_edit_result(Some(FILE_OPS_REASON))
            }
        }
    }
}

#[cfg(test)]
mod tests;
