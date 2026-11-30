//! The environment and program path a PTY child starts with (#1804). Both are built in the PARENT, before
//! the fork, so the child only walks ready `CString`s between fork and exec.
//!
//! The child talks to ruse's grid, not to the terminal ruse runs in, so the outer `TERM` (say
//! `tmux-256color` or `xterm-kitty`) would make it send sequences the grid does not implement. As nvim 0.12.6
//! does for `:terminal` (`create_environment` in `eval/funcs.c`), the child gets:
//!
//! - `TERM=xterm-256color`: the grid's cursor, erase, insert/delete, scroll-region, alt-screen, SGR and
//!   256-color sequences are xterm's, and the key encoder sends xterm's keys.
//! - `COLORTERM=truecolor`: the grid keeps 24-bit SGR colors and the renderer paints them (nvim sets it when
//!   `'termguicolors'` is on; ruse always paints truecolor).
//! - `RUSE_PID=<the editor's pid>`: the nested-instance marker. `RUSE` itself is reserved for a future
//!   server address, as nvim's `NVIM` holds `v:servername` (a socket that nvr, `--remote-ui` and child nvims
//!   connect to); ruse has no server yet, so the child gets no `RUSE`, not even an inherited one (#1907).
//! - No `COLUMNS`, `LINES`, `TERMCAP` or `COLORFGBG`: they describe the outer terminal. nvim drops the same.
//!
//! Every other variable is inherited unchanged.

