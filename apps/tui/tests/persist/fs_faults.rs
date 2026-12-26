//! Filesystem failure modes, hostile paths and odd file names through the real binary (#907). Each case
//! asserts the two things a user needs: no data is lost, and the failure is visible. Every wait is bounded
//! by the PTY harness; paths are passed relative to the scratch directory so the status line fits (#831).
//!
//! Not covered: a full disk cannot be simulated portably without root or a loop-mounted filesystem.

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use support::{Editor, Scratch};

const ESC: &str = "\u{1b}";

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions. Root ignores permission bits, so those cases cannot fail.
    unsafe { libc::geteuid() == 0 }
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Makes a directory writable again on drop, so a failing wait cannot leave a scratch directory that
/// cannot be removed.
struct Unlock<'a>(&'a Path);

impl Drop for Unlock<'_> {
    fn drop(&mut self) {
        chmod(self.0, 0o755);
    }
}

fn mkfifo(p: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
}

/// A mode-0200 (write-only) file is refused at startup, as #1039 made every unreadable file: it must not
/// open as an empty buffer that `:w` then truncates. (Neovim opens an empty `[Permission Denied]` buffer
/// and refuses `:w` with E45; ruse refuses the open.)
#[test]
fn write_only_file_refuses_to_open() {
    if is_root() {
        return;
    }
    let dir = Scratch::new();
    let file = dir.file("wo.txt", b"secret\n");
    chmod(&file, 0o200);
    let mut ed = Editor::start(&dir, &[Path::new("wo.txt")]);
    let status = ed.exit_status();
    let shown = ed.screen_bytes();
    chmod(&file, 0o644);
    assert_eq!(status, 1);
    assert!(
        shown.contains("ruse: wo.txt: "),
        "names the failure: {shown:?}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"secret\n");
}

/// `:w` of a writable file in a read-only directory writes it in place, as Neovim v0.12.6 does (#864;
/// before, the save failed because the temp could not be created). A NEW file there still fails visibly
/// and keeps the edit: the buffer stays modified (`:q` refuses).
#[test]
fn write_into_a_read_only_directory() {
    if is_root() {
        return;
    }
    let dir = Scratch::new();
    let locked = dir.path("ro");
    std::fs::create_dir(&locked).unwrap();
    let file = locked.join("f.txt");
    std::fs::write(&file, b"orig\n").unwrap();
    chmod(&locked, 0o555);
    let _unlock = Unlock(&locked);
    let mut ed = Editor::start(&dir, &[Path::new("ro/f.txt")]);
    ed.keys_then_wait_for(&format!("inew {ESC}:w\r"), "\"ro/f.txt\" 1L, 9B written");
    assert_eq!(support::wait_for_file(&file, b"new orig\n"), b"new orig\n");
    // nvim v0.12.7/v0.13.0: libuv's lower-case reason, no `(os error 13)` (#2163).
    ed.keys_then_wait_for(
        &format!(":e ro/g.txt\rinew {ESC}:w\r"),
        "E212: Can't open file for writing: permission denied",
    );
    ed.keys_then_wait_for(":q\r", "E37: No write since last change");
    assert!(ed.is_running(), ":q must refuse the unsaved edit");
    drop(ed);
    assert!(!locked.join("g.txt").exists());
}

/// #864: `:w` on one name of a hard-linked file updates every name, as Neovim v0.12.6 does (before, the
/// rename split the link: `f` had the edit, `g` kept the old bytes).
#[test]
fn write_keeps_a_hard_link() {
    let dir = Scratch::new();
    let f = dir.file("f.txt", b"v1\n");
    std::fs::hard_link(&f, dir.path("g.txt")).unwrap();
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.keys(&format!("Ax{ESC}:wq\r"));
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(dir.path("g.txt")).unwrap(), b"v1x\n");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(std::fs::metadata(&f).unwrap().nlink(), 2);
}

/// #864: a mode-0444 file is not silently overwritten: `:w` is refused with nvim's E505 and the buffer
/// stays modified; `:w!` writes it and keeps the mode, as Neovim v0.12.6 does (nvim says E45 here because it
/// sets 'readonly' at load; ruse has no 'readonly' yet, #619, so the write-time check reports E505).
#[test]
fn read_only_file_needs_a_bang() {
    if is_root() {
        return;
    }
    let dir = Scratch::new();
    let file = dir.file("r.txt", b"ro\n");
    chmod(&file, 0o444);
    let mut ed = Editor::start(&dir, &[Path::new("r.txt")]);
    ed.keys_then_wait_for(
        &format!("Ax{ESC}:w\r"),
        "E505: \"r.txt\" is read-only (add ! to override)",
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"ro\n");
    ed.keys_then_wait_for(":q\r", "E37: No write since last change");
    assert!(ed.is_running(), ":q must refuse the unsaved edit");
    ed.keys_then_wait_for(":w!\r", "\"r.txt\" 1L, 4B written");
    ed.keys(":q\r");
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"rox\n");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    chmod(&file, 0o644);
    assert_eq!(mode, 0o444);
}

