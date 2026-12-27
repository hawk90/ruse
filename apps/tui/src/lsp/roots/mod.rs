//! Project roots and workspace folders (RFC-0045 R1, R2, D-086): the per-kind marker walk that finds the
//! project root of a file handed to a language server, bounded by the innermost trusted root holding it,
//! and the folders a server is told about.
//!
//! The walk reads the filesystem only through a [`Probe`] (`exists`, `read_small`, `canonicalize`), so tests
//! fake a tree and a remote agent can run the same walk where the files are (INV-REMOTE-FIRST, D-039). It
//! runs no program: the Cargo step follows Cargo's own rule over `Cargo.toml` parsed with DEP-TOML.

use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

/// The largest manifest the walk reads (R2 step 6): a bigger one gives the crate directory.
pub(crate) const MANIFEST_CAP: u64 = 1 << 20;

/// The filesystem as the walk sees it.
pub(crate) trait Probe {
    /// Whether `dir` holds an entry `name`, of any type (`.git` is a directory, or a file in worktrees and
    /// submodules).
    fn exists(&self, dir: &Path, name: &str) -> bool;
    /// The bytes of the file at `path` when it can be read and holds at most `cap` bytes.
    fn read_small(&self, path: &Path, cap: u64) -> Option<Vec<u8>>;
    /// The canonical form of `path`, `None` when it cannot be resolved.
    fn canonicalize(&self, path: &Path) -> Option<PathBuf>;
}

/// The local filesystem.
pub(crate) struct LocalProbe;

impl Probe for LocalProbe {
    fn exists(&self, dir: &Path, name: &str) -> bool {
        std::fs::symlink_metadata(dir.join(name)).is_ok()
    }

    /// A regular file only, opened without blocking on a FIFO (#1920's reader).
    fn read_small(&self, path: &Path, cap: u64) -> Option<Vec<u8>> {
        crate::ui::image::files::read_regular(path, cap).ok()
    }

    fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }
}

/// A project root (RFC-0045 R2): built only by [`detect_root`], compared by canonical path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LspRoot {
    path: PathBuf,
}

impl LspRoot {
    /// The canonical directory.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// What the walk found: the root and the marker group that matched (`Cargo.toml`, `rust-project.json`,
/// `.git`, ... or `bound` when no marker did), for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Detected {
    pub(crate) root: LspRoot,
    pub(crate) group: &'static str,
}

/// One marker group: the Cargo step, or names of equal priority.
enum Group {
    Cargo,
    Names(&'static [&'static str]),
}

/// The ordered marker groups of server `kind` (R2's table, nvim-lspconfig's lists); `None` for a kind
/// without a table.
fn groups(kind: &str) -> Option<&'static [Group]> {
    const GIT: Group = Group::Names(&[".git"]);
    Some(match kind {
        "rust-analyzer" => &[Group::Cargo, Group::Names(&["rust-project.json"]), GIT],
        "clangd" => &[
            Group::Names(&[
                ".clangd",
                ".clang-tidy",
                ".clang-format",
                "compile_commands.json",
                "compile_flags.txt",
                "configure.ac",
            ]),
            GIT,
        ],
        "pyright" => &[
            Group::Names(&[
                "pyrightconfig.json",
                "pyproject.toml",
                "setup.py",
                "setup.cfg",
                "requirements.txt",
                "Pipfile",
            ]),
            GIT,
        ],
        "typescript-language-server" => &[
            Group::Names(&[
                "package-lock.json",
                "yarn.lock",
                "pnpm-lock.yaml",
                "bun.lockb",
                "bun.lock",
            ]),
            GIT,
        ],
        "gopls" => &[Group::Names(&["go.work"]), Group::Names(&["go.mod"]), GIT],
        "lua-language-server" => &[
            Group::Names(&[".emmyrc.json", ".luarc.json", ".luarc.jsonc"]),
            Group::Names(&[
                ".luacheckrc",
                ".stylua.toml",
                "stylua.toml",
                "selene.toml",
                "selene.yml",
            ]),
            GIT,
        ],
        _ => return None,
    })
}

