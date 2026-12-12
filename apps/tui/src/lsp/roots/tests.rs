//! The walk (RFC-0045 R2) on a fake probe: each kind's groups and order, the nearest marker within a
//! group, `.git` as a directory and as a file, the bound, and Cargo's rule.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

/// A fake tree: every file with its bytes (`None`: a directory). Directories are implied by their
/// entries. `canonicalize` resolves `links` (a prefix rewrite) and answers only for entries that exist.
#[derive(Default)]
struct Tree {
    entries: BTreeMap<PathBuf, Option<Vec<u8>>>,
    links: Vec<(PathBuf, PathBuf)>,
    reads: std::cell::Cell<u32>,
}

impl Tree {
    fn file(mut self, path: &str, text: &str) -> Tree {
        self.add(path, Some(text.as_bytes().to_vec()));
        self
    }

    fn dir(mut self, path: &str) -> Tree {
        self.add(path, None);
        self
    }

    fn link(mut self, from: &str, to: &str) -> Tree {
        self.links.push((from.into(), to.into()));
        self
    }

    fn add(&mut self, path: &str, bytes: Option<Vec<u8>>) {
        let p = PathBuf::from(path);
        for a in p.ancestors().skip(1) {
            self.entries.entry(a.to_path_buf()).or_insert(None);
        }
        self.entries.insert(p, bytes);
    }

    fn resolve(&self, path: &Path) -> PathBuf {
        let p = lexical(path);
        for (from, to) in &self.links {
            if let Ok(rest) = p.strip_prefix(from) {
                return to.join(rest);
            }
        }
        p
    }
}

impl Probe for Tree {
    fn exists(&self, dir: &Path, name: &str) -> bool {
        self.entries.contains_key(&self.resolve(&dir.join(name)))
    }

    fn read_small(&self, path: &Path, cap: u64) -> Option<Vec<u8>> {
        self.reads.set(self.reads.get() + 1);
        let bytes = self.entries.get(&self.resolve(path))?.clone()?;
        (bytes.len() as u64 <= cap).then_some(bytes)
    }

    fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
        let p = self.resolve(path);
        self.entries.contains_key(&p).then_some(p)
    }
}

/// The root `kind` gets for `file` under the trusted `roots`, and the group that matched.
fn root(t: &Tree, kind: &str, file: &str, roots: &[&str]) -> Option<(String, String)> {
    let roots: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
    detect_root(kind, Path::new(file), &roots, t)
        .map(|d| (d.root.path().display().to_string(), d.group.to_string()))
}

fn at(path: &str, group: &str) -> Option<(String, String)> {
    Some((path.to_string(), group.to_string()))
}

const WS: &str = "[workspace]\nmembers = [\"crates/*\"]\n";
const PKG: &str = "[package]\nname = \"x\"\n";

/// Case A: a crate two levels below the working directory with no manifest above it is its own root.
#[test]
fn case_a_a_deep_crate_is_its_own_root() {
    let t = Tree::default()
        .file("/mono/services/api/Cargo.toml", PKG)
        .file("/mono/services/api/src/main.rs", "");
    assert_eq!(
        root(
            &t,
            "rust-analyzer",
            "/mono/services/api/src/main.rs",
            &["/mono"]
        ),
        at("/mono/services/api", "Cargo.toml")
    );
}

/// Case B: the bound holds no marker, so the root is the bound (the working directory).
#[test]
fn case_b_no_marker_falls_back_to_the_bound() {
    let t = Tree::default()
        .file("/proj/Cargo.toml", PKG)
        .file("/proj/src/main.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/proj/src/main.rs", &["/proj/src"]),
        at("/proj/src", "bound")
    );
}

/// A marker above the bound is never read, though it would match.
#[test]
fn a_marker_above_the_bound_is_ignored() {
    let t = Tree::default()
        .dir("/repo/.git")
        .file("/repo/pyproject.toml", "")
        .file("/repo/sub/x.py", "");
    assert_eq!(
        root(&t, "pyright", "/repo/sub/x.py", &["/repo/sub"]),
        at("/repo/sub", "bound")
    );
}

