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
