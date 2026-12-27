//! RFC-0045 slices 1 and 2 (R3, library files) against recording servers: a `sh` script per server kind
//! that answers `initialize` with the given capabilities, asks `workspace/workspaceFolders` once, records
//! its process directory, and writes every message it reads to `{kind}.log` until its stdin ends. The
//! tests read what the server was sent, in order; no assertion depends on timing.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ruse_core::{BytePos, DocumentId, TransactionOrigin, Workspace};
use serde_json::{json, Value};

use crate::app::dispatch::{BufferFile, Files};
use crate::app::lsp_coordinator::{LspCoordinator, HANG_GUARD};
use crate::app::messages::Status;
use crate::lsp;

const RA: &str = "rust-analyzer";
const PKG: &str = "[package]\nname = \"x\"\n";

/// A server that takes folder changes.
const CHANGES: &str = r#"{"textDocumentSync":1,"workspace":{"workspaceFolders":{"supported":true,"changeNotifications":true}}}"#;
/// The same, `changeNotifications` given as a registration id.
const CHANGES_ID: &str = r#"{"textDocumentSync":1,"workspace":{"workspaceFolders":{"supported":true,"changeNotifications":"ws-folders"}}}"#;
/// A server that supports folders but not their change notifications.
const NO_CHANGES: &str =
    r#"{"textDocumentSync":1,"workspace":{"workspaceFolders":{"supported":true}}}"#;

