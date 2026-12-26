//! The workspace-trust gate (INV-TRUST-1, D-058): `:trust` and `:untrust`, where a buffer's file lies
//! (inside a trusted root, under a library location of its kind, or outside, #1933, RFC-0045 R3), the
//! project root walk bounded by the trusted roots (RFC-0045 R2), and the notices that say why no server
//! serves a buffer.

use std::path::PathBuf;

use ruse_core::{DocumentId, Workspace};

use super::LspCoordinator;
use crate::app::dispatch::Files;
use crate::app::messages::Status;
use crate::lsp;

/// Status shown when a language server is held back because the workspace is not trusted (D-058).
pub(super) const UNTRUSTED_NOTICE: &str =
    "no language server: workspace untrusted (:trust to allow, or RUSE_TRUSTED_WORKSPACES)";

/// The `failureReason` of a server `workspace/applyEdit` still queued when `:untrust` cuts its server off.
pub(super) const UNTRUSTED_REASON: &str = "the workspace was untrusted before the edit was applied";

/// Status shown when a buffer's file lies outside every trusted root, so no language server is given it
/// (INV-TRUST-1, #1933).
pub(super) const OUTSIDE_ROOT_NOTICE: &str =
    "no language server: file outside the trusted workspace \
     (add its root to RUSE_TRUSTED_WORKSPACES or workspace.trusted_roots)";

/// Why an LSP command on a library file does nothing: no server of its kind runs, and a library file
/// never starts one (RFC-0045 R3).
pub(super) const LIBRARY_NOTICE: &str =
    "no language server: a library file is served only by a running server of its kind";

/// Where a buffer's file lies for the trust filter (#1933, RFC-0045 R3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// Inside the working directory or one of `trusted_roots`: given to its kind's server, which it may
    /// start.
    Root,
    /// Under a library location of its own kind (D-086 Q1): given only to the kind's running server, never
    /// walked, never starting one. Checked first, so a trusted root holding a cache (a trusted `~`) does
    /// not make a dependency start a server or add a folder.
    Library,
    /// Neither: refused.
    Outside,
}

