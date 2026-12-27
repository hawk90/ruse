//! RFC-0048 R3: the planner over a faked file system (U), and the coordinator's decline over a temp dir
//! (H): every edit with a resource operation is declined (slice 1), naming the change that fails, and
//! nothing on disk changes.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde_json::json;

use super::{Buf, Cause, Entry, FsProbe, Planner, Refusal, DIR_DELETE_CAP};
use crate::lsp::libraries::Protected;
use crate::lsp::protocol::{Change, EditTarget};

/// One entry of the faked tree.
#[derive(Clone, Debug)]
enum E {
    /// A file with its inode (two names with one inode are hard links).
    File(u64),
    Dir,
    Link(PathBuf),
}

/// A faked file system: absolute paths to entries (`/` is implicit). `fold`: names compare ignoring case
/// and Unicode normalization, and canonicalization returns the stored name (APFS); with `keep_query`
/// too, canonicalization keeps the name as queried (glibc `realpath` on a Linux casefold directory).
/// `unlisted`: entries `lstat` finds but no listing shows.
#[derive(Default)]
struct Fake {
    entries: BTreeMap<PathBuf, E>,
    fold: bool,
    keep_query: bool,
    unlisted: Vec<PathBuf>,
}

fn key(fold: bool, p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if fold {
        s.replace("e\u{301}", "é").to_lowercase()
    } else {
        s
    }
}

impl Fake {
    fn new(entries: &[(&str, E)]) -> Fake {
        let mut f = Fake::default();
        for (p, e) in entries {
            f.add(p, e.clone());
        }
        f
    }

    /// Add `p` and its missing parent directories.
    fn add(&mut self, p: &str, e: E) {
        let p = PathBuf::from(p);
        for anc in p.ancestors().skip(1) {
            if anc != Path::new("/") {
                self.entries.entry(anc.to_path_buf()).or_insert(E::Dir);
            }
        }
        self.entries.insert(p, e);
    }

    fn find(&self, p: &Path) -> Option<(&PathBuf, &E)> {
        if !self.fold {
            return self.entries.get_key_value(p);
        }
        let k = key(true, p);
        self.entries.iter().find(|(q, _)| key(true, q) == k)
    }

    /// The canonical path: every component resolved, links followed, each name as stored.
    fn resolve(&self, p: &Path, depth: usize) -> Option<PathBuf> {
        self.resolve_as(p, depth, false)
    }

    /// `resolve`; `keep`: a name not from a link keeps the spelling queried.
    fn resolve_as(&self, p: &Path, depth: usize, keep: bool) -> Option<PathBuf> {
        if depth > 8 {
            return None;
        }
        let mut cur = PathBuf::from("/");
        for c in p.components() {
            match c {
                Component::RootDir => cur = PathBuf::from("/"),
                Component::ParentDir => {
                    cur.pop();
                }
                Component::Normal(n) => {
                    let (k, e) = self.find(&cur.join(n))?;
                    cur = match e {
                        E::Link(t) => self.resolve_as(t, depth + 1, keep)?,
                        _ if keep => cur.join(n),
                        _ => k.clone(),
                    };
                }
                _ => return None,
            }
        }
        Some(cur)
    }
}

impl FsProbe for Fake {
    fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
        if !path.is_absolute() {
            return None;
        }
        self.resolve_as(path, 0, self.keep_query)
    }

    fn entry(&self, path: &Path) -> Option<Entry> {
        if path == Path::new("/") {
            return Some(Entry::Dir);
        }
        let dir = self.resolve(path.parent()?, 0)?;
        Some(match self.find(&dir.join(path.file_name()?))?.1 {
            E::File(_) => Entry::File,
            E::Dir => Entry::Dir,
            E::Link(_) => Entry::Link,
        })
    }

    /// As `lstat` would: the final component is not followed; a file is known by its inode, anything else
    /// by its stored path.
    fn same_file(&self, a: &Path, b: &Path) -> bool {
        let id = |p: &Path| {
            let dir = self.resolve(p.parent()?, 0)?;
            let (k, e) = self.find(&dir.join(p.file_name()?))?;
            Some(match e {
                E::File(i) => Err(*i),
                _ => Ok(k.clone()),
            })
        };
        id(a).is_some() && id(a) == id(b)
    }

    fn list_dir(&self, dir: &Path, cap: usize) -> Option<Vec<OsString>> {
        let dir = self.resolve(dir, 0)?;
        Some(
            self.entries
                .keys()
                .filter(|p| p.parent() == Some(dir.as_path()) && !self.unlisted.contains(p))
                .filter_map(|p| p.file_name().map(ToOwned::to_owned))
                .take(cap + 1)
                .collect(),
        )
    }
}

fn uri(p: &str) -> String {
    format!("file://{p}")
}

fn text(p: &str, version: Option<i64>) -> Change {
    let target = EditTarget {
        uri: uri(p),
        version,
    };
    Change::Text((target, vec![((0, 0), (0, 0), "x".to_string())]))
}

fn create(p: &str, overwrite: bool, ignore_if_exists: bool) -> Change {
    Change::Create {
        uri: uri(p),
        overwrite,
        ignore_if_exists,
    }
}

fn rename(old: &str, new: &str, overwrite: bool, ignore_if_exists: bool) -> Change {
    Change::Rename {
        old: uri(old),
        new: uri(new),
        overwrite,
        ignore_if_exists,
    }
}

fn delete(p: &str, recursive: bool, ignore_if_not_exists: bool) -> Change {
    Change::Delete {
        uri: uri(p),
        recursive,
        ignore_if_not_exists,
    }
}

fn buf(p: &str, modified: bool) -> Buf {
    Buf {
        loc: PathBuf::from(p),
        modified,
    }
}