/// The recording server's script, `{key}` left for the coordinator to fill: it records its working
/// directory and what it reads, answers `initialize` once it read it, then asks for the folders. With
/// `hold` it answers only once `init.go` exists in `dir`.
fn script(dir: &Path, caps: &str, hold: bool) -> String {
    let d = dir.display();
    let reply = format!(r#"{{"jsonrpc":"2.0","id":1,"result":{{"capabilities":{caps}}}}}"#);
    let ask = r#"{"jsonrpc":"2.0","id":"wf","method":"workspace/workspaceFolders"}"#;
    let mut fake = crate::FakeServer::logging(format!("{d}/{{key}}.log"))
        .run(&format!("pwd -P > '{d}/{{key}}.pwd'"))
        .after("initialize");
    if hold {
        fake = fake.after_file(format!("{d}/init.go"));
    }
    fake.reply(&reply).notify(ask).idle()
}

/// A coordinator whose servers are the recording script, and a workspace in `cwd`.
struct Rig {
    dir: crate::TestDir,
    cwd: PathBuf,
    ws: Workspace,
    files: Files,
    c: LspCoordinator,
}

impl Rig {
    fn new(name: &str, caps: &str, hold: bool) -> Rig {
        Rig::at(name, caps, hold, false)
    }

    /// With `link`, the working directory is a symbolic link to the real one (#2313).
    fn at(name: &str, caps: &str, hold: bool, link: bool) -> Rig {
        let dir = crate::TestDir::new(name);
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let cwd = if link {
            let l = dir.join("link");
            std::os::unix::fs::symlink(&real, &l).unwrap();
            l
        } else {
            real
        };
        let mut c = LspCoordinator::new(cwd.clone(), crate::config::trust::Trusted::test(true));
        c.root_switch = false;
        c.fake_server = Some(script(&dir, caps, hold));
        Rig {
            dir,
            cwd,
            ws: Workspace::new(&b""[..]),
            files: Files::new(),
            c,
        }
    }

    /// Write `text` to `rel` under the working directory.
    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.cwd.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Open `rel` (created) in a new focused buffer and run one pass.
    fn open(&mut self, rel: &str) -> DocumentId {
        let path = self.put(rel, "fn main() {}\n");
        self.open_path(path)
    }

    /// Open the existing file at `path` in a new focused buffer and run one pass.
    fn open_path(&mut self, path: PathBuf) -> DocumentId {
        let id = self.ws.add_buffer(&b"fn main() {}\n"[..], None);
        self.files.insert(
            id,
            BufferFile {
                path,
                fmt: Default::default(),
                read_only: false,
                reloads: 0,
                large: false,
                swapfile: true,
                load: crate::app::dispatch::next_load(),
            },
        );
        self.ws.focus_buffer(id);
        self.pass();
        id
    }

    fn pass(&mut self) {
        let snap = self.ws.focused().doc.snapshot();
        let mut status = Status::default();
        self.c
            .sync_and_poll(&mut self.ws, &self.files, &snap, &mut status);
    }

    /// What server `key` read, in order.
    fn sent(&self, key: &str) -> Vec<Value> {
        let bytes = std::fs::read(self.dir.join(format!("{key}.log"))).unwrap_or_default();
        let mut cur = std::io::Cursor::new(bytes);
        let mut out = Vec::new();
        while let Ok(Some(v)) = lsp::codec::read_frame(&mut cur) {
            out.push(v);
        }
        out
    }

    /// Passes until what server `key` read satisfies `done`.
    fn until(&mut self, key: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let until = Instant::now() + HANG_GUARD;
        loop {
            self.pass();
            let sent = self.sent(key);
            if done(&sent) {
                return sent;
            }
            assert!(Instant::now() < until, "never done: {sent:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Passes until server `key` read the `didOpen` of `uri`.
    fn opened(&mut self, key: &str, uri: &str) -> Vec<Value> {
        self.until(key, |s| s.iter().any(|m| is_open(m, uri)))
    }

    /// The URI the server knows `rel` by.
    fn uri(&self, rel: &str) -> String {
        lsp::path_to_uri(&std::fs::canonicalize(self.cwd.join(rel)).unwrap())
    }

    /// The working directory's folder.
    fn cwd_folder(&self) -> Value {
        let canon = std::fs::canonicalize(&self.cwd).unwrap();
        folder(&canon)
    }

    /// `rel`'s folder.
    fn folder(&self, rel: &str) -> Value {
        folder(&std::fs::canonicalize(self.cwd.join(rel)).unwrap())
    }
}

fn folder(canon: &Path) -> Value {
    json!({
        "uri": lsp::path_to_uri(canon),
        "name": canon.file_name().unwrap().to_string_lossy(),
    })
}

fn method(m: &Value) -> &str {
    m.get("method").and_then(Value::as_str).unwrap_or("")
}

fn is_open(m: &Value, uri: &str) -> bool {
    method(m) == "textDocument/didOpen" && m["params"]["textDocument"]["uri"] == uri
}

/// The messages of the given methods, as (method, its URI or added folders) in order.
fn trail(sent: &[Value], methods: &[&str]) -> Vec<(String, Value)> {
    sent.iter()
        .filter(|m| methods.contains(&method(m)))
        .map(|m| {
            let what = match method(m) {
                "workspace/didChangeWorkspaceFolders" => {
                    assert_eq!(m["params"]["event"]["removed"], json!([]));
                    m["params"]["event"]["added"].clone()
                }
                "initialize" => m["params"]["workspaceFolders"].clone(),
                "initialized" => Value::Null,
                _ => m["params"]["textDocument"]["uri"].clone(),
            };
            (method(m).to_string(), what)
        })
        .collect()
}

const ADD: &str = "workspace/didChangeWorkspaceFolders";
const OPEN: &str = "textDocument/didOpen";
const CLOSE: &str = "textDocument/didClose";

fn adds(sent: &[Value]) -> usize {
    sent.iter().filter(|m| method(m) == ADD).count()
}

/// The client's answer to the server's `workspace/workspaceFolders` request.
fn folders_answer(sent: &[Value]) -> Option<Value> {
    sent.iter()
        .find(|m| m.get("id") == Some(&json!("wf")) && m.get("method").is_none())
        .map(|m| m["result"].clone())
}

/// #2313: under a symbolically linked working directory, `initialize` carries the canonical `rootUri` and
/// first folder, the form the document URIs take, and declares the folder capability; the server runs in
/// the working directory. A file whose root is the working directory sends no add.
#[test]
fn initialize_carries_the_canonical_root_and_folder() {
    let mut r = Rig::at("lsp-folders-2313", CHANGES, false, true);
    r.open("src/main.rs");
    let uri = r.uri("src/main.rs");
    let sent = r.opened(RA, &uri);
    let init = &sent[0];
    assert_eq!(method(init), "initialize");
    let canon = std::fs::canonicalize(&r.cwd).unwrap();
    assert_ne!(canon, r.cwd, "the working directory is a link");
    assert_eq!(init["params"]["rootUri"], lsp::path_to_uri(&canon));
    assert_eq!(init["params"]["workspaceFolders"], json!([r.cwd_folder()]));
    assert_eq!(
        init["params"]["capabilities"]["workspace"]["workspaceFolders"],
        json!(true)
    );
    assert!(uri.starts_with(&format!("{}/", lsp::path_to_uri(&canon))));
    assert_eq!(adds(&sent), 0);
    let pwd = std::fs::read_to_string(r.dir.join(format!("{RA}.pwd"))).unwrap();
    assert_eq!(Path::new(pwd.trim_end()), canon, "the server's directory");
    // The server's `workspace/workspaceFolders` is answered with the list, not `null`.
    let sent = r.until(RA, |s| folders_answer(s).is_some());
    assert_eq!(folders_answer(&sent), Some(json!([r.cwd_folder()])));
}

/// Case A: the file that starts rust-analyzer has its crate's root in `initialize`; a later file of
/// another crate sends one `didChangeWorkspaceFolders` before its `didOpen`; a second file of a known
/// project, and a file whose root is the working directory, send none.
#[test]
fn case_a_roots_go_in_initialize_then_as_one_add_before_didopen() {
    let mut r = Rig::new("lsp-folders-case-a", CHANGES, false);
    r.put("services/api/Cargo.toml", PKG);
    r.put("services/web/Cargo.toml", PKG);
    r.open("services/api/src/main.rs");
    let api = r.uri("services/api/src/main.rs");
    let sent = r.opened(RA, &api);
    assert_eq!(
        sent[0]["params"]["workspaceFolders"],
        json!([r.cwd_folder(), r.folder("services/api")])
    );
    assert_eq!(adds(&sent), 0, "the spawning file's root needs no add");

    r.open("services/web/src/main.rs");
    let web = r.uri("services/web/src/main.rs");
    let sent = r.opened(RA, &web);
    assert_eq!(
        trail(&sent, &[ADD, OPEN]),
        vec![
            (OPEN.into(), json!(api)),
            (ADD.into(), json!([r.folder("services/web")])),
            (OPEN.into(), json!(web)),
        ]
    );

    r.open("services/api/src/lib.rs");
    r.open("top.rs");
    let (lib, top) = (r.uri("services/api/src/lib.rs"), r.uri("top.rs"));
    let sent = r.until(RA, |s| {
        s.iter().any(|m| is_open(m, &lib)) && s.iter().any(|m| is_open(m, &top))
    });
    assert_eq!(
        adds(&sent),
        1,
        "no add for a known root or the working directory"
    );
    let health = r.c.folder_health();
    assert_eq!(health.len(), 1);
    assert_eq!(
        health[0].folders,
        [".", "services/api", "services/web"],
        "relative to the working directory"
    );
    assert_eq!(health[0].changes, Some(true));
}

/// A server that does not declare `changeNotifications` gets no add; one that declares it as a
/// registration id string does.
#[test]
fn only_a_server_with_change_notifications_gets_an_add() {
    for (caps, want) in [(NO_CHANGES, 0), (CHANGES_ID, 1)] {
        let mut r = Rig::new("lsp-folders-changes", caps, false);
        r.put("services/api/Cargo.toml", PKG);
        r.open("top.rs");
        let top = r.uri("top.rs");
        r.opened(RA, &top);
        r.open("services/api/src/main.rs");
        let api = r.uri("services/api/src/main.rs");
        let sent = r.opened(RA, &api);
        assert_eq!(adds(&sent), want, "{caps}");
        assert_eq!(r.c.folder_health()[0].changes, Some(want == 1));
    }
}

/// clangd, though it takes folder changes here, gets the working directory as its one folder and no add
/// for a project below it (#2363: clangd finds `compile_commands.json` itself). pyright,
/// lua-language-server and gopls get no add for a nested project inside the working directory either:
/// for the first two the add would cut the file off from the repository's configuration, and gopls
/// serves a nested module by itself (#2363's probe).
#[test]
fn clangd_and_nested_projects_of_other_kinds_get_no_add() {
    let mut r = Rig::new("lsp-folders-other-kinds", CHANGES, false);
    r.put("py/pyproject.toml", "");
    r.put("py/scripts/requirements.txt", "");
    r.put("lua/sub/.stylua.toml", "");
    r.put("go/go.mod", "module example.com/go\n");
    r.put("go/sub/go.mod", "module example.com/sub\n");
    r.put("cpp/compile_commands.json", "[]");
    for (key, first, second) in [
        ("pyright", "py/pkg/x.py", "py/scripts/y.py"),
        ("lua-language-server", "lua/x.lua", "lua/sub/y.lua"),
        ("gopls", "go/x.go", "go/sub/y.go"),
        ("clangd", "cpp/x.c", "cpp/sub/y.c"),
    ] {
        r.open(first);
        let uri = r.uri(first);
        let sent = r.opened(key, &uri);
        assert_eq!(
            sent[0]["params"]["workspaceFolders"],
            json!([r.cwd_folder()]),
            "{key}"
        );
        r.open(second);
        let uri = r.uri(second);
        let sent = r.opened(key, &uri);
        assert_eq!(adds(&sent), 0, "{key}");
    }
}

/// An add made before `initialize` is answered is held as its own item: a `didClose` of another document
/// (which drops that document's held `didOpen`) keeps it, and it goes out ahead of the `didOpen` it
/// precedes once the server is ready.
#[test]
fn a_held_add_survives_a_close_and_goes_in_order() {
    let mut r = Rig::new("lsp-folders-held", CHANGES, true);
    r.put("services/api/Cargo.toml", PKG);
    let top = r.open("top.rs");
    r.open("services/api/src/main.rs");
    assert!(!r.c.lsp[RA].ready(), "initialize is held");
    r.c.forget_buffer(top);
    std::fs::write(r.dir.join("init.go"), "").unwrap();
    let api = r.uri("services/api/src/main.rs");
    let sent = r.opened(RA, &api);
    assert_eq!(
        trail(&sent, &["initialize", "initialized", ADD, OPEN, CLOSE]),
        vec![
            ("initialize".into(), json!([r.cwd_folder()])),
            ("initialized".into(), Value::Null),
            (ADD.into(), json!([r.folder("services/api")])),
            (OPEN.into(), json!(api)),
        ]
    );
}

/// `:saveas` (the buffer's file changes): `didClose` of the old URI, the new file's root added, then
/// `didOpen` of the new URI.
#[test]
fn saveas_reopens_with_the_new_uri_adding_its_root_first() {
    let mut r = Rig::new("lsp-folders-saveas", CHANGES, false);
    let id = r.open("top.rs");
    let top = r.uri("top.rs");
    r.opened(RA, &top);
    r.put("services/api/Cargo.toml", PKG);
    let new = r.put("services/api/src/main.rs", "fn main() {}\n");
    r.files.get_mut(&id).unwrap().path = new;
    let api = r.uri("services/api/src/main.rs");
    let sent = r.opened(RA, &api);
    assert_eq!(
        trail(&sent, &[ADD, OPEN, CLOSE]),
        vec![
            (OPEN.into(), json!(top)),
            (CLOSE.into(), json!(top)),
            (ADD.into(), json!([r.folder("services/api")])),
            (OPEN.into(), json!(api)),
        ]
    );
    assert_eq!(r.c.lsp_docs[&id].uri, api);
}

/// Move buffer `id` to the file at `path` (created), as `:saveas` does, and run one pass.
fn save_as(r: &mut Rig, id: DocumentId, path: &Path) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, "fn main() {}\n").expect("write");
    r.files.get_mut(&id).expect("a file").path = path.to_path_buf();
    r.pass();
}

/// `:saveas` to a file outside every trusted root: only the `didClose` of the old URI goes, the document
/// is forgotten, and no request is routed for the buffer (`focused_server` is `None`), so a rename can
/// never edit the file the buffer left.
#[test]
fn saveas_outside_the_roots_only_closes() {
    let mut r = Rig::new("lsp-folders-saveas-out", CHANGES, false);
    let id = r.open("top.rs");
    let top = r.uri("top.rs");
    r.opened(RA, &top);
    let out = r.dir.join("outside/x.rs");
    save_as(&mut r, id, &out);
    assert!(!r.c.lsp_docs.contains_key(&id));
    assert_eq!(r.c.focused_server(&r.ws, &r.files), None);
    let sent = r.until(RA, |s| s.iter().any(|m| method(m) == CLOSE));
    assert_eq!(
        trail(&sent, &[ADD, OPEN, CLOSE]),
        vec![(OPEN.into(), json!(top)), (CLOSE.into(), json!(top))]
    );
    // A request on the buffer now refuses instead of going to the old URI.
    let mut status = Status::default();
    let bytes = r.ws.focused().doc.bytes().to_vec();
    assert!(r.c.on_ex(
        &crate::input::Ex::Rename("y".into()),
        &r.ws,
        &r.files,
        &bytes,
        &mut status
    ));
    assert!(status.contains("outside the trusted workspace"), "{status}");
}

/// `:saveas` to a file no server takes (`.txt`) closes the document; to another kind (`.py`) closes it
/// on rust-analyzer and opens it on pyright.
#[test]
fn saveas_to_another_kind_closes_and_reopens_there() {
    let mut r = Rig::new("lsp-folders-saveas-kind", CHANGES, false);
    let id = r.open("top.rs");
    let top = r.uri("top.rs");
    r.opened(RA, &top);
    let txt = r.cwd.join("notes.txt");
    save_as(&mut r, id, &txt);
    assert!(!r.c.lsp_docs.contains_key(&id));
    assert_eq!(r.c.focused_server(&r.ws, &r.files), None);
    r.until(RA, |s| s.iter().any(|m| method(m) == CLOSE));

    let id = r.open("b.rs");
    let b = r.uri("b.rs");
    r.opened(RA, &b);
    let py = r.cwd.join("b.py");
    save_as(&mut r, id, &py);
    let py_uri = r.uri("b.py");
    let sent = r.until(RA, |s| {
        s.iter()
            .any(|m| method(m) == CLOSE && m["params"]["textDocument"]["uri"] == b)
    });
    assert_eq!(
        trail(&sent, &[OPEN, CLOSE]),
        vec![
            (OPEN.into(), json!(top)),
            (CLOSE.into(), json!(top)),
            (OPEN.into(), json!(b)),
            (CLOSE.into(), json!(b)),
        ]
    );
    r.opened("pyright", &py_uri);
    assert_eq!(r.c.lsp_docs[&id].server, "pyright");
    assert_eq!(
        r.c.focused_server(&r.ws, &r.files),
        Some(("pyright", py_uri))
    );
}

/// #2006: a file under another trusted root (outside the working directory) gets its project root added.
#[test]
fn a_crate_under_another_trusted_root_is_added() {
    let mut r = Rig::new("lsp-folders-other-root", CHANGES, false);
    let other = r.dir.join("other");
    std::fs::create_dir_all(other.join("crate/src")).expect("mkdir");
    std::fs::write(other.join("crate/Cargo.toml"), PKG).expect("write");
    let file = other.join("crate/src/x.rs");
    std::fs::write(&file, "fn main() {}\n").expect("write");
    r.c.set_trusted_roots(vec![other.clone()]);
    r.open("top.rs");
    let top = r.uri("top.rs");
    r.opened(RA, &top);
    r.open_path(file.clone());
    let x = lsp::path_to_uri(&std::fs::canonicalize(&file).expect("canonical"));
    let sent = r.opened(RA, &x);
    let krate = folder(&std::fs::canonicalize(other.join("crate")).expect("canonical"));
    assert_eq!(
        trail(&sent, &[ADD, OPEN]),
        vec![
            (OPEN.into(), json!(top)),
            (ADD.into(), json!([krate])),
            (OPEN.into(), json!(x)),
        ]
    );
}

/// #2363: a pyright, lua-language-server or gopls project under another trusted root is added before its
/// file's `didOpen` (the probe: its imports, `require`s and module resolve only then); a nested project
/// inside that added folder is not.
#[test]
fn a_python_lua_or_go_project_under_another_trusted_root_is_added() {
    for (key, marker, file, nested) in [
        (
            "pyright",
            "pyproject.toml",
            "pkg/sub/mod.py",
            "scripts/requirements.txt",
        ),
        // `selene.toml` and `.stylua.toml` share a marker group, so `sub/` is the nearer root.
        (
            "lua-language-server",
            "selene.toml",
            "lib/util.lua",
            "sub/.stylua.toml",
        ),
        ("gopls", "go.mod", "cmd/main.go", "sub/go.mod"),
    ] {
        let mut r = Rig::new("lsp-folders-other-root-kinds", CHANGES, false);
        let other = r.dir.join("other");
        let proj = other.join("proj");
        let put = |rel: &str| {
            let path = proj.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, "").expect("write");
            path
        };
        put(marker);
        put(nested);
        let file = put(file);
        let ext = file.extension().expect("ext").to_owned();
        let below = put(&format!(
            "{}/z.{}",
            nested.split('/').next().expect("dir"),
            ext.to_string_lossy()
        ));
        r.c.set_trusted_roots(vec![other.clone()]);
        let top = format!("top.{}", ext.to_string_lossy());
        r.open(&top);
        let top = r.uri(&top);
        r.opened(key, &top);
        r.open_path(file.clone());
        let x = lsp::path_to_uri(&std::fs::canonicalize(&file).expect("canonical"));
        let sent = r.opened(key, &x);
        let root = folder(&std::fs::canonicalize(&proj).expect("canonical"));
        assert_eq!(
            trail(&sent, &[ADD, OPEN]),
            vec![
                (OPEN.into(), json!(top)),
                (ADD.into(), json!([root])),
                (OPEN.into(), json!(x)),
            ],
            "{key}"
        );
        r.open_path(below.clone());
        let z = lsp::path_to_uri(&std::fs::canonicalize(&below).expect("canonical"));
        let sent = r.opened(key, &z);
        assert_eq!(adds(&sent), 1, "{key}: no add for the nested project");
    }
}

/// The rig, a project `other/proj` (`pyproject.toml`, `scripts/requirements.txt`) under another trusted
/// root, and the canonical folders of `proj` and `proj/scripts`.
fn scripts_first(name: &str, hold: bool) -> (Rig, PathBuf, Value, Value) {
    let mut r = Rig::new(name, CHANGES, hold);
    let other = r.dir.join("other");
    let proj = other.join("proj");
    for rel in [
        "pyproject.toml",
        "scripts/requirements.txt",
        "scripts/y.py",
        "pkg/x.py",
    ] {
        let path = proj.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "").expect("write");
    }
    r.c.set_trusted_roots(vec![other]);
    let canon = std::fs::canonicalize(&proj).expect("canonical");
    let (p, s) = (folder(&canon), folder(&canon.join("scripts")));
    (r, canon, p, s)
}

