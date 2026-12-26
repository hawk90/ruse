//! The sync phase: spawn the focused buffer's server once (trust-gated, its environment reported), then
//! `didOpen` the buffer to it or sync it on a change, closing a document whose file moved out of what its
//! server may see (RFC-0045 R1).

use std::path::Path;

use ruse_core::{DocumentId, DocumentSnapshot, Workspace};

use super::super::doc_sync::{LspDoc, SentText};
use super::super::supervisor::ServerState;
use super::super::{env_notice, LspCoordinator, Place, UNTRUSTED_NOTICE};
use crate::app::dispatch::Files;
use crate::app::messages::{Kind, Msg, Status};
use crate::lsp::roots::Folder;
use crate::lsp::sync::CrFlag;
use crate::lsp::{self, LspClient};
use crate::sched::Scheduler;

impl LspCoordinator {
    /// The sync phase: spawn the focused buffer's server once (trust-gated), then didOpen the buffer once
    /// per client instance or sync it on a change ([`LspCoordinator::sync_doc`]). Returns the URI the
    /// server knows the buffer by, if any.
    pub(super) fn sync_focused(
        &mut self,
        ws: &Workspace,
        id: DocumentId,
        files: &Files,
        doc: &DocumentSnapshot,
        status: &mut Status,
        sched: &mut Scheduler,
    ) -> Option<String> {
        let bf = files.get(&id)?;
        let server = bf
            .path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(lsp::server_for_ext);
        // RFC-0045 R1: a document opened to a server stays open only while the session is trusted, its
        // file's kind is still that server's, the file lies inside a trusted root and its URI is the one
        // the server knows (made again only when the buffer's path changed, so `:cd`, which rewrites the
        // path but not the file, sends nothing). Otherwise (`:saveas` to another file, kind or root) it
        // is closed and its diagnostics go; the open path below opens it again where it now qualifies.
        self.check_moved(id, &bf.path, server.as_ref().map(|(k, _, _)| *k));
        let (key, cmd, lang) = server?;
        // INV-TRUST-1 / D-058: never spawn a server (which runs workspace code) in an untrusted
        // workspace. Say why once, instead of failing silently.
        if self.trusted.is_none() {
            if !self.trust_notice_shown {
                self.trust_notice_shown = true;
                status.warn(UNTRUSTED_NOTICE);
            }
            return None;
        }
        // INV-TRUST-1 / #1933: trusting the working directory does not trust a file elsewhere — a server
        // given it loads the project configuration found next to it. Only a file inside a trusted root is
        // handed to a server (no spawn for it, no didOpen / didChange).
        // RFC-0045 R3 (D-086 Q1): a file under a library location of its kind (a dependency's source) goes
        // to the kind's running server only: it is not walked, adds no folder and starts no server, so
        // with none running it is not served.
        let library = match self.file_place(id, &bf.path) {
            Place::Outside => {
                self.notice_outside_root(id, status);
                return None;
            }
            Place::Library => {
                if !self.lsp.contains_key(key) {
                    return None;
                }
                true
            }
            Place::Root => false,
        };
        // RFC-0045 R2: the project root, for a kind with folder adds, while the server may take them (its
        // support is unknown until `initialize` is answered).
        let adds = lsp::roots::adds_folders(key) && !self.root_switch && !library;
        let client = self.lsp.get(key);
        let open_here = self.lsp_docs.get(&id).is_some_and(|d| {
            d.server == key && client.is_some_and(|c| c.generation() == d.client_gen)
        });
        let walk = adds && !open_here && client.is_none_or(|c| !c.ready() || c.folder_changes());
        let detected = if walk {
            self.project_root(id, &bf.path, key)
        } else {
            None
        };
        // A kind without nested adds gets only a root outside every folder announced or held.
        let nested = lsp::roots::adds_nested(key);
        // Spawn the server once per the kind's state (RFC-0046 R7: a kind that failed is not retried each
        // frame, one waiting out its backoff waits, a stopped one starts for a file loaded since).
        // Its reader and writer are the scheduler's lanes for it (RFC-0038 slice 2).
        let start = !self.lsp.contains_key(key) && self.may_spawn(key, bf.load);
        if start && self.held(key) {
            // Its old server is still being stopped (RFC-0050, D-087): the start waits for the stop's end.
            self.note_then_start(key, bf.load);
        } else if start {
            let recovering = matches!(
                self.supervised.get(key).map(|s| s.state),
                Some(ServerState::Recovering { .. })
            );
            if recovering {
                // A restart that came due with no document of the kind to start it with (R6b).
                self.restart(key, status, sched);
            } else {
                // The kind's folders when it ran before (R6c); else the working directory, and the
                // spawning file's root when it differs (as nvim sends the root in `initialize`), so the
                // first file needs no add.
                let folders = self.restart_folders(key).unwrap_or_else(|| {
                    (!self.root_switch).then(|| {
                        let mut folders = vec![Folder::new(self.cwd_canon.clone())];
                        if let Some(d) = detected
                            .as_ref()
                            .filter(|d| nested || !d.root.path().starts_with(&self.cwd_canon))
                        {
                            let root = Folder::of(&d.root);
                            if !folders.contains(&root) {
                                crate::observe::log::lsp_folder_added(key, d.group, root.path());
                                folders.push(root);
                            }
                        }
                        folders
                    })
                });
                self.spawn_server(key, cmd, folders, status, sched);
            }
        }
        let client = self.lsp.get_mut(key)?;
        let opened = self
            .lsp_docs
            .get(&id)
            .filter(|d| d.server == key && d.client_gen == client.generation())
            .map(|d| d.uri.clone());
        if let Some(uri) = opened {
            self.sync_doc(id, doc, bf.fmt.final_newline);
            return Some(uri);
        }
        // RFC-0044 5b: a client that cannot answer is given nothing, and no text is built for it.
        if !client.answers() {
            return self.lsp_docs.get(&id).map(|d| d.uri.clone());
        }
        // RFC-0045 R1: a root no announced folder equals (for a kind without nested adds, none holds) is
        // added before the `didOpen` (held, in order, before `initialize` is answered). For a kind without
        // nested adds it absorbs the folders below it, so the list never nests whatever the open order.
        if let Some(d) = detected
            .as_ref()
            .filter(|d| nested || !client.folder_holds(d.root.path()))
        {
            if client.add_folder(Folder::of(&d.root), !nested) {
                crate::observe::log::lsp_folder_added(key, d.group, d.root.path());
            }
        }
        self.open_doc(ws, id, key, lang, bf, doc)
    }

