//! modifyOtherKeys through a real tmux (#1118, RFC-0030 slice 3): tmux 3.8a with `extended-keys on` sends its
//! extended keys (`CSI 27 ; m ; c ~` in format `xterm`, `CSI c ; m u` in format `csi-u`) only to a pane that asked
//! for them (`CSI > 4 ; 2 m`), so a key that reaches the editor as its chord proves both the request and the
//! decoding. Each run is compared with tmux sending the legacy keys (`extended-keys off`). Skipped, with the
//! reason logged, where `tmux` is not installed.

#![allow(
    clippy::disallowed_methods,
    reason = "INV-CHILD: the test runs its own tmux server, which runs the binary under test"
)]

use crate::support;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use support::{hygiene, Scratch, HANG_GUARD};

/// One tmux server of its own (`-S`, a socket in the scratch dir), killed on drop.
struct Tmux {
    socket: std::path::PathBuf,
    conf: std::path::PathBuf,
}

impl Tmux {
    fn cmd(&self) -> Command {
        let mut c = Command::new("tmux");
        c.arg("-S").arg(&self.socket).arg("-f").arg(&self.conf);
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hygiene::detached(&mut c);
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.cmd().args(args).output().expect("run tmux");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn alive(&self) -> bool {
        self.cmd()
            .arg("has-session")
            .output()
            .is_ok_and(|o| o.status.success())
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.cmd().arg("kill-server").output();
    }
}

/// `tmux -V`'s version as (major, minor): `tmux 3.8a` is (3, 8) and `tmux next-3.9` (3, 9). `None` when tmux is not
/// installed or prints no `major.minor` (`tmux master`, a build from git).
fn tmux_version() -> Option<(u32, u32)> {
    let out = Command::new("tmux")
        .arg("-V")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let v = text.split_whitespace().nth(1)?;
    let v = v.trim_start_matches(|c: char| !c.is_ascii_digit());
    let mut parts = v.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((major, minor.parse().ok()?))
}

/// Wait for `cond`, within the hang guard.
fn wait(what: &str, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < HANG_GUARD, "tmux: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run the editor on `start` in a tmux pane whose `extended-keys` is `format` (`off`, `xterm` or `csi-u`), send
/// `keys` with `send-keys` once the file is drawn, then `quit`, and return the file once the editor exits.
fn edit(env: &str, format: &str, start: &[u8], keys: &[&str], quit: &[&str]) -> Vec<u8> {
    let dir = Scratch::new();
    let file = dir.file("f.txt", start);
    let extended = if format == "off" {
        "set -g extended-keys off\n".to_owned()
    } else {
        format!("set -g extended-keys on\nset -g extended-keys-format {format}\n")
    };
    let conf = dir.file(
        "tmux.conf",
        format!("{extended}set -s escape-time 0\nset -g default-terminal tmux-256color\n")
            .as_bytes(),
    );
    let tmux = Tmux {
        socket: dir.path("s"),
        conf,
    };
    let home = dir.path("home");
    // The pane's shell ends the editor with the test (`ALIVE`), so a killed run leaves no server behind.
    let script = format!(
        "{pid}={test}; export {pid}; ( while kill -0 $$ 2>/dev/null && {alive}; do sleep 0.05; done; kill -HUP $$ ) \
         </dev/null >/dev/null 2>&1 & \
         exec env {env} HOME={home} XDG_CONFIG_HOME={home} XDG_STATE_HOME={home} {ruse} {file}",
        alive = hygiene::ALIVE,
        home = home.display(),
        pid = hygiene::TEST_PID_ENV,
        test = std::process::id(),
        ruse = support::ruse_on_a_pty_of_its_own().display(),
        file = file.display(),
    );
    tmux.run(&["new-session", "-d", "-x", "80", "-y", "24", &script]);
    if format != "off" {
        let set = tmux.run(&["show", "-gv", "extended-keys-format"]);
        assert_eq!(set.trim(), format, "tmux took extended-keys-format");
    }
    let first = String::from_utf8_lossy(start)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    wait("the file is drawn", || {
        tmux.run(&["capture-pane", "-p"]).contains(&first)
    });
    for key in keys.iter().chain(quit) {
        tmux.run(&["send-keys", key]);
    }
    wait("the editor exits", || !tmux.alive());
    std::fs::read(&file).unwrap()
}

#[test]
fn modify_other_keys_keys_arrive_through_tmux_in_both_formats() {
    // `extended-keys-format` came in tmux 3.5.
    match tmux_version() {
        Some(v) if v >= (3, 5) => {}
        Some(v) => {
            eprintln!("skipped: needs tmux 3.5 or later for extended-keys-format, found {v:?}");
            return;
        }
        None => {
            eprintln!(
                "skipped: tmux is not installed, or `tmux -V` names no version (`tmux master`)"
            );
            return;
        }
    }
    let wq = [":", "w", "q", "Enter"];
    // C-S-a is C-a (nvim: an unmapped <C-S-A> increments), M-x is Esc then x, S-a is A, then C-i, C-m and C-[
    // in Insert mode; the legacy keys tmux sends without extended keys give the same edit.
    let extended = ["C-S-a", "M-x", "S-a", "Z", "C-i", "b", "C-m", "c", "C-["];
    let legacy = [
        "C-a", "Escape", "x", "A", "Z", "Tab", "b", "Enter", "c", "Escape",
    ];
    let want = edit("RUSE_PROFILE=vim", "off", b"5 xy\n", &legacy, &wq);
    assert!(want.starts_with(b" xyZ"), "{want:?}");
    let ctrl_x = ["C-x", "C-s", "C-x", "C-c"];
    for format in ["xterm", "csi-u"] {
        assert_eq!(
            edit("RUSE_PROFILE=vim", format, b"5 xy\n", &extended, &wq),
            want,
            "{format}"
        );
        // Emacs 31.1's C-S-<backspace> (kill-whole-line): no legacy byte sends it.
        assert_eq!(
            edit(
                "RUSE_PROFILE=emacs",
                format,
                b"one\ntwo\n",
                &["C-S-BSpace"],
                &ctrl_x
            ),
            b"two\n",
            "{format}"
        );
    }
}