/// Review of #2363: the outside-only rule does not depend on the order files are opened. `scripts/y.py`
/// first adds `proj/scripts`; `pkg/x.py` next adds `proj`, its ancestor, and removes `proj/scripts` in the
/// same notification, so the server ends with `{cwd, proj}` as if `pkg/x.py` had come first.
#[test]
fn an_ancestor_add_absorbs_the_folder_below_it() {
    let (mut r, proj, p, scripts) = scripts_first("lsp-folders-absorb", false);
    r.open("top.py");
    let top = r.uri("top.py");
    r.opened("pyright", &top);
    r.open_path(proj.join("scripts/y.py"));
    let y = lsp::path_to_uri(&proj.join("scripts/y.py"));
    r.opened("pyright", &y);
    r.open_path(proj.join("pkg/x.py"));
    let x = lsp::path_to_uri(&proj.join("pkg/x.py"));
    let sent = r.opened("pyright", &x);
    let events: Vec<Value> = sent
        .iter()
        .filter(|m| method(m) == ADD)
        .map(|m| m["params"]["event"].clone())
        .collect();
    assert_eq!(
        events,
        vec![
            json!({"added": [scripts], "removed": []}),
            json!({"added": [p], "removed": [scripts]}),
        ]
    );
    assert_eq!(r.c.folder_health()[0].folders.len(), 2);
    let list = r.c.lsp["pyright"].folders().expect("folders").to_vec();
    assert_eq!(
        list.iter().map(|f| folder(f.path())).collect::<Vec<_>>(),
        vec![r.cwd_folder(), p]
    );
}

