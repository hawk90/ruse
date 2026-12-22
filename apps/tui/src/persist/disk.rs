//! External-change detection (RFC-0023 §8, design doc §5, #938): whether a file on disk still holds what
//! ruse last read from it or saved to it. A stat (size, modification time, inode, device) is the cheap
//! hint; when it differs, the file's bytes are hashed and compared, so a `touch` or an mtime that moved
//! without a change never counts. The modification time alone is never trusted.
//!
//! An unchanged stat is not trusted either while it is recent ([`Look`], #2542): a write in the same
//! timestamp tick as the stat, of the same length and in place, leaves the stat as it was, and so does a
//! write between a read and the stat taken after it. Such a stat makes the next look hash the bytes, until
//! one is taken [`RACY`] after the modification time (git's "racily clean" entries). Every check of a file
//! against what ruse holds goes through here: the buffers' files ([`check`]), the config layers
//! (`config::Stamp`) and the image files a document shows (`image_files`, #2548).

use std::fs;
use std::hash::Hasher;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The parts of a file's metadata that change when it is written or replaced.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stat {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    dev: u64,
}

fn stat_of(m: &fs::Metadata) -> Stat {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Stat {
        len: m.len(),
        modified: m.modified().ok(),
        #[cfg(unix)]
        ino: m.ino(),
        #[cfg(unix)]
        dev: m.dev(),
    }
}

/// How long after a file's modification time a stat of it still cannot vouch for its bytes: a write that
/// soon after may leave the same modification time. Filesystems keep it to a tick: HFS+ in whole seconds,
/// FAT in two (covered exactly), Linux from a coarse clock (a scheduler tick, while the field shows
/// nanoseconds).
///
/// The rule assumes the file's timestamps come from the same clock as [`SystemTime::now`]. A network
/// filesystem stamps with the server's clock: one ahead of this host's is covered by the future side of
/// [`Look::vouches_for`]; one behind it by more than `RACY` makes a fresh write look settled, and the
/// check degrades to plain stat equality (what it was before #2542).
pub const RACY: Duration = Duration::from_secs(2);

/// A stat of a path and when it was taken: what tells, without reading the file, that it was not written
/// since.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    stat: Option<Stat>,
    /// Taken before the stat, so a write after the stat is later than this.
    at: SystemTime,
}

impl Look {
    /// `path` as it is now, through a symbolic link.
    #[must_use]
    pub fn of(path: &Path) -> Look {
        Look::with_meta(path, SystemTime::now()).0
    }

    /// `path` through a symbolic link, with the metadata the stat read, for a caller that needs more of it
    /// (its type) without a second stat. `at` is the caller's clock read just before: an injected clock in
    /// a test (`image_files`), else [`SystemTime::now`].
    pub fn with_meta(path: &Path, at: SystemTime) -> (Look, std::io::Result<fs::Metadata>) {
        let meta = fs::metadata(path);
        let look = Look {
            stat: meta.as_ref().ok().map(stat_of),
            at,
        };
        (look, meta)
    }

    /// `path` as `probe` looks at it.
    #[must_use]
    pub fn by(path: &Path, probe: Probe) -> Look {
        probe.look(path)
    }

    /// `path` itself, a symbolic link not followed.
    #[must_use]
    pub fn of_entry(path: &Path) -> Look {
        let at = SystemTime::now();
        Look {
            stat: fs::symlink_metadata(path).ok().map(|m| stat_of(&m)),
            at,
        }
    }

    /// Whether the path existed.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.stat.is_some()
    }

    /// Whether this look, taken before `later`, shows that the path was not written in between: the same
    /// stat, and a modification time no write between the two looks can share (#2542). A write between them
    /// is stamped between `self.at` and `later.at`, give or take a tick, so the stat vouches when its
    /// modification time is [`RACY`] before `self.at` (the earliest such write) or `RACY` after `later.at`
    /// (the latest). A recent stat does not vouch: a write within the timestamp tick, of the same length and
    /// in place, leaves it unchanged. A modification time far in the future (an unpacked tarball, `touch
    /// -d`, a server clock ahead) does, so such a file is not hashed at every look. A missing one never does.
    #[must_use]
    pub fn vouches_for(&self, later: &Look) -> bool {
        let settled = |s: &Stat| {
            s.modified.is_some_and(|m| {
                let past = m.checked_add(RACY).is_some_and(|m| m <= self.at);
                let future = later.at.checked_add(RACY).is_some_and(|t| t <= m);
                past || future
            })
        };
        self.stat == later.stat && self.stat.as_ref().is_none_or(settled)
    }
}