/// The innermost trusted root holding the file bounds the walk, not the outermost.
#[test]
fn the_innermost_trusted_root_bounds_the_walk() {
    let t = Tree::default().dir("/w/.git").file("/w/inner/a/x.go", "");
    assert_eq!(
        root(&t, "gopls", "/w/inner/a/x.go", &["/w", "/w/inner"]),
        at("/w/inner", "bound")
    );
    assert_eq!(
        root(&t, "gopls", "/w/inner/a/x.go", &["/w"]),
        at("/w", ".git")
    );
    assert_eq!(root(&t, "gopls", "/elsewhere/x.go", &["/w"]), None);
    assert_eq!(root(&t, "unknown", "/w/inner/a/x.go", &["/w"]), None);
}

/// A file not created yet is placed by its canonical directory; a symlinked root compares canonical.
#[test]
fn a_new_file_and_a_linked_root_are_placed_canonically() {
    let t = Tree::default()
        .file("/real/p/go.mod", "")
        .dir("/real/p/cmd")
        .link("/link", "/real");
    assert_eq!(
        root(&t, "gopls", "/link/p/cmd/new.go", &["/link"]),
        at("/real/p", "go.mod")
    );
    assert_eq!(
        root(&t, "gopls", "/link/p/missing/new.go", &["/link"]),
        None
    );
}

/// `.git` counts as a directory and as a file (a worktree or submodule).
#[test]
fn git_is_a_directory_or_a_file() {
    let t = Tree::default()
        .dir("/a/.git")
        .file("/a/x.c", "")
        .file("/b/.git", "gitdir: /a/.git/worktrees/b")
        .file("/b/y.c", "");
    assert_eq!(root(&t, "clangd", "/a/x.c", &["/"]), at("/a", ".git"));
    assert_eq!(root(&t, "clangd", "/b/y.c", &["/"]), at("/b", ".git"));
}

/// Within a group the nearest directory wins; the first group with a hit decides, however far its hit.
#[test]
fn nearest_within_a_group_and_groups_in_order() {
    let t = Tree::default()
        .dir("/r/.git")
        .file("/r/go.work", "")
        .file("/r/m/go.mod", "")
        .dir("/r/m/.git")
        .file("/r/m/p/x.go", "");
    // go.work beats a nearer go.mod and a nearer .git.
    assert_eq!(
        root(&t, "gopls", "/r/m/p/x.go", &["/r"]),
        at("/r", "go.work")
    );
    let t = Tree::default()
        .file("/r/setup.py", "")
        .file("/r/m/requirements.txt", "")
        .file("/r/m/x.py", "");
    // One equal-priority group: the nearest of any of its names.
    assert_eq!(
        root(&t, "pyright", "/r/m/x.py", &["/r"]),
        at("/r/m", "requirements.txt")
    );
}

/// Each kind's table: its first group, and `.git` last.
#[test]
fn each_kind_has_its_groups() {
    let cases: [(&str, &str, &str); 9] = [
        ("rust-analyzer", "rust-project.json", "x.rs"),
        ("clangd", "compile_commands.json", "x.c"),
        ("clangd", ".clangd", "x.c"),
        ("pyright", "pyrightconfig.json", "x.py"),
        ("typescript-language-server", "pnpm-lock.yaml", "x.ts"),
        ("gopls", "go.mod", "x.go"),
        ("lua-language-server", ".luarc.json", "x.lua"),
        ("lua-language-server", "stylua.toml", "x.lua"),
        ("typescript-language-server", "bun.lockb", "x.ts"),
    ];
    for (kind, marker, file) in cases {
        let t = Tree::default()
            .dir("/r/.git")
            .file(&format!("/r/p/{marker}"), "")
            .file(&format!("/r/p/s/{file}"), "");
        assert_eq!(
            root(&t, kind, &format!("/r/p/s/{file}"), &["/r"]),
            at("/r/p", marker),
            "{kind} {marker}"
        );
        let bare = Tree::default()
            .dir("/r/.git")
            .file(&format!("/r/p/s/{file}"), "");
        assert_eq!(
            root(&bare, kind, &format!("/r/p/s/{file}"), &["/r"]),
            at("/r", ".git"),
            "{kind} falls back to .git"
        );
    }
    // lua: the `.luarc` group comes before the formatter group.
    let t = Tree::default()
        .file("/r/.luarc.json", "")
        .file("/r/p/stylua.toml", "")
        .file("/r/p/x.lua", "");
    assert_eq!(
        root(&t, "lua-language-server", "/r/p/x.lua", &["/r"]),
        at("/r", ".luarc.json")
    );
    // rust-analyzer: the Cargo step before rust-project.json.
    let t = Tree::default()
        .file("/r/rust-project.json", "{}")
        .file("/r/p/Cargo.toml", PKG)
        .file("/r/p/src/x.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/r/p/src/x.rs", &["/r"]),
        at("/r/p", "Cargo.toml")
    );
}