/// The same order before `initialize` is answered: the held add of `proj` takes the place of the held
/// `proj/scripts`, so one add goes out once the server is ready, still ahead of `scripts/y.py`'s `didOpen`
/// (R1: the add precedes the `didOpen` it was held for).
#[test]
fn a_held_ancestor_add_drops_the_held_folder_below_it() {
    let (mut r, proj, p, _) = scripts_first("lsp-folders-absorb-held", true);
    r.open("top.py");
    let top = r.uri("top.py");
    r.open_path(proj.join("scripts/y.py"));
    r.open_path(proj.join("pkg/x.py"));
    assert!(!r.c.lsp["pyright"].ready(), "initialize is held");
    std::fs::write(r.dir.join("init.go"), "").expect("write");
    let x = lsp::path_to_uri(&proj.join("pkg/x.py"));
    let y = lsp::path_to_uri(&proj.join("scripts/y.py"));
    let sent = r.opened("pyright", &x);
    assert_eq!(
        trail(&sent, &[ADD, OPEN]),
        vec![
            (OPEN.into(), json!(top)),
            (ADD.into(), json!([p])),
            (OPEN.into(), json!(y)),
            (OPEN.into(), json!(x)),
        ],
        "one add, nothing removed, ahead of y.py's didOpen"
    );
    let list = r.c.lsp["pyright"].folders().expect("folders").to_vec();
    assert_eq!(
        list.iter().map(|f| folder(f.path())).collect::<Vec<_>>(),
        vec![r.cwd_folder(), p]
    );
}

/// The walk runs once per (buffer, path), and not at all for a server that answered `initialize`
/// without folder changes.
#[test]
fn the_walk_runs_once_per_buffer_and_only_while_adds_can_go() {
    let mut r = Rig::new("lsp-folders-walks", CHANGES, false);
    r.put("services/api/Cargo.toml", PKG);
    r.open("top.rs");
    let top = r.uri("top.rs");
    r.opened(RA, &top);
    for _ in 0..3 {
        r.pass();
    }
    assert_eq!(r.c.walks, 1, "once for the open buffer");
    r.open("services/api/src/main.rs");
    let api = r.uri("services/api/src/main.rs");
    r.opened(RA, &api);
    for _ in 0..3 {
        r.pass();
    }
    assert_eq!(r.c.walks, 2, "once more for the second buffer");

    let mut r = Rig::new("lsp-folders-walks-none", NO_CHANGES, false);
    r.put("services/api/Cargo.toml", PKG);
    r.open("top.rs");
    let top = r.uri("top.rs");
    r.opened(RA, &top);
    assert!(r.c.lsp[RA].ready());
    assert_eq!(
        r.c.walks, 1,
        "the spawning file, before the support was known"
    );
    r.open("services/api/src/main.rs");
    let api = r.uri("services/api/src/main.rs");
    r.opened(RA, &api);
    assert_eq!(r.c.walks, 1, "no walk for a server without folder changes");
}

