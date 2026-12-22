//! An LSP client: one language-server child process (F-014 slice 1). Spawns the server over stdio pipes,
//! reads framed messages off a dedicated thread (the terminal's async pattern, but cross-platform), drives the
//! `initialize`→`initialized`→`didOpen` handshake, and surfaces `publishDiagnostics`. Notifications sent before
//! the server is ready are queued and flushed on `initialized`.

use std::borrow::BorrowMut;
use std::io::BufReader;
use std::path::Path;
use std::process::ExitStatus;

use crate::child::{ChildHandle, Io, Spec};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::codec::{spawn_reader, ReaderEnd};
use super::protocol::{did_change_range_params, initialize_params, Opaque, RpcError};
use super::roots::Folder;
use super::sync::{Change, CrFlag, Offer, SyncKind, SyncStats};
use super::writer::{Deferred, Sent, Writer};
use crate::sched::{byte_lane, LaneRx, Pump};

pub struct LspClient {
    child: ChildHandle,
    /// The server's program name (`rust-analyzer`), for the log; never a path or an argument.
    server: String,
    /// The server ended on its own (#966); the coordinator logs it once the end is recorded (RFC-0046 R5).
    exited: bool,
    /// The coordinator logged this client's end itself (`lsp.exited` for a silent end, RFC-0046 R5), so
    /// the drop that ends its process is not logged again as `lsp.stopped`.
    end_logged: bool,
    /// When [`LspClient::check_exit`] first saw the exit ([`EXIT_GRACE`]), on the caller's clock.
    exited_at: Option<Instant>,
    /// The exit status [`LspClient::check_exit`] saw, for the coordinator's crash rule ([`is_crash`],
    /// #773, RFC-0046 R2).
    status: Option<ExitStatus>,
    /// When [`LspClient::check_exit`] first saw the reader's EOF while the exit was not seen yet: the loop
    /// looks for the exit for up to [`EXIT_GRACE`] after it ([`LspClient::exit_poll`]), so a crash is
    /// reported without waiting for a key.
    eof_at: Option<Instant>,
    /// The server's stdin, written by its own thread through a bounded queue (#1930).
    writer: Writer,
    /// The queue filled because the server stopped reading (#1930): a message was dropped, so the server's
    /// view of the documents is stale; nothing more is sent for the session (logged once as `degrade`).
    degraded: bool,
    /// The server's messages: the reader thread's scheduler lane (RFC-0038 B4), bounded by frame bytes.
    rx: LaneRx<Value>,
    /// How many messages [`LspClient::take_one`] took off the lane: the arrival index of the next one
    /// (#2432).
    taken: u64,
    /// The requests whose write is stamped (#2526, [`LspClient::request_stamped`]), held or not yet
    /// queued.
    stamped: std::collections::HashSet<i64>,
    reader: Option<JoinHandle<()>>,
    /// Set by the reader thread when it ends (EOF on the server's stdout, or a framing error, which it
    /// marks as malformed, #2367), before it wakes the loop: every message the server wrote is in the lane
    /// by then (#2213).
    reader_end: Arc<ReaderEnd>,
    next_id: i64,
    init_id: i64,
    ready: bool,
    /// Notifications (didOpen/didChange) and requests issued before `initialized` — flushed in order once
    /// the server is ready. A held full `didChange` takes a later change for the same document in place
    /// (#1930) unless a request is held after it (#2366), so a server that never answers `initialize`
    /// holds at most one copy of each document here per request held.
    pending: Vec<Held>,
    /// This client instance among every client started this session (RFC-0044 5b): a document's last-sent
    /// text belongs to one instance, and a new one starts with `didOpen`.
    generation: u64,
    /// How the server takes `didChange`, from its `initialize` result.
    sync: SyncKind,
    /// The workspace folders the server was told about (RFC-0045 R1): sent in `initialize`, then appended
    /// to by [`LspClient::add_folder`], deduplicated by canonical path; a folder leaves it only when an
    /// absorbing add of an ancestor removes it (D-086's amendment; never the first). `None` under the
    /// `RUSE_LSP_ROOT=cwd` kill-switch: no folder capability is declared and `workspace/workspaceFolders`
    /// is answered `null`.
    folders: Option<Vec<Folder>>,
    /// The server declared `workspace.workspaceFolders.supported` and `changeNotifications` (`true` or a
    /// registration id) in its `initialize` result: it takes `didChangeWorkspaceFolders`. A later dynamic
    /// registration is not honoured.
    folder_changes: bool,
    /// The server's `completionProvider.triggerCharacters` from its `initialize` result (#1018); a later
    /// dynamic registration is not honoured.
    triggers: Vec<String>,
    /// The server answered `initialize` since the coordinator last asked ([`LspClient::take_became_ready`]).
    became_ready: bool,
    /// The folders an absorbing add removed since the coordinator last asked
    /// ([`LspClient::take_removed_folders`], #2434).
    removed: Vec<std::path::PathBuf>,
    /// The sync counters (`:checkhealth`).
    pub(crate) stats: SyncStats,
    /// A [`ServerStop`] took the server (at its `begin`): the drop has nothing left to do.
    stopped: bool,
}

/// A message held until `initialize` is answered: a deferred text (a `didOpen` or a full `didChange`), a
/// folder add (RFC-0045 R1), sent ahead of the `didOpen` it precedes once the server's folder support is
/// known, and dropped if it has none, or a request (#2366: the protocol allows none before the
/// `initialize` result). Their own variants keep [`LspClient::did_close`] from dropping them. A folder add
/// carries whether it absorbs the folders below it ([`LspClient::add_folder`]).
enum Held {
    Text(Deferred),
    Folder(Folder, bool),
    /// A request and its id: answered against the texts held before it, so a later change never takes a
    /// held text before it in place.
    Request(i64, Value),
}

/// The next client generation (RFC-0044 5b).
static GENERATION: AtomicU64 = AtomicU64::new(1);

impl LspClient {
    /// Spawn `command` (already carrying its args) as a language server rooted at `root_uri`, sending the
    /// `initialize` request. Returns `None` if the server binary cannot be launched (e.g. not installed) so a
    /// missing server is a silent no-op, never a hang.
    #[cfg(test)]
    pub fn spawn(command: std::process::Command, root_uri: &str) -> Option<LspClient> {
        Self::spawn_bounded(command, root_uri, crate::sched::LSP_IN_BYTES)
    }

    /// [`LspClient::spawn`] with an ingest lane of `bound` bytes, so a test can fill it.
    #[cfg(test)]
    pub(crate) fn spawn_bounded(
        command: std::process::Command,
        root_uri: &str,
        bound: usize,
    ) -> Option<LspClient> {
        let policy = crate::child::env::EnvPolicy::default();
        let pump = Pump::detached();
        let roots = (root_uri, None);
        let spec = Spec::from(command);
        let trusted = crate::trust::Trusted::test(true).expect("a test token");
        let env = (&policy, std::env::vars_os());
        Self::spawn_lane(spec, &trusted, roots, env, pump, bound).0
    }

    /// [`LspClient::spawn`] with the environment policy (`lsp.env.*`, D-077) over the editor's `outer`
    /// environment, its reader and writer on `pump` (the lanes the caller registers with the scheduler,
    /// `Scheduler::register_lsp`). `roots`: the `rootUri` and the workspace folders to announce (`None`:
    /// no folder capability, the `RUSE_LSP_ROOT=cwd` kill-switch). The report names (never values) what
    /// the server received and what was held back; it is made whether or not the server starts. Only
    /// with the user's trust in the workspace (`trusted`, INV-TRUST-1).
    pub fn spawn_with(
        command: Spec,
        trusted: &crate::trust::Trusted,
        roots: (&str, Option<Vec<Folder>>),
        policy: &crate::child::env::EnvPolicy,
        outer: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
        pump: Pump,
    ) -> (Option<LspClient>, crate::child::env::EnvReport) {
        let bound = crate::sched::LSP_IN_BYTES;
        Self::spawn_lane(command, trusted, roots, (policy, outer), pump, bound)
    }

    /// [`LspClient::spawn_with`] with an ingest lane of `bound` bytes.
    fn spawn_lane(
        mut command: Spec,
        trusted: &crate::trust::Trusted,
        roots: (&str, Option<Vec<Folder>>),
        (policy, outer): (
            &crate::child::env::EnvPolicy,
            impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
        ),
        pump: Pump,
        bound: usize,
    ) -> (Option<LspClient>, crate::child::env::EnvReport) {
        command.stdin(Io::Piped).stdout(Io::Piped);
        let server = Path::new(command.get_program())
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        // A program started on the workspace's behalf (D-077): the signal reset (#1819), its own process
        // group (#1923), the environment the user's policy builds, the group registry, and a null stderr
        // (the class's, #2474).
        let (spawned, report) = command.spawn_workspace(trusted, policy, outer);
        crate::log::lsp_env(&server, report.received.len(), report.held_back.len());
        (Self::start(spawned, server, roots, pump, bound), report)
    }