    /// `didOpen` document `id` (its file `bf`, its text `doc`) to kind `key`'s client as language `lang`,
    /// recording what was sent for that client instance (RFC-0044), or, when another buffer holds the URI
    /// open to it, join that copy (#2323). The URI the server knows it by; `None` when there is no client
    /// that answers.
    pub(in crate::app::lsp_coordinator) fn open_doc(
        &mut self,
        ws: &Workspace,
        id: DocumentId,
        key: &'static str,
        lang: &'static str,
        bf: &crate::app::dispatch::BufferFile,
        doc: &DocumentSnapshot,
    ) -> Option<String> {
        let gen = self.lsp.get(key).filter(|c| c.answers())?.generation();
        // The server sees the file's view: without `'endofline'` the buffer's final newline is not part of
        // it (nvim's `_buf_get_full_text`, RFC-0024 §3).
        let eol = bf.fmt.final_newline;
        let uri = doc_uri(&bf.path);
        let saves = ws.document(id).map_or(0, ruse_core::Document::saves);
        // #2323: another buffer already holds this URI open to the client (two spellings of a file that did
        // not exist yet): the server keeps one copy, so this buffer joins it with no `didOpen` and sends
        // its text as the URI's next change.
        let mut shared = false;
        for (other, d) in &mut self.lsp_docs {
            if *other != id && d.server == key && d.client_gen == gen && d.uri == uri {
                d.shared = true;
                shared = true;
            }
        }
        if shared {
            let mut entry = LspDoc::new(uri.clone(), doc.revision(), eol, key, gen, saves, None);
            entry.path.clone_from(&bf.path);
            entry.shared = true;
            entry.displaced = true;
            self.lsp_docs.insert(id, entry);
            self.sync_doc(id, doc, eol);
            return Some(uri);
        }
        let client = self.lsp.get_mut(key)?;
        let cr = CrFlag::unknown();
        #[cfg(test)]
        {
            self.text_builds += 1;
        }
        let sent = client
            .did_open(&uri, lang, 1, doc.clone(), eol, cr.share())
            .then(|| SentText {
                snap: doc.clone(),
                eol,
                lone_cr: cr,
                ranged_since_full: 0,
                opened: true,
            });
        let mut entry = LspDoc::new(uri.clone(), doc.revision(), eol, key, gen, saves, sent);
        entry.path.clone_from(&bf.path);
        self.lsp_docs.insert(id, entry);
        Some(uri)
    }

