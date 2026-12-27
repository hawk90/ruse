//! Workspace trust (INV-TRUST-1, D-058): the decision that gates any process which would execute code from
//! the workspace — today, language servers (rust-analyzer runs the project's `build.rs` and proc-macros;
//! other servers load project plugins/config). A workspace is **untrusted by default**; it becomes trusted
//! only by an explicit grant from the USER principal, never from anything inside the workspace:
//!
//! - `:trust` — trust the current workspace for this session (handled by the LSP coordinator);
//! - `workspace.trusted_roots` in the user config, or `RUSE_TRUSTED_WORKSPACES`, an OS path list
//!   (`:`-separated on Unix) of absolute roots the user trusts; the workspace is trusted when its root is
//!   one of them or inside one.
//!
//! The workspace CONFIG layer (`.ruse/config.toml`) has its own, content-bound gate (D-062, #614): `:trust`
//! also writes a user-side [`TrustStore`] record holding a hash of the root's `.ruse/` contents
//! ([`ruse_dir_hash`]), and the layer loads only while the record exists and the hash still matches. A
//! pull or branch switch that changes `.ruse/` makes the layer stale until `:trust` records the new hash;
//! `:untrust` deletes the record. The records live in `${XDG_STATE_HOME:-~/.local/state}/ruse/trust/`,
//! one file per root, named by the SHA-256 of the canonical absolute root path (Helix's workspace trust
//! model), and are never written into the repository.
//!
//! The workspace root is the process working directory (the same root the LSP `rootUri` uses). A buffer is
//! given to a language server only when its file also lies inside a trusted root ([`file_in_roots`]: the
//! trusted working directory or a listed root, #1933).

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The environment variable listing the user's trusted workspace roots (see the module docs).
pub const TRUSTED_WORKSPACES_ENV: &str = "RUSE_TRUSTED_WORKSPACES";

/// Proof that the user trusted the workspace (INV-TRUST-1, D-058, RFC-0049 slice 1f): a workspace child (a
/// language server) starts only with one (`child::Spec::spawn_workspace` takes it). Its field is private,
/// so only this module builds one, and only at the user's two decisions: [`Trusted::at_startup`] and
/// [`Trusted::by_command`] (`:trust`), each banned by clippy outside its one site (`clippy.toml`,
/// `#[expect(clippy::disallowed_methods, reason = "INV-TRUST-1: …")]`). Neither `Clone` nor `Copy`: the
/// LSP coordinator holds the one there is, and `:untrust` drops it.
#[derive(Debug)]
pub struct Trusted(());

impl Trusted {
    /// The startup decision for the workspace at `root`: trusted when the user's `RUSE_TRUSTED_WORKSPACES`
    /// or `configured` (the user config's `workspace.trusted_roots`) names it or a root above it.
    #[must_use]
    pub(crate) fn at_startup(root: &Path, configured: Vec<PathBuf>) -> Option<Trusted> {
        (workspace_trusted(root) || is_trusted(root, configured)).then_some(Trusted(()))
    }

    /// `:trust`: the user trusts the workspace for this session.
    #[must_use]
    pub(crate) fn by_command() -> Trusted {
        Trusted(())
    }

    /// A test's token (`true`) or none.
    #[cfg(test)]
    pub(crate) fn test(trusted: bool) -> Option<Trusted> {
        trusted.then_some(Trusted(()))
    }
}

/// The planted violations of [`Trusted`]'s ban (RFC-0049 R3): each names exactly a banned constructor under
/// an `#[expect]`, so a constructor renamed (the ban then silently resolves to nothing) fails the build,
/// and without its `#[expect]` clippy rejects it. Nothing here is called.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-TRUST-1: canary for `ruse_tui::trust::Trusted::at_startup`"
)]
const _: () = {
    let _ = Trusted::at_startup;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-TRUST-1: canary for `ruse_tui::trust::Trusted::by_command`"
)]
const _: () = {
    let _ = Trusted::by_command;
};