/// The file's directory disappears while it is open: `:w` fails visibly, the edit survives in the buffer,
/// and once the directory is back the same `:w` writes it (nothing was lost in between).
#[test]
fn write_after_the_directory_disappears_keeps_the_edit() {
    let dir = Scratch::new();
    let sub = dir.path("gone");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("f.txt"), b"orig\n").unwrap();
    let mut ed = Editor::start(&dir, &[Path::new("gone/f.txt")]);
    ed.keys(&format!("inew {ESC}"));
    std::fs::remove_dir_all(&sub).unwrap();
    ed.keys_then_wait_for(
        ":w\r",
        "E212: Can't open file for writing: no such file or directory",
    );
    ed.keys_then_wait_for(":q\r", "E37: No write since last change");
    assert!(ed.is_running(), ":q must refuse the unsaved edit");
    std::fs::create_dir(&sub).unwrap();
    ed.keys(":wq\r");
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(sub.join("f.txt")).unwrap(), b"new orig\n");
}

/// A journal write that fails (the journal directory is read-only) is shown, as Neovim's E303 is, instead
/// of leaving the work silently unprotected. A read-only PROJECT directory no longer matters: journals live
/// in the state directory (RFC-0023 §3).
#[test]
fn journal_append_failure_is_visible() {
    if is_root() {
        return;
    }
    // 200 changes (one per typed character) trigger a sync without waiting for the idle timer.
    let burst = format!("i{}{ESC}", "x".repeat(200));
    let dir = Scratch::new();
    let locked = dir.path("ro");
    std::fs::create_dir(&locked).unwrap();
    let file = locked.join("f.txt");
    std::fs::write(&file, b"orig\n").unwrap();
    chmod(&locked, 0o555);
    let mut ed = Editor::start(&dir, &[Path::new("ro/f.txt")]);
    ed.keys(&burst);
    let journal = dir.journals().path_for(&file);
    let journaled = support::wait_until(support::HANG_GUARD, || journal.exists());
    let shown = ed.screen_bytes();
    drop(ed);
    chmod(&locked, 0o755);
    assert!(journaled, "a file in a read-only directory is journaled");
    assert!(!shown.contains("E303"), "{shown:?}");

    let dir = Scratch::new();
    let file = dir.file("f.txt", b"orig\n");
    let jdir = dir.journals().dir().to_path_buf();
    std::fs::create_dir_all(&jdir).unwrap();
    chmod(&jdir, 0o555);
    let _unlock = Unlock(&jdir);
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    ed.keys_then_wait_for(&burst, "E303");
    drop(ed);
    assert_eq!(std::fs::read(&file).unwrap(), b"orig\n");
}

/// RFC-0023 §8 (#938): while the journal cannot be written, the status line shows `[journal!]` after
/// `[+]`; the first failure names the journal; `:checkhealth` reports it; a sync that works again (`:!`
/// syncs first) takes the flag away.
#[test]
fn a_failing_journal_shows_journal_bang_until_a_sync_works() {
    if is_root() {
        return;
    }
    let dir = Scratch::new();
    let file = dir.file("f.txt", b"orig\n");
    let journal = dir.journals().path_for(&file);
    let jdir = dir.journals().dir().to_path_buf();
    std::fs::create_dir_all(&jdir).unwrap();
    chmod(&jdir, 0o555);
    let unlock = Unlock(&jdir);
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    // 200 changes trigger a sync; the first failure is shown whole above the hit-enter prompt (#1222),
    // the journal path after the error (the unit test `journal_outcome_names_the_journal` reads it).
    ed.keys(&format!("i{}", "x".repeat(200)));
    let rows = ed.wait_for_row("Press ENTER or type command to continue");
    assert!(
        rows.iter()
            .any(|r| r.starts_with("E303: unable to write the recovery journal for")),
        "{rows:#?}"
    );
    // `<Esc>` answers the prompt and then runs: Insert mode ends.
    ed.keys(ESC);
    // The bar keeps its own row, and the flag shows there.
    ed.keys_then_wait_for(":set ts?\r", "  tabstop=4");
    let rows = ed.rows();
    assert_eq!(rows[22..], ["NORMAL  f.txt [+][journal!]", "  tabstop=4"]);
    ed.keys_then_wait_for(":checkhealth\r", "WARN journal: f.txt: last write failed");
    ed.keys(ESC);
    drop(unlock);
    let before = ed.mark();
    ed.keys(":!true\r");
    assert!(support::wait_until(support::HANG_GUARD, || journal.exists()));
    ed.wait_for_after(before, ":!true");
    ed.keys(":checkhealth\r");
    let after = ed.wait_for_after(before, "OK   journal: f.txt: ")[before..].to_string();
    assert!(
        after.contains(" bytes, synced "),
        "{:?}",
        &after[after.len().saturating_sub(1500)..]
    );
    ed.keys(ESC);
    ed.keys_then_wait_for(":set ts?\r", "  tabstop=4");
    assert_eq!(ed.rows()[22], "NORMAL  f.txt [+]", "the flag is gone");
    ed.keys(":q!\r");
    assert_eq!(ed.exit_status(), 0);
}