    /// The moved-document check of buffer `id` (RFC-0045 R1), whose file is now at `path`, of server kind
    /// `kind`: its open document is kept only while the session is trusted, `kind` is the server it was
    /// opened to, the file lies inside a trusted root and its canonical URI is the one sent; otherwise it
    /// is closed (`didClose` to its server) and its diagnostics are dropped.
    fn check_moved(&mut self, id: DocumentId, path: &Path, kind: Option<&'static str>) {
        let Some((server, same_path)) = self.lsp_docs.get(&id).map(|d| (d.server, d.path == path))
        else {
            return;
        };
        let keep = self.trusted.is_some()
            && kind == Some(server)
            && self.file_trusted(id, path)
            && (same_path
                || self
                    .lsp_docs
                    .get(&id)
                    .is_some_and(|d| d.uri == doc_uri(path)));
        if keep {
            if let Some(d) = self.lsp_docs.get_mut(&id) {
                if !same_path {
                    d.path = path.to_path_buf();
                }
            }
        } else if let Some(old) = self.lsp_docs.remove(&id) {
            self.close_doc(&old);
            self.diagnostics.remove(id);
            self.diag_jobs.forget(id);
        }
    }

    /// Start server `key` as `cmd` in the working directory, announcing `folders` (`None` under the
    /// `RUSE_LSP_ROOT=cwd` kill-switch), its reader and writer on lanes registered with `sched`. A server that
    /// cannot be started (most often: not installed) is reported, as a warning with code
    /// `lsp.spawn_failed` (#773, RFC-0041 N9); its `lsp.spawn_failed` event carries the code and stays the
    /// one log record, shown once a session per key (the N9 guard, RFC-0046 R2). The kind's state is set:
    /// `Starting`, or `Failed { lsp.spawn_failed }`, which is never retried.
    pub(in crate::app::lsp_coordinator) fn spawn_server(
        &mut self,
        key: &'static str,
        cmd: crate::platform::child::Spec,
        folders: Option<Vec<Folder>>,
        status: &mut Status,
        sched: &mut Scheduler,
    ) {
        // A backstop (RFC-0050): a kind whose old server is still being stopped is never started over it
        // (D-087: one live process per kind; its lanes are still registered). The gates before this one
        // (`Supervised::due`, the sync's check) keep any caller from getting here.
        if self.held(key) {
            crate::observe::log::lsp_spawn_held(key);
            self.note_then_start(key, crate::app::dispatch::last_load());
            return;
        }
        #[cfg(test)]
        let cmd = self.fake_server.as_ref().map_or(cmd, |script| {
            let mut fake = crate::platform::child::Spec::new("sh");
            fake.args(["-c", &script.replace("{key}", key)]);
            fake
        });
        #[cfg(test)]
        let cmd = self
            .fake_program
            .as_ref()
            .map_or(cmd, crate::platform::child::Spec::new);
        let mut cmd = cmd;
        let program = Path::new(cmd.get_program())
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        // The server runs in the working directory the session started in, not wherever `:cd` went
        // (RFC-0045 R1).
        cmd.current_dir(&self.cwd);
        // INV-TRUST-1 (#2477): no server without the user's trust; the gates before this one hold it back,
        // and the spawn needs the token they checked for.
        let Some(trusted) = self.trusted.as_ref() else {
            return;
        };
        let pump = sched.pump();
        let (client, report) = LspClient::spawn_with(
            cmd,
            trusted,
            (&self.root_uri, folders),
            &self.env_policy,
            std::env::vars_os(),
            pump.clone(),
        );
        let Some(c) = client else {
            self.note_spawn(key, false, &program);
            if self.spawn_failure_shown.insert(key.to_string()) {
                status.give_logged(Msg::coded(
                    Kind::Warning,
                    format!(
                        "language server {key} failed to start: {program} is not installed, not on \
                         PATH, or not executable"
                    ),
                    crate::ui::codes::LSP_SPAWN_FAILED,
                ));
            }
            return;
        };
        self.note_spawn(key, true, &program);
        sched.register_lsp(key, &pump);
        self.note_env(key, report, status);
        // A new server is not hung (#2362): not after `:untrust` and `:trust`, nor after a restart.
        self.hung.remove(key);
        self.lsp.insert(key.to_string(), c);
    }