/// A planner over `fs` with the trusted root `/ws` (and `/ws/inner`), the protected location
/// `/ws/.cargo/registry` (a trusted `~`), every version fresh unless it is 99.
fn plan_with(fs: &Fake, changes: &[Change], bufs: Vec<Buf>) -> Result<Vec<String>, Refusal> {
    let protected = Protected::of(vec![PathBuf::from("/ws/.cargo/registry")]);
    let fresh = |_: &Path, v: i64| v != 99;
    let planner = Planner {
        probe: fs,
        roots: vec![PathBuf::from("/ws"), PathBuf::from("/ws/inner")],
        protected: &protected,
        cwd: Path::new("/ws"),
        fresh: &fresh,
    };
    planner.plan(changes, bufs)
}

/// The cause and index of the first refusal, or `None` when the plan passes.
fn refused(fs: &Fake, changes: &[Change], bufs: Vec<Buf>) -> Option<(usize, Cause)> {
    plan_with(fs, changes, bufs)
        .err()
        .map(|r| (r.index, r.cause))
}

fn tree() -> Fake {
    Fake::new(&[
        ("/ws/src/lib.rs", E::File(1)),
        ("/ws/src/foo.rs", E::File(2)),
        ("/ws/src/link.rs", E::Link(PathBuf::from("/out/x.rs"))),
        ("/ws/out", E::Link(PathBuf::from("/out"))),
        ("/ws/inner/a.rs", E::File(3)),
        ("/ws/.cargo/registry/src/x/src/lib.rs", E::File(4)),
        ("/ws/d/a.rs", E::File(5)),
        ("/ws/d/e/b.rs", E::File(6)),
        ("/ws/empty", E::Dir),
        ("/out/x.rs", E::File(7)),
    ])
}

/// R3's create rows, the parent walk (`missing/mod.rs` with `missing/` absent) and a text change after
/// the create.
#[test]
fn create_rows() {
    let fs = tree();
    let ok = |c: &[Change]| plan_with(&fs, c, Vec::new());
    assert_eq!(
        ok(&[create("/ws/src/missing.rs", false, false)]),
        Ok(vec!["create src/missing.rs".to_string()])
    );
    assert!(ok(&[
        create("/ws/src/missing/mod.rs", false, false),
        text("/ws/src/missing/mod.rs", None)
    ])
    .is_ok());
    let r = |c: Change| refused(&fs, &[c], Vec::new());
    assert_eq!(
        r(create("/ws/src/foo.rs", false, false)),
        Some((0, Cause::Exists)),
        "the spec gives no default: declined, not truncated"
    );
    assert_eq!(r(create("/ws/src/foo.rs", false, true)), None, "no-op");
    assert_eq!(r(create("/ws/src/foo.rs", true, false)), None, "overwrite");
    assert_eq!(
        r(create("/ws/src/foo.rs", true, true)),
        None,
        "overwrite wins"
    );
    assert_eq!(r(create("/ws/d", true, false)), Some((0, Cause::IsDir)));
    assert_eq!(
        r(create("/ws/src/lib.rs/x.rs", false, false)),
        Some((0, Cause::ParentNotDir))
    );
    // An overwrite of a file held by a modified buffer; a create on an unwritten buffer's path.
    assert_eq!(
        refused(
            &fs,
            &[create("/ws/src/foo.rs", true, false)],
            vec![buf("/ws/src/foo.rs", true)]
        ),
        Some((0, Cause::Modified))
    );
    assert_eq!(
        refused(
            &fs,
            &[create("/ws/src/foo.rs", true, false)],
            vec![buf("/ws/src/foo.rs", false)]
        ),
        None,
        "a clean buffer follows the overwrite row"
    );
    assert_eq!(
        refused(
            &fs,
            &[create("/ws/src/new.rs", false, false)],
            vec![buf("/ws/src/new.rs", false)]
        ),
        Some((0, Cause::Unwritten))
    );
}

/// R3.1-R3.5: not local, `..` under a missing directory, outside, a root or its ancestor, a protected
/// location under a trusted root (a new file under a missing directory of a registry crate included), a
/// symbolic-link endpoint, and a link in a parent leading outside.
#[test]
fn path_checks() {
    let fs = tree();
    let r = |c: Change| refused(&fs, &[c], Vec::new());
    assert_eq!(
        r(Change::Create {
            uri: "untitled:x".into(),
            overwrite: false,
            ignore_if_exists: false
        }),
        Some((0, Cause::NotLocal))
    );
    assert_eq!(
        r(create("/ws/missing/../../etc/x", false, false)),
        Some((0, Cause::NotPlain))
    );
    assert_eq!(
        r(create("/ws/src/../../etc/x", false, false)),
        Some((0, Cause::Outside)),
        "an existing `..` resolves, outside"
    );
    assert_eq!(
        r(create("/elsewhere/x.rs", false, false)),
        Some((0, Cause::Outside))
    );
    assert_eq!(
        r(delete("/ws/inner", true, false)),
        Some((0, Cause::Root)),
        "a root"
    );
    assert_eq!(
        r(delete("/ws", true, false)),
        Some((0, Cause::Root)),
        "not strictly inside"
    );
    assert_eq!(
        r(delete("/", true, false)),
        Some((0, Cause::NotPlain)),
        "no final name"
    );
    assert_eq!(
        r(rename("/ws/inner", "/ws/moved", false, false)),
        Some((0, Cause::Root))
    );
    assert_eq!(
        r(create(
            "/ws/.cargo/registry/src/x/newdir/f.rs",
            false,
            false
        )),
        Some((0, Cause::Protected)),
        "the `holds` fail-open"
    );
    assert_eq!(
        r(delete("/ws/.cargo", true, false)),
        Some((0, Cause::Protected)),
        "a directory holding a location"
    );
    assert_eq!(
        r(rename("/ws/.cargo", "/ws/c2", false, false)),
        Some((0, Cause::Protected)),
        "moving one"
    );
    assert_eq!(
        r(text("/ws/.cargo/registry/src/x/src/lib.rs", None)),
        Some((0, Cause::Protected))
    );
    assert_eq!(
        r(delete("/ws/src/link.rs", false, false)),
        Some((0, Cause::Link))
    );
    assert_eq!(
        r(rename("/ws/src/link.rs", "/ws/src/l2.rs", false, false)),
        Some((0, Cause::Link))
    );
    assert_eq!(
        r(create("/ws/src/link.rs", true, false)),
        Some((0, Cause::Link))
    );
    assert_eq!(r(delete("/ws/out", true, false)), Some((0, Cause::Link)));
    assert_eq!(
        r(create("/ws/out/new.rs", false, false)),
        Some((0, Cause::Outside)),
        "a link in a parent is followed, and leads outside"
    );
    assert_eq!(
        r(rename("/ws/src/foo.rs", "/ws/out/foo.rs", false, false)),
        Some((0, Cause::Outside))
    );
}

