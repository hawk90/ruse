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

use std::path::{Path, PathBuf};
use std::process::Command;

use percent_encoding::{percent_decode_str, percent_encode, AsciiSet, NON_ALPHANUMERIC};

/// The language server for a file extension: `(server key, launch command, LSP languageId)`. The key dedups
/// spawns so one process serves every buffer of that language (acceptance: no duplicate process per server) —
/// e.g. `.ts` and `.js` share `typescript-language-server`, `.c`/`.cpp`/`.h` share `clangd`. A missing binary
/// is a silent no-op (`LspClient::spawn` → `None`), so an unavailable server never breaks the editor. This
/// hard-coded map is the seam a config-driven `language-servers` registry replaces later.
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: builds the language server's command for its spawn site; moves onto child::Spec (#2471)"
)]
pub fn server_for_ext(ext: &str) -> Option<(&'static str, Command, &'static str)> {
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
    let mut cmd = Command::new(bin);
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
pub fn server_for_key(key: &str) -> Option<(&'static str, Command)> {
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
mod tests {
    use super::{path_to_uri, server_for_ext, server_for_key, uri_to_path};
    use std::path::Path;

    /// Regression: `path_to_uri` percent-encodes per RFC 3986 (previously it pasted the raw path, so a
    /// space / `%` / `#` / non-ASCII path produced an invalid URI that servers mis-parsed — `#` even cut the
    /// path into a fragment). Safe path characters stay literal.
    #[cfg(unix)]
    #[test]
    fn path_to_uri_percent_encodes_reserved_and_non_ascii() {
        let cases = [
            (
                "/home/u/proj/src/main.rs",
                "file:///home/u/proj/src/main.rs",
            ),
            ("/tmp/my dir/a b.rs", "file:///tmp/my%20dir/a%20b.rs"),
            ("/tmp/100%/x#1?.rs", "file:///tmp/100%25/x%231%3F.rs"),
            ("/tmp/한글/é.rs", "file:///tmp/%ED%95%9C%EA%B8%80/%C3%A9.rs"),
            ("/tmp/a[1]{2}.rs", "file:///tmp/a%5B1%5D%7B2%7D.rs"),
            ("/tmp/k=v,x@y:z~_-.rs", "file:///tmp/k=v,x@y:z~_-.rs"),
        ];
        for (path, uri) in cases {
            assert_eq!(path_to_uri(Path::new(path)), uri, "{path}");
            assert_eq!(
                uri_to_path(uri).as_deref(),
                Some(Path::new(path)),
                "round trip {uri}"
            );
        }
    }

    /// `uri_to_path` also accepts the shapes servers send: a `localhost` authority, any letter case in the
    /// scheme and authority, lowercase hex escapes. A non-UTF-8 Unix filename survives the round trip.
    #[cfg(unix)]
    #[test]
    fn uri_to_path_accepts_server_shapes() {
        use std::os::unix::ffi::OsStrExt;
        let p = |u: &str| uri_to_path(u);
        assert_eq!(p("file:///a/b").as_deref(), Some(Path::new("/a/b")));
        assert_eq!(
            p("file://localhost/a/b").as_deref(),
            Some(Path::new("/a/b"))
        );
        assert_eq!(
            p("file://localhost/a%20b").as_deref(),
            Some(Path::new("/a b"))
        );
        assert_eq!(p("FILE://LocalHost/a").as_deref(), Some(Path::new("/a")));
        assert_eq!(p("file:///x%c3%a9").as_deref(), Some(Path::new("/xé")));
        assert_eq!(p("file:///a/b#frag").as_deref(), Some(Path::new("/a/b")));
        // A drive-letter URI is a plain absolute path on Unix.
        assert_eq!(p("file:///C:/a/b").as_deref(), Some(Path::new("/C:/a/b")));
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe"));
        assert_eq!(path_to_uri(odd), "file:///tmp/%FF%FE");
        assert_eq!(p(&path_to_uri(odd)).as_deref(), Some(odd));
    }

    /// #1936: only a local file is accepted. Another host, an authority that merely starts with
    /// `localhost`, another scheme, a URI with no path and a bare string are all rejected, so none of them
    /// is resolved against the working directory.
    #[test]
    fn uri_to_path_rejects_non_local_uris() {
        for uri in [
            "file://host/a",
            "file://localhostfoo/a",
            "file://localhost:8080/a",
            "file://user@localhost/a",
            "file://localhost",
            "file:",
            "file:/a/b",
            "http://a/b",
            "https://localhost/a",
            "/plain/path",
            "relative/path",
            "",
        ] {
            assert_eq!(uri_to_path(uri), None, "{uri:?}");
        }
    }

    /// The Windows drive-letter form: `file:///C:/a/b` and its `localhost` spelling name `C:/a/b`.
    #[cfg(not(unix))]
    #[test]
    fn uri_to_path_maps_a_drive_letter() {
        assert_eq!(
            uri_to_path("file:///C:/a/b").as_deref(),
            Some(Path::new("C:/a/b"))
        );
        assert_eq!(
            uri_to_path("file://localhost/c:/x").as_deref(),
            Some(Path::new("c:/x"))
        );
        assert_eq!(uri_to_path("file://server/share/x"), None);
    }

    /// Each supported extension maps to the expected `(server key, languageId)`; extensions that share a
    /// server (ts/js → typescript-language-server; c/cpp/h → clangd) reuse the SAME key so one process serves
    /// them all. Unknown extensions have no server.
    #[test]
    fn server_for_ext_maps_languages_and_dedups_by_key() {
        let key_lang = |ext: &str| server_for_ext(ext).map(|(k, _, l)| (k, l));
        assert_eq!(key_lang("rs"), Some(("rust-analyzer", "rust")));
        assert_eq!(key_lang("py"), Some(("pyright", "python")));
        assert_eq!(key_lang("go"), Some(("gopls", "go")));
        // ts and js share one server key but keep distinct languageIds.
        assert_eq!(
            key_lang("ts"),
            Some(("typescript-language-server", "typescript"))
        );
        assert_eq!(
            key_lang("jsx"),
            Some(("typescript-language-server", "javascript"))
        );
        // c and its C++ siblings share `clangd`.
        assert_eq!(key_lang("c"), Some(("clangd", "c")));
        assert_eq!(key_lang("hpp"), Some(("clangd", "cpp")));
        assert_eq!(key_lang("txt"), None);
        assert_eq!(key_lang(""), None);
    }

    /// Every kind the extension table names is started by its key (RFC-0046 R6b), with the same program.
    #[test]
    fn every_kind_is_found_by_its_key() {
        for ext in ["rs", "py", "ts", "js", "go", "c", "cpp", "lua"] {
            let (key, cmd, _) = server_for_ext(ext).expect("a kind");
            let (k, c) = server_for_key(key).expect("found by its key");
            assert_eq!(k, key);
            assert_eq!(c.get_program(), cmd.get_program(), "{ext}");
        }
        assert!(server_for_key("sh").is_none());
    }
}
