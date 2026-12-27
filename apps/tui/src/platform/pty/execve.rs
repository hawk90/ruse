//! The C strings a PTY child's `execve` takes (#1804): its environment as `KEY=VALUE` entries and the paths
//! `execvp` would try for its program. Both are built in the PARENT, before the fork, so the child only walks
//! ready `CString`s between fork and exec. What the environment holds is decided by
//! [`crate::platform::child::env`] (`ChildClass::Terminal`).

use std::ffi::{CString, OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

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