/// Whether `root` is trusted by the user's `trusted_roots` list: `root` equals a listed root or lies inside
/// one, compared after canonicalization (so a symlinked path cannot dodge or fake a match). Relative or empty
/// entries are ignored — "." would otherwise trust whatever directory ruse happens to start in — and an entry
/// or root that cannot be canonicalized (missing) never matches.
pub fn is_trusted(root: &Path, trusted_roots: impl IntoIterator<Item = PathBuf>) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else {
        return false;
    };
    trusted_roots
        .into_iter()
        .filter(|r| r.is_absolute())
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|r| root.starts_with(r))
}

/// Whether the file at `path` lies inside one of `roots` (absolute entries only, compared after
/// canonicalization like [`is_trusted`]). A file that does not exist yet (a new buffer `:w` will create)
/// is placed by its canonical parent directory; a path whose directory cannot be resolved matches nothing.
/// A symbolic link that cannot be resolved (dangling, or a loop) matches nothing either: its parent says
/// nothing about where its target is, and a write through it creates that target.
pub fn file_in_roots(path: &Path, roots: impl IntoIterator<Item = PathBuf>) -> bool {
    file_in_roots_with(path, roots, &|p| std::fs::canonicalize(p).ok(), &|p| {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
    })
}

/// [`file_in_roots`] over a file system seen through `canon` (a path's canonical form) and `is_link`
/// (whether a path's final component is a symbolic link), as a probe a remote agent can run (#2418).
pub fn file_in_roots_with(
    path: &Path,
    roots: impl IntoIterator<Item = PathBuf>,
    canon: &dyn Fn(&Path) -> Option<PathBuf>,
    is_link: &dyn Fn(&Path) -> bool,
) -> bool {
    let file = canon(path).or_else(|| {
        if is_link(path) {
            return None;
        }
        let dir = canon(path.parent()?)?;
        Some(dir.join(path.file_name()?))
    });
    let Some(file) = file else {
        return false;
    };
    roots
        .into_iter()
        .filter(|r| r.is_absolute())
        .filter_map(|r| canon(&r))
        .any(|r| file.starts_with(r))
}

/// Where a path lies, for a trust check (RFC-0048 R3.2): a canonical location, built only by
/// [`PlacedPath::resolve`] or [`PlacedPath::beside`], so a check cannot be handed an unplaced path. A path
/// whose directories do not all exist yet (a file a server creates under a missing directory) is placed by
/// its nearest existing ancestor's canonical path joined with the rest, which must be plain names: neither
/// `..` nor a symbolic link in the part that does not exist can lead out of where it is placed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacedPath(PathBuf);

/// Why a path could not be placed ([`PlacedPath`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unplaced {
    /// A `.`, `..` or root component where no directory exists yet to resolve it, no final name, or a NUL
    /// byte in a name.
    NotPlain,
    /// No ancestor resolves (a relative path, or one the process cannot read).
    Unresolved,
}

impl PlacedPath {
    /// `path` by its canonical form (`canon`, following a final symbolic link) when it resolves, else by
    /// its nearest existing ancestor's canonical form joined with the remaining components, each of which
    /// must be a plain name.
    pub fn resolve(
        path: &Path,
        canon: &dyn Fn(&Path) -> Option<PathBuf>,
    ) -> Result<PlacedPath, Unplaced> {
        if has_nul(path) {
            return Err(Unplaced::NotPlain);
        }
        if let Some(c) = canon(path) {
            return Ok(PlacedPath(c));
        }
        let parts: Vec<std::path::Component<'_>> = path.components().collect();
        // Walk up: `parts[..k]` is the ancestor tried, `parts[k..]` the tail that does not exist.
        for k in (1..parts.len()).rev() {
            let std::path::Component::Normal(_) = parts[k] else {
                return Err(Unplaced::NotPlain);
            };
            let ancestor: PathBuf = parts[..k].iter().collect();
            if let Some(base) = canon(&ancestor) {
                return Ok(PlacedPath(parts[k..].iter().fold(base, |p, c| p.join(c))));
            }
        }
        Err(Unplaced::Unresolved)
    }