    /// Own the just-spawned server `server`, its reader on an ingest lane of `bound` bytes woken through
    /// `pump`, and send `initialize` with `roots` (`rootUri`, folders).
    fn start(
        spawned: std::io::Result<ChildHandle>,
        server: String,
        (root_uri, folders): (&str, Option<Vec<Folder>>),
        pump: Pump,
        bound: usize,
    ) -> Option<LspClient> {
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                crate::log::lsp_spawn_failed(&server, &e);
                return None;
            }
        };
        crate::log::lsp_spawned(&server, child.id());
        let stdin = child.take_stdin()?;
        let stdout = child.take_stdout()?;
        let egress = pump.clone();
        let (tx, rx) = byte_lane(bound, pump);
        let reader_end = Arc::new(ReaderEnd::default());
        let reader = spawn_reader(BufReader::new(stdout), tx, Arc::clone(&reader_end));
        let writer = Writer::spawn_stamping(stdin, &egress, rx.counter());
        let mut client = LspClient {
            child,
            server,
            exited: false,
            end_logged: false,
            exited_at: None,
            status: None,
            eof_at: None,
            writer,
            degraded: false,
            rx,
            taken: 0,
            stamped: std::collections::HashSet::new(),
            reader: Some(reader),
            reader_end,
            next_id: 1,
            init_id: 0,
            ready: false,
            pending: Vec::new(),
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            sync: SyncKind::None,
            folders,
            folder_changes: false,
            triggers: Vec::new(),
            became_ready: false,
            removed: Vec::new(),
            stats: SyncStats::default(),
            stopped: false,
        };
        client.init_id = client.next_id;
        let params = initialize_params(root_uri, client.folders.as_deref());
        let _ = client.request("initialize", Opaque(params));
        #[cfg(test)]
        if START_AWAITS_EOF.with(std::cell::Cell::get) {
            client.await_eof_for_test();
        }
        Some(client)
    }

    /// Block until the reader saw the server's EOF, under a hang guard: the [`await_eof_at_start`] seam.
    #[cfg(test)]
    fn await_eof_for_test(&self) {
        let until = Instant::now() + Duration::from_secs(60);
        while !self.eof() {
            assert!(Instant::now() < until, "the server's stdout never ended");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Queue `msg` for the writer thread; never blocks on the server. Whether it was queued: once the
    /// queue has filled, the client is degraded and sends nothing more; a server whose stdin failed takes
    /// nothing either.
    fn send(&mut self, msg: &Value) -> bool {
        if self.degraded {
            return false;
        }
        // Only a request of ours (a `method` and an `id`) carries a stamp: a reply to a server's request
        // has an `id` from the server's numbering, which may equal one of ours (#2526).
        let stamp = msg
            .get("id")
            .filter(|_| msg.get("method").is_some())
            .and_then(Value::as_i64)
            .filter(|id| self.stamped.remove(id));
        let sent = match stamp {
            Some(id) => self.writer.stamped(msg, id),
            None => self.writer.send(msg),
        };
        match sent {
            Sent::Queued => true,
            Sent::Full => {
                self.degraded = true;
                crate::log::degrade("lsp", "write_queue_full", "");
                false
            }
            Sent::Closed => false,
        }
    }

    /// Send a request, returning its id (correlate the reply via [`Polled::responses`]); `None` when it
    /// was not sent, so no reply will come (#2248): the client is degraded or the server has ended. Before
    /// `initialize` is answered it is held, behind the notifications held before it, and sent once it is
    /// (#2366).
    pub fn request(&mut self, method: &str, params: Opaque) -> Option<i64> {
        let params = params.0;
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        if self.ended() || self.degraded {
            return None;
        }
        // #2366: no request but `initialize` itself before it is answered; it goes, in order, once it is.
        if !self.ready && id != self.init_id {
            self.pending.push(Held::Request(id, msg));
            return Some(id);
        }
        self.send(&msg).then_some(id)
    }

    /// [`LspClient::request`], with its write stamped (#2526): when the writer thread writes it, held
    /// behind `initialize` or queued behind other messages as it may be, it records the count of messages
    /// the server had sent by then, which [`Polled::written`] hands on. That count, not the one when the
    /// request was made, bounds what can answer it.
    pub fn request_stamped(&mut self, method: &str, params: Opaque) -> Option<i64> {
        let id = self.next_id;
        self.stamped.insert(id);
        let sent = self.request(method, params);
        if sent.is_none() {
            self.stamped.remove(&id);
        }
        sent
    }

    /// Tell the server request `id` is no longer wanted (`$/cancelRequest`, RFC-0038 slice 4, #1021). The
    /// server still replies (a result, or a `RequestCancelled` error); the caller has already forgotten
    /// the request, so the reply is dropped unseen. Nothing goes to a server that has ended or a degraded
    /// client.
    pub fn cancel_request(&mut self, id: i64) {
        // A request still held was never sent: it goes, and nothing is said (#2366).
        if !self.ready {
            let before = self.pending.len();
            self.pending
                .retain(|h| !matches!(h, Held::Request(held, _) if *held == id));
            if self.pending.len() != before {
                self.stamped.remove(&id);
                self.merge_held_changes();
            }
            return;
        }
        if !self.ended() {
            self.send(&json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}}));
        }
    }

    /// The server can no longer send anything (#2213): its process exited (as [`LspClient::check_exit`]
    /// last saw it) or its stdout reached EOF (the reader thread ended). Every message it wrote before
    /// then is in the ingest lane.
    pub fn ended(&self) -> bool {
        self.exited || self.eof()
    }

    /// The coordinator logged this client's end (a silent end's `lsp.exited`): its drop logs nothing more.
    pub fn note_end_logged(&mut self) {
        self.end_logged = true;
    }

    /// Everything the ended server wrote is in the ingest lane, so its requests can be retired after one
    /// last drain (#2213): the reader thread finished (EOF or a framing error: every byte of the pipe was
    /// parsed), or the process exited more than [`EXIT_GRACE`] ago while something else keeps its stdout
    /// open.
    pub fn settled(&self, now: Instant) -> bool {
        self.eof() || self.exited_at.is_some_and(|t| now >= t + EXIT_GRACE)
    }

    /// How long until an exited server whose stdout is still open is [`LspClient::settled`] anyway: the
    /// loop's timer for it, as nothing else wakes the loop then (#2213). `None` unless it still waits.
    pub fn grace_left(&self, now: Instant) -> Option<Duration> {
        let t = self.exited_at.filter(|_| !self.eof())?;
        EXIT_GRACE
            .checked_sub(now.saturating_duration_since(t))
            .filter(|d| !d.is_zero())
    }

    /// How soon the loop should look again for the exit of a server whose stdout reached EOF while its
    /// exit was not seen yet (#773): the reader usually sees EOF a moment before the process can be
    /// waited for, and nothing else wakes the loop for the exit, whose crash report would wait for a key.
    /// Polled for up to [`EXIT_GRACE`] after the EOF was seen, backing off: the next look is as far off as
    /// the time since the EOF, at least [`EXIT_POLL`] (20, 20, 40, 80 … ms: about 8 looks), and the last
    /// look at the end of the grace, when the end is recorded without an exit (RFC-0046 R2 case 3); `None`
    /// otherwise, and for a malformed end, which is known at once (#2367).
    pub fn exit_poll(&self, now: Instant) -> Option<Duration> {
        let since = now.saturating_duration_since(
            self.eof_at
                .filter(|_| !self.exited && !self.reader_end.malformed())?,
        );
        (since < EXIT_GRACE).then(|| since.max(EXIT_POLL).min(EXIT_GRACE - since))
    }

    /// How the server ended, once that is known and everything it wrote is in the ingest lane (RFC-0046
    /// R6a): its reader stopped at a malformed message (#2367: at once, whether or not it exited, as the
    /// malformed message is the first fault); its exit was seen and it is [`LspClient::settled`]; or its
    /// stdout reached EOF and no exit was seen within [`EXIT_GRACE`] after it. `None` while it runs, or
    /// while either is still awaited.
    pub fn end(&self, now: Instant) -> Option<End> {
        if self.reader_end.malformed() {
            return Some(End::Malformed);
        }
        if let Some(status) = self.status.filter(|_| self.settled(now)) {
            return Some(End::Exit(status));
        }
        let silent = !self.exited && self.eof_at.is_some_and(|t| now >= t + EXIT_GRACE);
        silent.then_some(End::Silent)
    }

    /// [`LspClient::check_exit`] saw the process exit (a test).
    #[cfg(test)]
    pub(crate) fn exit_seen(&self) -> bool {
        self.exited
    }

    /// The reader thread ended (EOF or a framing error).
    fn eof(&self) -> bool {
        self.reader_end.ended()
    }

    /// The server can still answer a request (#2248): it has not ended and the client is not degraded
    /// (#1930: a degraded client sends nothing more, so it cannot reply to a server or follow up).
    pub fn answers(&self) -> bool {
        !self.degraded && !self.ended()
    }

    /// Why a request to this server was not sent or will not be answered (#773): the words after
    /// `formatting failed: `.
    pub fn silent_reason(&self) -> &'static str {
        if self.reader_end.malformed() {
            MALFORMED_REASON
        } else if self.ended() {
            "language server exited"
        } else {
            "language server stopped reading its input"
        }
    }

    /// Degrade the client as a queue refusal does (a test).
    #[cfg(test)]
    pub(crate) fn degrade_for_test(&mut self) {
        self.degraded = true;
    }

    /// Take the server as past `initialize` without its reply (a test's server that answers nothing), so
    /// requests go at once rather than being held (#2366). Nothing is sent.
    #[cfg(test)]
    pub(crate) fn assume_ready(&mut self) {
        self.ready = true;
    }

    /// The server's pid (a test kills it).
    #[cfg(all(test, unix))]
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The server answered `initialize`: `initialized` and the held notifications went out.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// How the server takes `didChange` ([`SyncKind::None`] until `initialize` is answered).
    pub fn sync_kind(&self) -> SyncKind {
        self.sync
    }

    /// The server's completion trigger characters (none until `initialize` is answered, #1018).
    pub fn trigger_chars(&self) -> &[String] {
        &self.triggers
    }

    /// This client instance (RFC-0044 5b).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the server answered `initialize` since the last call (the coordinator's re-sync, 2b-ii).
    pub fn take_became_ready(&mut self) -> bool {
        std::mem::take(&mut self.became_ready)
    }

    /// The folders a `didChangeWorkspaceFolders` removed since the last call (#2434): the documents open
    /// under them moved to the ancestor that absorbed them.
    pub fn take_removed_folders(&mut self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut self.removed)
    }

    /// Whether request `id` is held until `initialize` is answered (#2366): not written yet.
    pub(crate) fn holds(&self, id: i64) -> bool {
        self.pending
            .iter()
            .any(|h| matches!(h, Held::Request(held, _) if *held == id))
    }

    /// Whether the writer thread has taken every queued item (a test waits for it rather than racing it).
    #[cfg(test)]
    pub(crate) fn writer_idle(&self) -> bool {
        self.writer.queued().0 == 0
    }

    /// The writer thread's deferred texts serialized and their bytes, and the pinned bytes of orphaned
    /// ones (`:checkhealth`).
    pub(crate) fn writer_stats(&self) -> (u64, u64, usize) {
        let (built, bytes) = self.writer.built();
        (built, bytes, self.writer.pinned_bytes())
    }

    /// A queue refusal degrades the client (#1930); `Closed` sends nothing more either.
    fn refused(&mut self, sent: Sent) {
        if sent == Sent::Full {
            self.degraded = true;
            crate::log::degrade("lsp", "write_queue_full", "");
        }
    }

    /// `didOpen` `uri` at `version` with the text of `snap` (`eol`: `'endofline'`), as a deferred item the
    /// writer thread serializes (RFC-0044 R3); held until `initialize` is answered. `cr` is the item's
    /// lone-`\r` flag, shared with the caller's record. Whether it was queued or held.
    #[allow(clippy::too_many_arguments)]
    pub fn did_open(
        &mut self,
        uri: &str,
        language: &'static str,
        version: i64,
        snap: ruse_core::DocumentSnapshot,
        eol: bool,
        cr: CrFlag,
    ) -> bool {
        if self.degraded {
            return false;
        }
        let item = Deferred {
            uri: uri.to_string(),
            version,
            language: Some(language),
            snap,
            eol,
            cr,
        };
        if !self.ready {
            self.pending.push(Held::Text(item));
            return true;
        }
        match self.writer.open(item) {
            Sent::Queued => true,
            sent => {
                self.refused(sent);
                false
            }
        }
    }

    /// `didClose` `uri` (#783, RFC-0040 D1). Before `initialize` is answered the document's held `didOpen`
    /// and change are dropped instead: the server never saw it open. Once queued, the writer drops the
    /// document's queued `didChange` items of the generation it ends (RFC-0044 § 2c).
    pub fn did_close(&mut self, uri: &str) {
        if !self.ready {
            self.pending.retain(|h| match h {
                Held::Text(d) => d.uri != uri,
                Held::Folder(..) | Held::Request(..) => true,
            });
            return;
        }
        self.send(&json!({"jsonrpc":"2.0","method":"textDocument/didClose",
            "params": {"textDocument": {"uri": uri}}}));
    }

    /// Hand `change` of `uri` at `version` to the writer (RFC-0044 § 2c), which queues a range, collapses
    /// past the cap, or replaces a queued full text. Before `initialize` is answered a change is held as
    /// full text, taking a held one for the document in place.
    pub fn did_change(&mut self, uri: &str, version: i64, change: Change) -> Offer {
        if self.degraded {
            return Offer::Refused;
        }
        let (frame, snap, eol) = match change {
            Change::Full { snap, eol } => (None, snap, eol),
            Change::Range {
                start,
                end,
                text,
                snap,
                eol,
            } => {
                let msg = json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":
                    did_change_range_params(uri, version, start, end, &text)});
                let mut frame = Vec::new();
                if super::codec::write_message(&mut frame, &msg).is_err() {
                    return Offer::Refused;
                }
                (Some(frame), snap, eol)
            }
        };
        if !self.ready {
            // Only a change held after the last held request is taken in place (#2366).
            let from = self
                .pending
                .iter()
                .rposition(|h| matches!(h, Held::Request(..)))
                .map_or(0, |i| i + 1);
            let held = self.pending[from..].iter_mut().rev().find_map(|h| match h {
                Held::Text(d) if d.uri == uri && d.language.is_none() => Some(d),
                _ => None,
            });
            let cr = match held {
                Some(d) => {
                    (d.snap, d.eol, d.version) = (snap, eol, version);
                    d.cr.share()
                }
                None => {
                    let cr = CrFlag::unknown();
                    self.pending.push(Held::Text(Deferred {
                        uri: uri.to_string(),
                        version,
                        language: None,
                        snap,
                        eol,
                        cr: cr.share(),
                    }));
                    cr
                }
            };
            return Offer::Full {
                cr,
                collapsed: false,
            };
        }
        let len = frame.as_ref().map_or(0, Vec::len);
        let (offer, sent) = self
            .writer
            .change(uri, version, frame, snap, eol, CrFlag::unknown());
        match offer {
            Offer::Refused => self.refused(sent),
            Offer::Ranged => {
                self.stats.ranged += 1;
                self.stats.ranged_bytes += len as u64;
            }
            Offer::Full { .. } => {}
        }
        offer
    }

    /// A held request went (cancelled): the held changes it kept apart may now share a segment. Only the
    /// last held change of a document in each run between requests is kept, so a later change takes the
    /// newest text in place and the texts held stay in version order (#2366). A `didOpen` is never
    /// dropped: it is not a change.
    fn merge_held_changes(&mut self) {
        let mut seen: Vec<String> = Vec::new();
        let mut keep = vec![true; self.pending.len()];
        for (i, h) in self.pending.iter().enumerate().rev() {
            match h {
                Held::Request(..) => seen.clear(),
                Held::Text(d) if d.language.is_none() => {
                    if seen.contains(&d.uri) {
                        keep[i] = false;
                    } else {
                        seen.push(d.uri.clone());
                    }
                }
                Held::Text(d) => seen.retain(|u| *u != d.uri),
                Held::Folder(..) => {}
            }
        }
        let mut keep = keep.into_iter();
        self.pending.retain(|_| keep.next().unwrap_or(true));
    }

    /// Drain every incoming message ([`LspClient::check_exit`], then [`LspClient::take_one`] until the lane
    /// is dry): what the `RUSE_SCHED=tick` kill-switch and non-Unix targets do once per pass.
    pub fn poll(&mut self, now: Instant) -> Polled {
        let mut out = Polled::default();
        self.check_exit(now);
        while self.take_one(&mut out) {}
        out
    }

    /// Note a server that ended on its own (a crash, or an exit the editor did not ask for), stamped with
    /// the caller's clock `now` (RFC-0046 R11). On Unix the exit is observed without reaping (#1923): the
    /// leader's zombie keeps its group id ours until `Drop` has ended whatever is left of the group. The
    /// status is kept for the coordinator ([`LspClient::end`]), which decides what the user is shown and
    /// writes the `lsp.exited` record (RFC-0046 R5).
    ///
    /// Nothing once a [`ServerStop`] took the server: from its `begin` the reaper's job owns the pid and may
    /// reap it at any moment, after which the pid can name another process (RFC-0050).
    pub fn check_exit(&mut self, now: Instant) {
        if !self.exited && !self.stopped {
            let status = self.child.exited();
            if let Some(status) = status {
                self.exited = true;
                self.exited_at = Some(now);
                self.status = Some(status);
            } else if self.eof_at.is_none() && self.eof() {
                self.eof_at = Some(now);
            }
        }
    }

    /// One scheduler slice (RFC-0038 B2): take one message off the lane, drive the handshake, answer a
    /// server-to-client request (so the server never blocks), and collect diagnostics, responses and
    /// `workspace/applyEdit`s into `out`. Whether a message was taken (`false`: the lane is dry).
    pub fn take_one(&mut self, out: &mut Polled) -> bool {
        let Some(mut msg) = self.rx.try_recv() else {
            return false;
        };
        let arrival = self.taken;
        self.taken += 1;
        // The requests written so far, taken after the message: one written before the server could
        // send this message has its stamp in by now (#2526).
        out.written.extend(self.writer.take_stamps());
        match classify(&mut msg, self.init_id) {
            // A server→client REQUEST: reply with a null result so the server proceeds (we advertise no
            // dynamic capabilities / config).
            Incoming::ServerRequest(id) => {
                self.send(&json!({"jsonrpc":"2.0","id":id,"result":Value::Null}));
            }
            // RFC-0045 R1: the folder list; `null` (a single file, LSP 3.17) under the kill-switch.
            Incoming::WorkspaceFolders(id) => {
                let result = self.folders.as_ref().map_or(Value::Null, |f| {
                    Value::Array(f.iter().map(Folder::json).collect())
                });
                self.send(&json!({"jsonrpc":"2.0","id":id,"result":result}));
            }
            // A `workspace/applyEdit` server→client request: surfaced so the coordinator applies the
            // edit and replies `{applied}` (we do NOT auto-reply — the reply must follow the apply).
            // It carries its arrival index, which ties it to the commands sent before it came (#2432).
            Incoming::ApplyEdit(id, params) => {
                out.apply_edits.push((Opaque(id), Opaque(params), arrival));
            }
            Incoming::Diagnostics => out.diagnostics.extend(Published::take(&mut msg)),
            Incoming::Response(id, result) => out.responses.push((id, Opaque(result))),
            Incoming::ErrorResponse(id, error) => out.errors.push((id, RpcError::read(&error))),
            Incoming::InitResponse(caps) => {
                self.sync = SyncKind::from_capabilities(&caps);
                self.folder_changes = folder_changes(&caps);
                self.triggers = trigger_characters(&caps);
                self.become_ready();
            }
            // The server refused `initialize`: it never becomes ready; the coordinator tells the user.
            Incoming::InitError(error) => out.init_error = Some(RpcError::read(&error)),
            Incoming::Other => {}
        }
        true
    }

    /// The frame bytes queued in the ingest lane, and the bytes queued for the writer (`:checkhealth`).
    pub(crate) fn queued(&self) -> (usize, usize) {
        (self.rx.queued_bytes(), self.writer.queued_bytes())
    }

    /// Reply to a server→client request `id` with `result` (used for `workspace/applyEdit` after applying).
    pub fn respond(&mut self, id: Opaque, result: Opaque) {
        self.send(&json!({"jsonrpc": "2.0", "id": id.0, "result": result.0}));
    }

    /// The workspace folders announced to the server (`None` under the `RUSE_LSP_ROOT=cwd` kill-switch).
    pub fn folders(&self) -> Option<&[Folder]> {
        self.folders.as_deref()
    }

    /// Whether the server takes `didChangeWorkspaceFolders` (known once `initialize` is answered).
    pub fn folder_changes(&self) -> bool {
        self.folder_changes
    }

    /// Whether an announced or held folder holds the canonical directory `dir` (itself or an ancestor).
    pub fn folder_holds(&self, dir: &std::path::Path) -> bool {
        self.folders
            .iter()
            .flatten()
            .chain(self.pending.iter().filter_map(|h| match h {
                Held::Folder(f, _) => Some(f),
                Held::Text(_) | Held::Request(..) => None,
            }))
            .any(|f| dir.starts_with(f.path()))
    }

    /// Announce `folder` (RFC-0045 R1) unless a folder already announced, or held, equals it: sent as
    /// `workspace/didChangeWorkspaceFolders` when the server takes it, held before `initialize` is
    /// answered (ahead of the `didOpen` the caller queues next), nothing otherwise (no folder list: the
    /// kill-switch; or no change support). With `absorb` (a kind without nested folders, D-086's
    /// amendment) the folders below it are dropped: the first held one is replaced by it in place, the
    /// other held ones are not sent, and an announced one other than the first (the working directory's)
    /// is removed in the same notification. Whether it was sent
    /// or held.
    pub fn add_folder(&mut self, folder: Folder, absorb: bool) -> bool {
        let Some(list) = &self.folders else {
            return false;
        };
        let held = self
            .pending
            .iter()
            .any(|h| matches!(h, Held::Folder(f, _) if *f == folder));
        if held || list.contains(&folder) || self.degraded {
            return false;
        }
        if !self.ready {
            // An absorbing add takes the place of the first held add below it (so it still precedes
            // the `didOpen` that add was held for) and drops the others; otherwise it goes last.
            let below = |h: &Held| {
                absorb && matches!(h, Held::Folder(f, _) if f.path().starts_with(folder.path()))
            };
            match self.pending.iter().position(below) {
                Some(first) => {
                    let mut i = 0;
                    self.pending.retain(|h| {
                        i += 1;
                        i - 1 == first || !below(h)
                    });
                    self.pending[first] = Held::Folder(folder, absorb);
                }
                None => self.pending.push(Held::Folder(folder, absorb)),
            }
            return true;
        }
        self.send_folder(folder, absorb)
    }

    /// Send the add of `folder` and append it to the list, when the server takes folder changes and no
    /// announced folder equals it; with `absorb`, the announced folders below it but the first go in the
    /// same notification's `removed` and leave the list. Whether it was sent.
    fn send_folder(&mut self, folder: Folder, absorb: bool) -> bool {
        let Some(list) = self.folders.as_ref() else {
            return false;
        };
        if list.contains(&folder) || !self.folder_changes {
            return false;
        }
        let below = |i: usize, f: &Folder| absorb && i > 0 && f.path().starts_with(folder.path());
        let removed: Vec<Value> = list
            .iter()
            .enumerate()
            .filter(|(i, f)| below(*i, f))
            .map(|(_, f)| f.json())
            .collect();
        let msg = json!({"jsonrpc":"2.0","method":"workspace/didChangeWorkspaceFolders",
            "params": {"event": {"added": [folder.json()], "removed": removed}}});
        if !self.send(&msg) {
            return false;
        }
        if let Some(l) = self.folders.as_mut() {
            let mut i = 0;
            let mut gone = Vec::new();
            l.retain(|f| {
                i += 1;
                let keep = !below(i - 1, f);
                if !keep {
                    gone.push(f.path().to_path_buf());
                }
                keep
            });
            l.push(folder);
            self.removed.extend(gone);
        }
        true
    }

    fn become_ready(&mut self) {
        if self.ready {
            return;
        }
        self.ready = true;
        self.became_ready = true;
        self.send(&json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
        for held in std::mem::take(&mut self.pending) {
            if self.degraded {
                break;
            }
            match held {
                Held::Folder(f, absorb) => {
                    self.send_folder(f, absorb);
                }
                Held::Text(d) if d.language.is_some() => {
                    let sent = self.writer.open(d);
                    self.refused(sent);
                }
                Held::Text(d) => {
                    let (_, sent) = self
                        .writer
                        .change(&d.uri, d.version, None, d.snap, d.eol, d.cr);
                    self.refused(sent);
                }
                Held::Request(_, msg) => {
                    self.send(&msg);
                }
            }
        }
    }
}