/// An add held before `initialize` is dropped when the server turns out not to take folder changes.
#[test]
fn a_held_add_is_dropped_without_change_support() {
    let mut r = Rig::new("lsp-folders-held-none", NO_CHANGES, true);
    r.put("services/api/Cargo.toml", PKG);
    r.open("top.rs");
    r.open("services/api/src/main.rs");
    assert!(!r.c.lsp[RA].ready(), "initialize is held");
    std::fs::write(r.dir.join("init.go"), "").expect("write");
    let api = r.uri("services/api/src/main.rs");
    let sent = r.opened(RA, &api);
    assert_eq!(adds(&sent), 0);
    assert_eq!(r.c.folder_health()[0].folders, ["."]);
}

/// `:cd` rewrites a buffer's path but not its file: the canonical URI is unchanged, so nothing is closed,
/// opened or added.
#[test]
fn cd_sends_nothing() {
    let mut r = Rig::new("lsp-folders-cd", CHANGES, false);
    r.put("services/api/Cargo.toml", PKG);
    let id = r.open("services/api/src/main.rs");
    let api = r.uri("services/api/src/main.rs");
    r.opened(RA, &api);
    let builds = r.c.text_builds;
    let other = r.cwd.join("services/api/../api/./src/main.rs");
    r.files.get_mut(&id).unwrap().path = other.clone();
    r.pass();
    r.pass();
    assert_eq!(r.c.closes, 0, "no didClose");
    assert_eq!(r.c.text_builds, builds, "no didOpen");
    assert_eq!(r.c.lsp_docs[&id].uri, api);
    assert_eq!(r.c.lsp_docs[&id].path, other);
    assert_eq!(r.c.folder_health()[0].folders, [".", "services/api"]);
}

/// `:untrust` stops the server and its list goes with it; after `:trust` the new server starts with the
/// working directory and the focused file's root only.
#[test]
fn untrust_and_trust_reset_the_list() {
    let mut r = Rig::new("lsp-folders-trust", CHANGES, false);
    r.put("services/api/Cargo.toml", PKG);
    r.put("services/web/Cargo.toml", PKG);
    r.open("services/api/src/main.rs");
    r.open("services/web/src/main.rs");
    let web = r.uri("services/web/src/main.rs");
    let sent = r.opened(RA, &web);
    assert_eq!(adds(&sent), 1);
    let mut sched = crate::sched::Scheduler::new(crate::sched::Mode::Tick);
    assert_eq!(r.c.revoke_trust(&mut sched), 1);
    assert!(r.c.folder_health().is_empty());
    r.c.grant_trust(&mut Status::default());
    let want = json!([r.cwd_folder(), r.folder("services/web")]);
    let sent = r.until(RA, |s| {
        s.first()
            .is_some_and(|m| method(m) == "initialize" && m["params"]["workspaceFolders"] == want)
            && s.iter().any(|m| is_open(m, &web))
    });
    assert_eq!(adds(&sent), 0);
}

/// `RUSE_LSP_ROOT=cwd`: no folder capability and no `workspaceFolders` in `initialize` (the `rootUri`
/// stays canonical), `workspace/workspaceFolders` answered `null`, no add; `:checkhealth` lists no
/// folders and names the switch.
#[test]
fn the_kill_switch_sends_no_folders() {
    let mut r = Rig::at("lsp-folders-kill-switch", CHANGES, false, true);
    r.c.root_switch = true;
    r.put("services/api/Cargo.toml", PKG);
    r.put("services/web/Cargo.toml", PKG);
    r.open("services/api/src/main.rs");
    r.open("services/web/src/main.rs");
    let web = r.uri("services/web/src/main.rs");
    let sent = r.until(RA, |s| {
        s.iter().any(|m| is_open(m, &web)) && folders_answer(s).is_some()
    });
    let init = &sent[0]["params"];
    assert!(init.get("workspaceFolders").is_none(), "{init}");
    assert!(init["capabilities"]["workspace"]
        .get("workspaceFolders")
        .is_none());
    let canon = std::fs::canonicalize(&r.cwd).unwrap();
    assert_eq!(init["rootUri"], lsp::path_to_uri(&canon));
    assert_eq!(folders_answer(&sent), Some(Value::Null));
    assert_eq!(adds(&sent), 0);
    assert!(r.c.folder_health().is_empty());
    assert!(r.c.root_switch());
}

/// RFC-0045 R3: a Cargo registry, a rustup toolchain and a GOMODCACHE file under locations taken from an
/// injected environment (never the real `~/.cargo`), outside every trusted root.
struct Libs {
    registry: PathBuf,
    toolchain: PathBuf,
    gomod: PathBuf,
}

impl Rig {
    /// Lay out the library files beside the working directory and point the coordinator's library
    /// locations at them (`CARGO_HOME`, `RUSTUP_HOME`, `GOMODCACHE`).
    fn libraries(&mut self) -> Libs {
        let put = |rel: &str| {
            let p = self.dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "fn f() {}\n").unwrap();
            p
        };
        let crate_dir = "cargo/registry/src/index.crates.io-1949cf8c6b5b557f/serde-1.0.0";
        put(&format!("{crate_dir}/Cargo.toml"));
        let libs = Libs {
            registry: put(&format!("{crate_dir}/src/lib.rs")),
            toolchain: put(
                "rustup/toolchains/stable-x86_64-unknown-linux-gnu/lib/rustlib/src/rust/library/core/src/lib.rs",
            ),
            gomod: put("gomod/golang.org/x/text@v0.14.0/language/tags.go"),
        };
        let (cargo, rustup, gomod) = (
            self.dir.join("cargo"),
            self.dir.join("rustup"),
            self.dir.join("gomod"),
        );
        self.c
            .inject_libraries(lsp::libraries::Libraries::from_vars(|k| match k {
                "CARGO_HOME" => Some(cargo.clone().into_os_string()),
                "RUSTUP_HOME" => Some(rustup.clone().into_os_string()),
                "GOMODCACHE" => Some(gomod.clone().into_os_string()),
                _ => None,
            }));
        for f in [&libs.registry, &libs.toolchain, &libs.gomod] {
            assert!(!crate::config::trust::file_in_roots(f, [self.cwd.clone()]));
        }
        libs
    }

    /// Focus buffer `id` again and run one pass.
    fn refocus(&mut self, id: DocumentId) {
        self.ws.focus_buffer(id);
        self.pass();
    }
}