/// Whether server `kind` gets automatic folder adds (R1): each kind a probe showed failing without the add
/// and served with it. rust-analyzer (a crate two levels below the working directory); pyright,
/// lua-language-server and gopls (#2363: a project under another trusted root, whose imports or
/// `require`s go unresolved, or whose module gopls reports as not in the workspace).
/// typescript-language-server declares no folder support and finds `tsconfig.json` by itself; clangd
/// declares none.
pub(crate) fn adds_folders(kind: &str) -> bool {
    matches!(
        kind,
        "rust-analyzer" | "pyright" | "lua-language-server" | "gopls"
    )
}

/// Whether server `kind` gets a root that lies inside an announced folder (R1's "no folder equals it").
/// rust-analyzer does: its failing case is a crate inside the working directory. pyright and
/// lua-language-server do not: they serve a file in the innermost folder holding it, so a nested marker
/// (`scripts/requirements.txt`, `sub/.stylua.toml`) would cut the file off from its repository's
/// configuration and imports (#2363's probe). gopls does not either: it serves a nested module inside a
/// folder by itself, so the add fixes nothing there. These get only a root outside every folder.
pub(crate) fn adds_nested(kind: &str) -> bool {
    kind == "rust-analyzer"
}

/// The canonical form of `file`: itself, or for a file not created yet its canonical parent joined with
/// its name. The coordinator runs the walk only for a file `trust::file_in_roots` placed inside a trusted
/// root (`file_trusted` runs first), which also refuses a dangling link; this placement agrees with it
/// for every file it admits.
fn canonical_file(file: &Path, probe: &dyn Probe) -> Option<PathBuf> {
    probe.canonicalize(file).or_else(|| {
        let dir = probe.canonicalize(file.parent()?)?;
        Some(dir.join(file.file_name()?))
    })
}

/// The innermost of the trusted `roots` that holds the canonical `file`, canonicalized.
fn innermost(file: &Path, roots: &[PathBuf], probe: &dyn Probe) -> Option<PathBuf> {
    roots
        .iter()
        .filter(|r| r.is_absolute())
        .filter_map(|r| probe.canonicalize(r))
        .filter(|r| file.starts_with(r))
        .max_by_key(|r| r.components().count())
}

/// The project root of `file` for server `kind` (R2): the walk starts at the file's directory and never
/// looks above the innermost of the trusted `roots` holding it; within a group the nearest directory
/// wins and the first group with a hit decides; with no marker the root is that bound. `None` when the
/// file cannot be placed, lies in no trusted root, or the kind has no table.
pub(crate) fn detect_root(
    kind: &str,
    file: &Path,
    roots: &[PathBuf],
    probe: &dyn Probe,
) -> Option<Detected> {
    let groups = groups(kind)?;
    let file = canonical_file(file, probe)?;
    let bound = innermost(&file, roots, probe)?;
    let start = file.parent()?;
    // The directories from the file's up to the bound, nearest first.
    let dirs: Vec<&Path> = start
        .ancestors()
        .take_while(|d| d.starts_with(&bound))
        .collect();
    let found = |root: &Path, group| Detected {
        root: LspRoot {
            path: root.to_path_buf(),
        },
        group,
    };
    for g in groups {
        match g {
            Group::Cargo => {
                if let Some(root) = cargo_root(&dirs, probe) {
                    return Some(found(&root, "Cargo.toml"));
                }
            }
            Group::Names(names) => {
                for d in &dirs {
                    if let Some(name) = names.iter().find(|n| probe.exists(d, n)) {
                        return Some(found(d, name));
                    }
                }
            }
        }
    }
    Some(found(&bound, "bound"))
}

/// The parsed `Cargo.toml` in `dir`, or `None` when it resolves outside `bound` (a link pointing out of
/// the trusted root is never read), cannot be read, is over [`MANIFEST_CAP`] or does not parse.
fn manifest(dir: &Path, bound: &Path, probe: &dyn Probe) -> Option<toml::Table> {
    let path = probe
        .canonicalize(&dir.join("Cargo.toml"))
        .filter(|p| p.starts_with(bound))?;
    let bytes = probe.read_small(&path, MANIFEST_CAP)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    toml::from_str(text).ok()
}

/// The `[workspace]` table of a manifest.
fn workspace(m: &toml::Table) -> Option<&toml::Table> {
    m.get("workspace").and_then(toml::Value::as_table)
}

/// The string entries of `ws.<key>`, as paths with `.` components dropped.
fn entries(ws: &toml::Table, key: &str) -> Vec<PathBuf> {
    ws.get(key)
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(toml::Value::as_str)
                .map(|s| lexical(Path::new(s)))
                .collect()
        })
        .unwrap_or_default()
}