/// Cargo: a member gets its workspace's root.
#[test]
fn cargo_a_member_gets_its_workspace_root() {
    let t = Tree::default()
        .file("/ws/Cargo.toml", WS)
        .file("/ws/crates/a/Cargo.toml", PKG)
        .file("/ws/crates/a/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/ws/crates/a/src/lib.rs", &["/ws"]),
        at("/ws", "Cargo.toml")
    );
    // A crate that is its own workspace root.
    let t = Tree::default()
        .file("/ws/Cargo.toml", WS)
        .file(
            "/ws/crates/a/Cargo.toml",
            "[package]\nname = \"a\"\n[workspace]\n",
        )
        .file("/ws/crates/a/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/ws/crates/a/src/lib.rs", &["/ws"]),
        at("/ws/crates/a", "Cargo.toml")
    );
}

/// Cargo: walking up, a `[workspace]` whose `exclude` covers the crate is skipped and the first that does
/// not is the root; `members` is not checked.
#[test]
fn cargo_the_first_non_excluding_ancestor_wins_and_members_are_unchecked() {
    let t = Tree::default()
        .file("/o/Cargo.toml", "[workspace]\nmembers = []\n")
        .file("/o/i/Cargo.toml", "[workspace]\nexclude = [\"c\"]\n")
        .file("/o/i/c/Cargo.toml", PKG)
        .file("/o/i/c/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/o/i/c/src/lib.rs", &["/o"]),
        at("/o", "Cargo.toml"),
        "the inner workspace excludes it; the outer one, listing no members, is the root"
    );
}

/// Cargo: `exclude` entries are path prefixes, not globs, and `./` is dropped.
#[test]
fn cargo_exclude_is_a_path_prefix() {
    let cases = [
        ("[\"vendor\"]", "/ws/vendor/x", "/ws/vendor/x"),
        ("[\"./vendor/\"]", "/ws/vendor/x", "/ws/vendor/x"),
        ("[\"vend\"]", "/ws/vendor/x", "/ws"),
        ("[\"vendor/*\"]", "/ws/vendor/x", "/ws"),
    ];
    for (exclude, krate, want) in cases {
        let t = Tree::default()
            .file(
                "/ws/Cargo.toml",
                &format!("[workspace]\nexclude = {exclude}\n"),
            )
            .file(&format!("{krate}/Cargo.toml"), PKG)
            .file(&format!("{krate}/src/lib.rs"), "");
        assert_eq!(
            root(
                &t,
                "rust-analyzer",
                &format!("{krate}/src/lib.rs"),
                &["/ws"]
            ),
            at(want, "Cargo.toml"),
            "exclude = {exclude}"
        );
    }
}

/// Cargo: a `members` entry the crate lies under overrides `exclude`, as a path prefix like Cargo's
/// `is_excluded` (`manifest_path.starts_with(root.join(member))`), not a glob.
#[test]
fn cargo_a_member_prefix_overrides_exclude() {
    for (members, want) in [
        ("[\"vendor\"]", "/ws"),
        ("[\"./vendor/\"]", "/ws"),
        ("[\"vend\"]", "/ws/vendor/x"),
        ("[\"vendor/*\"]", "/ws/vendor/x"),
        ("[\"other\"]", "/ws/vendor/x"),
    ] {
        let t = Tree::default()
            .file(
                "/ws/Cargo.toml",
                &format!("[workspace]\nmembers = {members}\nexclude = [\"vendor/x\"]\n"),
            )
            .file("/ws/vendor/x/Cargo.toml", PKG)
            .file("/ws/vendor/x/src/lib.rs", "");
        assert_eq!(
            root(&t, "rust-analyzer", "/ws/vendor/x/src/lib.rs", &["/ws"]),
            at(want, "Cargo.toml"),
            "members = {members}"
        );
    }
}