/// R3's rename rows, a rename target held by a modified or unwritten buffer, and a moved buffer keeping
/// its state.
#[test]
fn rename_rows() {
    let fs = tree();
    let r = |c: Change, bufs| refused(&fs, &[c], bufs);
    assert_eq!(
        plan_with(
            &fs,
            &[rename("/ws/src/foo.rs", "/ws/src/bar.rs", false, false)],
            Vec::new()
        ),
        Ok(vec!["rename src/foo.rs → src/bar.rs".to_string()])
    );
    assert_eq!(
        r(
            rename("/ws/src/foo.rs", "/ws/src/sub/bar.rs", false, false),
            Vec::new()
        ),
        None,
        "parents too"
    );
    assert_eq!(
        r(
            rename("/ws/src/foo.rs", "/ws/src/lib.rs", false, false),
            Vec::new()
        ),
        Some((0, Cause::Exists))
    );
    assert_eq!(
        r(
            rename("/ws/src/foo.rs", "/ws/src/lib.rs", false, true),
            Vec::new()
        ),
        None,
        "ignoreIfExists: no-op"
    );
    assert_eq!(
        r(
            rename("/ws/src/foo.rs", "/ws/src/lib.rs", true, false),
            Vec::new()
        ),
        None
    );
    assert_eq!(
        r(
            rename("/ws/src/foo.rs", "/ws/src/lib.rs", true, false),
            vec![buf("/ws/src/lib.rs", true)]
        ),
        Some((0, Cause::Modified))
    );
    assert_eq!(
        r(
            rename("/ws/src/foo.rs", "/ws/src/new.rs", false, false),
            vec![buf("/ws/src/new.rs", false)]
        ),
        Some((0, Cause::Unwritten))
    );
    assert_eq!(
        r(
            rename("/ws/src/gone.rs", "/ws/src/x.rs", false, false),
            Vec::new()
        ),
        Some((0, Cause::Missing))
    );
    assert_eq!(
        r(rename("/ws/d", "/ws/d/e/d", false, false), Vec::new()),
        Some((0, Cause::IntoItself))
    );
    assert_eq!(
        r(rename("/ws/d", "/ws/src/lib.rs", true, false), Vec::new()),
        Some((0, Cause::KindMismatch))
    );
    assert_eq!(
        r(rename("/ws/src", "/ws/d", true, false), Vec::new()),
        Some((0, Cause::NotEmpty))
    );
    assert_eq!(
        r(rename("/ws/src", "/ws/empty", true, false), Vec::new()),
        None,
        "over an empty directory"
    );
    // A modified buffer under a renamed directory moves with it: deleting it at its new path declines.
    assert_eq!(
        r(Change::Invalid { kind: "x".into() }, Vec::new()),
        Some((0, Cause::Invalid))
    );
    assert_eq!(
        refused(
            &fs,
            &[
                rename("/ws/d", "/ws/moved", false, false),
                delete("/ws/moved/a.rs", false, false)
            ],
            vec![buf("/ws/d/a.rs", true)]
        ),
        Some((1, Cause::Modified))
    );
}

/// R10: a case-only rename (and, on APFS, an NFC/NFD one) of the same file is not a conflict; a hard
/// link (the same inode under another name) is an existing target.
#[test]
fn case_only_renames_and_hard_links() {
    let mut fs = Fake::new(&[
        ("/ws/foo.rs", E::File(1)),
        ("/ws/caf\u{e9}.rs", E::File(2)),
        ("/ws/link-a.rs", E::File(3)),
        ("/ws/link-b.rs", E::File(3)),
    ]);
    fs.fold = true;
    assert_eq!(
        refused(
            &fs,
            &[rename("/ws/foo.rs", "/ws/Foo.rs", false, false)],
            Vec::new()
        ),
        None,
        "case only"
    );
    assert_eq!(
        refused(
            &fs,
            &[
                rename("/ws/caf\u{e9}.rs", "/ws/cafe\u{301}.rs", false, false),
                text("/ws/cafe\u{301}.rs", None)
            ],
            vec![buf("/ws/caf\u{e9}.rs", false)]
        ),
        None,
        "NFC to NFD"
    );
    assert_eq!(
        refused(
            &fs,
            &[rename("/ws/link-a.rs", "/ws/link-b.rs", false, false)],
            Vec::new()
        ),
        Some((0, Cause::Exists)),
        "a hard link"
    );
    // On a case-sensitive file system `Foo.rs` is another file.
    let fs = Fake::new(&[("/ws/foo.rs", E::File(1)), ("/ws/Foo.rs", E::File(2))]);
    assert_eq!(
        refused(
            &fs,
            &[rename("/ws/foo.rs", "/ws/Foo.rs", false, false)],
            Vec::new()
        ),
        Some((0, Cause::Exists))
    );
}

