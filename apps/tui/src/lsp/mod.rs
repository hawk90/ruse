//! The Language Service host (F-014 slice 1): a local LSP client per server, normalizing `publishDiagnostics`
//! into the byte-range [`Diag`] model the UI reads. Cross-platform (stdio pipes, not a PTY). Slice 1 covers
//! local diagnostics for Rust (`rust-analyzer`); more languages, more requests, merge + remote come later.
//!
//! **Determinism boundary (F-022):** LSP I/O is external and non-deterministic — it never mutates a
//! `Document`, is not recorded as `Command`s, and `--replay` ignores it.

pub mod client;
pub mod codec;
pub(crate) mod libraries;
pub mod model;
pub(crate) mod process;
pub mod protocol;
pub mod roots;
pub mod snippet;
pub mod sync;
pub(crate) mod writer;

/// Test seam (#2297): once [`detached::keep_from_now`] is called, the pump threads that would otherwise
/// run detached (every writer thread, and a reader not joined within its grace) are kept here, so a leak
/// probe can wait for each to end (an event) instead of for the counts to look still for a while.
#[cfg(test)]
pub(crate) mod detached {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, PoisonError};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    static KEEP: AtomicBool = AtomicBool::new(false);
    static KEPT: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

    /// Keep every pump thread detached from now on. Only for a probe in its own process: the handles
    /// are held until [`join_all`].
    pub(crate) fn keep_from_now() {
        KEEP.store(true, Ordering::SeqCst);
    }

    /// Keep `handle` if [`keep_from_now`] was called; else drop it, detaching its thread.
    pub(crate) fn keep(handle: JoinHandle<()>) {
        if KEEP.load(Ordering::SeqCst) {
            KEPT.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(handle);
        }
    }

    /// Join every kept thread, failing if one still runs `guard` from now (a hang, not a slow end).
    pub(crate) fn join_all(guard: Duration) {
        let deadline = Instant::now() + guard;
        let kept = std::mem::take(&mut *KEPT.lock().unwrap_or_else(PoisonError::into_inner));
        for handle in kept {
            while !handle.is_finished() {
                assert!(Instant::now() < deadline, "an LSP pump thread never ended");
                std::thread::sleep(Duration::from_millis(2));
            }
            let _ = handle.join();
        }
    }
}

pub use client::LspClient;
pub use model::{counts, Diag};
pub use protocol::{Opaque, RpcError};

use crate::platform::child::Spec;
use std::path::{Path, PathBuf};

use percent_encoding::{percent_decode_str, percent_encode, AsciiSet, NON_ALPHANUMERIC};

/// The language server for a file extension: `(server key, launch command, LSP languageId)`. The key dedups
/// spawns so one process serves every buffer of that language (acceptance: no duplicate process per server) —
/// e.g. `.ts` and `.js` share `typescript-language-server`, `.c`/`.cpp`/`.h` share `clangd`. A missing binary
/// is a silent no-op (`LspClient::spawn` → `None`), so an unavailable server never breaks the editor. This
/// hard-coded map is the seam a config-driven `language-servers` registry replaces later.
pub fn server_for_ext(ext: &str) -> Option<(&'static str, Spec, &'static str)> {
    let (key, bin, args, lang): (_, _, &[&str], _) = match ext {
        "rs" => ("rust-analyzer", "rust-analyzer", &[], "rust"),
        "py" | "pyi" => ("pyright", "pyright-langserver", &["--stdio"], "python"),
        "ts" | "tsx" => (
            "typescript-language-server",
            "typescript-language-server",
            &["--stdio"],
            "typescript",
        ),
        "js" | "jsx" | "mjs" | "cjs" => (
            "typescript-language-server",
            "typescript-language-server",
            &["--stdio"],
            "javascript",
        ),
        "go" => ("gopls", "gopls", &[], "go"),
        "c" => ("clangd", "clangd", &[], "c"),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "h" => ("clangd", "clangd", &[], "cpp"),
        "lua" => ("lua-language-server", "lua-language-server", &[], "lua"),
        _ => return None,
    };
    let mut cmd = Spec::new(bin);
    cmd.args(args);
    Some((key, cmd, lang))
}