/// Cargo: a literal `members` entry naming the crate overrides `exclude`.
#[test]
fn cargo_a_literal_member_overrides_exclude() {
    let t = Tree::default()
        .file(
            "/ws/Cargo.toml",
            "[workspace]\nmembers = [\"vendor/x\"]\nexclude = [\"vendor\"]\n",
        )
        .file("/ws/vendor/x/Cargo.toml", PKG)
        .file("/ws/vendor/x/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/ws/vendor/x/src/lib.rs", &["/ws"]),
        at("/ws", "Cargo.toml")
    );
}

/// Cargo: an implicit member (a path dependency of a root package under a `[workspace]` with no
/// `members`) is reached by walking up.
#[test]
fn cargo_an_implicit_member_is_reached() {
    let t = Tree::default()
        .file(
            "/app/Cargo.toml",
            "[package]\nname = \"app\"\n[workspace]\n[dependencies]\nlib = { path = \"lib\" }\n",
        )
        .file("/app/lib/Cargo.toml", PKG)
        .file("/app/lib/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/app/lib/src/lib.rs", &["/app"]),
        at("/app", "Cargo.toml")
    );
}

/// Cargo: `package.workspace` names the root when it lies within the bound and has `[workspace]`;
/// otherwise the crate is its own root.
#[test]
fn cargo_package_workspace_points_at_the_root() {
    let pointed = "[package]\nname = \"x\"\nworkspace = \"../../top\"\n";
    let t = Tree::default()
        .file("/r/top/Cargo.toml", "[workspace]\n")
        .file("/r/a/b/Cargo.toml", pointed)
        .file("/r/a/b/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/r/a/b/src/lib.rs", &["/r"]),
        at("/r/top", "Cargo.toml")
    );
    // Outside the bound: not followed.
    assert_eq!(
        root(&t, "rust-analyzer", "/r/a/b/src/lib.rs", &["/r/a"]),
        at("/r/a/b", "Cargo.toml")
    );
    // Pointing at a manifest without `[workspace]`: the crate.
    let t = Tree::default()
        .file("/r/top/Cargo.toml", PKG)
        .file("/r/a/b/Cargo.toml", pointed)
        .file("/r/a/b/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/r/a/b/src/lib.rs", &["/r"]),
        at("/r/a/b", "Cargo.toml")
    );
}

/// Cargo: a manifest that does not parse, is over 1 MiB or cannot be read gives the crate directory.
#[test]
fn cargo_a_bad_or_oversized_manifest_gives_the_crate() {
    let big = format!("{PKG}# {}\n", "x".repeat(MANIFEST_CAP as usize));
    for own in ["[package", big.as_str()] {
        let t = Tree::default()
            .file("/ws/Cargo.toml", WS)
            .file("/ws/c/Cargo.toml", own)
            .file("/ws/c/src/lib.rs", "");
        assert_eq!(
            root(&t, "rust-analyzer", "/ws/c/src/lib.rs", &["/ws"]),
            at("/ws/c", "Cargo.toml")
        );
    }
    // A manifest that is a directory cannot be read.
    let t = Tree::default()
        .file("/ws/Cargo.toml", WS)
        .dir("/ws/c/Cargo.toml")
        .file("/ws/c/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/ws/c/src/lib.rs", &["/ws"]),
        at("/ws/c", "Cargo.toml")
    );
    // An ancestor's bad manifest stops the climb at the crate.
    let t = Tree::default()
        .file("/ws/Cargo.toml", "[workspace")
        .file("/ws/c/Cargo.toml", PKG)
        .file("/ws/c/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/ws/c/src/lib.rs", &["/ws"]),
        at("/ws/c", "Cargo.toml")
    );
}

/// A manifest that is a link resolving outside the bound is never read: the crate is its own root.
#[test]
fn cargo_a_manifest_linked_outside_the_bound_is_not_read() {
    let t = Tree::default()
        .file("/out/Cargo.toml", "[workspace]\n")
        .file("/ws/Cargo.toml", WS)
        .file("/ws/c/src/lib.rs", "")
        .link("/ws/c/Cargo.toml", "/out/Cargo.toml");
    assert_eq!(
        root(&t, "rust-analyzer", "/ws/c/src/lib.rs", &["/ws"]),
        at("/ws/c", "Cargo.toml")
    );
    assert_eq!(t.reads.get(), 0, "the outside manifest was not read");
}