/// R3's delete rows: a modified buffer is never deleted, a directory needs `recursive` when not empty,
/// any modified buffer under it declines, the cap; and the overlay counts what earlier changes put there.
#[test]
fn delete_rows() {
    let fs = tree();
    let r = |c: &[Change], bufs| refused(&fs, c, bufs);
    assert_eq!(
        r(&[delete("/ws/src/gone.rs", false, true)], Vec::new()),
        None
    );
    assert_eq!(
        r(&[delete("/ws/src/gone.rs", false, false)], Vec::new()),
        Some((0, Cause::Missing))
    );
    assert_eq!(
        r(&[delete("/ws/src/foo.rs", false, false)], Vec::new()),
        None
    );
    assert_eq!(
        r(
            &[delete("/ws/src/foo.rs", false, false)],
            vec![buf("/ws/src/foo.rs", true)]
        ),
        Some((0, Cause::Modified))
    );
    assert_eq!(
        r(&[delete("/ws/d", false, false)], Vec::new()),
        Some((0, Cause::NotEmpty))
    );
    assert_eq!(r(&[delete("/ws/d", true, false)], Vec::new()), None);
    assert_eq!(r(&[delete("/ws/empty", false, false)], Vec::new()), None);
    assert_eq!(
        r(
            &[delete("/ws/d", true, false)],
            vec![buf("/ws/d/e/b.rs", true)]
        ),
        Some((0, Cause::Modified)),
        "a modified buffer under the directory"
    );
    assert_eq!(
        r(
            &[
                create("/ws/empty/x.rs", false, false),
                delete("/ws/empty", false, false)
            ],
            Vec::new()
        ),
        Some((1, Cause::NotEmpty)),
        "what an earlier change created counts"
    );
    assert_eq!(
        r(
            &[
                rename("/ws/d/a.rs", "/ws/a.rs", false, false),
                rename("/ws/d/e/b.rs", "/ws/b.rs", false, false),
                delete("/ws/d/e", false, false),
                delete("/ws/d", false, false)
            ],
            Vec::new()
        ),
        None,
        "emptied by earlier changes"
    );
    // A delete after a text change of the same path in the same edit: its buffer is modified then.
    assert_eq!(
        r(
            &[
                text("/ws/src/foo.rs", None),
                delete("/ws/src/foo.rs", false, false)
            ],
            vec![buf("/ws/src/foo.rs", false)]
        ),
        Some((1, Cause::Modified))
    );
    assert_eq!(
        r(
            &[
                text("/ws/src/foo.rs", None),
                delete("/ws/src/foo.rs", false, false)
            ],
            Vec::new()
        ),
        Some((1, Cause::Modified)),
        "the text change opens it"
    );
    // The cap.
    let mut big = Fake::default();
    for i in 0..=DIR_DELETE_CAP {
        big.add(&format!("/ws/big/f{i}"), E::File(i as u64));
    }
    assert_eq!(
        refused(&big, &[delete("/ws/big", true, false)], Vec::new()),
        Some((0, Cause::TooMany))
    );
    big.entries.remove(Path::new("/ws/big/f0"));
    assert_eq!(
        refused(&big, &[delete("/ws/big", true, false)], Vec::new()),
        None
    );
}

/// A text change after a create, after a rename (the new URI; the old one no longer exists), after a
/// delete; one at a version the document no longer has; an unknown kind; the reason names the index.
#[test]
fn text_changes_against_the_overlay() {
    let fs = tree();
    let r = |c: &[Change]| refused(&fs, c, Vec::new());
    assert_eq!(
        r(&[create("/ws/n.rs", false, false), text("/ws/n.rs", None)]),
        None
    );
    assert_eq!(
        r(&[
            rename("/ws/src/foo.rs", "/ws/src/bar.rs", false, false),
            text("/ws/src/bar.rs", None)
        ]),
        None
    );
    assert_eq!(
        r(&[
            rename("/ws/src/foo.rs", "/ws/src/bar.rs", false, false),
            text("/ws/src/foo.rs", None)
        ]),
        Some((1, Cause::WillNotExist))
    );
    assert_eq!(
        r(&[
            delete("/ws/src/foo.rs", false, false),
            text("/ws/src/foo.rs", None)
        ]),
        Some((1, Cause::WillNotExist))
    );
    assert_eq!(
        r(&[text("/ws/src/never.rs", None)]),
        Some((0, Cause::WillNotExist))
    );
    assert_eq!(
        refused(
            &fs,
            &[text("/ws/src/never.rs", None)],
            vec![buf("/ws/src/never.rs", false)]
        ),
        None,
        "an unwritten buffer takes text"
    );
    assert_eq!(
        r(&[text("/ws/src/lib.rs", Some(99))]),
        Some((0, Cause::Stale))
    );
    assert_eq!(r(&[text("/ws/d", None)]), Some((0, Cause::IsDir)));
    // rust-analyzer's measured module rename, and the mixed edit whose second change fails.
    assert_eq!(
        plan_with(
            &fs,
            &[
                text("/ws/src/lib.rs", Some(1)),
                rename("/ws/src/foo.rs", "/ws/src/bar.rs", false, false)
            ],
            Vec::new()
        ),
        Ok(vec!["rename src/foo.rs → src/bar.rs".to_string()])
    );
    let err = plan_with(
        &fs,
        &[
            create("/ws/src/ok.rs", false, false),
            rename("/ws/src/foo.rs", "/elsewhere/foo.rs", false, false),
            Change::Invalid {
                kind: "chmod".into(),
            },
        ],
        Vec::new(),
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "change 1 (rename src/foo.rs → /elsewhere/foo.rs) is outside the trusted workspace"
    );
    assert_eq!(
        r(&[
            create("/ws/src/ok.rs", false, false),
            Change::Invalid {
                kind: "chmod".into()
            }
        ]),
        Some((1, Cause::Invalid))
    );
}