    /// Keep server `key`'s environment report for `:checkhealth`, and show the credential notice the first
    /// time in the session a server receives such names while the user has not decided (D-077).
    pub(in crate::app::lsp_coordinator) fn note_env(
        &mut self,
        key: &str,
        report: crate::platform::child::env::EnvReport,
        status: &mut Status,
    ) {
        if !report.received.is_empty() && !self.env_acknowledged && !self.env_notice_shown {
            self.env_notice_shown = true;
            status.warn(env_notice(key, report.received.len()));
        }
        self.env_reports.insert(key.to_string(), report);
    }
}

/// The URI a server knows the file at `path` by: its canonical path's (#2313), or the path's own when it
/// cannot be resolved.
fn doc_uri(path: &Path) -> String {
    // A file that does not exist yet cannot be canonicalized: a relative path is made absolute against the
    // working directory, or `./x.rs` would become `file://./x.rs`, `.` its authority (#2323), and its
    // nearest existing directory is canonicalized, the missing rest joined on, so the URI takes the form
    // `rootUri` does (#2313: a symbolically linked working directory, macOS's `/tmp`).
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path).map(|abs| canonical_ancestor(&abs)))
        .map_or_else(|_| lsp::path_to_uri(path), |p| lsp::path_to_uri(&p))
}

/// The absolute `path` with its nearest existing ancestor canonicalized and the missing rest joined on;
/// `path` itself when no ancestor resolves.
fn canonical_ancestor(path: &Path) -> std::path::PathBuf {
    path.ancestors()
        .skip(1)
        .find_map(|dir| {
            let canon = std::fs::canonicalize(dir).ok()?;
            Some(canon.join(path.strip_prefix(dir).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2323: a relative path to a file that does not exist yet is made absolute against the working
    /// directory, not sent as `file://./x.rs` (whose authority would be `.`).
    #[test]
    fn a_relative_missing_path_gets_an_absolute_uri() {
        let name = "ruse-2323-never-created.rs";
        let cwd = std::env::current_dir().expect("a working directory");
        assert!(!cwd.join(name).exists());
        let cwd = std::fs::canonicalize(cwd).expect("a canonical working directory");
        let want = lsp::path_to_uri(&cwd.join(name));
        for path in [format!("./{name}"), name.to_string()] {
            let uri = doc_uri(Path::new(&path));
            assert_eq!(uri, want, "{path}");
            assert_eq!(lsp::uri_to_path(&uri), Some(cwd.join(name)), "{path}");
        }
    }

    /// #2323 (review): a missing file in a directory reached through a symbolic link, or in a missing
    /// directory under one, gets the URI of the canonical directory, the form `rootUri` takes (#2313).
    #[cfg(unix)]
    #[test]
    fn a_missing_file_takes_its_canonical_directory() {
        let dir = crate::TestDir::new("lsp-2323-link");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let canon = std::fs::canonicalize(&real).unwrap();
        assert_eq!(
            doc_uri(&link.join("new.rs")),
            lsp::path_to_uri(&canon.join("new.rs"))
        );
        // A missing directory under the link: the nearest existing one is canonicalized.
        assert_eq!(
            doc_uri(&link.join("sub/deeper/new.rs")),
            lsp::path_to_uri(&canon.join("sub/deeper/new.rs"))
        );
    }
}