    /// `path` without following its final component (RFC-0048 R3.2): its parent placed as by
    /// [`PlacedPath::resolve`], joined with its final name, which must be a plain name. A symbolic link at
    /// the end is placed where the link itself is, not where it points.
    pub fn beside(
        path: &Path,
        canon: &dyn Fn(&Path) -> Option<PathBuf>,
    ) -> Result<PlacedPath, Unplaced> {
        if has_nul(path) {
            return Err(Unplaced::NotPlain);
        }
        let mut parts = path.components();
        let Some(std::path::Component::Normal(name)) = parts.next_back() else {
            return Err(Unplaced::NotPlain);
        };
        let parent = parts.as_path();
        if parent.as_os_str().is_empty() {
            return Err(Unplaced::Unresolved);
        }
        Ok(PlacedPath(PlacedPath::resolve(parent, canon)?.0.join(name)))
    }

    /// [`PlacedPath::resolve`] on the local file system.
    #[cfg(test)]
    pub fn local(path: &Path) -> Result<PlacedPath, Unplaced> {
        PlacedPath::resolve(path, &|p| std::fs::canonicalize(p).ok())
    }

    /// The location.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// Whether `path` holds a NUL byte (a `%00` a URI decoded to), which no file name can hold.
fn has_nul(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().contains(&0)
}

/// The roots listed in the user's `RUSE_TRUSTED_WORKSPACES` (relative entries are kept here and ignored by
/// the checks); unset lists nothing.
pub fn env_trusted_roots() -> Vec<PathBuf> {
    std::env::var_os(TRUSTED_WORKSPACES_ENV)
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// [`is_trusted`] against an OS path-list value (the `RUSE_TRUSTED_WORKSPACES` format). `None` (unset) trusts
/// nothing.
pub fn is_trusted_by_list(root: &Path, list: Option<&OsStr>) -> bool {
    list.is_some_and(|v| is_trusted(root, std::env::split_paths(v)))
}

/// The startup trust decision for the workspace at `root`, from the user's `RUSE_TRUSTED_WORKSPACES`.
pub fn workspace_trusted(root: &Path) -> bool {
    is_trusted_by_list(root, std::env::var_os(TRUSTED_WORKSPACES_ENV).as_deref())
}

/// The user-side trust record directory: `${XDG_STATE_HOME:-$HOME/.local/state}/ruse/trust`.
#[must_use]
pub fn trust_dir() -> Option<PathBuf> {
    let var = |n: &str| {
        std::env::var_os(n)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("XDG_STATE_HOME")
        .or_else(|| var("HOME").map(|h| h.join(".local").join("state")))
        .map(|s| s.join("ruse").join("trust"))
}

/// The most entries and bytes [`ruse_dir_hash`] reads before it gives up (a `.ruse/` holds a few small
/// config files; this bounds a hostile one).
const MAX_HASH_ENTRIES: usize = 10_000;
const MAX_HASH_BYTES: u64 = 64 << 20;

/// The content hash a trust record binds to: `sha256:` and the hex SHA-256 of every entry under
/// `<root>/.ruse/`, sorted by relative path (`/`-separated bytes). After the tag `ruse-trust-v1\0`, a
/// regular file contributes `F`, its path, `\0`, its length as 8 big-endian bytes and its bytes; a symbolic
/// link (never followed) contributes `L`, its path, `\0`, the link target's length and bytes; directories
/// are walked; anything else is skipped. An absent `.ruse/` is the empty set (D-062), so its hash is the
/// tag's alone.
///
/// # Errors
/// A read error, or a `.ruse/` past [`MAX_HASH_ENTRIES`] / [`MAX_HASH_BYTES`].
pub fn ruse_dir_hash(root: &Path) -> io::Result<String> {
    ruse_dir_snapshot(root).map(|s| s.hash)
}

/// What [`ruse_dir_snapshot`] read: the content hash and the bytes it hashed for `config.toml`.
pub struct RuseSnapshot {
    /// The [`ruse_dir_hash`] of the bytes read.
    pub hash: String,
    /// `.ruse/config.toml` as hashed, when it is a regular file. The loader parses these bytes and never
    /// reads the file again, so a file swapped after the hash cannot load unhashed content.
    pub config: Option<Vec<u8>>,
}

/// Read `<root>/.ruse/` once: its [`ruse_dir_hash`] and the hashed `config.toml` bytes.
///
/// # Errors
/// As [`ruse_dir_hash`].
pub fn ruse_dir_snapshot(root: &Path) -> io::Result<RuseSnapshot> {
    let base = root.join(".ruse");
    let mut entries: Vec<(Vec<u8>, PathBuf, bool)> = Vec::new();
    if std::fs::symlink_metadata(&base).is_ok_and(|m| m.is_dir()) {
        let mut dirs = vec![(base.clone(), Vec::<u8>::new())];
        while let Some((dir, rel)) = dirs.pop() {
            for e in std::fs::read_dir(&dir)? {
                let e = e?;
                let mut name = rel.clone();
                if !name.is_empty() {
                    name.push(b'/');
                }
                name.extend_from_slice(os_bytes(&e.file_name()));
                let ft = e.file_type()?;
                if ft.is_dir() {
                    dirs.push((e.path(), name));
                } else if ft.is_file() || ft.is_symlink() {
                    entries.push((name, e.path(), ft.is_symlink()));
                }
                if entries.len() + dirs.len() > MAX_HASH_ENTRIES {
                    return Err(io::Error::other(".ruse/ has too many entries to hash"));
                }
            }
        }
    }
    entries.sort();
    let mut h = Sha256::new();
    h.update(b"ruse-trust-v1\0");
    let mut total = 0u64;
    let mut config = None;
    for (name, path, link) in &entries {
        let bytes = if *link {
            os_bytes(std::fs::read_link(path)?.as_os_str()).to_vec()
        } else {
            read_bounded(path, MAX_HASH_BYTES - total)?
        };
        total += bytes.len() as u64;
        if total > MAX_HASH_BYTES {
            return Err(io::Error::other(".ruse/ is too large to hash"));
        }
        h.update(if *link { b"L" } else { b"F" });
        h.update(name);
        h.update(b"\0");
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(&bytes);
        if !*link && name.as_slice() == b"config.toml" {
            config = Some(bytes);
        }
    }
    Ok(RuseSnapshot {
        hash: format!("sha256:{}", crate::hex_lower(&h.finalize())),
        config,
    })
}

/// Read `path` without following a symbolic link swapped in after the directory walk, and without
/// holding more than `limit` bytes (a larger file is an error, not a huge allocation).
fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other(".ruse/ is too large to hash"));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn os_bytes(s: &OsStr) -> &[u8] {
    std::os::unix::ffi::OsStrExt::as_bytes(s)
}

#[cfg(not(unix))]
fn os_bytes(s: &OsStr) -> &[u8] {
    s.as_encoded_bytes()
}

/// The user-side trust records: one JSON file per workspace root in [`TrustStore::dir`], named by the hex
/// SHA-256 of the canonical root path, holding `{"root": …, "hash": …}` (the [`ruse_dir_hash`] at grant).
pub struct TrustStore {
    dir: PathBuf,
}

impl TrustStore {
    #[must_use]
    pub fn new(dir: PathBuf) -> TrustStore {
        TrustStore { dir }
    }

    /// Where `root`'s record lives (whether or not it exists).
    #[must_use]
    pub fn record_path(&self, root: &Path) -> PathBuf {
        self.file(root).0
    }

    /// The record file for `root` (canonicalized when it exists).
    fn file(&self, root: &Path) -> (PathBuf, String) {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let name = crate::hex_lower(&Sha256::digest(os_bytes(root.as_os_str())));
        (self.dir.join(name), root.to_string_lossy().into_owned())
    }

    /// The content hash recorded for `root`, if it is trusted.
    #[must_use]
    pub fn lookup(&self, root: &Path) -> Option<String> {
        let (file, root) = self.file(root);
        let text = std::fs::read_to_string(file).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        // The name is a hash of the root; the stored root guards against a mismatched file.
        (v.get("root")?.as_str()? == root).then(|| v.get("hash")?.as_str().map(str::to_string))?
    }

    /// Record `root` as trusted with content hash `hash` (write-new-then-rename; the directory is private
    /// to the user on Unix). Returns the record's path.
    ///
    /// # Errors
    /// The directory or the file cannot be written.
    pub fn record(&self, root: &Path, hash: &str) -> io::Result<PathBuf> {
        let (file, root) = self.file(root);
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let body = serde_json::json!({ "root": root, "hash": hash }).to_string() + "\n";
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &file)?;
        Ok(file)
    }

    /// Delete `root`'s record. Returns whether there was one.
    ///
    /// # Errors
    /// The record exists and cannot be removed.
    pub fn remove(&self, root: &Path) -> io::Result<bool> {
        let (file, _) = self.file(root);
        match std::fs::remove_file(file) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> crate::TestDir {
        let d = crate::TestDir::new(&format!("trust-{name}"));
        std::fs::create_dir_all(d.join("sub/deeper")).unwrap();
        d
    }

    /// The trust decision: unset / empty → untrusted; a listed root trusts itself and everything under it;
    /// a sibling or parent of a listed root is NOT trusted; relative entries are ignored.
    #[test]
    fn trusted_roots_match_root_and_descendants_only() {
        let base = scratch("match");
        let ws = base.join("sub");
        assert!(!is_trusted_by_list(&ws, None), "unset → untrusted");
        assert!(!is_trusted(&ws, Vec::new()), "empty list → untrusted");

        assert!(is_trusted(&ws, vec![ws.clone()]), "the root itself");
        assert!(is_trusted(&ws.join("deeper"), vec![ws.clone()]), "inside");
        assert!(!is_trusted(&base, vec![ws.clone()]), "a parent is not");
        assert!(
            !is_trusted(&ws, vec![base.join("su")]),
            "a string prefix is not a path prefix"
        );
        assert!(
            !is_trusted(&ws, vec![PathBuf::from("."), PathBuf::from("sub")]),
            "relative entries are ignored"
        );

        // The OS path-list form, with an unrelated entry first.
        let list =
            std::env::join_paths([PathBuf::from("/nonexistent-ruse-root"), ws.clone()]).unwrap();
        assert!(is_trusted_by_list(&ws.join("deeper"), Some(&list)));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// #1933: a file is inside a root when its canonical path is; a file not created yet is placed by its
    /// parent directory, and one whose directory is missing matches nothing.
    #[test]
    fn file_in_roots_places_existing_and_new_files() {
        let base = scratch("file-in-roots");
        let ws = base.join("sub");
        std::fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
        assert!(file_in_roots(&ws.join("main.rs"), vec![ws.clone()]));
        assert!(
            file_in_roots(&ws.join("new.rs"), vec![ws.clone()]),
            "new file"
        );
        assert!(file_in_roots(&ws.join("deeper/x.rs"), vec![ws.clone()]));
        assert!(
            !file_in_roots(&base.join("x.rs"), vec![ws.clone()]),
            "outside"
        );
        assert!(!file_in_roots(&ws.join("missing/x.rs"), vec![ws.clone()]));
        assert!(
            !file_in_roots(&ws.join("../x.rs"), vec![ws.clone()]),
            "`..` resolves outside"
        );
        assert!(!file_in_roots(&ws.join("main.rs"), Vec::new()), "no roots");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// RFC-0048 R3.2 over a faked tree: `/ws` exists, `/ws/link` resolves to `/out`, nothing else. A path
    /// under a missing directory is placed by its nearest existing ancestor; `..` or `.` in the missing
    /// part is refused, while `..` in the existing part is resolved by the canonicalization; `beside` does
    /// not follow the final component.
    #[test]
    fn a_path_is_placed_by_its_nearest_existing_ancestor() {
        let canon = |p: &Path| -> Option<PathBuf> {
            match p.to_str()? {
                "/" => Some(PathBuf::from("/")),
                "/ws" | "/ws/real/.." => Some(PathBuf::from("/ws")),
                "/ws/link" => Some(PathBuf::from("/out")),
                _ => None,
            }
        };
        let place = |p: &str| PlacedPath::resolve(Path::new(p), &canon).map(|p| p.0);
        let beside = |p: &str| PlacedPath::beside(Path::new(p), &canon).map(|p| p.0);
        assert_eq!(place("/ws"), Ok(PathBuf::from("/ws")));
        assert_eq!(
            place("/ws/missing/mod.rs"),
            Ok(PathBuf::from("/ws/missing/mod.rs")),
            "the measured `missing/mod.rs`"
        );
        assert_eq!(place("/ws/missing/../x.rs"), Err(Unplaced::NotPlain));
        assert_eq!(
            place("/ws/sub/../new/x.rs"),
            Err(Unplaced::NotPlain),
            "`/ws/sub` is missing, so its `..` cannot be resolved"
        );
        assert_eq!(
            place("/ws/real/../new/x.rs"),
            Ok(PathBuf::from("/ws/new/x.rs")),
            "an existing `/ws/real/..` resolves"
        );
        assert_eq!(place("/ws/link/x.rs"), Ok(PathBuf::from("/out/x.rs")));
        assert_eq!(place("/ws/link"), Ok(PathBuf::from("/out")), "followed");
        assert_eq!(
            beside("/ws/link"),
            Ok(PathBuf::from("/ws/link")),
            "not followed"
        );
        assert_eq!(beside("/ws/new.rs"), Ok(PathBuf::from("/ws/new.rs")));
        assert_eq!(beside("/ws/.."), Err(Unplaced::NotPlain));
        assert_eq!(beside("rel.rs"), Err(Unplaced::Unresolved));
        assert_eq!(place("/ws/a\0b.rs"), Err(Unplaced::NotPlain), "a NUL byte");
        assert_eq!(beside("/ws/a\0b.rs"), Err(Unplaced::NotPlain));
        assert_eq!(place("rel/x.rs"), Err(Unplaced::Unresolved));
        assert_eq!(
            place("/elsewhere/x.rs"),
            Ok(PathBuf::from("/elsewhere/x.rs")),
            "placed under `/`; the root check refuses it"
        );
    }

    /// #1933: a dangling link inside a root whose target lies outside it is not placed by its in-root
    /// parent; neither is a link loop. A link that resolves is judged by its target.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_is_in_no_root() {
        let root = scratch("dangling-root");
        let outside = scratch("dangling-outside");
        let ws = root.join("sub");
        let link = ws.join("escape.rs");
        std::os::unix::fs::symlink(outside.join("sub/new.rs"), &link).unwrap();
        assert!(
            !file_in_roots(&link, vec![ws.clone()]),
            "dangling, target outside"
        );
        let inner = ws.join("inner.rs");
        std::os::unix::fs::symlink(ws.join("deeper/new.rs"), &inner).unwrap();
        assert!(
            !file_in_roots(&inner, vec![ws.clone()]),
            "dangling, even with the target inside: it cannot be resolved"
        );
        let (l1, l2) = (ws.join("loop1"), ws.join("loop2"));
        std::os::unix::fs::symlink(&l2, &l1).unwrap();
        std::os::unix::fs::symlink(&l1, &l2).unwrap();
        assert!(!file_in_roots(&l1, vec![ws.clone()]), "a link loop");
        std::fs::write(outside.join("sub/real.rs"), "").unwrap();
        let resolved = ws.join("resolved.rs");
        std::os::unix::fs::symlink(outside.join("sub/real.rs"), &resolved).unwrap();
        assert!(
            !file_in_roots(&resolved, vec![ws.clone()]),
            "judged by its target"
        );
        assert!(file_in_roots(&resolved, vec![outside.join("sub")]));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// A symlink cannot fake trust: a link that lives inside a trusted root but points outside it resolves
    /// to the untrusted target.
    #[cfg(unix)]
    #[test]
    fn symlink_into_untrusted_dir_is_not_trusted() {
        let trusted = scratch("trusted");
        let other = scratch("other");
        let link = trusted.join("escape");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(!is_trusted(&link, vec![trusted.to_path_buf()]));
        let _ = std::fs::remove_dir_all(&trusted);
        let _ = std::fs::remove_dir_all(&other);
    }
}