/// Review H1: a directory renamed earlier in the edit does not hide a symbolic link inside it. A path
/// under the new name is placed by plain names (the new name is not on disk yet), so the link the backing
/// path passes through must be refused by the view, as the disk placement refuses it without the rename;
/// chained renames too. A directory deleted earlier is placed by the disk, which still follows the link.
#[test]
fn a_link_inside_a_directory_moved_earlier_is_still_refused() {
    let fs = Fake::new(&[
        ("/ws/a/link", E::Link(PathBuf::from("/out"))),
        ("/ws/a/f.rs", E::File(1)),
        ("/out/x.rs", E::File(2)),
    ]);
    let mv = || rename("/ws/a", "/ws/b", false, false);
    for second in [
        create("/ws/b/link/x.rs", true, false),
        create("/ws/b/link/x.rs", false, false),
        delete("/ws/b/link/x.rs", false, false),
        rename("/ws/b/link/x.rs", "/ws/y.rs", false, false),
        text("/ws/b/link/x.rs", None),
        text("/ws/b/link", None),
        delete("/ws/b/link", true, false),
    ] {
        assert_eq!(
            refused(&fs, &[mv(), second.clone()], Vec::new()),
            Some((1, Cause::Link)),
            "{second:?}"
        );
    }
    assert_eq!(
        refused(&fs, &[create("/ws/a/link/x.rs", true, false)], Vec::new()),
        Some((0, Cause::Outside)),
        "without the rename"
    );
    assert_eq!(
        refused(
            &fs,
            &[
                mv(),
                rename("/ws/b", "/ws/c", false, false),
                create("/ws/c/link/x.rs", true, false)
            ],
            Vec::new()
        ),
        Some((2, Cause::Link)),
        "chained renames"
    );
    assert_eq!(
        refused(&fs, &[mv(), text("/ws/b/f.rs", None)], Vec::new()),
        None,
        "a plain file of the moved directory"
    );
    assert_eq!(
        refused(
            &fs,
            &[
                delete("/ws/a", true, false),
                create("/ws/a/link/x.rs", false, false)
            ],
            Vec::new()
        ),
        Some((1, Cause::Outside)),
        "deleted earlier: placed by the disk"
    );
    assert_eq!(
        refused(
            &fs,
            &[create("/ws/n/f.rs", false, false), text("/ws/n/f.rs", None)],
            Vec::new()
        ),
        None,
        "a directory created earlier has no disk behind it"
    );
}

/// Review rounds 2-4 (H1 through spelling): a missing ancestor beside a directory an earlier change
/// creates or moves is declined, whatever the spelling, since on some file system it might be that
/// directory (and a link inside a moved one would be followed unseen): another case, another Unicode
/// normalization (`é`, Hangul jamo, kana voicing), characters APFS takes for ASCII ones (`≠` and `=` +
/// U+0338, the Kelvin sign, long s, U+037E, U+1FEF), a moved directory inside a created one. The rule
/// folds no name, so it is the same on a case-sensitive and a folding (faked) volume. Two new sibling
/// directories in one edit decline too (the accepted over-decline); new files, an ordinary refactor and
/// the exact spelling plan.
#[test]
fn a_new_directory_beside_a_planned_one_is_refused() {
    let pairs: &[(&str, &str)] = &[
        ("B", "b"),
        ("caf\u{e9}", "cafe\u{301}"),
        ("\u{ac00}", "\u{1100}\u{1161}"),
        ("\u{1100}\u{1161}", "\u{ac00}"),
        ("\u{304c}", "\u{304b}\u{3099}"),
        ("\u{2260}", "=\u{338}"),
        ("\u{212a}", "k"),
        ("\u{17f}", "s"),
        ("\u{37e}", ";"),
        ("\u{1fef}", "`"),
    ];
    let conflict = Some((1, Cause::CaseConflict));
    for fold in [false, true] {
        let mut fs = Fake::new(&[
            ("/ws/a/link", E::Link(PathBuf::from("/out"))),
            ("/ws/a/f.rs", E::File(1)),
            ("/ws/\u{d30c}\u{c77c}.rs", E::File(3)),
            ("/ws/\u{ad6c}\u{c870}.rs", E::File(4)),
            ("/out/x.rs", E::File(2)),
        ]);
        fs.fold = fold;
        let r = |c: &[Change]| refused(&fs, c, Vec::new());
        for (from, to) in pairs {
            for overwrite in [false, true] {
                let moved = vec![
                    rename("/ws/a", &format!("/ws/{from}"), false, false),
                    create(&format!("/ws/{to}/link/x.rs"), overwrite, false),
                ];
                assert_eq!(r(&moved), conflict, "fold {fold}: {from:?} / {to:?}");
                // A moved directory inside a created one.
                let nested = vec![
                    create(&format!("/ws/{from}/x.rs"), false, false),
                    rename("/ws/a", &format!("/ws/{from}/a"), false, false),
                    create(&format!("/ws/{to}/a/link/x.rs"), overwrite, false),
                ];
                assert_eq!(
                    r(&nested),
                    Some((2, Cause::CaseConflict)),
                    "fold {fold}: nested {from:?} / {to:?}"
                );
            }
            assert_eq!(
                r(&[
                    rename("/ws/a", &format!("/ws/{from}"), false, false),
                    text(&format!("/ws/{to}/f.rs"), None)
                ]),
                conflict,
                "fold {fold}: text {from:?} / {to:?}"
            );
        }
        // Two new sibling directories: declined (the over-decline).
        assert_eq!(
            r(&[
                create("/ws/\u{ac00}/a.rs", false, false),
                create("/ws/\u{b098}/a.rs", false, false)
            ]),
            conflict
        );
        assert_eq!(
            r(&[
                create("/ws/d1/x.rs", false, false),
                create("/ws/d2/x.rs", false, false)
            ]),
            conflict,
            "ASCII names too"
        );
        assert_eq!(
            r(&[
                rename("/ws/a", "/ws/b", false, false),
                create("/ws/c/x.rs", false, false)
            ]),
            conflict,
            "a moved directory and a new one beside it"
        );
        // Plans: new files, an ordinary refactor, the exact spelling, a directory beside nothing planned.
        assert_eq!(
            r(&[
                create("/ws/\u{d14c}\u{c2a4}\u{d2b8}.rs", false, false),
                create("/ws/\u{c2e4}\u{d5d8}\u{c6a9}.rs", false, false)
            ]),
            None
        );
        assert_eq!(
            r(&[
                rename(
                    "/ws/\u{d30c}\u{c77c}.rs",
                    "/ws/\u{baa8}\u{b4c8}.rs",
                    false,
                    false
                ),
                text("/ws/\u{ad6c}\u{c870}.rs", None)
            ]),
            None,
            "an ordinary refactor"
        );
        assert_eq!(
            r(&[
                rename("/ws/a", "/ws/B", false, false),
                text("/ws/B/f.rs", None)
            ]),
            None,
            "the exact spelling"
        );
        assert_eq!(
            r(&[
                create("/ws/New.rs", false, false),
                create("/ws/new/a.rs", false, false)
            ]),
            None,
            "a planned file is no directory"
        );
        assert_eq!(
            r(&[
                rename("/ws/a", "/ws/B", false, false),
                create("/ws/B/new/x.rs", false, false)
            ]),
            None,
            "inside the moved directory, beside nothing planned"
        );
    }
}