/// A content hash for change detection (not a security boundary): SipHash with fixed keys, so equal
/// bytes give equal hashes within the process.
fn hash(bytes: &[u8]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

/// How a file on disk compares with what ruse last read from it or saved to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// It holds the bytes ruse read or saved (or ruse never read or wrote it).
    Same,
    /// It holds other bytes, or exists but cannot be read (nvim's W11/W12).
    Changed,
    /// It is gone: deleted, renamed away, or a dangling link (nvim's E211).
    Gone,
}

/// What a [`Seen`] compares: a file's bytes through a link, or a path's own entry. A caller probes what
/// it reads: a buffer, or a config layer the loader reads through a link, is a `File`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Probe {
    /// The file a path names, through a symbolic link: its bytes ([`crate::persist::read_file`]). A
    /// buffer, the machine and user config layers, and the trust record.
    File,
    /// The path itself, a link not followed ([`entry_bytes`]): what the loader refuses to follow (the
    /// workspace layer, the `.ruse/` directory).
    Entry,
}

impl Probe {
    fn look(self, path: &Path) -> Look {
        match self {
            Probe::File => Look::of(path),
            Probe::Entry => Look::of_entry(path),
        }
    }

    fn bytes(self, path: &Path) -> std::io::Result<Vec<u8>> {
        match self {
            Probe::File => crate::persist::read_file(path),
            Probe::Entry => entry_bytes(path),
        }
    }

    /// The hash of what this probe reads at `path`. A read that fails hashes its error's kind, so a file
    /// that stays unreadable compares the same, and never as the bytes ruse read.
    fn hash(self, path: &Path) -> u64 {
        match self.bytes(path) {
            Ok(b) => hash(&b),
            Err(e) => hash(format!("\0unreadable: {:?}", e.kind()).as_bytes()),
        }
    }
}

/// The most of a regular file [`entry_bytes`] reads: a config layer is refused well below it.
const ENTRY_MAX: u64 = 4 << 20;

/// What [`Probe::Entry`] compares of `path`, a link not followed: a regular file's bytes (at most
/// [`ENTRY_MAX`]), a link's target, or a directory's entries (each name, type and inode, sorted). A FIFO or
/// a device is never read.
pub fn entry_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let m = fs::symlink_metadata(path)?;
    let ft = m.file_type();
    let mut out = Vec::new();
    if ft.is_symlink() {
        out.push(b'L');
        out.extend(crate::persist::journal::path_bytes(&fs::read_link(path)?));
    } else if ft.is_dir() {
        out.push(b'D');
        let mut names = Vec::new();
        for e in fs::read_dir(path)? {
            let e = e?;
            let m = e.metadata()?;
            let mut n = crate::persist::journal::path_bytes(Path::new(&e.file_name()));
            n.push(0);
            n.push(u8::from(m.is_dir()) | u8::from(m.file_type().is_symlink()) << 1);
            #[cfg(unix)]
            n.extend(std::os::unix::fs::MetadataExt::ino(&m).to_be_bytes());
            names.push(n);
        }
        names.sort();
        out.extend(names.concat());
    } else if ft.is_file() {
        out.push(b'F');
        fs::File::open(path)?
            .take(ENTRY_MAX)
            .read_to_end(&mut out)?;
    } else {
        out.push(b'O');
    }
    Ok(out)
}

/// What ruse last read from or saved to a file, and whether the file still holds it.
#[derive(Clone, Debug)]
pub struct Seen {
    /// The hash of the bytes ruse read or wrote.
    hash: u64,
    /// The look the last check took (the read or save first).
    last: Look,
    state: State,
    probe: Probe,
}

impl Seen {
    /// `path` as ruse just read or wrote it: `bytes` are the file's bytes, as they are on disk. The stat is
    /// taken after them: a write in between leaves a recent stat, which the next check does not trust.
    #[must_use]
    pub fn of(path: &Path, bytes: &[u8]) -> Seen {
        Seen::of_probe(path, bytes, Probe::File)
    }