/// How a server ended, as [`LspClient::end`] knows it (RFC-0046 R2, R6a).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Its process exited with this status (a crash or a clean exit, by [`is_crash`]).
    Exit(ExitStatus),
    /// Its stdout reached EOF and no exit was seen within [`EXIT_GRACE`]: it stopped talking.
    Silent,
    /// It sent a message that could not be framed (#2367): its reader stopped, and the process, which may
    /// still run, is ended with the client.
    Malformed,
}

/// Why a request to a server that sent a malformed message failed (#2367, #2326).
pub const MALFORMED_REASON: &str = "language server sent a malformed message";

/// What [`LspClient::poll`] collected this tick.
#[derive(Default)]
pub struct Polled {
    /// Each `publishDiagnostics`, its params still raw: they are converted off the loop (#2246).
    pub diagnostics: Vec<Published>,
    /// `(request id, result)` for each reply to one of our requests (hover, definition, …).
    pub responses: Vec<(i64, Opaque)>,
    /// `(request id, error)` for each error reply to one of our requests, so the caller retires the
    /// request it answers.
    pub errors: Vec<(i64, RpcError)>,
    /// `(request id, applyEdit params, arrival index)` for each `workspace/applyEdit` the server issued
    /// (F-014): the index is the message's place among everything the server sent this client, from 0
    /// (#2432). The coordinator applies the edit then `respond`s `{applied}`.
    pub apply_edits: Vec<(Opaque, Opaque, u64)>,
    /// `(request id, count)` for each stamped request ([`LspClient::request_stamped`]) the writer thread
    /// wrote: the count of messages the server had sent when it was written (#2526). A message whose
    /// arrival index is below the count was written before the server could read the request.
    pub written: Vec<(i64, u64)>,
    /// The error the server answered `initialize` with, if it refused it (#773).
    pub init_error: Option<RpcError>,
}

/// One `publishDiagnostics` as the reader parsed it: the URI of the document it is about and its raw
/// params. The loop only matches the URI; the params are converted on the worker pool (#2246, RFC-0038
/// § The latency bound), which also frees them.
pub struct Published {
    pub uri: String,
    pub params: Opaque,
}

impl Published {
    /// Move the params out of a `publishDiagnostics` message (no copy); `None` without a string `uri`.
    fn take(msg: &mut Value) -> Option<Published> {
        let params = msg.get_mut("params").map(Value::take)?;
        let uri = params.get("uri").and_then(Value::as_str)?.to_owned();
        Some(Published {
            uri,
            params: Opaque(params),
        })
    }

    /// How many diagnostics the params carry (tests).
    pub fn count(&self) -> usize {
        self.params
            .0
            .get("diagnostics")
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    }
}

/// One `publishDiagnostics` message's dispatch on the loop, as one scheduler slice runs it for the focused
/// buffer (#2246): classify it and move its params out ([`LspClient::take_one`]), and take the snapshot
/// the worker maps it against. For the `lsp_dispatch` bench only; [`convert_diagnostics`] is the worker's
/// part.
#[doc(hidden)]
pub fn dispatch_diagnostics(
    mut msg: Value,
    snap: &ruse_core::DocumentSnapshot,
) -> Option<(Published, ruse_core::DocumentSnapshot)> {
    match classify(&mut msg, 0) {
        Incoming::Diagnostics => Published::take(&mut msg).map(|p| (p, snap.clone())),
        _ => None,
    }
}

/// The worker pool's part of one `publishDiagnostics` (#2246): read the params into typed values and map
/// every range to bytes of the snapshot. For the `lsp_dispatch` bench only.
#[doc(hidden)]
pub fn convert_diagnostics(
    job: (Published, ruse_core::DocumentSnapshot),
) -> Option<super::protocol::Converted> {
    let (p, snap) = job;
    super::protocol::Converted::from_value(p.params, &snap)
}

/// One reply's step on the loop, as one scheduler slice runs it ([`LspClient::take_one`]): classify the
/// message and take its `(id, result)` (#2252). For the `lsp_dispatch` bench only.
#[doc(hidden)]
pub fn dispatch_reply(mut msg: Value) -> Option<(i64, Opaque)> {
    match classify(&mut msg, 0) {
        Incoming::Response(id, result) => Some((id, Opaque(result))),
        _ => None,
    }
}

/// A classified incoming message — the pure core of [`LspClient::poll`], testable without a process.
enum Incoming {
    /// A server→client `workspace/applyEdit` request: `(id, params)`. Applied then replied by the caller.
    ApplyEdit(Value, Value),
    /// Any OTHER server→client request; carries the id to null-reply (we advertise no dynamic config).
    ServerRequest(Value),
    /// A `workspace/workspaceFolders` request: answered with the folder list (RFC-0045 R1).
    WorkspaceFolders(Value),
    /// A `publishDiagnostics`: the caller moves its params out ([`Published::take`]).
    Diagnostics,
    /// A reply to one of our (non-initialize) requests: `(id, result)`.
    Response(i64, Value),
    /// An error reply to one of our (non-initialize) requests: `(id, error)`.
    ErrorResponse(i64, Value),
    /// The response to our `initialize` request (handshake complete), with the server's `capabilities`.
    InitResponse(Value),
    /// An error reply to our `initialize` request: the server will not start.
    InitError(Value),
    Other,
}

/// Classify `msg` and move the parts the caller keeps (`id`, `result`, `error`, `params`) out of it: no
/// part is cloned, so a large reply is neither copied nor freed twice on the loop (#2252). A
/// `publishDiagnostics` keeps its params in `msg` for [`Published::take`].
fn classify(msg: &mut Value, init_id: i64) -> Incoming {
    // Move the member `k` out (`Null` when absent).
    fn take(msg: &mut Value, k: &str) -> Value {
        msg.get_mut(k).map(Value::take).unwrap_or(Value::Null)
    }
    match msg.get("method").and_then(Value::as_str) {
        // A server→client `workspace/applyEdit` (has an id) — surfaced for the caller to apply + reply.
        Some("workspace/applyEdit") if msg.get("id").is_some() => {
            Incoming::ApplyEdit(take(msg, "id"), take(msg, "params"))
        }
        Some("workspace/workspaceFolders") if msg.get("id").is_some() => {
            Incoming::WorkspaceFolders(take(msg, "id"))
        }
        Some(_) if msg.get("id").is_some() => Incoming::ServerRequest(take(msg, "id")),
        Some("textDocument/publishDiagnostics") => Incoming::Diagnostics,
        Some(_) => Incoming::Other, // window/logMessage, $/progress, …
        None => match msg.get("id").and_then(Value::as_i64) {
            // A response to one of our requests. The initialize reply is special (handshake); others carry a
            // result we correlate by id.
            Some(id) if msg.get("result").is_some() => {
                if id == init_id {
                    Incoming::InitResponse(
                        msg.pointer_mut("/result/capabilities")
                            .map(Value::take)
                            .unwrap_or(Value::Null),
                    )
                } else {
                    Incoming::Response(id, take(msg, "result"))
                }
            }
            Some(id) if msg.get("error").is_some() => {
                let error = take(msg, "error");
                if id == init_id {
                    Incoming::InitError(error)
                } else {
                    Incoming::ErrorResponse(id, error)
                }
            }
            _ => Incoming::Other,
        },
    }
}

/// Whether an `initialize` result's `capabilities` declare workspace-folder change notifications
/// (RFC-0045 R1): `workspace.workspaceFolders.supported` and `changeNotifications`, `true` or a
/// registration id string.
fn folder_changes(caps: &Value) -> bool {
    let wf = caps.pointer("/workspace/workspaceFolders");
    let supported = wf
        .and_then(|w| w.get("supported"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let notifies = match wf.and_then(|w| w.get("changeNotifications")) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(_)) => true,
        _ => false,
    };
    supported && notifies
}

/// An `initialize` result's `completionProvider.triggerCharacters` (#1018): the non-empty strings among
/// them, as nvim keys its `autotrigger` on them (`vim/lsp/completion.lua`).
fn trigger_characters(caps: &Value) -> Vec<String> {
    caps.pointer("/completionProvider/triggerCharacters")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |chars| {
            chars
                .iter()
                .filter_map(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
                .collect()
        })
}

/// How long after a server's exit was seen its requests wait for the reader thread to reach EOF before they
/// are retired anyway (#2213). The exit is usually seen before the reader has parsed the pipe's last bytes,
/// which may hold a final reply, so retirement waits for EOF; but a process the server started that keeps
/// its stdout open (a grandchild that left the group) would hold EOF off forever, and its requests with it.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(2);

/// The shortest wait before the loop looks again for the exit of a server whose stdout reached EOF first
/// ([`LspClient::exit_poll`], which backs off from it): a few looks, for [`EXIT_GRACE`] at most, once per server.
const EXIT_POLL: Duration = Duration::from_millis(20);

/// Whether an exit the editor did not ask for is reported to the user (`lsp.server_crashed`, #773): nvim's
/// rule (`runtime/lua/vim/lsp/client.lua`, RFC-0041 N10), a non-zero exit code or a signal other than
/// SIGTERM. A clean exit, and SIGTERM (someone stopped it on purpose), are logged only.
pub(crate) fn is_crash(status: ExitStatus) -> bool {
    let (code, signal) = exit_parts(status);
    code != 0 || signal != 0 && signal != 15
}

/// An exit's `(code, signal)` as nvim reports them: a process ended by a signal has exit code 0.
pub(crate) fn exit_parts(status: ExitStatus) -> (i32, i32) {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0);
    #[cfg(not(unix))]
    let signal = 0;
    (status.code().unwrap_or(0), signal)
}

/// How long `Drop` waits for the reader thread once the server's group is ended before detaching it (#1923).
/// Ending the group closes every holder of the server's stdout, so the thread normally sees EOF at once; a
/// process that left the group could still hold it, and must not hold up quitting.
const READER_GRACE: Duration = Duration::from_millis(100);

/// The server's pid, which on Unix is also its process group id (#1923): a test looks it up.
#[cfg(all(test, unix))]
fn server_pid(child: &ChildHandle) -> libc::pid_t {
    libc::pid_t::try_from(child.id()).unwrap_or(-1)
}

/// How long stopping waits for the servers' replies to `shutdown` before it sends `exit` anyway (#1016): one
/// bound shared by every server stopped together. A server that answers at once costs none of it.
///
/// nvim 0.13 (`vim.lsp`, `exit_timeout`, default `false`) does not wait at quit: it sends `shutdown` and
/// exits, and a server in its own process group (`detached`, the default) runs on until it ends by itself.
/// Ruse ends each server's group before it exits (#1923), so it gives the server its time up front instead,
/// bounded: half a second lets a server finish what it writes on `shutdown` (nvim warns that forcing a stop
/// then can corrupt a server's index files) and stays short for a key that quits.
pub(crate) const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

