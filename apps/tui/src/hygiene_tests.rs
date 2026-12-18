//! The shared test hygiene helper (`tests/support/hygiene.rs`, #2023, #2311): a `TestDir` is fresh, short
//! and removed whatever a test left in it, and `UNTIL_ORPHANED` ends when the process that started it dies.

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use crate::{TestDir, UNTIL_ORPHANED};

/// A liveness bound: what must happen is waited for up to this long, never slept for.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// #2199, #2000: a leftover of an earlier run whose process had this pid is never reused, whatever it
/// holds: the next free name is taken. Leftovers are planted at the names this process's next dirs would
/// take (the counter is per process, so an earlier dir's name shows where it stands).
#[test]
fn a_leftover_with_the_same_name_is_never_reused() {
    let probe = TestDir::new("fresh");
    let name = probe.file_name().unwrap().to_string_lossy().into_owned();
    let (stem, n) = name.rsplit_once('-').expect("ruse-fresh-{pid}-{n}");
    let n: u64 = n.parse().expect("a counter");
    let base = probe.parent().unwrap().to_path_buf();
    // Other tests of this binary take names too: plant leftovers past where they reach, fewer than the
    // names `TestDir::new` tries. A name a parallel test took first is skipped: only what this test made
    // is a leftover, and it goes when `Planted` drops, also on a failure.
    struct Planted(Vec<std::path::PathBuf>);
    impl Drop for Planted {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_dir_all(p);
            }
        }
    }
    let planted = Planted(
        (n + 1..n + 500)
            .map(|k| base.join(format!("{stem}-{k}")))
            .filter(|p| std::fs::create_dir(p).is_ok())
            .collect(),
    );
    for p in &planted.0 {
        std::fs::write(p.join("stale"), b"an earlier run's file").expect("plant a file");
    }
    let dir = TestDir::new("fresh");
    assert!(
        !planted.0.iter().any(|p| p == &dir.to_path_buf()),
        "{} is a leftover",
        dir.display()
    );
    assert_eq!(
        std::fs::read_dir(&*dir).expect("list").count(),
        0,
        "{} holds an earlier run's files",
        dir.display()
    );
}

/// #2000: a tree a test left read-only goes with its `TestDir` all the same.
#[test]
fn a_read_only_tree_is_removed_on_drop() {
    let dir = TestDir::new("read-only");
    let sub = dir.path("sub");
    std::fs::create_dir(&sub).expect("sub");
    std::fs::write(sub.join("f"), b"x").expect("file");
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let path = dir.to_path_buf();
    drop(dir);
    assert!(!path.exists(), "{} stayed", path.display());
}

/// #2498: with the longest tag the path leaves room in `sun_path` (104 bytes on macOS) for a socket name,
/// whatever `$TMPDIR` the environment sets, and it is owner-only.
#[test]
fn a_test_dir_is_short_and_owner_only() {
    let dir = TestDir::new(&"t".repeat(32));
    assert!(dir.as_os_str().len() <= 61, "{}", dir.display());
    let mode = std::fs::metadata(&*dir).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "{mode:o}");
}

/// #2311: a script waiting with `UNTIL_ORPHANED` ends once the process that started it is gone, as a
/// test's child does when the test is killed. Its parent here is a shell that starts it and exits at
/// once; the end is waited for by its event (the pid is gone), never slept for.
#[test]
fn until_orphaned_ends_when_its_parent_dies() {
    let inner = format!("trap '' HUP; {UNTIL_ORPHANED}");
    let out = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "sh -c \"$1\" </dev/null >/dev/null 2>&1 & echo $!",
            "sh",
            &inner,
        ])
        .output()
        .expect("run the parent shell");
    let pid: libc::pid_t = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("the waiter's pid");
    let deadline = Instant::now() + HANG_GUARD;
    // SAFETY: signal 0 only probes whether `pid` (the test's orphaned grandchild) exists.
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: as above.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        // SAFETY: `pid` is this test's own grandchild; do not leak it past a failure.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(!alive, "the waiter outlived its parent");
}