    /// [`Seen::of`] for what `probe` compares: `bytes` as [`Probe::Entry`] gives them, for an entry.
    #[must_use]
    pub fn of_probe(path: &Path, bytes: &[u8], probe: Probe) -> Seen {
        Seen {
            hash: hash(bytes),
            last: probe.look(path),
            state: State::Same,
            probe,
        }
    }

    /// `path` as it is now, read by `probe`; `None` when there is nothing at it.
    #[must_use]
    pub fn now(path: &Path, probe: Probe) -> Option<Seen> {
        let look = probe.look(path);
        look.exists().then(|| Seen {
            hash: probe.hash(path),
            last: look,
            state: State::Same,
            probe,
        })
    }

    /// How the file compared at the last [`Seen::check`].
    #[must_use]
    pub fn state(&self) -> State {
        self.state
    }

    /// Look at `path` again and compare it with what ruse read or saved. Only a stat that moved, or one too
    /// recent to vouch for the bytes ([`Look::vouches_for`]), reads and hashes the file. A file that comes
    /// back after it was gone is compared by content again, so one restored as ruse saw it is the same (nvim
    /// forgets a deleted file's timestamp and never notices).
    pub fn check(&mut self, path: &Path) -> State {
        self.check_look(path, self.probe.look(path))
    }

    /// [`Seen::check`] with `now`, the look at `path` the caller just took.
    fn check_look(&mut self, path: &Path, now: Look) -> State {
        if self.last.vouches_for(&now) {
            return self.state;
        }
        self.last = now;
        self.state = match now.stat {
            None => State::Gone,
            Some(_) if self.probe.hash(path) == self.hash => State::Same,
            Some(_) => State::Changed,
        };
        self.state
    }
}

/// What this process last read from or wrote to each file, keyed by canonical path. Every read of a
/// buffer's file and every save records here ([`saw`]), as every save clears the journal by path
/// ([`super::journal::clear`]), so no call site needs the session's file registry.
#[derive(Default)]
struct Registry {
    seen: std::collections::HashMap<PathBuf, Seen>,
    /// The canonical key each path was last given as resolved to (#2219), so the sweep over every file
    /// buffer stats each file without canonicalizing it again. A cached key is trusted only while the
    /// path's stat equals the one its entry last saw (same device, inode, length and mtime: the path still
    /// names that very file); any other stat (the file changed, is gone, or the path now leads elsewhere:
    /// a symlink repointed, a parent directory renamed or replaced) canonicalizes again, as every check did
    /// before, and a path not cached yet does too. Only paths that resolved to an entry are cached.
    keys: std::collections::HashMap<PathBuf, PathBuf>,
}

impl Registry {
    /// Remember that `path` resolved to the key `k`.
    fn remember(&mut self, path: &Path, k: PathBuf) {
        if self.keys.get(path) != Some(&k) {
            self.keys.insert(path.to_path_buf(), k);
        }
    }
}

fn registry() -> &'static std::sync::Mutex<Registry> {
    static R: std::sync::OnceLock<std::sync::Mutex<Registry>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

fn key(path: &Path) -> PathBuf {
    #[cfg(test)]
    tests::CANONICALIZED.with(|n| n.set(n.get() + 1));
    super::journal::canonical(path)
}

/// Why a save without `!` was refused: the file changed on disk since ruse read or saved it (nvim asks
/// with this warning; ruse refuses and takes `!` as the answer, design doc §5).
pub const CHANGED_SINCE_READ: &str =
    "WARNING: The file has been changed since reading it!!! (add ! to write anyway)";

/// Record that ruse just read `bytes` from `path`, or wrote them to it.
pub fn saw(path: &Path, bytes: &[u8]) {
    let seen = Seen::of(path, bytes);
    let k = key(path);
    if let Ok(mut r) = registry().lock() {
        r.seen.insert(k.clone(), seen);
        r.remember(path, k);
    }
}

/// [`Seen::check`] for `path`; [`State::Same`] for a file ruse has not read or written. When `path` still
/// names the file its entry last saw, this is one stat and no canonicalization ([`Registry::keys`]).
pub fn check(path: &Path) -> State {
    let now = Look::of(path);
    let Ok(mut r) = registry().lock() else {
        return State::Same;
    };
    if now.exists() {
        // The cached key holds while the stat names the same file; whether its bytes need a hash is the
        // entry's own question ([`Seen::check`]).
        if let Some(k) = r.keys.get(path).cloned() {
            if let Some(s) = r.seen.get_mut(&k).filter(|s| s.last.stat == now.stat) {
                return s.check_look(path, now);
            }
        }
    }
    let k = key(path);
    let Some(state) = r.seen.get_mut(&k).map(|s| s.check_look(path, now)) else {
        r.keys.remove(path); // never read or written: nothing to remember
        return State::Same;
    };
    r.remember(path, k);
    state
}