/// [`SHUTDOWN_GRACE`]. A debug build reads `RUSE_DEBUG_SHUTDOWN_GRACE_MS` instead when it is set, so an
/// end-to-end test holds the quit's stop on its server's reply (#2421), free of how loaded the machine is.
/// Not in a release build.
fn shutdown_grace() -> Duration {
    #[cfg(test)]
    if let Some(grace) = SHUTDOWN_WAIT.with(std::cell::Cell::get) {
        return grace;
    }
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("RUSE_DEBUG_SHUTDOWN_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    SHUTDOWN_GRACE
}

/// Start stopping the `(kind, client)` pairs together at `now` with the shutdown grace (debug-raised by
/// `RUSE_DEBUG_SHUTDOWN_GRACE_MS`): the loop's records (RFC-0050 slice 2), woken by `wake`, an unregistered
/// `Scheduler::pump`; `None` for a blocking driver.
pub(crate) fn begin_stop(
    clients: impl IntoIterator<Item = (String, LspClient)>,
    now: Instant,
    wake: Option<Pump>,
) -> ServerStop {
    ServerStop::begin_for(clients, shutdown_grace(), now, wake)
}

/// Drive every stop in `stops` to its end on this thread together, sleeping between looks (the quit's
/// blocking driver, after the terminal is restored, #2421): records begun at different times keep their own
/// deadlines, so one already past its shutdown grace does not wait it again.
pub(crate) fn finish_all<'a>(stops: impl IntoIterator<Item = &'a mut ServerStop>) {
    let _driving = Driving::open();
    let mut stops: Vec<&mut ServerStop> = stops.into_iter().collect();
    loop {
        let now = Instant::now();
        stops.iter_mut().for_each(|s| s.step(now));
        let Some(next) = stops.iter().filter_map(|s| s.next_deadline()).min() else {
            return;
        };
        std::thread::sleep(
            next.saturating_duration_since(Instant::now())
                .min(DRIVE_POLL),
        );
    }
}

thread_local! {
    /// How many blocking drivers are open on this thread ([`Driving`]).
    static DRIVING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A blocking driver's scope (RFC-0050): while one is open on a thread, a client dropped there unstopped is
/// expected ([`finish_all`], a [`ServerStop`]'s `Drop`); anywhere else, in a debug build, it is
/// a stop the loop would block on, and `LspClient`'s `Drop` asserts against it.
pub(crate) struct Driving(());

impl Driving {
    pub(crate) fn open() -> Driving {
        DRIVING.with(|d| d.set(d.get() + 1));
        Driving(())
    }

    /// Whether a blocking driver is open on this thread.
    #[cfg(not(test))]
    fn open_here() -> bool {
        DRIVING.with(std::cell::Cell::get) > 0
    }
}

impl Drop for Driving {
    fn drop(&mut self) {
        DRIVING.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// How often a blocking driver ([`ServerStop::finish`]) looks at its stop again.
const DRIVE_POLL: Duration = Duration::from_millis(2);

/// The servers' stop in flight (RFC-0050, #2528), a state machine that never sleeps. Its protocol half runs
/// in [`ServerStop::step`], on the caller's clock:
///
/// - `shutdown` goes only to a server that answered `initialize` and has not ended (nvim's rule); one not
///   yet initialized is sent `exit` alone, which the protocol lets a server take before `initialize`.
/// - `exit` follows the reply (a result or an error), the server's end, or the end of the shared grace.
///   nvim sends no `exit` after an error reply or its bound and goes straight to the force-stop; ruse sends
///   it anyway, and the process half bounds what follows.
/// - The messages are only queued (#1930): a server that stopped reading cannot block this. Closing each
///   queue closes the server's stdin once they are written (#1923); the flush is awaited up to
///   `writer::FLUSH_GRACE`.
///
/// Its process half is each server's `reap::end_server` job, handed to the reaper thread at
/// [`ServerStop::begin`] with an absolute schedule: no blocking step of the caller can keep a server alive.
/// The job's watch is cut when `exit` is written and again when the flush is over, so a free caller keeps
/// the old timing (`SIGTERM` [`super::process::EXIT_GRACE`] after the flush). The stop is
/// [done](ServerStop::is_done) once every job ended and the reader threads were joined (or detached after
/// [`READER_GRACE`]).
///
/// `C` is how the stop holds its clients: owned (the loop's records, the quit's [`finish_all`]) or borrowed (a client's
/// own `Drop`). A stop dropped before it is done is finished on the spot, blocking and bounded.
pub(crate) struct ServerStop<C: BorrowMut<LspClient> = LspClient> {
    stops: Vec<Stopping<C>>,
    phase: Phase,
    /// The flush wait (`writer::FLUSH_GRACE`, or a test's).
    flush: Duration,
    /// When `Ending` first looks without a wake: the end of the schedule the jobs were given, plus
    /// [`READER_GRACE`].
    look: Instant,
}

/// Where a [`ServerStop`] stands. Each phase but `Done` carries its deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// `shutdown` queued; the replies are awaited until the shared grace ends.
    Asking {
        until: Instant,
    },
    /// `exit` queued and each writer closed; the flush is awaited until then.
    Flushing {
        until: Instant,
    },
    /// The process half: left only once every job is done. `look` is a wake only, re-armed every
    /// [`READER_GRACE`] while a job runs.
    Ending {
        look: Instant,
    },
    /// Every job is done: the reader threads are given until then to end.
    Joining {
        until: Instant,
    },
    Done,
}

/// One client in a [`ServerStop`].
struct Stopping<C> {
    /// Its server kind (the coordinator's key, its lanes' `LaneKey::Lsp`); empty for a stop that is not the
    /// loop's.
    kind: String,
    client: C,
    /// Its `shutdown` request, while its reply is awaited.
    shutdown: Option<i64>,
    /// The editor ends the server (it did not end on its own, and the coordinator did not log its end):
    /// logged as `lsp.stopped`.
    report: bool,
    /// The reaper's job that ends its process.
    #[cfg(unix)]
    job: crate::child::ServerJob,
    /// The process was killed (off Unix, in `Ending`).
    #[cfg(not(unix))]
    killed: bool,
    /// Its exit was seen (off Unix).
    #[cfg(not(unix))]
    gone: bool,
}

impl<C: BorrowMut<LspClient>> ServerStop<C> {
    /// Start stopping `clients` (one already stopped is left out) at `now`: queue each `shutdown` (or
    /// `exit` alone), mark each stopped, and hand each process to the reaper with a watch until
    /// `now + grace + flush + process::EXIT_GRACE`. `wake` is the pump the jobs wake the loop through when
    /// they end: an unregistered `Scheduler::pump`, which no lane's close can cancel; `None` for a blocking
    /// driver, which looks at the jobs itself.
    pub(crate) fn begin(
        clients: impl IntoIterator<Item = C>,
        grace: Duration,
        now: Instant,
        wake: Option<Pump>,
    ) -> ServerStop<C> {
        ServerStop::begin_for(
            clients.into_iter().map(|c| (String::new(), c)),
            grace,
            now,
            wake,
        )
    }

    /// [`ServerStop::begin`] for clients each of a server kind: the loop's records, whose lane traffic is
    /// routed by kind ([`ServerStop::take_one`]).
    pub(crate) fn begin_for(
        clients: impl IntoIterator<Item = (String, C)>,
        grace: Duration,
        now: Instant,
        wake: Option<Pump>,
    ) -> ServerStop<C> {
        let flush = super::writer::FLUSH_GRACE;
        #[cfg(test)]
        let flush = FLUSH_WAIT.with(std::cell::Cell::get).unwrap_or(flush);
        let (watch, look) = schedule(now, grace, flush);
        let stops: Vec<Stopping<C>> = clients
            .into_iter()
            .filter(|(_, c)| !c.borrow().stopped)
            .map(|(kind, c)| Stopping::ask(kind, c, watch, wake.clone()))
            .collect();
        #[cfg(test)]
        if !stops.is_empty() {
            STOP_BATCHES.with(|b| b.borrow_mut().push(stops.len()));
        }
        let phase = if stops.is_empty() {
            Phase::Done
        } else {
            Phase::Asking { until: now + grace }
        };
        ServerStop {
            stops,
            phase,
            flush,
            look,
        }
    }

    /// Move the stop on as far as it can go at `now`, without sleeping: a reply or the end of the grace
    /// writes `exit`; a finished flush or its end hands over to the jobs; the jobs' end closes the lanes
    /// and logs `lsp.stopped`; the readers' end (or [`READER_GRACE`]) makes it done.
    pub(crate) fn step(&mut self, now: Instant) {
        loop {
            let before = self.phase;
            match self.phase {
                Phase::Asking { until } => {
                    self.stops.iter_mut().for_each(Stopping::settle);
                    if now >= until || self.stops.iter().all(|s| s.shutdown.is_none()) {
                        self.write_exit(now);
                    }
                }
                Phase::Flushing { until } => {
                    let flushed = self
                        .stops
                        .iter()
                        .all(|s| s.client.borrow().writer.finished());
                    if flushed || now >= until {
                        self.end_processes(now);
                    }
                }
                Phase::Ending { look } => {
                    if self.stops.iter_mut().all(|s| s.ended()) {
                        self.close(now);
                    } else if now >= look {
                        self.phase = Phase::Ending {
                            look: now + READER_GRACE,
                        };
                    }
                }
                Phase::Joining { until } => {
                    let joined = self.stops.iter_mut().all(Stopping::join);
                    if joined || now >= until {
                        self.stops.iter_mut().for_each(Stopping::detach);
                        self.phase = Phase::Done;
                    }
                }
                Phase::Done => {}
            }
            if self.phase == before {
                return;
            }
        }
    }

    /// When the stop next needs a look though nothing wakes the caller: the open phase's deadline.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Asking { until } | Phase::Flushing { until } | Phase::Joining { until } => {
                Some(until)
            }
            Phase::Ending { look } => Some(look),
            Phase::Done => None,
        }
    }

    /// Every server is gone and its reader joined or detached.
    pub(crate) fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }

    /// The server kinds this stop holds (RFC-0050: each is held, not spawned, until the stop is done).
    pub(crate) fn kinds(&self) -> impl Iterator<Item = &str> {
        self.stops
            .iter()
            .map(|s| s.kind.as_str())
            .filter(|k| !k.is_empty())
    }

    /// Whether this stop holds kind `kind`.
    pub(crate) fn holds(&self, kind: &str) -> bool {
        self.kinds().any(|k| k == kind)
    }

    /// One scheduler slice of kind `kind`'s ingest lane while its server stops: take one message and
    /// handle it as the wait for `shutdown`'s reply does. The reply is noted; a `workspace/applyEdit` is
    /// declined (`applied: false`); any other request is answered as [`LspClient::take_one`] answers it (a
    /// null result, the folder list), so the server never waits on the editor; a notification and any
    /// other reply are dropped. Nothing reaches the coordinator. `Dry` once the lane is empty or closed.
    /// The caller steps the stop after it.
    pub(crate) fn take_one(&mut self, kind: &str) -> crate::sched::Step {
        use crate::sched::Step;
        if self.phase == Phase::Done {
            return Step::Dry;
        }
        let Some(s) = self.stops.iter_mut().find(|s| s.kind == kind) else {
            return Step::Dry;
        };
        let shutdown = s.shutdown;
        let c = s.client.borrow_mut();
        let mut out = Polled::default();
        if !c.take_one(&mut out) {
            return Step::Dry;
        }
        if let Some(id) = shutdown {
            if out.responses.iter().any(|(r, _)| *r == id)
                || out.errors.iter().any(|(r, _)| *r == id)
            {
                s.shutdown = None;
            }
        }
        for (edit, ..) in out.apply_edits {
            c.respond(edit, super::protocol::apply_edit_result(Some(STOPPING)));
        }
        Step::Fed
    }

    /// The frame bytes queued in kind `kind`'s ingest lane and for its writer (`:checkhealth`), while it
    /// stops.
    pub(crate) fn queued(&self, kind: &str) -> Option<(usize, usize)> {
        self.stops
            .iter()
            .find(|s| s.kind == kind)
            .map(|s| s.client.borrow().queued())
    }

    /// Skip the rest of the shutdown grace (RFC-0050 Q3: a second stop or restart of a stopping kind):
    /// `exit` is written now and each job's watch is cut, so the escalation follows at once. Past the
    /// grace it does nothing: the processes are already on their schedule.
    pub(crate) fn hurry(&mut self, now: Instant) {
        if let Phase::Asking { .. } = self.phase {
            self.write_exit(now);
        }
    }

    /// The phase (a test).
    #[cfg(test)]
    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    /// Drive the stop to its end on this thread, sleeping between looks (a blocking driver:
    /// a client's `Drop`, a stop dropped before it was done). Bounded by its graces and the jobs' schedule.
    pub(crate) fn finish(&mut self) {
        loop {
            self.step(Instant::now());
            let Some(next) = self.next_deadline() else {
                return;
            };
            // A reply, a flush, a job's end or a reader's end comes with no wake here: look every
            // `DRIVE_POLL`, and at the deadline if it is sooner.
            std::thread::sleep(
                next.saturating_duration_since(Instant::now())
                    .min(DRIVE_POLL),
            );
        }
    }

    /// Queue `exit` to each server, close each writer (its stdin closes once the queue is written), and cut
    /// each job's watch to the flush and the exit grace from `now`.
    fn write_exit(&mut self, now: Instant) {
        for s in &mut self.stops {
            let c = s.client.borrow_mut();
            c.send(&json!({"jsonrpc":"2.0","method":"exit"}));
            c.writer.close();
            #[cfg(unix)]
            s.job.hurry(now + self.flush + super::process::EXIT_GRACE);
        }
        self.phase = Phase::Flushing {
            until: now + self.flush,
        };
    }

    /// The flush is over (or ran out): the exit grace is the server's own from `now`. Off Unix the
    /// process is killed now and polled for its exit at each step.
    fn end_processes(&mut self, now: Instant) {
        #[cfg(not(unix))]
        let _ = now; // the jobs' cut, which only Unix has
        for s in &mut self.stops {
            #[cfg(unix)]
            s.job.hurry(now + super::process::EXIT_GRACE);
            #[cfg(not(unix))]
            s.kill();
        }
        self.phase = Phase::Ending { look: self.look };
    }

    /// Every job is done: log the stops, close each ingest lane, and give the readers [`READER_GRACE`].
    fn close(&mut self, now: Instant) {
        for s in &mut self.stops {
            let c = s.client.borrow_mut();
            if s.report {
                crate::log::lsp_stopped(&c.server);
            }
            // A reader blocked on a full ingest lane waits on the lane, not on the pipe, so ending the
            // server does not end it: close the lane, so its send fails and it returns (RFC-0038 B4).
            c.rx.close();
        }
        self.phase = Phase::Joining {
            until: now + READER_GRACE,
        };
    }
}

impl<C: BorrowMut<LspClient>> Drop for ServerStop<C> {
    /// A stop dropped before it is done is finished here, blocking and bounded. Its processes do not
    /// depend on this: the reaper's jobs end them regardless.
    fn drop(&mut self) {
        if !self.is_done() {
            let _driving = Driving::open();
            self.finish();
        }
    }
}

/// The jobs' watch deadline and `Ending`'s first look for a stop that begins at `now` with shutdown grace
/// `grace` and flush wait `flush`.
fn schedule(now: Instant, grace: Duration, flush: Duration) -> (Instant, Instant) {
    #[cfg(unix)]
    {
        let watch = now + grace + flush + super::process::EXIT_GRACE;
        let end = watch + super::process::TERM_GRACE + crate::child::KILL_GRACE;
        (watch, end + READER_GRACE)
    }
    #[cfg(not(unix))]
    {
        let watch = now + grace + flush;
        (watch, watch + READER_GRACE)
    }
}