/// Review rounds 5 and 6: a component found through a moved directory's backing is respelled as its
/// directory lists it, so a directory moved under it is found whatever spelling the server sends (`B/SUB/c`
/// for `B/sub/c` on a folding volume, an NFD name for an NFC one), and a link inside is refused; one
/// planned under it is keyed by the real name. The exact spelling behaves as before. Both models of a
/// folding volume: `canonicalize` returns the stored name (APFS) or keeps the queried one (Linux casefold).
#[test]
fn a_component_found_through_a_moved_directory_takes_its_disk_spelling() {
    for keep_query in [false, true] {
        let mut fs = Fake::new(&[
            ("/ws/a/sub/f.rs", E::File(1)),
            ("/ws/a/caf\u{e9}/g.rs", E::File(2)),
            ("/ws/c/link", E::Link(PathBuf::from("/out"))),
            ("/out/x.rs", E::File(3)),
        ]);
        fs.fold = true;
        fs.keep_query = keep_query;
        moved_directory_spelling_rows(&fs, keep_query);
    }
}

fn moved_directory_spelling_rows(fs: &Fake, keep_query: bool) {
    let r = |c: &[Change]| refused(fs, c, Vec::new());
    let link = Some((2, Cause::Link));
    let moves = |into: &str| {
        vec![
            rename("/ws/a", "/ws/B", false, false),
            rename("/ws/c", &format!("/ws/B/{into}/c"), false, false),
        ]
    };
    let with = |mut changes: Vec<Change>, last: Change| {
        changes.push(last);
        changes
    };
    for overwrite in [false, true] {
        assert_eq!(
            r(&with(
                moves("sub"),
                create("/ws/B/SUB/c/link/x.rs", overwrite, false)
            )),
            link,
            "keep_query {keep_query}: the repro, overwrite {overwrite}"
        );
        assert_eq!(
            r(&with(
                moves("SUB"),
                create("/ws/B/sub/c/link/x.rs", overwrite, false)
            )),
            link,
            "keep_query {keep_query}: moved in under another spelling, overwrite {overwrite}"
        );
        assert_eq!(
            r(&with(
                moves("caf\u{e9}"),
                create("/ws/B/cafe\u{301}/c/link/x.rs", overwrite, false)
            )),
            link,
            "keep_query {keep_query}: NFC / NFD, overwrite {overwrite}"
        );
        assert_eq!(
            r(&with(
                moves("sub"),
                create("/ws/B/sub/c/link/x.rs", overwrite, false)
            )),
            link,
            "keep_query {keep_query}: the exact spelling, as before"
        );
    }
    assert_eq!(
        r(&with(moves("sub"), text("/ws/B/SUB/c/link/x.rs", None))),
        link,
        "keep_query {keep_query}: text"
    );
    assert_eq!(
        r(&with(
            moves("sub"),
            create("/ws/B/sub/c/new.rs", false, false)
        )),
        None,
        "keep_query {keep_query}: the exact spelling, a plain file"
    );
    assert_eq!(
        r(&with(
            moves("sub"),
            create("/ws/B/SUB/c/new.rs", false, false)
        )),
        None,
        "keep_query {keep_query}: another spelling of a planned directory, a plain file"
    );
    assert_eq!(
        r(&with(moves("sub"), text("/ws/B/SUB/f.rs", None))),
        None,
        "keep_query {keep_query}: a file of the moved directory under another spelling"
    );
}

/// Review round 6: an entry `lstat` finds but its directory does not list under any name has no known
/// spelling, so a path through it is declined; listed, the same path plans.
#[test]
fn an_entry_found_but_not_listed_is_declined() {
    for keep_query in [false, true] {
        let mut fs = Fake::new(&[("/ws/a/sub/f.rs", E::File(1))]);
        fs.fold = true;
        fs.keep_query = keep_query;
        let changes = [
            rename("/ws/a", "/ws/B", false, false),
            create("/ws/B/SUB/new.rs", false, false),
        ];
        assert_eq!(
            refused(&fs, &changes, Vec::new()),
            None,
            "keep_query {keep_query}"
        );
        fs.unlisted.push(PathBuf::from("/ws/a/sub"));
        assert_eq!(
            refused(&fs, &changes, Vec::new()),
            Some((1, Cause::Unspelled)),
            "keep_query {keep_query}"
        );
        assert_eq!(
            refused(&fs, &[text("/ws/a/SUB/f.rs", None)], Vec::new()),
            Some((0, Cause::Unspelled)),
            "keep_query {keep_query}: text"
        );
    }
}