fn file_uri(path: &Path) -> String {
    lsp::path_to_uri(&std::fs::canonicalize(path).unwrap())
}

/// A registry, a toolchain and a GOMODCACHE file each reach the kind's running server, unwalked and with
/// no folder added; requests on them go to it.
#[test]
fn library_files_reach_the_running_server() {
    let mut r = Rig::new("lsp-libs-running", CHANGES, false);
    let libs = r.libraries();
    r.open("src/main.rs");
    let main = r.uri("src/main.rs");
    r.opened(RA, &main);
    let walks = r.c.walks;
    for f in [&libs.registry, &libs.toolchain] {
        let id = r.open_path(f.clone());
        let sent = r.opened(RA, &file_uri(f));
        assert_eq!(adds(&sent), 0, "a library file adds no folder");
        assert_eq!(
            r.c.focused_server(&r.ws, &r.files),
            Some((RA, file_uri(f))),
            "requests go to the running server"
        );
        assert!(r.c.lsp_docs.contains_key(&id));
    }
    assert_eq!(r.c.walks, walks, "a library file is not walked");
    assert_eq!(r.c.folder_health()[0].folders, ["."]);

    r.open("main.go");
    let go = r.uri("main.go");
    r.opened("gopls", &go);
    r.open_path(libs.gomod.clone());
    let sent = r.opened("gopls", &file_uri(&libs.gomod));
    assert_eq!(adds(&sent), 0);
    assert_eq!(
        sent[0]["params"]["workspaceFolders"],
        json!([r.cwd_folder()])
    );
}

/// With no server of its kind running, a library file starts none and is not served, even under a
/// trusted root that holds the cache (a trusted `~`); a command on it says why. Once a project file
/// starts the server, the library buffer is served on its next sync, still with no add.
#[test]
fn a_library_file_starts_no_server() {
    let mut r = Rig::new("lsp-libs-no-server", CHANGES, false);
    let libs = r.libraries();
    let holder = r.dir.to_path_buf();
    r.c.set_trusted_roots(vec![holder]);
    let reg = r.open_path(libs.registry.clone());
    r.open_path(libs.gomod.clone());
    for _ in 0..3 {
        r.pass();
    }
    assert!(r.c.lsp.is_empty(), "no server started");
    assert!(!r.dir.join(format!("{RA}.pwd")).exists());
    assert!(!r.dir.join("gopls.pwd").exists());
    assert_eq!(
        r.c.refusal(&r.ws, &r.files),
        (crate::app::lsp_coordinator::LIBRARY_NOTICE, false)
    );
    assert_eq!(r.c.walks, 0);

    r.open("src/main.rs");
    let main = r.uri("src/main.rs");
    let sent = r.opened(RA, &main);
    assert_eq!(
        sent[0]["params"]["workspaceFolders"],
        json!([r.cwd_folder()])
    );
    r.refocus(reg);
    let sent = r.opened(RA, &file_uri(&libs.registry));
    assert_eq!(adds(&sent), 0);
    assert_eq!(r.c.walks, 1, "only the project file was walked");
}

/// `RUSE_LSP_ROOT=cwd` turns the routing off: a library file is refused as today, though its kind's
/// server runs.
#[test]
fn the_kill_switch_refuses_library_files() {
    let mut r = Rig::new("lsp-libs-kill-switch", CHANGES, false);
    let libs = r.libraries();
    r.c.root_switch = true;
    r.open("src/main.rs");
    let main = r.uri("src/main.rs");
    r.opened(RA, &main);
    r.open_path(libs.registry.clone());
    assert_eq!(
        r.c.refusal(&r.ws, &r.files),
        (crate::app::lsp_coordinator::OUTSIDE_ROOT_NOTICE, true)
    );
    r.open("src/other.rs");
    let other = r.uri("src/other.rs");
    let sent = r.opened(RA, &other);
    assert!(
        !sent.iter().any(|m| is_open(m, &file_uri(&libs.registry))),
        "{sent:?}"
    );
}

/// A symbolic link from inside a library location to an untrusted directory, and `..` out of one, are
/// placed by their canonical target: refused, though the kind's server runs.
#[test]
fn a_link_out_of_a_library_location_is_refused() {
    let mut r = Rig::new("lsp-libs-link", CHANGES, false);
    r.libraries();
    let untrusted = r.dir.join("untrusted");
    std::fs::create_dir_all(&untrusted).unwrap();
    std::fs::write(untrusted.join("evil.rs"), "fn f() {}\n").unwrap();
    let src = r.dir.join("cargo/registry/src");
    std::os::unix::fs::symlink(&untrusted, src.join("linked")).unwrap();
    r.open("src/main.rs");
    let main = r.uri("src/main.rs");
    r.opened(RA, &main);
    let linked = r.open_path(src.join("linked/evil.rs"));
    assert_eq!(
        r.c.refusal(&r.ws, &r.files),
        (crate::app::lsp_coordinator::OUTSIDE_ROOT_NOTICE, true)
    );
    let dotdot = r.open_path(src.join("../../../untrusted/evil.rs"));
    r.open("src/other.rs");
    let other = r.uri("src/other.rs");
    let sent = r.opened(RA, &other);
    assert!(
        !sent.iter().any(|m| method(m) == OPEN
            && m["params"]["textDocument"]["uri"]
                .as_str()
                .is_some_and(|u| u.ends_with("evil.rs"))),
        "{sent:?}"
    );
    assert!(!r.c.lsp_docs.contains_key(&linked));
    assert!(!r.c.lsp_docs.contains_key(&dotdot));
}

fn write(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "let x = 1;\n").unwrap();
    path.to_path_buf()
}

/// The constructor drops a library location that holds the working directory: a Go contributor working
/// in `$GOROOT/src` keeps the trusted-root rule there (Root, so gopls may start), while the module
/// cache beside it stays a library location.
#[test]
fn a_working_directory_inside_a_library_location_keeps_the_root_rule() {
    let d = crate::TestDir::new("lsp-libs-cwd-in-goroot");
    let (goroot, cache) = (d.join("goroot"), d.join("modcache"));
    let own = write(&goroot.join("src/fmt/print.go"));
    let dep = write(&cache.join("golang.org/x/text@v0.14.0/x.go"));
    let env = lsp::libraries::Libraries::from_vars(|k| match k {
        "GOROOT" => Some(goroot.clone().into_os_string()),
        "GOMODCACHE" => Some(cache.clone().into_os_string()),
        _ => None,
    });
    let mut c = LspCoordinator::new_with_libraries(
        goroot.join("src"),
        crate::config::trust::Trusted::test(true),
        env,
    );
    let mut ws = Workspace::new(&b""[..]);
    let (a, b) = (ws.focused_buffer(), ws.add_buffer(&b""[..], None));
    assert_eq!(
        c.file_place(a, &own),
        crate::app::lsp_coordinator::Place::Root
    );
    assert_eq!(
        c.file_place(b, &dep),
        crate::app::lsp_coordinator::Place::Library
    );
}