impl<C: BorrowMut<LspClient>> Stopping<C> {
    /// Start stopping `client`: note whether its end is the editor's to report, ask `shutdown`, mark it
    /// stopped, and hand its process to the reaper with a watch until `watch`.
    fn ask(kind: String, mut client: C, watch: Instant, wake: Option<Pump>) -> Stopping<C> {
        #[cfg(not(unix))]
        let _ = (watch, wake); // the reaper's, which only Unix has
        let c = client.borrow_mut();
        let report = !c.exited && !c.end_logged;
        let shutdown = c.ask_shutdown();
        c.stopped = true;
        #[cfg(unix)]
        let job = c.child.end_server(watch, wake);
        Stopping {
            kind,
            client,
            shutdown,
            report,
            #[cfg(unix)]
            job,
            #[cfg(not(unix))]
            killed: false,
            #[cfg(not(unix))]
            gone: false,
        }
    }

    /// Note `shutdown`'s reply, or the server's end.
    fn settle(&mut self) {
        let Some(id) = self.shutdown else {
            return;
        };
        // The pid is never looked at from here on (the job owns it): its end is the job's done flag.
        #[cfg(unix)]
        let reaped = self.job.is_done();
        #[cfg(not(unix))]
        let reaped = self.gone;
        if reaped || self.client.borrow_mut().shutdown_settled(id) {
            self.shutdown = None;
        }
    }

    /// The process half is over: the job reaped the server or gave up on it (run here first when there is
    /// no reaper thread). Off Unix: its exit was seen.
    #[cfg(unix)]
    fn ended(&mut self) -> bool {
        self.job.run_here();
        self.job.is_done()
    }

    /// Off Unix: whether the killed process's exit was seen, looked at once per step (INV-CHILD's stated
    /// exception: the bound is counted in steps).
    #[cfg(not(unix))]
    fn ended(&mut self) -> bool {
        if !self.gone {
            let c = self.client.borrow_mut();
            self.gone = c.child.exited().is_some();
        }
        self.gone
    }

    /// Off Unix: kill the process once.
    #[cfg(not(unix))]
    fn kill(&mut self) {
        if !self.killed {
            self.killed = true;
            self.client.borrow_mut().child.kill();
        }
    }

    /// Join the reader thread if it has ended; whether there is none left to wait for.
    fn join(&mut self) -> bool {
        let c = self.client.borrow_mut();
        match c.reader.take_if(|h| h.is_finished()) {
            Some(h) => {
                let _ = h.join();
                true
            }
            None => c.reader.is_none(),
        }
    }