use std::ffi::{CString, OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

/// `TERM` for a PTY child (nvim's `:terminal` value).
pub const CHILD_TERM: &str = "xterm-256color";

/// `COLORTERM` for a PTY child: the grid keeps 24-bit colors.
pub const CHILD_COLORTERM: &str = "truecolor";

/// The nested-instance variable a PTY child gets, holding the editor's pid.
pub const NESTED_VAR: &str = "RUSE_PID";

/// Reserved for the editor's server address (nvim's `NVIM`); unset in a PTY child until ruse has a server.
const SERVER_VAR: &str = "RUSE";

/// Outer-terminal variables a PTY child does not inherit (nvim's `pty_ignored_env_vars`, less the ones
/// set below and nvim's own `VIM`/`VIMRUNTIME`).
const DROPPED: [&str; 4] = ["COLUMNS", "LINES", "TERMCAP", "COLORFGBG"];

/// The child's environment from the editor's `outer` one and the editor's `pid`: `outer` without the
/// variables this module replaces or drops (and the reserved `RUSE`), then `TERM`, `COLORTERM` and
/// [`NESTED_VAR`].
pub fn child_env(
    outer: impl IntoIterator<Item = (OsString, OsString)>,
    pid: u32,
) -> Vec<(OsString, OsString)> {
    let set = [
        ("TERM", OsString::from(CHILD_TERM)),
        ("COLORTERM", OsString::from(CHILD_COLORTERM)),
        (NESTED_VAR, OsString::from(pid.to_string())),
    ];
    let mut env: Vec<(OsString, OsString)> = outer
        .into_iter()
        .filter(|(k, _)| {
            k != SERVER_VAR
                && !DROPPED.iter().any(|d| k == d)
                && !set.iter().any(|(name, _)| k == name)
        })
        .collect();
    env.extend(set.into_iter().map(|(k, v)| (OsString::from(k), v)));
    env
}

/// `KEY=VALUE` C strings for `execve`. An entry whose key holds `=` or a NUL, or whose value holds a NUL,
/// is skipped (the OS cannot hand such an entry over anyway).
pub fn envp(env: &[(OsString, OsString)]) -> Vec<CString> {
    env.iter()
        .filter(|(k, _)| !k.is_empty() && !k.as_bytes().contains(&b'='))
        .filter_map(|(k, v)| {
            let mut entry = k.clone().into_vec();
            entry.push(b'=');
            entry.extend_from_slice(v.as_bytes());
            CString::new(entry).ok()
        })
        .collect()
}

/// The paths `execvp` would try for `prog`, in order: `prog` itself when it holds a `/`, else each `PATH`
/// entry joined with it (an empty entry is the current directory). `path` is the child's `PATH`; unset, it
/// is `/usr/bin:/bin`, the POSIX default `execvp` uses. A candidate with a NUL is skipped.
pub fn exec_candidates(prog: &OsStr, path: Option<&OsStr>) -> Vec<CString> {
    let prog = prog.as_bytes();
    if prog.contains(&b'/') {
        return CString::new(prog).ok().into_iter().collect();
    }
    if prog.is_empty() {
        return Vec::new();
    }
    let path = path.map_or(&b"/usr/bin:/bin"[..], OsStrExt::as_bytes);
    path.split(|&b| b == b':')
        .filter_map(|dir| {
            let mut p = if dir.is_empty() {
                b".".to_vec()
            } else {
                dir.to_vec()
            };
            p.push(b'/');
            p.extend_from_slice(prog);
            CString::new(p).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    fn get<'a>(env: &'a [(OsString, OsString)], key: &str) -> Vec<&'a OsStr> {
        env.iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_os_str())
            .collect()
    }

    /// #1804: the outer TERM and COLORTERM are replaced, the outer terminal's size and colors are dropped,
    /// the nested marker is the pid in `RUSE_PID`, an inherited `RUSE` (reserved for a server address) is
    /// dropped, and everything else is kept as it was.
    #[test]
    fn the_child_gets_the_grids_term_and_keeps_the_rest() {
        let outer = os(&[
            ("TERM", "tmux-256color"),
            ("COLORTERM", "24bit"),
            ("COLUMNS", "80"),
            ("LINES", "24"),
            ("TERMCAP", "x"),
            ("COLORFGBG", "15;0"),
            ("RUSE", "/tmp/outer.sock"),
            ("RUSE_PID", "1"),
            ("PATH", "/bin"),
            ("TERM_PROGRAM", "tmux"),
        ]);
        let env = child_env(outer, 4242);
        assert_eq!(get(&env, "TERM"), [OsStr::new("xterm-256color")]);
        assert_eq!(get(&env, "COLORTERM"), [OsStr::new("truecolor")]);
        assert_eq!(get(&env, "RUSE_PID"), [OsStr::new("4242")]);
        assert!(
            get(&env, "RUSE").is_empty(),
            "RUSE is reserved for a server address"
        );
        for gone in ["COLUMNS", "LINES", "TERMCAP", "COLORFGBG"] {
            assert!(get(&env, gone).is_empty(), "{gone} is dropped");
        }
        assert_eq!(get(&env, "PATH"), [OsStr::new("/bin")]);
        assert_eq!(get(&env, "TERM_PROGRAM"), [OsStr::new("tmux")]);
    }

    #[test]
    fn envp_is_key_equals_value_and_skips_what_the_os_cannot_take() {
        let env = vec![
            (OsString::from("A"), OsString::from("1=2")),
            (OsString::from("B=C"), OsString::from("x")),
            (OsString::from(""), OsString::from("x")),
            (
                OsString::from_vec(b"D".to_vec()),
                OsString::from_vec(vec![0xff]),
            ),
        ];
        let got: Vec<Vec<u8>> = envp(&env).into_iter().map(CString::into_bytes).collect();
        assert_eq!(got, [b"A=1=2".to_vec(), b"D=\xff".to_vec()]);
    }

    #[test]
    fn exec_candidates_follow_execvp() {
        let c = |prog: &str, path: Option<&str>| -> Vec<String> {
            exec_candidates(OsStr::new(prog), path.map(OsStr::new))
                .into_iter()
                .map(|s| s.into_string().unwrap())
                .collect()
        };
        assert_eq!(c("/bin/sh", Some("/x")), ["/bin/sh"]);
        assert_eq!(c("./run", Some("/x")), ["./run"]);
        assert_eq!(c("sh", Some("/a::/b")), ["/a/sh", "./sh", "/b/sh"]);
        assert_eq!(c("sh", None), ["/usr/bin/sh", "/bin/sh"]);
        assert!(c("", Some("/a")).is_empty());
    }
}