/// Every server kind [`server_for_ext`] knows, sorted: what `:lsp disable ` completes (#2395).
pub const SERVER_KEYS: [&str; 6] = [
    "clangd",
    "gopls",
    "lua-language-server",
    "pyright",
    "rust-analyzer",
    "typescript-language-server",
];

/// The launch command of the server kind `key` (a key [`server_for_ext`] returns), and the key as the
/// table spells it; `None` for any other string. A restart starts a kind by its key (RFC-0046 R6b).
pub fn server_for_key(key: &str) -> Option<(&'static str, Spec)> {
    let ext = match key {
        "rust-analyzer" => "rs",
        "pyright" => "py",
        "typescript-language-server" => "ts",
        "gopls" => "go",
        "clangd" => "c",
        "lua-language-server" => "lua",
        _ => return None,
    };
    server_for_ext(ext).map(|(k, cmd, _)| (k, cmd))
}

/// Bytes a `file://` URI path must percent-encode (RFC 3986 §3.3): everything except `unreserved`
/// (ALPHA / DIGIT / `-._~`), `sub-delims` (`!$&'()*+,;=`), `:`, `@`, and the `/` segment separator. So
/// space, `%`, `#`, `?`, `[`, `]`, controls and every non-ASCII byte (UTF-8, byte-wise) are encoded.
const URI_PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b':')
    .remove(b'@')
    .remove(b'/');

/// A `file://` URI for an absolute path (RFC 3986 / RFC 8089): `file://` + the percent-encoded path, so a
/// path with a space, `%`, `#`, `?` or non-ASCII characters round-trips through a language server intact.
/// On Windows, `C:\a\b` becomes `file:///C:/a/b`. Inverse: [`uri_to_path`].
pub fn path_to_uri(path: &Path) -> String {
    #[cfg(unix)]
    let (lead, raw): (&str, std::borrow::Cow<'_, [u8]>) = {
        use std::os::unix::ffi::OsStrExt;
        ("", path.as_os_str().as_bytes().into())
    };
    #[cfg(not(unix))]
    let (lead, raw): (&str, std::borrow::Cow<'_, [u8]>) = {
        let s = path.to_string_lossy().replace('\\', "/");
        let lead = if s.starts_with('/') { "" } else { "/" }; // `C:/x` → `/C:/x`
        (lead, s.into_bytes().into())
    };
    format!("file://{lead}{}", percent_encode(&raw, URI_PATH))
}

/// The local filesystem path a `file` URI names — the inverse of [`path_to_uri`], also accepting what
/// servers send: a `localhost` authority, any letter case in the scheme and authority, and any
/// percent-encoding (decoded byte-wise, so a non-UTF-8 Unix filename survives).
///
/// Only a local file is accepted: the `file` scheme, an empty or exactly `localhost` authority, then an
/// absolute path. Anything else (another host, another scheme, a bare string) is `None`, so a caller
/// never resolves a server-supplied location against the working directory.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_at_checked(7)?;
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }
    let slash = rest.find('/')?;
    let authority = &rest[..slash];
    if !(authority.is_empty() || authority.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    // Only the path: a query or fragment is not part of a file name (`#` and `?` in one are escaped).
    let path = rest[slash..].split(['?', '#']).next().unwrap_or_default();
    let bytes: Vec<u8> = percent_decode_str(path).collect();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let s = String::from_utf8_lossy(&bytes);
        // `/C:/x` → `C:/x` (a drive letter after the leading slash).
        let b = s.as_bytes();
        let s = if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            &s[1..]
        } else {
            &s[..]
        };
        Some(PathBuf::from(s))
    }
}

#[cfg(test)]
mod tests;