/// Review H2: a text change to a dangling symbolic link inside a root is refused, as today's per-entry
/// text path refuses it (`file_in_roots`, #1933); one through a link that resolves is judged by its target.
#[test]
fn a_text_change_to_a_dangling_link_is_refused() {
    let fs = Fake::new(&[
        ("/ws/dangling.rs", E::Link(PathBuf::from("/out/new.rs"))),
        ("/ws/in.rs", E::Link(PathBuf::from("/ws/real.rs"))),
        ("/ws/real.rs", E::File(1)),
        ("/ws/away.rs", E::Link(PathBuf::from("/out/x.rs"))),
        ("/out/x.rs", E::File(2)),
    ]);
    assert_eq!(
        refused(
            &fs,
            &[
                text("/ws/dangling.rs", None),
                create("/ws/n.rs", false, false)
            ],
            Vec::new()
        ),
        Some((0, Cause::Link))
    );
    assert_eq!(refused(&fs, &[text("/ws/in.rs", None)], Vec::new()), None);
    assert_eq!(
        refused(&fs, &[text("/ws/away.rs", None)], Vec::new()),
        Some((0, Cause::Outside))
    );
}

/// Review L1: a NUL (`%00`) in a name is not a plain name.
#[test]
fn a_nul_in_a_name_is_refused() {
    let fs = tree();
    for c in [
        create("/ws/src/a%00b.rs", false, false),
        text("/ws/src/a%00b.rs", None),
        rename("/ws/src/foo.rs", "/ws/src/a%00/b.rs", false, false),
    ] {
        assert_eq!(
            refused(
                &fs,
                std::slice::from_ref(&c),
                vec![buf("/ws/src/a\0b.rs", false)]
            ),
            Some((0, Cause::NotPlain)),
            "{c:?}"
        );
    }
}

/// Review L2: two hard links with non-UTF-8 names are an existing target, not a case-only rename (the
/// lowercased names were both `None`, hence equal).
#[cfg(unix)]
#[test]
fn hard_links_with_non_utf8_names_are_an_existing_target() {
    use std::os::unix::ffi::OsStrExt;
    let p = |b: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(b));
    let mut fs = Fake::new(&[("/ws/keep.rs", E::File(1))]);
    fs.entries.insert(p(b"/ws/\xff.rs"), E::File(7));
    fs.entries.insert(p(b"/ws/\xfe.rs"), E::File(7));
    let change = Change::Rename {
        old: crate::lsp::path_to_uri(&p(b"/ws/\xff.rs")),
        new: crate::lsp::path_to_uri(&p(b"/ws/\xfe.rs")),
        overwrite: false,
        ignore_if_exists: false,
    };
    assert_eq!(
        refused(&fs, &[change], Vec::new()),
        Some((0, Cause::Exists))
    );
}

// ---- H: the coordinator over a temp dir: declined, the reply names the change, nothing changes. ----

use ruse_core::{BytePos, TransactionOrigin, Workspace};

use crate::app::dispatch::{BufferFile, Files};
use crate::app::lsp_coordinator::LspCoordinator;
use crate::app::messages::Status;

fn file_at(files: &mut Files, id: ruse_core::DocumentId, path: &Path) {
    files.insert(
        id,
        BufferFile {
            path: path.to_path_buf(),
            fmt: Default::default(),
            read_only: false,
            reloads: 0,
            large: false,
            swapfile: true,
            load: crate::app::dispatch::next_load(),
        },
    );
}

/// Every file under `dir` with its bytes, to show nothing changed.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let mut names: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        for p in names {
            let meta = std::fs::symlink_metadata(&p).unwrap();
            if meta.is_dir() {
                stack.push(p.clone());
                out.push((p, None));
            } else {
                out.push((p.clone(), std::fs::read(&p).ok()));
            }
        }
    }
    out
}