/// `path` with `.` components dropped and `..` taken back lexically (Cargo joins manifest paths the same
/// way, without touching the filesystem).
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            // `..` takes back a name; above the root it stays the root; with nothing to take back (an
            // empty or all-`..` relative path) it is kept.
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            other => out.push(other),
        }
    }
    out
}

/// The Cargo step (R2), over `dirs` (the file's directory up to the bound, nearest first):
/// 1. the nearest `Cargo.toml` is the crate `C`; none: `None`, the next group;
/// 2. `C/Cargo.toml` with `[workspace]`: `C`;
/// 3. `package.workspace = "<path>"`: `C/<path>` when it lies within the bound and has `[workspace]`,
///    else `C`;
/// 4. otherwise the first ancestor `[workspace]` up to the bound whose `exclude` does not cover `C`, or
///    `C` when none. As in Cargo's `is_excluded`, `exclude` and `members` entries are path prefixes
///    relative to the manifest, not globs: an `exclude` entry covers `C` when `C` lies under it, unless a
///    `members` entry also has `C` under it (the RFC's "literal member naming `C`" is the exact case of
///    that rule); `members` is not checked otherwise;
/// 6. a manifest that cannot be read, is over 1 MiB, does not parse or resolves outside the bound gives
///    `C`.
fn cargo_root(dirs: &[&Path], probe: &dyn Probe) -> Option<PathBuf> {
    let at = dirs.iter().position(|d| probe.exists(d, "Cargo.toml"))?;
    let crate_dir = dirs[at];
    let bound = dirs.last().copied().unwrap_or(crate_dir);
    let Some(own) = manifest(crate_dir, bound, probe) else {
        return Some(crate_dir.to_path_buf());
    };
    if workspace(&own).is_some() {
        return Some(crate_dir.to_path_buf());
    }
    let pointed = own
        .get("package")
        .and_then(toml::Value::as_table)
        .and_then(|p| p.get("workspace"))
        .and_then(toml::Value::as_str);
    if let Some(rel) = pointed {
        // Within the bound lexically before anything is resolved, then canonically.
        let target = lexical(&crate_dir.join(rel));
        let root = target
            .starts_with(bound)
            .then(|| probe.canonicalize(&target))
            .flatten()
            .filter(|t| {
                t.starts_with(bound)
                    && manifest(t, bound, probe).is_some_and(|m| workspace(&m).is_some())
            });
        return Some(root.unwrap_or_else(|| crate_dir.to_path_buf()));
    }
    for dir in &dirs[at + 1..] {
        if !probe.exists(dir, "Cargo.toml") {
            continue;
        }
        let Some(m) = manifest(dir, bound, probe) else {
            return Some(crate_dir.to_path_buf());
        };
        let Some(ws) = workspace(&m) else {
            continue;
        };
        let rel = crate_dir.strip_prefix(dir).unwrap_or(crate_dir);
        let member = entries(ws, "members").iter().any(|e| rel.starts_with(e));
        let excluded = entries(ws, "exclude").iter().any(|e| rel.starts_with(e));
        if member || !excluded {
            return Some(dir.to_path_buf());
        }
    }
    Some(crate_dir.to_path_buf())
}

/// One workspace folder announced to a server (R1): a canonical directory, compared by its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    path: PathBuf,
}

impl Folder {
    /// The folder of a canonical directory (the working directory's, canonicalized by the caller).
    pub(crate) fn new(canonical: PathBuf) -> Folder {
        Folder { path: canonical }
    }

    /// The folder of a detected root.
    pub(crate) fn of(root: &LspRoot) -> Folder {
        Folder::new(root.path.clone())
    }

    /// The canonical directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The LSP `WorkspaceFolder`: its URI and its directory's name.
    pub(in crate::lsp) fn json(&self) -> Value {
        let name = self
            .path
            .file_name()
            .map_or_else(|| self.path.to_string_lossy(), |n| n.to_string_lossy());
        json!({"uri": super::path_to_uri(&self.path), "name": name})
    }
}

/// Whether `RUSE_LSP_ROOT=cwd` is set (read once, at startup): the kill-switch (R4).
pub(crate) fn kill_switch_from_env() -> bool {
    std::env::var_os("RUSE_LSP_ROOT").is_some_and(|v| v == "cwd")
}

#[cfg(test)]
mod tests;