/// Whether a save without `!` to `path` would overwrite a change another program made. A file that is
/// gone is no conflict (nvim writes it again without asking); a dangling link that stands where it was
/// still is.
pub fn conflicts(path: &Path) -> bool {
    match check(path) {
        State::Same => false,
        State::Changed => true,
        State::Gone => fs::symlink_metadata(path).is_ok(),
    }
}

/// Record that ruse appended to `path` (`:w >>` to the buffer's own file), given what [`check`] said
/// just before: a file that held what ruse saw is now what ruse made it, as after a save (nvim does not
/// count its own append as a change). A file another program had changed first stays changed.
pub fn appended(path: &Path, before: State) {
    if before != State::Same {
        return;
    }
    let k = key(path);
    let known = registry().lock().is_ok_and(|r| r.seen.contains_key(&k));
    if known {
        if let Ok(bytes) = crate::persist::read_file(path) {
            saw(path, &bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// How many times this thread computed a registry key (#2219).
        pub(super) static CANONICALIZED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    fn canonicalized() -> u32 {
        CANONICALIZED.with(std::cell::Cell::take)
    }

    /// The sweep's common path (#2219): a file that has not moved since its entry last saw it is a stat,
    /// with no canonicalization. A change, and the stat after it, look the key up again.
    #[test]
    fn an_unchanged_file_is_checked_without_canonicalizing() {
        let dir = crate::TestDir::new("disk-key");
        let f = dir.join("k.txt");
        fs::write(&f, b"one\n").unwrap();
        saw(&f, b"one\n");
        canonicalized();
        for _ in 0..3 {
            assert_eq!(check(&f), State::Same);
        }
        assert_eq!(canonicalized(), 0, "unchanged: no canonicalize");
        fs::write(&f, b"two!\n").unwrap();
        assert_eq!(check(&f), State::Changed);
        assert_eq!(canonicalized(), 1, "the stat moved: resolved again");
        assert_eq!(check(&f), State::Changed);
        assert_eq!(canonicalized(), 0, "then unchanged again");
        let never = dir.join("never.txt");
        assert_eq!(check(&never), State::Same, "never seen");
    }

    /// A symlink and its target are one entry, whichever was read and whichever is checked; the cached
    /// key of the link follows it when it is repointed at another file ruse has seen.
    #[cfg(unix)]
    #[test]
    fn a_symlink_and_its_target_share_one_entry() {
        let dir = crate::TestDir::new("disk-link");
        let (a, b, link) = (dir.join("a.txt"), dir.join("b.txt"), dir.join("l.txt"));
        fs::write(&a, b"a\n").unwrap();
        fs::write(&b, b"b\n").unwrap();
        std::os::unix::fs::symlink(&a, &link).unwrap();
        saw(&link, b"a\n"); // read through the link
        saw(&b, b"b\n");
        assert_eq!(check(&a), State::Same);
        assert_eq!(check(&link), State::Same);
        fs::write(&a, b"other\n").unwrap();
        assert_eq!(check(&link), State::Changed, "a change to the target");
        assert_eq!(check(&a), State::Changed, "the same entry");
        saw(&a, b"other\n"); // saved through the target
        assert_eq!(check(&link), State::Same, "the save counts for the link");
        // Repointed at b, which then changes: b's entry, not a's.
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        assert_eq!(check(&link), State::Same);
        fs::write(&b, b"b changed\n").unwrap();
        assert_eq!(check(&link), State::Changed, "the link now leads to b");
        assert_eq!(check(&a), State::Same, "a is untouched");
    }

    /// A path through a directory symlink finds the right entry when the directory link is repointed,
    /// though the file's own name is the same in both directories: the cached key (d1/f) is not trusted
    /// for the file the path now names (d2/f, as ruse saw it).
    #[cfg(unix)]
    #[test]
    fn a_repointed_parent_directory_resolves_again() {
        let dir = crate::TestDir::new("disk-dir");
        let (d1, d2, dl) = (dir.join("d1"), dir.join("d2"), dir.join("dl"));
        fs::create_dir(&d1).unwrap();
        fs::create_dir(&d2).unwrap();
        fs::write(d1.join("f"), b"one\n").unwrap();
        fs::write(d2.join("f"), b"two\n").unwrap();
        saw(&d1.join("f"), b"one\n");
        saw(&d2.join("f"), b"two\n");
        std::os::unix::fs::symlink(&d1, &dl).unwrap();
        let p = dl.join("f");
        assert_eq!(check(&p), State::Same);
        fs::remove_file(&dl).unwrap();
        std::os::unix::fs::symlink(&d2, &dl).unwrap();
        assert_eq!(check(&p), State::Same, "d2/f is as ruse saw it");
        fs::write(d2.join("f"), b"two, changed\n").unwrap();
        assert_eq!(check(&p), State::Changed, "d2/f's entry");
        assert_eq!(check(&d1.join("f")), State::Same);
    }

    /// A file renamed away is gone under its old name; under its new name it is the file ruse recorded
    /// there, if any (a `:file`/`:saveas` rename of the buffer, then its save, records the new name).
    #[test]
    fn a_rename_finds_the_entry_of_the_new_name() {
        let dir = crate::TestDir::new("disk-mv");
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&a, b"one\n").unwrap();
        saw(&a, b"one\n");
        assert_eq!(check(&a), State::Same);
        fs::rename(&a, &b).unwrap();
        assert_eq!(check(&a), State::Gone, "renamed away");
        assert_eq!(check(&b), State::Same, "never recorded under b");
        saw(&b, b"one\n");
        fs::write(&b, b"theirs\n").unwrap();
        assert_eq!(check(&b), State::Changed);
        // A new file at the old name is compared with what ruse saw there.
        fs::write(&a, b"one\n").unwrap();
        assert_eq!(check(&a), State::Same, "restored as read");
        fs::write(&a, b"new!\n").unwrap();
        assert_eq!(check(&a), State::Changed);
    }

    /// Through a session (#2219): a buffer read through a symlink sees a change made to its target, and
    /// after `:file` and `:saveas` the sweep checks the buffer's new file, not its old one.
    #[cfg(unix)]
    #[test]
    fn the_sweep_follows_a_link_file_and_saveas() {
        use crate::headless::{Headless, Profile};
        let dir = crate::TestDir::new("disk-sess");
        let (t, link) = (dir.join("t.txt"), dir.join("l.txt"));
        fs::write(&t, b"one\n").unwrap();
        std::os::unix::fs::symlink(&t, &link).unwrap();
        let mut h = Headless::visiting(Profile::Vim, &link);
        h.keys(":set noautoread<CR>");
        fs::write(&t, b"other\n").unwrap();
        let w11 = |h: &mut Headless| h.keys(":checktime<CR>").status().starts_with("W11:");
        assert!(w11(&mut h), "a change to the link's target: {}", h.status());
        h.keys(":e!<CR>");
        assert!(!w11(&mut h), "read again");
        // `:file` renames the buffer: its old file changing is no longer its concern.
        let r = dir.join("r.txt");
        h.keys(&format!(":file {}<CR>:w<CR>", r.display()));
        assert!(r.exists(), "{}", h.status());
        fs::write(&t, b"third\n").unwrap();
        assert!(!w11(&mut h), "the old file");
        fs::write(&r, b"theirs\n").unwrap();
        assert!(w11(&mut h), "the renamed file: {}", h.status());
        h.keys(":e!<CR>");
        // `:saveas` likewise.
        let s = dir.join("s.txt");
        h.keys(&format!(":saveas {}<CR>", s.display()));
        assert!(!w11(&mut h), "just saved");
        fs::write(&r, b"fourth\n").unwrap();
        assert!(!w11(&mut h), "the file before :saveas");
        fs::write(&s, b"again\n").unwrap();
        assert!(w11(&mut h), "the saved-as file: {}", h.status());
    }

    /// The registry follows a read, a check and a save of one path.
    #[test]
    fn the_registry_tracks_reads_and_saves() {
        let dir = crate::TestDir::new("disk-reg");
        let f = dir.join("g.txt");
        assert_eq!(check(&f), State::Same, "never seen");
        fs::write(&f, b"one\n").unwrap();
        saw(&f, b"one\n");
        assert_eq!(check(&f), State::Same);
        fs::write(&f, b"other\n").unwrap();
        assert_eq!(check(&f), State::Changed);
        // ruse saves over it: what it wrote is what it saw.
        assert!(conflicts(&f));
        fs::write(&f, b"mine!!\n").unwrap();
        saw(&f, b"mine!!\n");
        assert_eq!(check(&f), State::Same);
        fs::remove_file(&f).unwrap();
        assert!(
            check(&f) == State::Gone && !conflicts(&f),
            "gone, and a save may write it"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// ruse's own append keeps the file "as ruse saw it"; an append over another program's change does not
    /// hide that change.
    #[test]
    fn an_own_append_is_not_a_change() {
        let dir = crate::TestDir::new("disk-app");
        let f = dir.join("a.txt");
        fs::write(&f, b"one\n").unwrap();
        saw(&f, b"one\n");
        let before = check(&f);
        fs::write(&f, b"one\none\n").unwrap(); // the append
        appended(&f, before);
        assert_eq!(check(&f), State::Same, "own append");
        fs::write(&f, b"theirs\n").unwrap();
        let before = check(&f);
        fs::write(&f, b"theirs\none\n").unwrap();
        appended(&f, before);
        assert_eq!(check(&f), State::Changed, "their change stays visible");
        let _ = fs::remove_dir_all(&dir);
    }

    /// #2542: a stat that cannot show a write does not hide it. Bytes of the same length written in place
    /// with the modification time put back (what a write within one timestamp tick of a coarse clock
    /// leaves) keep every stat field; and a write between ruse's read and the stat taken after it leaves the
    /// stat of the new bytes beside the hash of the old. Both stats are recent, so the check hashes.
    #[test]
    fn a_write_the_stat_cannot_show_is_a_change() {
        let dir = crate::TestDir::new("disk-tick");
        let f = dir.join("f.txt");
        fs::write(&f, b"one\n").unwrap();
        let mtime = fs::metadata(&f).unwrap().modified().unwrap();
        let mut seen = Seen::of(&f, b"one\n");
        let w = fs::OpenOptions::new().write(true).open(&f).unwrap();
        std::io::Write::write_all(&mut &w, b"two\n").unwrap();
        w.set_modified(mtime).unwrap();
        drop(w);
        assert_eq!(seen.check(&f), State::Changed, "same stat, other bytes");
        // Read "one", then the file became "two" before the stat was taken.
        let mut seen = Seen::of(&f, b"one\n");
        assert_eq!(
            seen.check(&f),
            State::Changed,
            "written between read and stat"
        );
        // Through the registry, as the session's sweep looks.
        fs::write(&f, b"one\n").unwrap();
        saw(&f, b"one\n");
        assert_eq!(check(&f), State::Same);
        let mtime = fs::metadata(&f).unwrap().modified().unwrap();
        let w = fs::OpenOptions::new().write(true).open(&f).unwrap();
        std::io::Write::write_all(&mut &w, b"two\n").unwrap();
        w.set_modified(mtime).unwrap();
        drop(w);
        assert_eq!(check(&f), State::Changed, "the sweep sees it too");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A settled stat vouches: a file last written well before the look is not read again while its stat
    /// holds, and a recent one is. A modification time far in the future vouches too (F3 of #2542's review):
    /// no write between the looks can be stamped with it, and such a file is not hashed at every look.
    #[test]
    fn only_a_settled_stat_vouches() {
        let dir = crate::TestDir::new("disk-settled");
        let f = dir.join("f.txt");
        fs::write(&f, b"one\n").unwrap();
        let recent = Look::of(&f);
        assert!(!recent.vouches_for(&Look::of(&f)), "written just now");
        let old = SystemTime::now() - 3 * RACY;
        fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let settled = Look::of(&f);
        assert!(settled.vouches_for(&Look::of(&f)), "settled");
        let future = SystemTime::now() + 3 * RACY;
        fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(future)
            .unwrap();
        let ahead = Look::of(&f);
        assert!(ahead.vouches_for(&Look::of(&f)), "far in the future");
        assert!(!settled.vouches_for(&ahead), "another stat");
        let gone = dir.join("none");
        assert!(
            Look::of(&gone).vouches_for(&Look::of(&gone)),
            "absent twice"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Rewrite `f` in place with `bytes` (the same length) and put its modification time back to `mtime`:
    /// what a write within one timestamp tick leaves.
    fn rewrite_in_tick(f: &Path, bytes: &[u8], mtime: SystemTime) {
        let w = fs::OpenOptions::new().write(true).open(f).unwrap();
        std::io::Write::write_all(&mut &w, bytes).unwrap();
        w.set_modified(mtime).unwrap();
    }

    /// Which look's clock each side of the rule reads (F2, F3 of #2542's review). The past side is the
    /// earlier look's: a stat recent at that look stays unproven however late the next look comes. The
    /// future side is the later look's: once the clock reaches a future mtime, a write can share it.
    #[test]
    fn each_side_reads_the_right_clock() {
        let dir = crate::TestDir::new("disk-clocks");
        let f = dir.join("f.txt");
        // Past side: recent at the first look, the next look 3 RACY later.
        fs::write(&f, b"one\n").unwrap();
        let mtime = fs::metadata(&f).unwrap().modified().unwrap();
        let mut seen = Seen::of(&f, b"one\n");
        rewrite_in_tick(&f, b"two\n", mtime);
        let later = Look {
            at: SystemTime::now() + 3 * RACY,
            ..Look::of(&f)
        };
        assert_eq!(
            seen.check_look(&f, later),
            State::Changed,
            "late look, recent stat"
        );
        // Future side: an mtime 3 RACY ahead, and the next look taken when the clock has reached it.
        let ahead = SystemTime::now() + 3 * RACY;
        fs::write(&f, b"one\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(ahead)
            .unwrap();
        let mut seen = Seen::of(&f, b"one\n");
        rewrite_in_tick(&f, b"two\n", ahead);
        let later = Look {
            at: ahead,
            ..Look::of(&f)
        };
        assert_eq!(
            seen.check_look(&f, later),
            State::Changed,
            "the clock reached the mtime"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file that stays unreadable compares the same (F4 of #2542's review): the read's error is what is
    /// hashed, so a fresh or future stat does not make every look a change.
    #[cfg(unix)]
    #[test]
    fn a_file_that_stays_unreadable_is_the_same() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions. Root reads a mode-000 file.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = crate::TestDir::new("disk-unreadable");
        let f = dir.join("f.txt");
        fs::write(&f, b"one\n").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o000)).unwrap();
        for probe in [Probe::File, Probe::Entry] {
            let mut seen = Seen::now(&f, probe).unwrap();
            assert_eq!(seen.check(&f), State::Same, "{probe:?}: still unreadable");
        }
        let mut seen = Seen::of(&f, b"one\n");
        assert_eq!(seen.check(&f), State::Changed, "not the bytes ruse read");
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_counts_and_a_touch_does_not() {
        let dir = crate::TestDir::new("disk");
        let f = dir.join("f.txt");
        fs::write(&f, b"one\n").unwrap();
        let mut seen = Seen::of(&f, b"one\n");
        assert_eq!(seen.check(&f), State::Same, "unchanged");
        // The same bytes written again (a new mtime, maybe a new inode): not a change.
        fs::remove_file(&f).unwrap();
        fs::write(&f, b"one\n").unwrap();
        assert_eq!(seen.check(&f), State::Same, "same content");
        // A different length: a stat within one mtime tick of the last still moves.
        fs::write(&f, b"two!\n").unwrap();
        assert!(seen.check(&f) == State::Changed && seen.state() == State::Changed);
        assert_eq!(seen.check(&f), State::Changed, "stays changed");
        // Back to what ruse read: no longer differs.
        fs::write(&f, b"one\n").unwrap();
        assert_eq!(seen.check(&f), State::Same);
        fs::remove_file(&f).unwrap();
        assert_eq!(seen.check(&f), State::Gone, "a file that is gone");
        // It comes back: compared by content again.
        fs::write(&f, b"one\n").unwrap();
        assert_eq!(seen.check(&f), State::Same, "restored as read");
        fs::remove_file(&f).unwrap();
        assert_eq!(seen.check(&f), State::Gone);
        fs::write(&f, b"three\n").unwrap();
        assert_eq!(seen.check(&f), State::Changed, "back with other bytes");
        let _ = fs::remove_dir_all(&dir);
    }
}