impl LspCoordinator {
    /// `:trust` — the user trusts this workspace for the session: language servers may start (the next
    /// `sync_and_poll` spawns the focused buffer's server). Not persisted (D-058). One of the two places a
    /// [`crate::config::trust::Trusted`] is built (INV-TRUST-1, #2477).
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-TRUST-1: `:trust`, the user's grant"
    )]
    pub(crate) fn grant_trust(&mut self, status: &mut Status) {
        status.info(if self.trusted.is_some() {
            "workspace already trusted".to_string()
        } else {
            self.trusted = Some(crate::config::trust::Trusted::by_command());
            self.file_trust.clear();
            self.doc_roots.clear();
            format!(
                "workspace trusted for this session: language servers enabled ({})",
                self.cwd.display()
            )
        });
    }

    /// `:untrust` — take back the session's trust (#2005): no language server starts from now on, and
    /// every running one is shut down, as each was started for the working directory whose trust went (a
    /// server runs workspace code on its own, so refusing its requests alone would not stop it). Its lanes
    /// on `sched` close once its stop is done (RFC-0050), its requests in flight are dropped (their tasks cancelled), and what the
    /// coordinator holds for it goes: the documents opened to it, its diagnostics, the completion pum, the
    /// code actions, the replies not yet applied (goto, format, rename, references), the windows of its
    /// commands, its stashed server edits, its `:checkhealth` environment report and its supervised state
    /// (RFC-0046 R10). `:trust` starts the servers again, afresh, each once its old one is gone. How many
    /// servers are being stopped.
    pub(crate) fn revoke_trust(&mut self, sched: &mut crate::sched::Scheduler) -> usize {
        self.trusted = None;
        self.trust_notice_shown = false;
        let docs: Vec<DocumentId> = self.buffer_ids().collect();
        for id in docs {
            self.forget_buffer(id);
        }
        self.file_trust.clear();
        self.doc_roots.clear();
        self.pending.clear();
        self.solicits.clear();
        // A queued server `workspace/applyEdit` is a request its server waits on: declined now, before its
        // client is cut off, never dropped unanswered (#2418).
        for se in std::mem::take(&mut self.pending_server_edits) {
            if let Some(client) = self.lsp.get_mut(&se.key) {
                client.respond(
                    se.reply_id,
                    lsp::protocol::apply_edit_result(Some(UNTRUSTED_REASON)),
                );
            }
        }
        self.pending_actions = None;
        self.actions_origin = None;
        self.goto_jump = None;
        self.pending_format = None;
        self.pending_rename = None;
        self.pending_refs = None;
        self.hover_panel = None;
        self.close_completion();
        // Cut off in this pass and stopped together in one record (`shutdown`, its reply, `exit`, the
        // end of each process group, #1016), without blocking the loop (RFC-0050): the editor sends them
        // nothing of its own but `shutdown` and `exit` (their requests are still answered: an applyEdit
        // declined, others `null`), and nothing they send is applied or shown (their lanes are routed to
        // the record, which closes them once the stop is done, #2361). The reaper ends
        // each process on its own clock, whatever the loop does next.
        let clients: Vec<(String, lsp::LspClient)> = self.lsp.drain().collect();
        let stopping = clients.len();
        for (key, _) in &clients {
            self.tasks.cancel_server(key);
            self.env_reports.remove(key);
        }
        self.begin_stop(clients, sched);
        // A kind the user disabled stays disabled (#2395); every other state goes.
        self.supervised
            .retain(|_, s| s.state == super::supervisor::ServerState::Disabled);
        for s in self.supervised.values_mut() {
            s.reopen.clear();
            s.folders = None;
        }
        self.spawn_failure_shown.clear();
        stopping
    }

    /// Why an LSP command on the focused buffer cannot run, and whether the reason is the trust gate
    /// (INV-TRUST-1): the workspace is not trusted (for a buffer a server would take), the file lies
    /// outside every trusted root, or the buffer has no language server. A key that otherwise falls through
    /// still says why when the gate refused it (#2005).
    pub(super) fn refusal(&self, ws: &Workspace, files: &Files) -> (&'static str, bool) {
        let bid = ws.focused_buffer();
        let has_server = files.get(&bid).is_some_and(|bf| {
            bf.path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(lsp::server_for_ext)
                .is_some()
        });
        let place = files
            .get(&bid)
            .and_then(|bf| self.file_trust.get(&bid).map(|t| (bf, t)))
            .filter(|(bf, (p, _, _))| *p == bf.path)
            .map(|(_, (_, place, _))| *place);
        let outside = place == Some(Place::Outside);
        if self.trusted.is_none() {
            (UNTRUSTED_NOTICE, has_server)
        } else if outside {
            (OUTSIDE_ROOT_NOTICE, true)
        } else if place == Some(Place::Library) {
            (LIBRARY_NOTICE, false)
        } else {
            ("no language server for this buffer", false)
        }
    }

    /// Install the user's trusted roots besides the working directory (`workspace.trusted_roots` and
    /// `RUSE_TRUSTED_WORKSPACES`, read at startup).
    /// A library location holding one of them leaves the routing set, as one holding the working directory
    /// does, and the root's subtree leaves the protected set (RFC-0045 R3): a trusted project inside a
    /// cache stays the user's, and the rest of that cache stays protected.
    pub(crate) fn set_trusted_roots(&mut self, roots: Vec<PathBuf>) {
        self.libraries = roots
            .iter()
            .filter(|r| r.is_absolute())
            .fold(self.env_libraries.clone(), |l, r| l.without_holding(r))
            .without_holding(&self.cwd_canon);
        self.protected = self.env_libraries.protected(
            std::iter::once(self.cwd_canon.as_path()).chain(roots.iter().map(PathBuf::as_path)),
        );
        self.trusted_roots = roots;
        self.file_trust.clear();
        self.doc_roots.clear();
    }

    /// Replace the environment's library locations with `env` (a test's injected ones), taking out those
    /// holding the working directory or a trusted root as startup does.
    #[cfg(test)]
    pub(crate) fn inject_libraries(&mut self, env: lsp::libraries::Libraries) {
        self.env_libraries = env;
        self.set_trusted_roots(self.trusted_roots.clone());
    }

    /// Whether buffer `id`'s file at `path` may be given to its kind's server: it lies inside a trusted
    /// root or under a library location of its kind ([`LspCoordinator::file_place`]).
    pub(super) fn file_trusted(&mut self, id: DocumentId, path: &std::path::Path) -> bool {
        self.file_place(id, path) != Place::Outside
    }

    /// Where buffer `id`'s file at `path` lies: under a routing-set location of its own kind (RFC-0045
    /// R3, off under the kill-switch), Library; else in the protected set (a cache location outside the
    /// user's projects, even under a trusted root that holds it), Outside; else inside the working
    /// directory (trusted, as every server is started with it as the root) or one of the user's
    /// `trusted_roots`, Root; else Outside. All compare canonical paths. Cached per buffer and path so the
    /// check does not touch the filesystem every frame.
    pub(super) fn file_place(&mut self, id: DocumentId, path: &std::path::Path) -> Place {
        if let Some((p, place, _)) = self.file_trust.get(&id) {
            if p == path {
                return *place;
            }
        }
        let kind = path
            .extension()
            .and_then(|e| e.to_str())
            .and_then(lsp::server_for_ext)
            .map(|(k, _, _)| k);
        let library = !self.root_switch && kind.is_some_and(|k| self.libraries.holds(k, path));
        let roots = std::iter::once(self.cwd.clone()).chain(self.trusted_roots.iter().cloned());
        let place = if library {
            Place::Library
        } else if self.protected.holds(path) {
            Place::Outside
        } else if crate::config::trust::file_in_roots(path, roots) {
            Place::Root
        } else {
            Place::Outside
        };
        self.file_trust
            .insert(id, (path.to_path_buf(), place, false));
        place
    }

    /// The project root of buffer `id`'s file at `path` for server `kind` (RFC-0045 R2): the walk, bounded
    /// by the innermost trusted root holding the file (the working directory or one of `trusted_roots`),
    /// cached per buffer and path.
    pub(super) fn project_root(
        &mut self,
        id: DocumentId,
        path: &std::path::Path,
        kind: &str,
    ) -> Option<lsp::roots::Detected> {
        if let Some((p, found)) = self.doc_roots.get(&id) {
            if p == path {
                return found.clone();
            }
        }
        let roots: Vec<PathBuf> = std::iter::once(self.cwd.clone())
            .chain(self.trusted_roots.iter().cloned())
            .collect();
        #[cfg(test)]
        {
            self.walks += 1;
        }
        let found = lsp::roots::detect_root(kind, path, &roots, &lsp::roots::LocalProbe);
        self.doc_roots
            .insert(id, (path.to_path_buf(), found.clone()));
        found
    }

    /// Show the outside-root notice for buffer `id` once (its cache entry records that it was shown).
    pub(super) fn notice_outside_root(&mut self, id: DocumentId, status: &mut Status) {
        if let Some((_, _, shown)) = self.file_trust.get_mut(&id) {
            if !*shown {
                *shown = true;
                status.warn(OUTSIDE_ROOT_NOTICE);
            }
        }
    }
}