/// The hostile cases on the real file system, each declined with the change's index in the reply and
/// the status, the tree (and what lies outside it) unchanged: `..` out of a missing directory, a
/// symbolic link out of the root, an existing target, a modified open buffer, a non-empty directory
/// without `recursive`, and a mixed edit whose second change fails after a first that would pass.
#[test]
fn hostile_edits_are_declined_and_touch_nothing() {
    let dir = crate::TestDir::new("lsp-2365-hostile");
    let cwd = dir.join("cwd");
    let outside = dir.join("outside");
    std::fs::create_dir_all(cwd.join("src/sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(cwd.join("src/a.rs"), "a\n").unwrap();
    std::fs::write(cwd.join("src/b.rs"), "b\n").unwrap();
    std::fs::write(cwd.join("src/sub/c.rs"), "c\n").unwrap();
    std::fs::write(outside.join("o.rs"), "o\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, cwd.join("escape")).unwrap();

    let mut ws = Workspace::new(&b"a\n"[..]);
    let a = ws.focused_buffer();
    let mut files = Files::new();
    file_at(&mut files, a, &cwd.join("src/a.rs"));
    let edited = vec![(BytePos(0), BytePos(0), "// ".to_string())];
    assert!(ws.apply_edits(&edited, TransactionOrigin::UserInput));
    let c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
    let before = (snapshot(&dir), ws.document(a).unwrap().bytes().to_vec());
    let u = |p: &Path| crate::lsp::path_to_uri(p);
    let ops = |c: Vec<serde_json::Value>| -> Vec<Change> {
        crate::lsp::protocol::parse_workspace_edit(&json!({ "documentChanges": c }).into())
    };
    let mut cases = vec![
        (
            ops(vec![json!({"kind": "create",
                "uri": format!("{}/missing/../../outside/new.rs", u(&cwd))})]),
            0,
            "names `.` or `..`",
        ),
        (
            ops(vec![
                json!({"kind": "rename", "oldUri": u(&cwd.join("src/a.rs")),
                "newUri": u(&cwd.join("src/b.rs"))}),
            ]),
            0,
            "meets an existing file",
        ),
        (
            ops(vec![
                json!({"kind": "delete", "uri": u(&cwd.join("src/a.rs"))}),
            ]),
            0,
            "a buffer with unsaved changes",
        ),
        (
            ops(vec![
                json!({"kind": "delete", "uri": u(&cwd.join("src/sub"))}),
            ]),
            0,
            "not empty without `recursive`",
        ),
        (
            ops(vec![
                json!({"kind": "create", "uri": u(&cwd.join("src/new.rs"))}),
                json!({"kind": "rename", "oldUri": u(&cwd.join("src/b.rs")),
                    "newUri": u(&outside.join("b.rs"))}),
            ]),
            1,
            "outside the trusted workspace",
        ),
    ];
    #[cfg(unix)]
    {
        cases.push((
            ops(vec![
                json!({"kind": "create", "uri": u(&cwd.join("escape/new.rs"))}),
            ]),
            0,
            "outside the trusted workspace",
        ));
        cases.push((
            ops(vec![
                json!({"kind": "delete", "uri": u(&cwd.join("escape")),
                "options": {"recursive": true}}),
            ]),
            0,
            "a symbolic link",
        ));
    }
    for (changes, index, cause) in cases {
        let mut status = Status::default();
        let reply = c.decline_resource_ops(&changes, &ws, &files, &mut status);
        assert_eq!(reply["applied"], json!(false), "{changes:?}");
        assert_eq!(
            reply["failedChange"],
            json!(index),
            "{changes:?}: {}",
            *reply
        );
        let reason = reply["failureReason"].as_str().unwrap();
        assert!(reason.starts_with(&format!("change {index} (")), "{reason}");
        assert!(reason.contains(cause), "{reason}");
        assert_eq!(
            status.text(),
            format!("declined a server edit: {reason}"),
            "{status}"
        );
        assert_eq!(status.code(), Some(crate::ui::codes::LSP_EDIT_REFUSED));
        assert_eq!(
            (snapshot(&dir), ws.document(a).unwrap().bytes().to_vec()),
            before,
            "nothing changed"
        );
    }
    // Every check passes: still declined (slice 1), naming what it would do, without `failedChange`.
    let mut status = Status::default();
    let changes = ops(vec![
        json!({"kind": "create", "uri": u(&cwd.join("src/missing/mod.rs"))}),
        json!({"kind": "rename", "oldUri": u(&cwd.join("src/b.rs")), "newUri": u(&cwd.join("src/bb.rs"))}),
    ]);
    let reply = c.decline_resource_ops(&changes, &ws, &files, &mut status);
    assert_eq!(
        reply,
        json!({"applied": false,
               "failureReason": "the edit creates, renames or deletes files, which this client does not apply"})
    );
    assert!(
        status
            .text()
            .ends_with("(create src/missing/mod.rs; rename src/b.rs → src/bb.rs)"),
        "{status}"
    );
    assert_eq!(snapshot(&dir), before.0, "nothing changed");
}

/// Review H2's audit: the same hostile text targets through today's per-entry text path
/// (`text_target_in` over the local file system) and the planner's text check, on the real file system, with a clean buffer on each
/// target so that existence alone does not decide: whatever the text path refuses, the planner refuses.
#[cfg(unix)]
#[test]
fn the_planner_refuses_every_text_target_the_text_path_refuses() {
    use super::super::workspace_edit::text_target_in;
    use super::LocalFs;
    let dir = crate::TestDir::new("lsp-2365-text-agree");
    let ws = dir.join("ws");
    let out = dir.join("out");
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(ws.join("a.rs"), "a").unwrap();
    std::fs::write(out.join("o.rs"), "o").unwrap();
    let link =
        |target: &Path, name: &str| std::os::unix::fs::symlink(target, ws.join(name)).unwrap();
    link(&out.join("new.rs"), "dangling.rs");
    link(&out.join("o.rs"), "away.rs");
    link(&ws.join("a.rs"), "in.rs");
    link(&out, "outdir");
    let c = LspCoordinator::new(ws.clone(), crate::config::trust::Trusted::test(true));
    let scope = c.edit_scope();
    let protected = Protected::default();
    let fresh = |_: &Path, _: i64| true;
    let planner = Planner {
        probe: &LocalFs,
        roots: vec![std::fs::canonicalize(&ws).unwrap()],
        protected: &protected,
        cwd: &ws,
        fresh: &fresh,
    };
    let u = |p: &Path| crate::lsp::path_to_uri(p);
    let targets = [
        (u(&ws.join("a.rs")), true),
        (u(&ws.join("new.rs")), true),
        (u(&ws.join("in.rs")), true),
        (u(&ws.join("sub/../a.rs")), true),
        (u(&ws.join("missing/x.rs")), false),
        (u(&ws.join("dangling.rs")), false),
        (u(&ws.join("away.rs")), false),
        (u(&ws.join("outdir/o.rs")), false),
        (u(&ws.join("outdir/new.rs")), false),
        (u(&ws.join("../out/o.rs")), false),
        (u(&out.join("o.rs")), false),
        ("untitled:a".to_string(), false),
    ];
    for (uri, allowed) in targets {
        let today = text_target_in(&uri, &scope, &LocalFs).is_ok();
        assert_eq!(today, allowed, "today's text path on {uri}");
        let bufs = crate::lsp::uri_to_path(&uri)
            .and_then(|p| crate::config::trust::PlacedPath::local(&p).ok())
            .map(|p| Buf {
                loc: p.as_path().to_path_buf(),
                modified: false,
            })
            .into_iter()
            .collect();
        let change = Change::Text((
            EditTarget {
                uri: uri.clone(),
                version: None,
            },
            vec![((0, 0), (0, 0), "x".to_string())],
        ));
        let planned = planner.plan(&[change], bufs);
        assert_eq!(
            planned.is_ok(),
            allowed,
            "the planner on {uri}: {planned:?}"
        );
    }
}