/// `package.workspace` climbing out of the bound lexically is refused before anything is resolved.
#[test]
fn cargo_package_workspace_out_of_the_bound_is_not_resolved() {
    let t = Tree::default()
        .file("/top/Cargo.toml", "[workspace]\n")
        .file(
            "/r/a/Cargo.toml",
            "[package]\nname = \"x\"\nworkspace = \"../../top\"\n",
        )
        .file("/r/a/src/lib.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/r/a/src/lib.rs", &["/r"]),
        at("/r/a", "Cargo.toml")
    );
    assert_eq!(t.reads.get(), 1, "only the crate's own manifest was read");
}

/// `lexical` drops `.` and takes `..` back without touching the filesystem; a `..` past the start stays.
#[test]
fn lexical_takes_dot_dot_back() {
    assert_eq!(lexical(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
    assert_eq!(lexical(Path::new("a/../../b")), Path::new("../b"));
    assert_eq!(lexical(Path::new("./vendor/")), Path::new("vendor"));
    assert_eq!(lexical(Path::new("/a/b/../../..")), Path::new("/"));
    assert_eq!(lexical(Path::new("a/../../../b")), Path::new("../../b"));
}

/// The local probe never blocks on a FIFO named `Cargo.toml`: the open does not wait for a writer and the
/// type is checked on the descriptor (#1920's reader).
#[cfg(unix)]
#[test]
fn the_local_probe_never_reads_a_fifo() {
    let dir = crate::TestDir::new("lsp-roots-fifo");
    let fifo = dir.join("Cargo.toml");
    let c = std::ffi::CString::new(fifo.to_str().expect("utf-8 path")).expect("no NUL");
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(LocalProbe.exists(&dir, "Cargo.toml"));
    assert_eq!(LocalProbe.read_small(&fifo, MANIFEST_CAP), None);
    let file = dir.join("src/lib.rs");
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("mkdir");
    std::fs::write(&file, "").expect("write");
    let found =
        detect_root("rust-analyzer", &file, &[dir.to_path_buf()], &LocalProbe).expect("a root");
    let canon = std::fs::canonicalize(&*dir).expect("canonical");
    assert_eq!(
        found.root.path(),
        canon,
        "an unreadable manifest gives the crate"
    );
}

/// Cargo: no manifest between the file and the bound falls through to the next group.
#[test]
fn cargo_without_a_manifest_goes_to_the_next_group() {
    let t = Tree::default()
        .file("/r/rust-project.json", "{}")
        .file("/r/src/x.rs", "");
    assert_eq!(
        root(&t, "rust-analyzer", "/r/src/x.rs", &["/r"]),
        at("/r", "rust-project.json")
    );
    assert_eq!(t.reads.get(), 0, "nothing was read");
}

/// The local probe: `exists` sees a directory and a file, `read_small` refuses a file over the cap and a
/// directory.
#[test]
fn the_local_probe_reads_small_files_only() {
    let dir = crate::TestDir::new("lsp-roots-probe");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join("Cargo.toml"), "12345").unwrap();
    let p = LocalProbe;
    assert!(p.exists(&dir, ".git") && p.exists(&dir, "Cargo.toml"));
    assert!(!p.exists(&dir, "go.mod"));
    assert_eq!(
        p.read_small(&dir.join("Cargo.toml"), 5).as_deref(),
        Some(&b"12345"[..])
    );
    assert_eq!(p.read_small(&dir.join("Cargo.toml"), 4), None);
    assert_eq!(p.read_small(&dir.join(".git"), 4), None);
}

/// A folder's LSP form: its URI and its directory's name.
#[cfg(unix)]
#[test]
fn a_folder_is_its_uri_and_name() {
    let f = Folder::new(PathBuf::from("/w/my proj"));
    assert_eq!(
        f.json(),
        json!({"uri": "file:///w/my%20proj", "name": "my proj"})
    );
}