    /// Detach a reader still running at the end of [`READER_GRACE`]: it ends when the last holder of the
    /// server's stdout closes it.
    fn detach(&mut self) {
        if let Some(_h) = self.client.borrow_mut().reader.take() {
            // A leak probe keeps it to wait for its end (#2297).
            #[cfg(test)]
            super::detached::keep(_h);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The size of each batch a [`ServerStop`] began on this thread, in order: a test seam (#1016).
    pub(crate) static STOP_BATCHES: std::cell::RefCell<Vec<usize>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// A longer flush wait for a [`ServerStop`] begun on this thread, in place of `writer::FLUSH_GRACE`: a
    /// test seam (#2297), so a test can have the stop wait for the writer's flush (an event) before the
    /// exit grace starts, instead of racing the two.
    static FLUSH_WAIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// A shutdown grace for the stops begun on this thread, in place of [`shutdown_grace`]'s: a test seam,
    /// so a test holds a stop on its server's reply (an event), free of the machine's load (#2297).
    static SHUTDOWN_WAIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    /// Set by [`await_eof_at_start`].
    static START_AWAITS_EOF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Have every client started on this thread (`on`) return from its start only once its reader saw the
/// server's EOF, after `initialize` was queued: a test seam (#2531), so a server that dies at once is dead
/// before anything after its start (the coordinator's `didOpen`) runs, by an event, not by a delay.
#[cfg(test)]
pub(crate) fn await_eof_at_start(on: bool) {
    START_AWAITS_EOF.with(|w| w.set(on));
}

/// Give the stops begun on this thread the shutdown grace `grace` (`None`: the usual one): a test holds a
/// stop on its server's reply, and the reaper's watch with it.
#[cfg(test)]
pub(crate) fn hold_shutdown(grace: Option<Duration>) {
    SHUTDOWN_WAIT.with(|w| w.set(grace));
}

impl LspClient {
    /// Send `shutdown` to a server that answered `initialize` and still runs; its request id, or `None`
    /// when none was sent.
    fn ask_shutdown(&mut self) -> Option<i64> {
        if !self.ready || self.ended() {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":"shutdown"}))
            .then_some(id)
    }

    /// Whether the wait for the reply to `shutdown` request `id` is over: the reply (a result or an error)
    /// arrived, or the server ended as its client last saw it (its stdout's EOF, or an exit seen before the
    /// stop began). Takes every message queued meanwhile, so a server that asks
    /// something before it replies is not left waiting: `take_one` answers its requests, and a
    /// `workspace/applyEdit` is declined (`applied: false`), as nothing is applied once the editor stops the
    /// server.
    fn shutdown_settled(&mut self, id: i64) -> bool {
        let mut out = Polled::default();
        while self.take_one(&mut out) {
            if out.responses.iter().any(|(r, _)| *r == id)
                || out.errors.iter().any(|(r, _)| *r == id)
            {
                return true;
            }
            for (edit, ..) in std::mem::take(&mut out.apply_edits) {
                self.respond(edit, super::protocol::apply_edit_result(Some(STOPPING)));
            }
            out = Polled::default();
        }
        // Not `check_exit`: once a stop began, the job owns the pid (it may reap it at any moment, after
        // which the pid can name another process), so only what the server's own pipes say is looked at.
        self.ended()
    }
}

/// The `failureReason` of a `workspace/applyEdit` that arrives while its server is being stopped.
const STOPPING: &str = "the language server is being stopped";

impl Drop for LspClient {
    /// Stop the server unless a [`ServerStop`] already did: the same machine, driven blocking on this
    /// thread (`shutdown`, its reply within [`SHUTDOWN_GRACE`], `exit`, the reaper's end of the group,
    /// then a bounded join of the reader thread).
    fn drop(&mut self) {
        // RFC-0050: no stop inside the session blocks the loop. A client the session drops was stopped by
        // a record or a blocking driver first; only an unwind, or a driver's own scope, drops one live.
        #[cfg(not(test))]
        debug_assert!(
            self.stopped || Driving::open_here() || std::thread::panicking(),
            "language server {} dropped unstopped outside a blocking driver: its stop would block the loop",
            self.server
        );
        if !self.stopped {
            ServerStop::begin([&mut *self], shutdown_grace(), Instant::now(), None).finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// #773: nvim's crash rule (RFC-0041 N10): a non-zero exit code or a signal other than SIGTERM.
    #[cfg(unix)]
    #[test]
    fn a_crash_is_a_nonzero_code_or_a_signal_other_than_sigterm() {
        use std::os::unix::process::ExitStatusExt;
        for (raw, crash) in [
            (0, false),
            (3 << 8, true),
            (libc::SIGTERM, false),
            (libc::SIGKILL, true),
            (libc::SIGSEGV, true),
        ] {
            assert_eq!(
                is_crash(ExitStatus::from_raw(raw)),
                crash,
                "raw status {raw}"
            );
        }
        assert_eq!(exit_parts(ExitStatus::from_raw(3 << 8)), (3, 0));
        assert_eq!(
            exit_parts(ExitStatus::from_raw(libc::SIGKILL)),
            (0, libc::SIGKILL)
        );
    }

    /// #773: after a server's EOF with its exit unseen, the loop looks again at [`EXIT_POLL`] first, then
    /// as far off as the time since the EOF, and not at all once [`EXIT_GRACE`] has passed or the exit
    /// was seen. The EOF time is set, never waited for. The server ends on EOF on its stdin (#2311).
    #[cfg(unix)]
    #[test]
    fn the_exit_poll_backs_off_and_ends_with_the_grace() {
        let mut cat = Command::new("sh");
        cat.args(["-c", &crate::FakeServer::new().idle()]);
        let mut c = LspClient::spawn(cat, "file:///").expect("sh starts");
        let t = Instant::now();
        assert_eq!(c.exit_poll(t), None, "no EOF seen");
        c.eof_at = Some(t);
        assert_eq!(c.exit_poll(t), Some(EXIT_POLL));
        let ms = Duration::from_millis;
        assert_eq!(c.exit_poll(t + ms(500)), Some(ms(500)));
        assert_eq!(
            c.exit_poll(t + ms(1500)),
            Some(ms(500)),
            "the last look is at the end of the grace"
        );
        assert_eq!(c.end(t + EXIT_GRACE - ms(1)), None, "within the grace");
        assert_eq!(c.exit_poll(t + EXIT_GRACE), None, "past the grace");
        assert_eq!(c.end(t + EXIT_GRACE), Some(End::Silent), "no exit seen");
        c.exited = true;
        assert_eq!(c.exit_poll(t), None, "the exit was seen");
        c.exited = false;
    }

    /// A server that reads everything and answers nothing, and keeps its stdout open for its life
    /// (`FakeServer::idle`): a closed stdout is the server's EOF, and an ended client sends no request
    /// (#2248); a test once raced the reader thread to that EOF (#2497).
    #[cfg(unix)]
    fn silent() -> Command {
        let mut silent = Command::new("sh");
        silent.args(["-c", &crate::FakeServer::new().idle()]);
        silent
    }

    /// The full text `text` as a change.
    fn full(text: &str) -> Change {
        Change::Full {
            snap: ruse_core::Document::new(ruse_core::DocumentId::FIRST, text).snapshot(),
            eol: true,
        }
    }

    /// `didOpen` `uri` with `text`.
    fn open(c: &mut LspClient, uri: &str, text: &str) -> bool {
        let snap = ruse_core::Document::new(ruse_core::DocumentId::FIRST, text).snapshot();
        c.did_open(uri, "rust", 1, snap, true, CrFlag::unknown())
    }

    /// D-077 end to end: a fake server writes the environment it was started with. The default policy
    /// reports the credential-shaped names it received; `lsp.env.drop` keeps them from it, and
    /// `lsp.env.pass` hands one back. The outer environment is injected, never set on the process.
    #[cfg(unix)]
    #[test]
    fn a_server_gets_its_environment_from_the_policy() {
        use crate::child::env::EnvPolicy;
        let dir = crate::TestDir::new("lsp-env");
        let sh = std::env::var_os("PATH").unwrap_or_default();
        let outer = || {
            [
                ("PATH", sh.clone()),
                ("RUSE_TEST_TOKEN", "a".into()),
                ("CARGO_REGISTRIES_X_TOKEN", "b".into()),
                ("SSH_AUTH_SOCK", "/s".into()),
                ("RUSTUP_HOME", "/r".into()),
            ]
            .map(|(k, v)| (std::ffi::OsString::from(k), v))
        };
        let run = |policy: &EnvPolicy, n: usize| {
            let out = dir.join(format!("env{n}"));
            let mut cmd = Command::new("sh");
            cmd.args([
                "-c",
                &crate::FakeServer::new()
                    .run("env > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"")
                    .idle(),
                "sh",
            ])
            .arg(&out);
            let (client, report) = LspClient::spawn_with(
                cmd.into(),
                &crate::trust::Trusted::test(true).expect("a test token"),
                ("file:///", None),
                policy,
                outer(),
                Pump::detached(),
            );
            let client = client.expect("sh starts");
            let deadline = Instant::now() + HANG_GUARD;
            while !out.exists() {
                assert!(
                    Instant::now() < deadline,
                    "the server never wrote its environment"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(client);
            let env = std::fs::read_to_string(&out).expect("the server wrote its environment");
            let names: Vec<String> = env
                .lines()
                .filter_map(|l| l.split_once('=').map(|(k, _)| k.to_string()))
                .collect();
            (names, report)
        };
        let policy = |drop: &[&str], pass: &[&str]| EnvPolicy {
            drop: drop.iter().map(|s| (*s).to_string()).collect(),
            pass: pass.iter().map(|s| (*s).to_string()).collect(),
        };

        let (_, report) = run(&EnvPolicy::default(), 0);
        assert_eq!(
            report.received,
            ["RUSE_TEST_TOKEN", "CARGO_REGISTRIES_X_TOKEN"]
        );
        assert!(report.held_back.is_empty());

        let (names, report) = run(&policy(&["*TOKEN"], &[]), 1);
        assert!(!names.iter().any(|n| n.ends_with("TOKEN")), "{names:?}");
        for kept in ["PATH", "SSH_AUTH_SOCK", "RUSTUP_HOME"] {
            assert!(names.iter().any(|n| n == kept), "{kept} missing: {names:?}");
        }
        assert_eq!(
            report.held_back,
            ["RUSE_TEST_TOKEN", "CARGO_REGISTRIES_X_TOKEN"]
        );

        let (names, _) = run(&policy(&["*TOKEN"], &["CARGO_REGISTRIES_*_TOKEN"]), 2);
        assert!(
            names.iter().any(|n| n == "CARGO_REGISTRIES_X_TOKEN"),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n == "RUSE_TEST_TOKEN"), "{names:?}");
    }

    /// A fake server that starts a helper holding its stdout open, records the helper's pid in `dir`, and
    /// then reads its stdin until EOF. Returns the client and the helper's pid.
    ///
    /// Neither process execs once the pid file is written: the server reads with the shell's `read`, and the
    /// helper is a subshell that waits with [`crate::UNTIL_ORPHANED`] (its naps are its children; it never
    /// execs). macOS undoes a stop signal that reaches a process inside `execve` once the exec completes,
    /// so a server that wrote the file and then ran `exec cat` (or a helper that exec'd `sleep`) could miss
    /// the caller's SIGTSTP and keep running. The helper's wait ends with this test process: it was a
    /// subshell blocked opening a FIFO nobody writes, which a killed run left blocked for good (#2552).
    #[cfg(unix)]
    fn server_with_helper(dir: &std::path::Path) -> (LspClient, libc::pid_t) {
        let pid_file = dir.join("helper.pid");
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            &format!(
                "( {} ) & echo $! >\"$1\"; while read -r _; do :; done",
                crate::UNTIL_ORPHANED
            ),
            "sh",
        ])
        .arg(&pid_file);
        let c = LspClient::spawn(cmd, "file:///").expect("sh starts");
        let until = Instant::now() + HANG_GUARD;
        let helper = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<libc::pid_t>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < until, "the helper never started");
            // No sleep: the caller's signals follow the pid file as closely as they can, so a fake server
            // that execs after writing it fails here every few runs instead of once in a while on a busy CI.
            std::thread::yield_now();
        };
        (c, helper)
    }

    /// Whether `pid` no longer exists, waiting up to [`HANG_GUARD`] (an orphaned helper is reaped by init,
    /// however late, #2297).
    #[cfg(unix)]
    fn gone(pid: libc::pid_t) -> bool {
        let until = Instant::now() + HANG_GUARD;
        loop {
            // SAFETY: signal 0 only probes whether the pid exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `ps`'s state letters for `pid` (`T` while stopped).
    #[cfg(unix)]
    fn state(pid: libc::pid_t) -> String {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }

    /// A deadline for a wait that should end promptly, never a measure of its speed.
    const HANG_GUARD: Duration = Duration::from_secs(60);

    /// The scripted server (`tests/fixtures/lsp/scripted_server.py`) in `dir`, logging the methods it
    /// receives to `dir/methods` (#2368), with `extra` arguments; ready (it answered `initialize`).
    #[cfg(unix)]
    fn scripted(dir: &std::path::Path, extra: &[&str]) -> LspClient {
        scripted_on(dir, extra, Pump::detached())
    }

    /// [`scripted`] with its lanes on `pump`.
    #[cfg(unix)]
    fn scripted_on(dir: &std::path::Path, extra: &[&str], pump: Pump) -> LspClient {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
        let mut cmd = Command::new("python3");
        cmd.arg(script)
            .args(["--method-log", "methods"])
            .args(extra)
            .current_dir(dir);
        let policy = crate::child::env::EnvPolicy::default();
        let (c, _) = LspClient::spawn_with(
            cmd.into(),
            &crate::trust::Trusted::test(true).expect("a test token"),
            ("file:///", None),
            &policy,
            std::env::vars_os(),
            pump,
        );
        let mut c = c.expect("python3 starts");
        let until = Instant::now() + HANG_GUARD;
        while !c.ready() {
            assert!(
                Instant::now() < until,
                "the server never answered initialize"
            );
            c.poll(Instant::now());
            std::thread::sleep(Duration::from_millis(2));
        }
        c
    }

    /// The methods the scripted server in `dir` received, in order.
    #[cfg(unix)]
    fn methods(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("methods"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// A blocking [`ServerStop`] with its flush wait raised to [`HANG_GUARD`]: the exit grace starts only
    /// once each writer thread wrote what was queued (`exit` last) and closed the pipe, however late it runs
    /// (#2297).
    #[cfg(unix)]
    fn stop_flushed<'a>(clients: impl IntoIterator<Item = &'a mut LspClient>, grace: Duration) {
        FLUSH_WAIT.with(|f| f.set(Some(HANG_GUARD)));
        ServerStop::begin(clients, grace, Instant::now(), None).finish();
        FLUSH_WAIT.with(|f| f.set(None));
    }

    /// Wait (a hang guard) for `c`'s writer thread to end, and check that every write succeeded: `exit`,
    /// queued last, reached the server's stdin pipe. Load-proof only after [`stop_flushed`], which ends the
    /// group once the writer finished; after a plain `stop` a writer not scheduled within the flush grace
    /// meets EPIPE.
    #[cfg(unix)]
    fn assert_exit_written(c: &LspClient) {
        let until = Instant::now() + HANG_GUARD;
        while !c.writer.finished() {
            assert!(Instant::now() < until, "the writer thread never ended");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !c.writer.broken(),
            "a write failed: `exit` may not have been written"
        );
    }

    /// What a server's log guarantees whatever the load: `shutdown` arrived, and `exit`, if it was read
    /// before the server was killed, came after it, last.
    #[cfg(unix)]
    fn assert_shutdown_then_exit(got: &[String]) {
        let shutdown = got.iter().position(|m| m == "shutdown");
        assert!(shutdown.is_some(), "no shutdown: {got:?}");
        if let Some(exit) = got.iter().position(|m| m == "exit") {
            assert!(
                exit > shutdown.unwrap_or(0) && exit + 1 == got.len(),
                "{got:?}"
            );
        }
    }

    /// #1016, #2368: servers that answer `shutdown` are stopped together without waiting out the grace
    /// (here a hang guard): each is written `exit` after its `shutdown`, and receives them in that order.
    #[cfg(unix)]
    #[test]
    fn a_server_that_answers_shutdown_gets_exit_after_it_at_once() {
        let dirs = [
            crate::TestDir::new("lsp-stop-a"),
            crate::TestDir::new("lsp-stop-b"),
        ];
        let mut clients: Vec<LspClient> = dirs.iter().map(|d| scripted(d, &[])).collect();
        let start = Instant::now();
        stop_flushed(&mut clients, HANG_GUARD);
        assert!(
            start.elapsed() < HANG_GUARD / 2,
            "the replies ended the wait: {:?}",
            start.elapsed()
        );
        clients.iter().for_each(assert_exit_written);
        drop(clients);
        for d in &dirs {
            assert_shutdown_then_exit(&methods(d));
        }
    }

    /// #1016: servers that never answer `shutdown` are waited for up to the grace, then each still gets
    /// `exit`. That the wait is shared (one deadline for both, not one each) is held by `ServerStop`'s structure,
    /// not measured here: a wall-clock upper bound would flake under load.
    #[cfg(unix)]
    #[test]
    fn servers_that_never_answer_shutdown_share_one_grace() {
        let grace = Duration::from_secs(2);
        let dirs = [
            crate::TestDir::new("lsp-stall-a"),
            crate::TestDir::new("lsp-stall-b"),
        ];
        let mut clients: Vec<LspClient> = dirs
            .iter()
            .map(|d| scripted(d, &["--ignore-shutdown"]))
            .collect();
        let start = Instant::now();
        stop_flushed(&mut clients, grace);
        let took = start.elapsed();
        assert!(took >= grace, "stopped before the grace ran out: {took:?}");
        assert!(took < HANG_GUARD, "never stopped: {took:?}");
        clients.iter().for_each(assert_exit_written);
        drop(clients);
        for d in &dirs {
            assert_shutdown_then_exit(&methods(d));
        }
    }

    /// RFC-0050 T1: on the caller's clock, a stop whose server does not answer stays `Asking` (no `exit`,
    /// the writer open) for every `now` short of the grace; at the grace it queues `exit` and closes the
    /// writer, whose thread then ends.
    #[cfg(unix)]
    #[test]
    fn a_stop_asks_until_the_grace_then_writes_exit() {
        let mut c = LspClient::spawn(silent(), "file:///").expect("sh starts");
        c.assume_ready();
        let t0 = Instant::now();
        let mut stop = ServerStop::begin([&mut c], HANG_GUARD, t0, None);
        assert!(stop.stops[0].shutdown.is_some(), "no shutdown was asked");
        for at in [
            t0,
            t0 + HANG_GUARD / 2,
            t0 + HANG_GUARD - Duration::from_millis(1),
        ] {
            stop.step(at);
            assert_eq!(
                stop.phase(),
                Phase::Asking {
                    until: t0 + HANG_GUARD
                }
            );
            assert!(
                !stop.stops[0].client.writer.finished(),
                "the writer was closed before the grace ran out"
            );
        }
        stop.step(t0 + HANG_GUARD);
        assert!(
            !matches!(stop.phase(), Phase::Asking { .. }),
            "{:?}",
            stop.phase()
        );
        let until = Instant::now() + HANG_GUARD;
        while !stop.stops[0].client.writer.finished() {
            assert!(Instant::now() < until, "the writer was never closed");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !stop.stops[0].client.writer.broken(),
            "`exit` was not written"
        );
    }

    /// RFC-0050 T1: a reply to `shutdown` moves the stop on at the next step whatever `now` is: the clock
    /// never reaches the grace here.
    #[cfg(unix)]
    #[test]
    fn a_reply_to_shutdown_moves_the_stop_on_before_the_grace() {
        let dir = crate::TestDir::new("lsp-stop-reply");
        let mut c = scripted(&dir, &[]);
        let t0 = Instant::now();
        let mut stop = ServerStop::begin([&mut c], HANG_GUARD, t0, None);
        let until = Instant::now() + HANG_GUARD;
        while matches!(stop.phase(), Phase::Asking { .. }) {
            assert!(Instant::now() < until, "the reply never moved the stop on");
            stop.step(t0);
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(stop);
        assert_shutdown_then_exit(&methods(&dir));
    }

    /// RFC-0050: a `shutdown` reply the loop's lane slice takes (`take_one`, the ingest) before any step is
    /// noted there, since the step's own look at the client finds nothing left to read: the first step
    /// then writes `exit` at once (`Flushing`, or `Ending` if the flush is done too), the clock short of
    /// the grace. A slice that took the reply without noting it would leave the stop asking until the grace
    /// ran out.
    #[cfg(unix)]
    #[test]
    fn a_reply_taken_by_the_lane_slice_moves_the_stop_on() {
        let dir = crate::TestDir::new("lsp-stop-slice");
        let mut c = scripted(&dir, &[]);
        let t0 = Instant::now();
        let mut stop = ServerStop::begin_for([("k".to_string(), &mut c)], HANG_GUARD, t0, None);
        let until = Instant::now() + HANG_GUARD;
        while stop.stops[0].shutdown.is_some() {
            assert!(
                Instant::now() < until,
                "the slice never noted the reply to `shutdown`"
            );
            if stop.take_one("k") == crate::sched::Step::Dry {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        stop.step(t0);
        // Past `Asking` on the first step: `Flushing`, or already `Ending` when the writer drained the
        // `exit` within that same step (seen on Linux CI).
        assert!(
            matches!(stop.phase(), Phase::Flushing { .. } | Phase::Ending { .. }),
            "{:?}",
            stop.phase()
        );
        assert_exit_written(stop.stops[0].client);
        drop(stop);
        assert_shutdown_then_exit(&methods(&dir));
    }

    /// RFC-0050 T3: `next_deadline` is the open phase's deadline: the shutdown grace, the flush, then
    /// `Ending`'s look (the end of the jobs' schedule plus `READER_GRACE`), re-armed every `READER_GRACE`
    /// while a job runs. The server stays alive (it ignores its stdin's end and SIGTERM), and the job's
    /// watch is a hang guard away, so the job cannot end while the clock is the test's.
    #[cfg(unix)]
    #[test]
    fn the_next_deadline_is_the_open_phases() {
        let mut keep = Command::new("sh");
        keep.args(["-c", &crate::FakeServer::new().run("trap '' TERM").hold()]);
        let mut c = LspClient::spawn(keep, "file:///").expect("sh starts");
        c.assume_ready();
        let t0 = Instant::now();
        let grace = HANG_GUARD;
        let mut stop = ServerStop::begin([&mut c], grace, t0, None);
        let flush = super::super::writer::FLUSH_GRACE;
        assert_eq!(stop.next_deadline(), Some(t0 + grace));
        stop.step(t0 + grace);
        if let Phase::Flushing { until } = stop.phase() {
            assert_eq!(until, t0 + grace + flush);
            assert_eq!(stop.next_deadline(), Some(until));
            let wait = Instant::now() + HANG_GUARD;
            while !stop.stops[0].client.writer.finished() {
                assert!(Instant::now() < wait, "the writer never finished");
                std::thread::sleep(Duration::from_millis(1));
            }
            stop.step(t0 + grace);
        }
        let look = t0
            + grace
            + flush
            + super::super::process::EXIT_GRACE
            + super::super::process::TERM_GRACE
            + crate::child::reap::KILL_GRACE
            + READER_GRACE;
        assert_eq!(stop.phase(), Phase::Ending { look });
        assert_eq!(stop.next_deadline(), Some(look));
        stop.step(look);
        assert_eq!(
            stop.next_deadline(),
            Some(look + READER_GRACE),
            "not re-armed"
        );
        // End it now: the job's watch is cut to the present.
        stop.stops[0].job.hurry(Instant::now());
        drop(stop);
        assert!(stop_is_reaped(&c), "the server was not reaped");
    }

    /// RFC-0050 (R2-5, the `:untrust | !make` case): once `exit` is written, the job's watch is cut to the
    /// flush and the exit grace, so a caller that never steps the stop again (its loop blocked) does not
    /// keep the server alive: the job ends a server that ignores `exit`, its stdin's end and SIGTERM within
    /// the hang guard, though the shutdown grace given at `begin` is twice that.
    #[cfg(unix)]
    #[test]
    fn a_caller_blocked_after_exit_does_not_keep_the_server_alive() {
        let mut keep = Command::new("sh");
        keep.args(["-c", &crate::FakeServer::new().run("trap '' TERM").hold()]);
        // Not initialized: `exit` alone is written at the first step.
        let mut c = LspClient::spawn(keep, "file:///").expect("sh starts");
        let pid = server_pid(&c.child);
        let since = Instant::now();
        let mut stop = ServerStop::begin([&mut c], 2 * HANG_GUARD, since, None);
        stop.step(Instant::now());
        assert!(
            !matches!(stop.phase(), Phase::Asking { .. }),
            "{:?}",
            stop.phase()
        );
        // No more steps: the reaper alone ends the server.
        let (end, events) = crate::child::reap::trace::wait_end(pid, since, HANG_GUARD);
        assert!(
            matches!(
                end,
                Some((_, crate::child::reap::trace::Event::Reaped(Some(_))))
            ),
            "the server outlived the cut watch: {events:?}"
        );
    }

    /// RFC-0050: once a stop began, the loop never looks at the server's pid (the reaper's job may reap it
    /// at any moment, and a reaped pid can name another process): stepping the stop and polling the client
    /// record no look, while the job runs (the watch is a hang guard away).
    #[cfg(unix)]
    #[test]
    fn a_stopping_servers_pid_is_never_peeked_by_the_loop() {
        let mut c = LspClient::spawn(silent(), "file:///").expect("sh starts");
        c.assume_ready();
        let pid = server_pid(&c.child);
        c.check_exit(Instant::now());
        let since = Instant::now();
        let t0 = Instant::now();
        let mut stop = ServerStop::begin([&mut c], HANG_GUARD, t0, None);
        for _ in 0..5 {
            stop.step(t0);
            stop.stops[0].client.check_exit(t0);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(matches!(stop.phase(), Phase::Asking { .. }));
        let (_, events) = crate::child::reap::trace::wait_end(pid, since, Duration::ZERO);
        assert!(
            !events
                .iter()
                .any(|&(_, e)| matches!(e, crate::child::reap::trace::Event::Peeked)),
            "the loop peeked a stopping server's pid: {events:?}"
        );
        stop.stops[0].job.hurry(Instant::now());
    }

    /// Whether `c`'s server was reaped (it is no longer our child).
    #[cfg(unix)]
    fn stop_is_reaped(c: &LspClient) -> bool {
        crate::child::reap::peek(server_pid(&c.child)).is_err()
    }

    /// RFC-0050 T14: a stop dropped mid-flight (`Asking`) is finished by its drop: when the drop returns the
    /// server was written `exit` after `shutdown` and its pid was reaped (the trace's end event is already
    /// there).
    #[cfg(unix)]
    #[test]
    fn a_stop_dropped_mid_flight_is_finished_by_its_drop() {
        let dir = crate::TestDir::new("lsp-stop-drop");
        let mut c = scripted(&dir, &[]);
        let pid = server_pid(&c.child);
        let since = Instant::now();
        let stop = ServerStop::begin([&mut c], HANG_GUARD, since, None);
        assert!(matches!(stop.phase(), Phase::Asking { .. }));
        drop(stop);
        let (end, events) = crate::child::reap::trace::wait_end(pid, since, Duration::ZERO);
        assert!(
            matches!(end, Some((_, crate::child::reap::trace::Event::Reaped(_)))),
            "the drop returned before the reap: {events:?}"
        );
        let got = methods(&dir);
        assert!(got.iter().any(|m| m == "exit"), "no exit: {got:?}");
        assert_shutdown_then_exit(&got);
    }

    /// RFC-0050 T17: the job wakes the loop through its own unregistered pump, which survives the close of
    /// the server's lanes (as `end_pass` closes them before it retires an ended server): with the lanes
    /// closed and the wake flag cleared, the job's end sets the flag.
    #[cfg(unix)]
    #[test]
    fn the_jobs_wake_survives_the_lane_close() {
        use crate::sched::{Mode, Scheduler, Step};
        let dir = crate::TestDir::new("lsp-stop-wake");
        let mut sched = Scheduler::new(Mode::Wake);
        let lane = sched.pump();
        let c = scripted_on(&dir, &[], lane.clone());
        sched.register_lsp("t17", &lane);
        let mut stop = ServerStop::begin([c], HANG_GUARD, Instant::now(), Some(sched.pump()));
        sched.close_lsp("t17");
        // Clear the flag (no lane is left to ingest): only a wake from here on sets it.
        sched.ingest(&mut || Duration::ZERO, &mut |_| Step::Dry);
        assert!(!sched.woken(), "the flag was not cleared");
        let until = Instant::now() + HANG_GUARD;
        while !stop.stops[0].job.is_done() {
            assert!(Instant::now() < until, "the job never ended");
            stop.step(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(sched.woken(), "the job's end woke nobody");
    }

    /// A server that has not answered `initialize` is written `exit` alone, with no wait for a reply.
    #[cfg(unix)]
    #[test]
    fn a_server_not_yet_initialized_gets_exit_alone() {
        let dir = crate::TestDir::new("lsp-stop-uninit");
        let log = dir.join("stdin");
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            &crate::FakeServer::new()
                .run("trap '' TERM")
                .log_to("$1")
                .idle(),
            "sh",
        ])
        .arg(&log);
        let mut c = LspClient::spawn(cmd, "file:///").expect("sh starts");
        // The event, not a wait (#2594): the server is up once its redirect made the log. Stopped before
        // that, `sh` may be ended before it opens the file, and the log proves nothing.
        let until = Instant::now() + HANG_GUARD;
        while !log.exists() {
            assert!(Instant::now() < until, "the server never opened its log");
            std::thread::sleep(Duration::from_millis(2));
        }
        stop_flushed([&mut c], HANG_GUARD);
        assert_exit_written(&c);
        drop(c);
        let got = std::fs::read_to_string(&log).expect("the server's stdin");
        assert!(!got.contains("\"shutdown\""), "{got}");
        let exit = r#"{"jsonrpc":"2.0","method":"exit"}"#;
        assert!(!got.contains(exit) || got.ends_with(exit), "{got}");
    }

    /// #1923: a helper the server started keeps its stdout open. Dropping the client still returns (the
    /// reader join is bounded and the group is ended; the helper blocks forever, so an unbounded join would
    /// hang, which the [`HANG_GUARD`] catches, #2297), and the helper is gone.
    #[cfg(unix)]
    #[test]
    fn drop_is_prompt_and_ends_a_helper_holding_stdout() {
        let dir = crate::TestDir::new("lsp-group-drop");
        let (c, helper) = server_with_helper(&dir);
        let start = Instant::now();
        drop(c);
        assert!(
            start.elapsed() < HANG_GUARD,
            "drop took {:?}",
            start.elapsed()
        );
        assert!(gone(helper), "the helper outlived the client");
    }

    /// #1923: suspending the editor stops each server's whole group (the server and its helper), and
    /// resuming continues it, as when the servers shared the editor's group (#988). The server is registered
    /// for `stop_all`/`continue_all`; the signals go through the same `signal_each` on this server alone, so
    /// the servers of tests running alongside are not stopped.
    #[cfg(unix)]
    #[test]
    fn suspend_and_resume_reach_the_server_group() {
        use crate::child::groups::{is_live, signal_members as signal_each};
        let dir = crate::TestDir::new("lsp-group-stop");
        let (c, helper) = server_with_helper(&dir);
        let server = server_pid(&c.child);
        assert!(is_live(server), "the server group is registered");
        let stopped = |pid| state(pid).starts_with('T');
        signal_each(&[server], libc::SIGTSTP);
        let until = Instant::now() + HANG_GUARD;
        while !(stopped(server) && stopped(helper)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Read before the SIGCONT below, so a failure reports the states that failed it.
        let (server_state, helper_state) = (state(server), state(helper));
        signal_each(&[server], libc::SIGCONT);
        assert!(
            server_state.starts_with('T') && helper_state.starts_with('T'),
            "server {server_state:?}, helper {helper_state:?}"
        );
        let until = Instant::now() + HANG_GUARD;
        while (stopped(server) || stopped(helper)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !stopped(server) && !stopped(helper),
            "server {:?}, helper {:?}",
            state(server),
            state(helper)
        );
        drop(c);
        assert!(!is_live(server), "teardown unregisters the group");
        assert!(gone(helper));
    }

    /// #1930: before `initialize` is answered, repeated full-text changes leave one pending entry per
    /// document (behind its `didOpen`), so a server that never answers holds a bounded amount.
    #[cfg(unix)]
    #[test]
    fn pending_changes_keep_one_entry_per_document() {
        let mut c = LspClient::spawn(silent(), "file:///").expect("sh starts");
        let text = "x".repeat(64 * 1024);
        assert!(open(&mut c, "file:///a.rs", &text));
        assert!(open(&mut c, "file:///b.rs", &text));
        for v in 2..102 {
            c.did_change("file:///a.rs", v, full(&text));
            c.did_change("file:///b.rs", v, full(&text));
        }
        let methods: Vec<(&str, i64)> = c
            .pending
            .iter()
            .filter_map(|h| match h {
                Held::Text(d) => Some(d),
                Held::Folder(..) | Held::Request(..) => None,
            })
            .map(|d| {
                let method = if d.language.is_some() {
                    "textDocument/didOpen"
                } else {
                    "textDocument/didChange"
                };
                (method, d.version)
            })
            .collect();
        assert_eq!(
            methods,
            vec![
                ("textDocument/didOpen", 1),
                ("textDocument/didOpen", 1),
                ("textDocument/didChange", 101),
                ("textDocument/didChange", 101),
            ]
        );
    }

    /// #2366: before `initialize` is answered a request is held, in order: a change after it never takes
    /// a change held before it in place, and a held request that is cancelled goes without a
    /// `$/cancelRequest`.
    #[cfg(unix)]
    #[test]
    fn a_request_before_initialize_is_held_behind_the_changes_before_it() {
        let mut c = LspClient::spawn(silent(), "file:///").expect("sh starts");
        assert!(open(&mut c, "file:///a.rs", "a"));
        c.did_change("file:///a.rs", 2, full("ab"));
        let hover = c.request("textDocument/hover", json!({}).into());
        c.did_change("file:///a.rs", 3, full("abc"));
        c.did_change("file:///a.rs", 4, full("abcd"));
        let format = c.request("textDocument/formatting", json!({}).into());
        assert!(hover.is_some() && format.is_some());
        c.cancel_request(format.unwrap());
        let held: Vec<String> = c
            .pending
            .iter()
            .map(|h| match h {
                Held::Text(d) => format!("{}@{}", d.language.unwrap_or("change"), d.version),
                Held::Folder(..) => "folder".into(),
                Held::Request(id, m) => format!("{}#{id}", m["method"].as_str().unwrap()),
            })
            .collect();
        assert_eq!(
            held,
            [
                "rust@1".to_string(),
                "change@2".into(),
                format!("textDocument/hover#{}", hover.unwrap()),
                "change@4".into(),
            ]
        );
    }

    /// #2366 (review): cancelling the held requests that kept two held changes apart merges them, keeping
    /// the newest, so a later change takes it in place and the held texts stay in version order (two
    /// completions superseded or dismissed before `initialize` is answered, then an edit and a hover).
    #[cfg(unix)]
    #[test]
    fn cancelled_held_requests_merge_the_changes_they_kept_apart() {
        let mut c = LspClient::spawn(silent(), "file:///").expect("sh starts");
        assert!(open(&mut c, "file:///a.rs", "a"));
        c.did_change("file:///a.rs", 2, full("ab"));
        let a = c
            .request("textDocument/completion", json!({}).into())
            .unwrap();
        c.did_change("file:///a.rs", 3, full("abc"));
        let b = c
            .request("textDocument/completion", json!({}).into())
            .unwrap();
        c.cancel_request(a);
        c.cancel_request(b);
        c.did_change("file:///a.rs", 4, full("abcd"));
        let hover = c.request("textDocument/hover", json!({}).into()).unwrap();
        let held: Vec<String> = c
            .pending
            .iter()
            .map(|h| match h {
                Held::Text(d) => format!(
                    "{}@{}:{}",
                    d.language.unwrap_or("change"),
                    d.version,
                    String::from_utf8_lossy(d.snap.bytes())
                ),
                Held::Folder(..) => "folder".into(),
                Held::Request(id, m) => format!("{}#{id}", m["method"].as_str().unwrap()),
            })
            .collect();
        assert_eq!(
            held,
            [
                "rust@1:a".to_string(),
                "change@4:abcd".into(),
                format!("textDocument/hover#{hover}"),
            ]
        );
    }

    /// #1930: a server that answers `initialize` and then never reads its stdin does not block the editor:
    /// sending documents far larger than the pipe buffer, and dropping the client, finish. The server
    /// outlives any [`HANG_GUARD`] (it waits while this test runs, ended by the drop), so a blocking write
    /// would hang past the guard; how fast the sends go decides nothing (#2297).
    #[cfg(unix)]
    #[test]
    fn a_server_that_stops_reading_never_blocks_the_editor() {
        let dir = crate::TestDir::new("lsp-stalled");
        let reply = r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#;
        let script = crate::FakeServer::logging(dir.join("in.log").display())
            .after("initialize")
            .stop_reading()
            .reply(reply)
            .hold();
        let mut stalled = Command::new("sh");
        stalled.args(["-c", &script]);
        let mut c = LspClient::spawn(stalled, "file:///").expect("sh starts");
        let until = std::time::Instant::now() + HANG_GUARD;
        while !c.ready && std::time::Instant::now() < until {
            c.poll(Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(c.ready, "initialize answered");
        let text = "y".repeat(1024 * 1024);
        let start = std::time::Instant::now();
        assert!(open(&mut c, "file:///big.rs", &text));
        for v in 2..20 {
            c.did_change("file:///big.rs", v, full(&text));
            c.poll(Instant::now());
        }
        assert!(
            start.elapsed() < HANG_GUARD,
            "sending blocked for {:?}",
            start.elapsed()
        );
        assert!(!c.degraded, "coalesced changes stay under the bound");
        let start = std::time::Instant::now();
        drop(c);
        assert!(
            start.elapsed() < HANG_GUARD,
            "drop blocked for {:?}",
            start.elapsed()
        );
    }

    /// RFC-0038 B4 (#911's scripted peer): a server that floods the editor while the loop takes nothing is
    /// held back by the ingest lane's byte bound (`NeverDrop`): the lane stops at its bound, the server
    /// blocks on its full stdout before it finishes, and once the loop takes messages again every one
    /// arrives, in order, and the server finishes.
    #[cfg(unix)]
    #[test]
    fn a_flooding_server_is_held_at_the_lane_bound_and_loses_nothing() {
        const FRAMES: usize = 64;
        const PAD: usize = 16 * 1024;
        const BOUND: usize = 128 * 1024;
        let dir = crate::TestDir::new("lsp-in-bound");
        let done = dir.join("done");
        // Each frame is a publishDiagnostics for `file:///{i}` padded to about 16 KiB (the pad is an unknown
        // field the client ignores): 64 frames are 1 MiB, far past the bound plus the pipe's buffer. Not a
        // `FakeServer`: a loop of computed, unsolicited frames, no reply among them (#2547 exception).
        let script = format!(
            "pad=$(head -c {PAD} /dev/zero | tr '\\0' x); i=0; while [ $i -lt {FRAMES} ]; do \
             b='{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":\
             {{\"uri\":\"file:///'$i'\",\"diagnostics\":[],\"pad\":\"'$pad'\"}}}}'; \
             printf 'Content-Length: %d\\r\\n\\r\\n%s' ${{#b}} \"$b\"; i=$((i+1)); done; \
             : > \"$1\"; exec cat >/dev/null"
        );
        let mut flood = Command::new("sh");
        flood.args(["-c", &script, "sh"]).arg(&done);
        let mut c = LspClient::spawn_bounded(flood, "file:///", BOUND).expect("sh starts");

        // The loop takes nothing: the lane fills until the next frame would not fit, and stays there.
        let frame = PAD + 120;
        let until = Instant::now() + HANG_GUARD;
        while c.queued().0 + frame <= BOUND {
            assert!(Instant::now() < until, "the lane never filled");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Held is an event (#2297): the reader waits on the full lane, so nothing more can be queued and
        // the server is held back for as long as the loop takes nothing.
        let until = Instant::now() + HANG_GUARD;
        while c.rx.waiting() != 1 {
            assert!(
                Instant::now() < until,
                "the reader was never held at the bound"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let full = c.queued().0;
        assert_eq!(c.queued().0, full, "the lane grew past its bound");
        assert!(
            full <= BOUND,
            "{full} bytes queued against a {BOUND}-byte bound"
        );
        assert!(!done.exists(), "the server was never held back");

        // The loop takes messages again: all of them arrive, in order, and the server finishes.
        let mut uris = Vec::new();
        let until = Instant::now() + HANG_GUARD;
        while !(uris.len() == FRAMES && done.exists()) && Instant::now() < until {
            let mut out = Polled::default();
            while c.take_one(&mut out) {}
            uris.extend(out.diagnostics.into_iter().map(|p| p.uri));
            std::thread::sleep(Duration::from_millis(2));
        }
        let want: Vec<String> = (0..FRAMES).map(|i| format!("file:///{i}")).collect();
        assert_eq!(uris, want, "every message, in order");
        assert!(done.exists(), "the server finished once the lane drained");
    }

    /// A server that cannot start and one the editor stops are each logged (#966), by program name only;
    /// one that dies on its own is noted with its status, which the coordinator logs (RFC-0046 R5).
    #[cfg(unix)]
    #[test]
    fn spawn_failure_exit_and_stop_are_logged() {
        let lines = crate::log::tests::Capture::run(|| {
            assert!(
                LspClient::spawn(Command::new("/nonexistent/ruse-no-such-server"), "file:///")
                    .is_none()
            );
            let mut dies = Command::new("sh");
            dies.args(["-c", &crate::FakeServer::new().exit(3)]);
            let mut c = LspClient::spawn(dies, "file:///").expect("sh starts");
            let until = std::time::Instant::now() + HANG_GUARD;
            while !c.exited && std::time::Instant::now() < until {
                c.poll(Instant::now());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let status = c.status.expect("the exit status is kept");
            assert_eq!(exit_parts(status), (3, 0));
            drop(c);
            let mut stays = Command::new("sh");
            stays.args(["-c", &crate::FakeServer::new().idle()]);
            drop(LspClient::spawn(stays, "file:///").expect("sh starts"));
        });
        let failed = crate::log::tests::line(&lines, "lsp.spawn_failed");
        assert!(
            failed.contains("server=\"ruse-no-such-server\"") && !failed.contains("/nonexistent")
        );
        assert!(failed.contains("error_kind=\"NotFound\""), "{failed}");
        assert!(
            !lines.iter().any(|l| l.contains("lsp.exited")),
            "the coordinator writes it: {lines:#?}"
        );
        assert_eq!(
            lines.iter().filter(|l| l.contains("lsp.spawned")).count(),
            2
        );
        // The server that died is not also reported stopped; the one the editor dropped is.
        assert_eq!(
            lines.iter().filter(|l| l.contains("lsp.stopped")).count(),
            1,
            "{lines:#?}"
        );
    }

    #[test]
    fn classify_init_response_diagnostics_and_requests() {
        // The initialize response (id matches, has a result) → InitResponse.
        let mut init = json!({"jsonrpc":"2.0","id":7,"result":{"capabilities":{}}});
        assert!(matches!(classify(&mut init, 7), Incoming::InitResponse(_)));
        // A different id / no result is not the init response.
        assert!(matches!(classify(&mut json!({"id":7}), 7), Incoming::Other));
        // A non-init response is correlated by id.
        assert!(matches!(
            classify(&mut json!({"jsonrpc":"2.0","id":9,"result":{"x":1}}), 7),
            Incoming::Response(9, _)
        ));
        // An error reply to a non-init request is surfaced with its error, so its request is retired.
        assert!(matches!(
            classify(
                &mut json!({"jsonrpc":"2.0","id":9,"error":{"code":-32603,"message":"x"}}),
                7
            ),
            Incoming::ErrorResponse(9, _)
        ));
        // A server→client request (method + id) → reply.
        let mut req =
            json!({"jsonrpc":"2.0","id":"cfg","method":"workspace/configuration","params":{}});
        assert!(matches!(classify(&mut req, 7), Incoming::ServerRequest(_)));
        // `workspace/applyEdit` (method + id) is surfaced distinctly (apply + reply, not null-reply).
        let mut apply =
            json!({"jsonrpc":"2.0","id":42,"method":"workspace/applyEdit","params":{"edit":{}}});
        assert!(matches!(classify(&mut apply, 7), Incoming::ApplyEdit(_, _)));
        // publishDiagnostics → parsed model.
        let mut diag = json!({
            "jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
            "params":{"uri":"file:///x.rs","diagnostics":[]}
        });
        assert!(matches!(classify(&mut diag, 7), Incoming::Diagnostics));
        // A plain notification we don't handle → Other.
        let mut log = json!({"jsonrpc":"2.0","method":"window/logMessage","params":{}});
        assert!(matches!(classify(&mut log, 7), Incoming::Other));
    }

    /// #2252: `classify` moves the parts it hands on out of the message instead of copying them; each
    /// reply still carries its own id and result, in arrival order, whatever order the ids came in; a
    /// server request keeps its id and params; a publish keeps its params in the message for
    /// `Published::take`.
    #[test]
    fn classify_moves_each_part_out_and_keeps_ids_paired() {
        let results: Vec<(i64, Value)> = [(12, json!({"items": [{"label": "a"}]})), (5, json!([]))]
            .into_iter()
            .chain([(9, json!({"contents": "T"})), (3, Value::Null)])
            .collect();
        let mut got = Vec::new();
        for (id, result) in &results {
            let mut msg = json!({"jsonrpc": "2.0", "id": id, "result": result});
            match classify(&mut msg, 1) {
                Incoming::Response(rid, r) => got.push((rid, r)),
                _ => panic!("a reply to {id}"),
            }
            assert_eq!(msg["result"], Value::Null, "moved out, not copied");
        }
        assert_eq!(got, results);
        let mut err = json!({"jsonrpc":"2.0","id":4,"error":{"code":-32801,"message":"m"}});
        let Incoming::ErrorResponse(4, e) = classify(&mut err, 1) else {
            panic!("an error reply to 4");
        };
        assert_eq!(e, json!({"code":-32801,"message":"m"}));
        assert_eq!(err["error"], Value::Null);
        let mut apply =
            json!({"jsonrpc":"2.0","id":"s1","method":"workspace/applyEdit","params":{"edit":{}}});
        let Incoming::ApplyEdit(id, params) = classify(&mut apply, 1) else {
            panic!("an applyEdit");
        };
        assert_eq!((id, params), (json!("s1"), json!({"edit":{}})));
        let mut init = json!({"jsonrpc":"2.0","id":1,"result":{"capabilities":{"x":1}}});
        let Incoming::InitResponse(caps) = classify(&mut init, 1) else {
            panic!("the initialize reply");
        };
        assert_eq!(caps, json!({"x":1}));
        let mut diag = json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
            "params":{"uri":"file:///x.rs","diagnostics":[{"message":"m"}]}});
        assert!(matches!(classify(&mut diag, 1), Incoming::Diagnostics));
        let p = Published::take(&mut diag).expect("the params are still there");
        assert_eq!((p.uri.as_str(), p.count()), ("file:///x.rs", 1));
    }

    /// RFC-0045 R1: `workspace/workspaceFolders` is answered by the client with its list; a server takes
    /// folder changes only when it declares `supported` and `changeNotifications` (`true` or an id).
    #[test]
    fn workspace_folders_requests_and_change_support() {
        let mut req = json!({"jsonrpc":"2.0","id":3,"method":"workspace/workspaceFolders"});
        assert!(matches!(
            classify(&mut req, 7),
            Incoming::WorkspaceFolders(_)
        ));
        let caps = |wf: Value| json!({"workspace": {"workspaceFolders": wf}});
        assert!(folder_changes(&caps(
            json!({"supported": true, "changeNotifications": true})
        )));
        assert!(folder_changes(&caps(
            json!({"supported": true, "changeNotifications": "reg"})
        )));
        assert!(!folder_changes(&caps(json!({"supported": true}))));
        assert!(!folder_changes(&caps(
            json!({"supported": true, "changeNotifications": false})
        )));
        assert!(!folder_changes(&caps(
            json!({"supported": false, "changeNotifications": true})
        )));
        assert!(!folder_changes(&caps(json!({"changeNotifications": true}))));
        assert!(!folder_changes(&json!({})));
    }

    /// #1018: the trigger characters a server declares; an empty or non-string entry is skipped.
    #[test]
    fn trigger_characters_are_read_from_the_completion_provider() {
        let caps = json!({"completionProvider": {"triggerCharacters": [".", "::", "", 3]}});
        assert_eq!(trigger_characters(&caps), [".", "::"]);
        assert!(trigger_characters(&json!({"completionProvider": {}})).is_empty());
        assert!(trigger_characters(&json!({})).is_empty());
    }

    /// A MOCK JSON-RPC contract test (no process): for every request kind, build the exact `{id, result}`
    /// envelope a server sends, run it through `classify` (→ `Response`), then the matching parser, and
    /// assert the normalized output. This pins the protocol round-trip fast + RA-version-independently —
    /// the `#[ignore]` live smoke is the complement (real wire, occasionally), not the everyday guard.
    #[test]
    fn classify_and_parse_every_response_shape() {
        use crate::lsp::protocol::{
            parse_code_actions, parse_completion, parse_definition, parse_hover, parse_locations,
            parse_text_edits, parse_workspace_edit,
        };
        let init_id = 1;
        // Classify `{id, result}` as a (non-init) Response and hand back the inner result.
        let result_of = |id: i64, result: Value| -> Value {
            let mut msg = json!({"jsonrpc": "2.0", "id": id, "result": result});
            match classify(&mut msg, init_id) {
                Incoming::Response(got, r) => {
                    assert_eq!(got, id, "response id correlates");
                    r
                }
                _ => panic!("expected a Response for id {id}"),
            }
        };
        let loc = |uri: &str| json!({"uri": uri, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}});
        let te = json!({"range": {"start": {"line":0,"character":0}, "end": {"line":0,"character":1}}, "newText": "X"});

        // hover
        assert!(parse_hover(&result_of(2, json!({"contents": "T"})).into()).is_some());
        // definition (single Location)
        assert_eq!(
            parse_definition(&result_of(3, loc("file:///d.rs")).into()),
            Some(("file:///d.rs".into(), 0, 0))
        );
        // references (Location[])
        assert_eq!(
            parse_locations(
                &result_of(4, json!([loc("file:///a.rs"), loc("file:///b.rs")])).into()
            )
            .len(),
            2
        );
        // completion (CompletionList)
        assert_eq!(
            parse_completion(result_of(5, json!({"items": [{"label": "foo"}]})).into()).len(),
            1
        );
        // formatting (TextEdit[])
        assert_eq!(
            parse_text_edits(&result_of(6, json!([te.clone()])).into()).map(|e| e.len()),
            Some(1)
        );
        // rename (WorkspaceEdit, changes form)
        assert_eq!(
            parse_workspace_edit(
                &result_of(7, json!({"changes": {"file:///a.rs": [te.clone()]}})).into()
            )
            .len(),
            1
        );
        // code actions (edit-bearing CodeAction[])
        assert_eq!(
            parse_code_actions(
                &result_of(
                    8,
                    json!([{"title": "Fix", "edit": {"changes": {"file:///a.rs": [te]}}}])
                )
                .into()
            )
            .len(),
            1
        );
    }

    // End-to-end against a REAL rust-analyzer (not run in CI). Verifies the whole pipeline: spawn → handshake
    // → didOpen → publishDiagnostics (parsed), a hover, a formatting, AND a rename request-response.
    // Run: `cargo test -p ruse-tui --lib -- --ignored live_diagnostics_hover_format_and_rename`. Requires
    // `rustup component add rust-analyzer`.
    #[test]
    #[ignore = "spawns a real rust-analyzer; run with --ignored; quarantined in tests/quarantine.yaml (#911)"]
    fn live_lsp_pipeline() {
        use crate::lsp::protocol::{
            code_action_params, completion_params, formatting_params, parse_code_actions,
            parse_completion, parse_hover, parse_locations, parse_text_edits, parse_workspace_edit,
            position_params, references_params, rename_params,
        };
        use std::process::Command as PCommand;
        use std::time::{Duration, Instant};

        let dir = crate::TestDir::new("lsp_smoke");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"t\"\nversion=\"0.0.0\"\nedition=\"2021\"\n\n[[bin]]\nname=\"t\"\npath=\"src/main.rs\"\n",
        )
        .unwrap();
        let main_rs = dir.join("src/main.rs");
        // Valid syntax but a TYPE error (diagnostic) AND mis-formatted (rustfmt will emit edits).
        let src = "fn main() {\nlet x:i32=\"nope\";\nlet _=x;\n}\n";
        std::fs::write(&main_rs, src).unwrap();

        let root_uri = format!("file://{}", dir.display());
        let file_uri = format!("file://{}", main_rs.display());
        let mut client =
            LspClient::spawn(PCommand::new("rust-analyzer"), &root_uri).expect("spawn RA");
        assert!(open(&mut client, &file_uri, src));

        let (
            mut got_diag,
            mut got_hover,
            mut got_fmt,
            mut got_rename,
            mut got_completion,
            mut got_refs,
            mut got_actions,
        ) = (false, false, false, false, false, false, false);
        let mut hover_id: Option<i64> = None;
        let mut fmt_id: Option<i64> = None;
        let mut rename_id: Option<i64> = None;
        let mut completion_id: Option<i64> = None;
        let mut refs_id: Option<i64> = None;
        let mut action_id: Option<i64> = None;
        let mut last_hover = Instant::now();
        let mut last_fmt = Instant::now();
        let mut last_rename = Instant::now();
        let mut last_completion = Instant::now();
        let mut last_refs = Instant::now();
        let mut last_action = Instant::now();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(120) {
            let polled = client.poll(Instant::now());
            for p in &polled.diagnostics {
                if p.uri == file_uri && p.count() > 0 {
                    got_diag = true;
                }
            }
            for (id, result) in &polled.responses {
                if Some(*id) == hover_id && parse_hover(result).is_some() {
                    got_hover = true;
                }
                if Some(*id) == fmt_id && parse_text_edits(result).is_some_and(|e| !e.is_empty()) {
                    got_fmt = true;
                }
                // Renaming `x` → `y` rewrites its binding (line 1) and its use (line 2): ≥2 edits, one file.
                if Some(*id) == rename_id {
                    let we = parse_workspace_edit(result);
                    let edits = we.iter().map(|c| match c {
                        crate::lsp::protocol::Change::Text((_, e)) => e.len(),
                        _ => 0,
                    });
                    if edits.sum::<usize>() >= 2 {
                        got_rename = true;
                    }
                }
                // #1014: with `snippetSupport` advertised, the reply carries snippet items.
                if Some(*id) == completion_id
                    && parse_completion(result.clone()).iter().any(|i| i.snippet)
                {
                    got_completion = true;
                }
                if Some(*id) == refs_id && !parse_locations(result).is_empty() {
                    got_refs = true;
                }
                // #1014: with `codeActionLiteralSupport` advertised, RA offers actionable code actions here.
                if Some(*id) == action_id && !parse_code_actions(result).is_empty() {
                    got_actions = true;
                }
            }
            // Once diagnostics flow the server is ready; (re)send hover on `x` (line 1 col 4), a format, and a
            // rename of `x` at the same position.
            if got_diag && !got_hover && last_hover.elapsed() > Duration::from_secs(2) {
                hover_id = client.request("textDocument/hover", position_params(&file_uri, 1, 4));
                last_hover = Instant::now();
            }
            if got_diag && !got_fmt && last_fmt.elapsed() > Duration::from_secs(2) {
                fmt_id = client.request(
                    "textDocument/formatting",
                    formatting_params(&file_uri, 4, true),
                );
                last_fmt = Instant::now();
            }
            if got_diag && !got_rename && last_rename.elapsed() > Duration::from_secs(2) {
                rename_id =
                    client.request("textDocument/rename", rename_params(&file_uri, 1, 4, "y"));
                last_rename = Instant::now();
            }
            // Completion at the start of the `let _=x;` expression (line 2 col 6) → many candidates.
            if got_diag && !got_completion && last_completion.elapsed() > Duration::from_secs(2) {
                completion_id = client.request(
                    "textDocument/completion",
                    completion_params(&file_uri, 2, 6, crate::lsp::protocol::Trigger::Invoked),
                );
                last_completion = Instant::now();
            }
            // References to `x` (line 1 col 4): its binding + use → ≥1 location.
            if got_diag && !got_refs && last_refs.elapsed() > Duration::from_secs(2) {
                refs_id = client.request(
                    "textDocument/references",
                    references_params(&file_uri, 1, 4, true),
                );
                last_refs = Instant::now();
            }
            // Code action at the type-error line (empty diagnostics context: RA's cursor-position assists).
            if got_diag && !got_actions && last_action.elapsed() > Duration::from_secs(2) {
                action_id = client.request(
                    "textDocument/codeAction",
                    code_action_params(&file_uri, 1, 4, &[]),
                );
                last_action = Instant::now();
            }
            if got_diag
                && got_hover
                && got_fmt
                && got_rename
                && got_completion
                && got_refs
                && got_actions
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(got_diag, "no diagnostics arrived from rust-analyzer");
        assert!(got_hover, "no hover response arrived from rust-analyzer");
        assert!(got_fmt, "no formatting edits arrived from rust-analyzer");
        assert!(
            got_rename,
            "no rename WorkspaceEdit arrived from rust-analyzer"
        );
        assert!(
            got_completion,
            "no snippet completion item arrived from rust-analyzer"
        );
        assert!(got_refs, "no references arrived from rust-analyzer");
        assert!(
            got_actions,
            "no actionable code action arrived from rust-analyzer"
        );
    }
}