/// Start on a hostile path and expect a refusal naming `why`. The exit status and message are the check;
/// `exit_status` gives up at [`support::HANG_GUARD`], so a start that blocks (a FIFO's `open`) or reads
/// without end (`/dev/zero`) fails there, with no wall-clock budget that load could break (#2297).
fn refuses_quickly(dir: &Scratch, arg: &str, why: &str) {
    let mut ed = Editor::start(dir, &[Path::new(arg)]);
    assert_eq!(ed.exit_status(), 1, "{arg}");
    let shown = ed.screen_bytes();
    assert!(shown.contains(why), "{arg}: {shown:?}");
}

/// A FIFO with no writer is refused at once. Neovim v0.12.6 blocks in open() before any UI (and ignores
/// SIGTERM there); ruse opens it without blocking and reports that nothing is writing.
#[test]
fn fifo_without_a_writer_does_not_hang() {
    let dir = Scratch::new();
    mkfifo(&dir.path("pipe"));
    refuses_quickly(&dir, "pipe", "is a FIFO with no writer");
}

/// A character device is not read without end (`/dev/zero` would exhaust memory); Neovim says the same
/// `is not a file`.
#[test]
fn device_is_not_a_file() {
    let dir = Scratch::new();
    refuses_quickly(&dir, "/dev/zero", "is not a file");
}

/// The same paths through `:e` keep the session alive and report the failure in the status line.
#[test]
fn edit_of_hostile_paths_reports_and_keeps_the_session() {
    let dir = Scratch::new();
    mkfifo(&dir.path("pipe"));
    std::fs::create_dir(dir.path("sub")).unwrap();
    let file = dir.file("f.txt", b"orig\n");
    let mut ed = Editor::start(&dir, &[Path::new("f.txt")]);
    for (arg, why) in [
        ("pipe", "is a FIFO with no writer"),
        ("/dev/zero", "is not a file"),
        ("sub", "is a directory"),
    ] {
        // The wait gives up at the hang guard, so an `:e` that blocks fails there (#2297).
        ed.keys_then_wait_for(
            &format!(":e {arg}\r"),
            &format!("E484: can't open {arg}: {why}"),
        );
        assert!(ed.is_running(), ":e {arg}");
    }
    ed.keys(&format!("ix{ESC}:wq\r"));
    assert_eq!(ed.exit_status(), 0);
    assert_eq!(std::fs::read(&file).unwrap(), b"xorig\n");
}

/// Open, edit, save and journal a file under `name`: the bytes land in that exact file, and the crash
/// journal is written for it under a name derived from the odd one.
fn round_trips(dir: &Scratch, name: &Path) {
    let file = dir.0.join(name);
    // `--` first: a leading-dash name is otherwise an unknown option (#896), as in nvim.
    let mut ed = Editor::start(dir, &[Path::new("--"), name]);
    ed.settle();
    ed.keys(&format!("ix{ESC}:w\r"));
    // Poll the bytes, bounded by the hang guard: on a loaded runner the write can land after the output
    // went quiet, and a 5 s bound is not a liveness guard (#2297).
    let deadline = Instant::now() + support::HANG_GUARD;
    let mut on_disk = std::fs::read(&file).unwrap();
    while on_disk != b"xorig\n" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        on_disk = std::fs::read(&file).unwrap();
    }
    if on_disk != b"xorig\n" {
        let shown = ed.screen_bytes();
        let tail: String = shown
            .chars()
            .rev()
            .take(1500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let listing: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        panic!(
            "{name:?}: disk {on_disk:?}, running {}, files {listing:?}, screen tail {tail:?}",
            ed.is_running()
        );
    }
    // The edit must be applied before the signal, or the journal rightly lacks it.
    ed.keys_then_wait_for(&format!("iy{ESC}"), "yxorig");
    ed.signal(libc::SIGTERM);
    assert_eq!(ed.exit_status(), -libc::SIGTERM);
    assert_eq!(
        dir.journals().replay(Some(&file)).as_deref(),
        Some(&b"yxorig\n"[..]),
        "{name:?}"
    );
}

#[test]
fn leading_dash_name_round_trips() {
    let dir = Scratch::new();
    dir.file("-dash.txt", b"orig\n");
    round_trips(&dir, Path::new("-dash.txt"));
}

#[test]
fn newline_in_name_round_trips() {
    let dir = Scratch::new();
    dir.file("a\nb.txt", b"orig\n");
    round_trips(&dir, Path::new("a\nb.txt"));
}

/// A non-UTF-8 name: `std::env::args` used to panic on it before anything opened. Skipped where the
/// filesystem rejects such names (APFS on macOS does, with EILSEQ).
#[test]
fn non_utf8_name_round_trips() {
    use std::os::unix::ffi::OsStrExt;
    let dir = Scratch::new();
    let name = Path::new(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    if std::fs::write(dir.0.join(name), b"orig\n").is_err() {
        return;
    }
    round_trips(&dir, name);
}