/// A trusted root inside a library location makes that location none, so the trusted project there is
/// Root, as the working directory's would be; taking the root away restores the location.
#[test]
fn a_trusted_root_inside_a_library_location_stays_root() {
    let mut r = Rig::new("lsp-libs-trusted-in-cache", CHANGES, false);
    let libs = r.libraries();
    let project = r.dir.join("gomod/example.com/mine@v0.0.0");
    let own = write(&project.join("main.go"));
    let mut ws = Workspace::new(&b""[..]);
    let ids: Vec<DocumentId> = (0..3).map(|_| ws.add_buffer(&b""[..], None)).collect();
    assert_eq!(
        r.c.file_place(ids[0], &own),
        crate::app::lsp_coordinator::Place::Library
    );
    r.c.set_trusted_roots(vec![project.clone()]);
    assert_eq!(
        r.c.file_place(ids[0], &own),
        crate::app::lsp_coordinator::Place::Root
    );
    assert_eq!(
        r.c.file_place(ids[1], &libs.registry),
        crate::app::lsp_coordinator::Place::Library,
        "another kind's location is kept"
    );
    r.c.set_trusted_roots(Vec::new());
    assert_eq!(
        r.c.file_place(ids[2], &libs.gomod),
        crate::app::lsp_coordinator::Place::Library
    );
}

/// A server edit never touches a library file, even under a trusted root that holds the cache (a trusted
/// `~`): the entry is skipped, never opened, and counted as outside, so a server `applyEdit` replies
/// `applied: false`; the project file in the same edit is applied.
#[test]
fn a_server_edit_never_touches_a_library_file() {
    let mut r = Rig::new("lsp-libs-edit", CHANGES, false);
    let libs = r.libraries();
    let holder = r.dir.to_path_buf();
    r.c.set_trusted_roots(vec![holder]);
    let own = write(&r.cwd.join("src/a.rs"));
    let mut ws = Workspace::new(&b""[..]);
    let mut files = Files::new();
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut recorded = Vec::new();
    let rename = |p: &Path| {
        let target = lsp::protocol::EditTarget {
            uri: lsp::path_to_uri(p),
            version: None,
        };
        (target, vec![((0, 4), (0, 5), "y".to_string())])
    };
    let done = crate::app::lsp_coordinator::workspace_edit::apply_edit_for_test(
        vec![rename(&libs.registry), rename(&own)],
        &r.c.edit_scope(),
        &mut ws,
        &mut files,
        &mut highlighters,
        &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
    );
    // Declined whole (#2418): the library entry fails, so the project's file is not edited either.
    let refusal = done.as_ref().expect_err("declined");
    assert_eq!(
        (refusal.index, refusal.cause),
        (
            0,
            crate::app::lsp_coordinator::resource_ops::Cause::Protected
        ),
        "{done:?}"
    );
    assert_eq!(files.len(), 0, "no file was opened");
    assert_eq!(
        std::fs::read_to_string(&libs.registry).unwrap(),
        "fn f() {}\n"
    );
    let reply = crate::app::lsp_coordinator::workspace_edit::server_edit_reply(Ok(&done));
    assert_eq!(reply["applied"], json!(false), "{reply:?}");
    assert_eq!(reply["failedChange"], json!(0), "{reply:?}");
}

/// Apply a rename of `x` on line 0 in the file at `path` through coordinator `c`'s edit scope: whether it
/// was applied (else it was skipped as outside).
fn edits(c: &LspCoordinator, path: &Path) -> bool {
    let mut ws = Workspace::new(&b""[..]);
    let mut files = Files::new();
    let mut highlighters = crate::app::dispatch::Highlighters::new();
    let mut recorded = Vec::new();
    let target = lsp::protocol::EditTarget {
        uri: lsp::path_to_uri(path),
        version: None,
    };
    let done = crate::app::lsp_coordinator::workspace_edit::apply_edit_for_test(
        vec![(target, vec![((0, 4), (0, 5), "y".to_string())])],
        &c.edit_scope(),
        &mut ws,
        &mut files,
        &mut highlighters,
        &mut |ws, ex| crate::app::dispatch::run_ex(ex, ws, &mut recorded),
    );
    match done {
        Ok(applied) => applied.files == 1,
        Err(r) => {
            assert!(
                matches!(
                    r.cause,
                    crate::app::lsp_coordinator::resource_ops::Cause::Outside
                        | crate::app::lsp_coordinator::resource_ops::Cause::Protected
                ),
                "{r:?}"
            );
            false
        }
    }
}

/// The places of `paths`, each checked as a fresh buffer.
fn places(c: &mut LspCoordinator, paths: &[&Path]) -> Vec<crate::app::lsp_coordinator::Place> {
    let mut ws = Workspace::new(&b""[..]);
    paths
        .iter()
        .map(|p| {
            let id = ws.add_buffer(&b""[..], None);
            c.file_place(id, p)
        })
        .collect()
}

/// The review's probe: a trusted root holding the cache and a trusted project inside its module cache.
/// The project is Root and editable; every other module there stays protected: Outside (no server, no
/// walk, no folder) and no edit, under the kill-switch too.
#[test]
fn a_trusted_project_inside_a_cache_leaves_the_rest_protected() {
    use crate::app::lsp_coordinator::Place::{Outside, Root};
    let mut r = Rig::new("lsp-libs-probe", CHANGES, false);
    let libs = r.libraries();
    let mine = r.dir.join("gomod/example.com/mine@v0.0.0");
    let own = write(&mine.join("main.go"));
    let holder = r.dir.to_path_buf();
    r.c.set_trusted_roots(vec![holder, mine]);
    assert_eq!(places(&mut r.c, &[&own, &libs.gomod]), [Root, Outside]);
    assert!(edits(&r.c, &own));
    assert!(!edits(&r.c, &libs.gomod), "another module is not edited");
    r.c.root_switch = true;
    assert_eq!(
        places(&mut r.c, &[&own, &libs.gomod, &libs.registry]),
        [Root, Outside, Outside],
        "the protected placement stays under the kill-switch"
    );
    assert!(!edits(&r.c, &libs.registry));
}

/// A trusted `~` with the working directory in one registry crate: the routing set drops the registry,
/// but the other crates stay protected (Outside, never edited); the working directory's crate is Root.
#[test]
fn a_working_directory_in_one_crate_leaves_the_others_protected() {
    use crate::app::lsp_coordinator::Place::{Outside, Root};
    let d = crate::TestDir::new("lsp-libs-cwd-in-registry");
    let src = d.join("cargo/registry/src/index.crates.io-1");
    let own = write(&src.join("mine-0.1.0/src/lib.rs"));
    let other = write(&src.join("serde-1.0.0/src/lib.rs"));
    let cargo = d.join("cargo").into_os_string();
    let env = lsp::libraries::Libraries::from_vars(|k| (k == "CARGO_HOME").then(|| cargo.clone()));
    let mut c = LspCoordinator::new_with_libraries(
        src.join("mine-0.1.0"),
        crate::config::trust::Trusted::test(true),
        env,
    );
    c.root_switch = false;
    c.set_trusted_roots(vec![d.to_path_buf()]);
    assert_eq!(places(&mut c, &[&own, &other]), [Root, Outside]);
    assert!(edits(&c, &own));
    assert!(!edits(&c, &other));
}

/// `GOROOT=/` routes nothing (the location holds the working directory, so the routing set drops it)
/// and refuses no ordinary project file: the working directory and a trusted root are carved out, and a
/// file elsewhere is Outside as it always was.
#[test]
fn goroot_slash_routes_nothing_and_refuses_no_project_file() {
    use crate::app::lsp_coordinator::Place::{Outside, Root};
    let d = crate::TestDir::new("lsp-libs-goroot-slash");
    let own = write(&d.join("cwd/main.go"));
    let trusted = write(&d.join("trusted/lib.go"));
    let elsewhere = write(&d.join("elsewhere/x.go"));
    let env = lsp::libraries::Libraries::from_vars(|k| (k == "GOROOT").then(|| "/".into()));
    assert_eq!(env.locations().len(), 1);
    let mut c = LspCoordinator::new_with_libraries(
        d.join("cwd"),
        crate::config::trust::Trusted::test(true),
        env,
    );
    c.root_switch = false;
    c.set_trusted_roots(vec![d.join("trusted")]);
    assert_eq!(
        places(&mut c, &[&own, &trusted, &elsewhere]),
        [Root, Root, Outside]
    );
    assert!(edits(&c, &own) && edits(&c, &trusted));
    assert!(!edits(&c, &elsewhere));
}

/// #2434: pyright 1.1.414 clears the diagnostics of a file whose folder an ancestor add removed, and
/// publishes them again only at its next `didChange` (#2363's probe). So `scripts/y.py`, open under the
/// removed `proj/scripts`, is sent again whole at its next version (2) after the folder change; the other
/// files are not.
#[test]
fn a_document_under_a_removed_folder_is_sent_again() {
    const CHANGE: &str = "textDocument/didChange";
    let (mut r, proj, p, scripts) = scripts_first("lsp-folders-refresh", false);
    r.open("top.py");
    let top = r.uri("top.py");
    r.opened("pyright", &top);
    let y = lsp::path_to_uri(&proj.join("scripts/y.py"));
    let y_id = r.open_path(proj.join("scripts/y.py"));
    r.opened("pyright", &y);
    let x = lsp::path_to_uri(&proj.join("pkg/x.py"));
    r.open_path(proj.join("pkg/x.py"));
    let sent = r.until("pyright", |s| s.iter().any(|m| method(m) == CHANGE));
    let at = |pred: &dyn Fn(&Value) -> bool| sent.iter().position(pred).expect("sent");
    let absorbed = at(&|m| method(m) == ADD && m["params"]["event"]["removed"] == json!([scripts]));
    assert_eq!(
        sent[absorbed]["params"]["event"]["added"],
        json!([p]),
        "the ancestor's add"
    );
    let changes: Vec<&Value> = sent.iter().filter(|m| method(m) == CHANGE).collect();
    assert_eq!(changes.len(), 1, "{changes:?}");
    let change = &changes[0]["params"];
    assert_eq!(change["textDocument"], json!({"uri": y, "version": 2}));
    assert_eq!(
        change["contentChanges"],
        json!([{"text": "fn main() {}\n"}]),
        "the whole text"
    );
    assert!(absorbed < at(&|m| method(m) == CHANGE), "after the removal");
    assert!(sent.iter().any(|m| is_open(m, &x)));
    // A later pass sends nothing more for it.
    r.pass();
    r.until("pyright", |s| s.iter().any(|m| is_open(m, &x)));
    let again = r.sent("pyright");
    assert_eq!(again.iter().filter(|m| method(m) == CHANGE).count(), 1);
    // The resend took version 2: the next edit of y.py goes at 3.
    r.ws.focus_buffer(y_id);
    let typed = vec![(BytePos(0), BytePos(0), "# a\n".to_string())];
    assert!(r.ws.apply_edits(&typed, TransactionOrigin::UserInput));
    let sent = r.until("pyright", |s| {
        s.iter().filter(|m| method(m) == CHANGE).count() == 2
    });
    let edit = &sent
        .iter()
        .rfind(|m| method(m) == CHANGE)
        .expect("a change")["params"];
    assert_eq!(edit["textDocument"], json!({"uri": y, "version": 3}));
}

/// #2434 with a displaced copy: two buffers on `scripts/y.py` share the server's copy (#2323), which follows
/// the one that synced last; the other is displaced. The folder change sends y.py again once, from the
/// buffer the server holds, at the URI's next version; the displaced one is skipped.
#[test]
fn a_displaced_copy_under_a_removed_folder_is_not_sent_again() {
    const CHANGE: &str = "textDocument/didChange";
    let (mut r, proj, _, _) = scripts_first("lsp-folders-refresh-shared", false);
    r.open("top.py");
    let top = r.uri("top.py");
    r.opened("pyright", &top);
    let y = lsp::path_to_uri(&proj.join("scripts/y.py"));
    r.open_path(proj.join("scripts/y.py"));
    r.opened("pyright", &y);
    // The second buffer joins the copy with its text as the URI's next change (version 2).
    let holder = r.open_path(proj.join("scripts/y.py"));
    let joined = r.until("pyright", |s| s.iter().any(|m| method(m) == CHANGE));
    let versions = |sent: &[Value]| -> Vec<Value> {
        sent.iter()
            .filter(|m| method(m) == CHANGE)
            .map(|m| m["params"]["textDocument"]["version"].clone())
            .collect()
    };
    assert_eq!(versions(&joined), vec![json!(2)]);
    let x = lsp::path_to_uri(&proj.join("pkg/x.py"));
    r.open_path(proj.join("pkg/x.py"));
    r.until("pyright", |s| s.iter().any(|m| is_open(m, &x)));
    // An edit in the holder after the folder change goes out after every resend (one writer, in order):
    // once it is read, the resends are all there.
    r.ws.focus_buffer(holder);
    let typed = vec![(BytePos(0), BytePos(0), "# a\n".to_string())];
    assert!(r.ws.apply_edits(&typed, TransactionOrigin::UserInput));
    let edited = |m: &Value| {
        method(m) == CHANGE && m["params"]["contentChanges"][0]["text"] == "# a\nfn main() {}\n"
    };
    let sent = r.until("pyright", |s| s.iter().any(edited));
    assert_eq!(
        versions(&sent),
        vec![json!(2), json!(3), json!(4)],
        "one resend, then the edit"
    );
}
