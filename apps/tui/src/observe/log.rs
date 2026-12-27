//! Structured diagnostic logging (D-040 / stability §3, §4), kept strictly separate from the replay `Trace`:
//! the Trace is the deterministic command record (a product artifact); this is operator-facing telemetry for
//! "why did it misbehave". Off by default — set `RUSE_LOG=<file>` (optionally `RUSE_LOG_LEVEL=debug`) to
//! append structured events to a file. Never writes to the terminal (that surface belongs to the editor).
//!
//! Every event goes through one function below (#966): each has a fixed `event` name, a fixed field set and
//! a fixed level (stability §4.1). A call site never writes its own `tracing::` macro, so the field set and
//! the privacy rules hold in one place.
//!
//! **Privacy (stability §10, D-017's direction).** No field ever carries buffer text, the text of a message
//! shown to the user (it can quote buffer text, a pattern or a command line), an environment variable, or
//! a path: a file is logged as [`path_id`], a stable 16-hex-digit hash of its path, plus its extension. An
//! error is logged by its [`io::ErrorKind`] and OS error number, never its message (a custom `io::Error`
//! can name a path). A panic is logged by its location, which the code writes, and its message's length and
//! [`text_id`] hash (#1928): the message itself can be formatted from buffer text. The full message still
//! reaches stderr through the previous panic hook (stability §8, #866).
//!
//! **The file.** A log file `init` creates is owner-only (`0600`), and `init` does not follow a symlink
//! at the `RUSE_LOG` path (#1928).
//!
//! **Levels.** `info`: a lifecycle change (`save`, `lsp.spawned`, `recover.chosen`); `warn`: recovered with
//! possible user impact (a failure the user was told about, a degrade); `error`: a component or request
//! failed (`recover.failed`, `lsp.exited` with a crash). `tracing` has no `fatal`; a fatal event is logged
//! at `error` with `severity="fatal"` (only `panic`).
//!
//! **Cost when off.** With no `RUSE_LOG` no subscriber is installed: every `tracing` callsite is disabled,
//! and a field's value (a hash, a kind) is never computed, so a call is a branch on a cached flag.

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::app::messages::Kind;
use crate::persist::atomic::SaveError;

/// A cloneable file sink so `tracing_subscriber`'s `MakeWriter` can hand out a writer per event.
#[derive(Clone)]
struct FileSink(Arc<Mutex<std::fs::File>>);

impl std::io::Write for FileSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().map_or(Ok(buf.len()), |mut f| f.write(buf))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().map_or(Ok(()), |mut f| f.flush())
    }
}

/// Initialize file logging if `RUSE_LOG` is set (an empty value counts as unset). Best-effort: a bad path
/// or level disables logging rather than blocking startup (external-failure degrade, §7). A file that
/// cannot be opened comes back as its error, for the caller to say once before the UI starts (#1324): this
/// module never writes to the terminal. Safe to call once at startup.
pub fn init() -> io::Result<()> {
    let Some(path) = std::env::var_os("RUSE_LOG").filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let file = open_log(Path::new(&path))?;
    let level = std::env::var("RUSE_LOG_LEVEL").unwrap_or_else(|_| "info".into());
    let filter = tracing_subscriber::EnvFilter::try_new(&level)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let sink = FileSink(Arc::new(Mutex::new(file)));
    let _ = tracing_subscriber::fmt()
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .with_target(false)
        .with_env_filter(filter)
        .try_init();
    Ok(())
}

/// Open the log file at `path` for appending: created owner-only (`0600`) on unix, and refused when `path`
/// itself is a symlink (`O_NOFOLLOW`), so the log never lands in a file the link points at (#1928). An
/// existing file keeps its mode.
fn open_log(path: &Path) -> io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// The line the user is told, on stderr, when the `RUSE_LOG` file cannot be opened: the OS reason, never
/// the path (a custom error's text could name one, so only its kind is shown).
pub fn open_error_message(e: &io::Error) -> String {
    let reason = e.raw_os_error().map_or_else(
        || e.kind().to_string(),
        |n| io::Error::from_raw_os_error(n).to_string(),
    );
    format!("ruse: RUSE_LOG: cannot open the log file: {reason}; logging is off")
}

/// A file as the log names it: the 64-bit FNV-1a hash of its path's bytes, as 16 hex digits. Stable across
/// runs and builds, so events about one file line up, and it never shows the path.
pub(crate) fn path_id(path: &Path) -> String {
    text_id(&crate::persist::journal::path_bytes(path))
}

/// The 64-bit FNV-1a hash of `bytes`, as 16 hex digits: names a text in the log without showing it.
pub(crate) fn text_id(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A document's id for the log: [`path_id`], or `unnamed` for the unnamed buffer.
fn doc_id(path: Option<&Path>) -> String {
    path.map_or_else(|| "unnamed".to_string(), path_id)
}

/// A document's extension (`rs`, `md`), empty when it has none: what decides its syntax and server.
fn ext(path: Option<&Path>) -> &str {
    path.and_then(Path::extension)
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

/// An `io::Error` as two fields: its kind and its OS error number (0 when it has none).
fn error_kind(e: &io::Error) -> String {
    format!("{:?}", e.kind())
}
fn os_error(e: &io::Error) -> i32 {
    e.raw_os_error().unwrap_or(0)
}

/// `message`: an error or a warning was shown to the user (`Status::set`, once per message given). Logs its
/// kind, its code as the message carries it (`-` when it has none; a report's links' codes joined by `,`,
/// RFC-0041) and its length, never its text.
pub(crate) fn message(kind: Kind, code: &str, len: usize) {
    match kind {
        Kind::Error => {
            tracing::warn!(event = "message", kind = "error", code, len)
        }
        Kind::Warning => {
            tracing::warn!(event = "message", kind = "warning", code, len)
        }
        Kind::Info | Kind::Echo => {}
    }
}

/// `panic`: a core panic (fatal: an invariant broke). `recovered` is how many buffers went to their
/// journals, `None` when the buffer store was busy and nothing could be journaled. The message is logged
/// as its length and [`text_id`], never its text (#1928).
pub(crate) fn panic(message: &str, location: &str, recovered: Option<usize>) {
    let message_len = message.len();
    let message_id = text_id(message.as_bytes());
    match recovered {
        Some(n) => tracing::error!(
            event = "panic",
            severity = "fatal",
            recovered = n,
            location,
            message_len,
            message_id,
            "core panic"
        ),
        None => tracing::error!(
            event = "panic",
            severity = "fatal",
            store = "busy",
            location,
            message_len,
            message_id,
            "core panic"
        ),
    }
}

/// `recover.written`: a modified buffer's text went to its journal on a crash path (`reason`: `panic`,
/// `signal`, `input_eof`, `io_error`).
pub(crate) fn recover_written(reason: &str, doc: Option<&Path>, journal: &Path) {
    tracing::warn!(
        event = "recover.written",
        reason,
        doc = doc_id(doc),
        ext = ext(doc),
        journal = path_id(journal)
    );
}

/// `recover.failed`: a step of crash recovery failed. `stage` is `rescue` (writing a journal on a crash
/// path), `adopt` (taking a recovered journal over), `archive` (moving one to the archive) or `offer` (a
/// journal that exists but cannot be offered).
pub(crate) fn recover_failed(
    stage: &str,
    doc: Option<&Path>,
    journal: Option<&Path>,
    e: &io::Error,
) {
    tracing::error!(
        event = "recover.failed",
        stage,
        doc = doc_id(doc),
        journal = journal.map_or_else(String::new, path_id),
        error_kind = error_kind(e),
        os_error = os_error(e)
    );
}

/// `recover.unreplayable`: a journal exists for `doc` but cannot be offered (newer version, unreadable, or a
/// large-file journal whose disk text changed). The reason is the status line, not logged.
pub(crate) fn recover_unreplayable(doc: Option<&Path>) {
    tracing::warn!(event = "recover.unreplayable", doc = doc_id(doc));
}

/// `recover.found`: opening `doc` found a journal to offer. `offer` is `available` (unsaved work of a gone
/// session) or `in_use` (another live session; `crashed` when a gone one left work beside it).
pub(crate) fn recover_found(offer: &str, doc: Option<&Path>, journal: &Path, crashed: bool) {
    tracing::info!(
        event = "recover.found",
        offer,
        crashed,
        doc = doc_id(doc),
        ext = ext(doc),
        journal = path_id(journal)
    );
}

/// `recover.chosen`: the user answered the recovery prompt for `doc` (`recover`, `edit_disk`, `discard`,
/// `quit`, `read_only`, `edit_anyway`, `recover_crashed`).
pub(crate) fn recover_chosen(choice: &str, doc: Option<&Path>) {
    tracing::info!(event = "recover.chosen", choice, doc = doc_id(doc));
}

/// `journal.failed`: the per-frame journal sync of `doc` failed (logged once until it succeeds again).
pub(crate) fn journal_failed(doc: &Path, e: &io::Error) {
    tracing::warn!(
        event = "journal.failed",
        doc = path_id(doc),
        error_kind = error_kind(e),
        os_error = os_error(e)
    );
}

/// `open.failed`: a file could not be read (`site`: `startup`, `edit`, `reload`, `read`).
pub(crate) fn open_failed(site: &str, doc: &Path, e: &io::Error) {
    tracing::warn!(
        event = "open.failed",
        site,
        doc = path_id(doc),
        ext = ext(Some(doc)),
        error_kind = error_kind(e),
        os_error = os_error(e)
    );
}

/// `save`: `bytes` bytes of `doc` reached the disk.
pub(crate) fn save(doc: &Path, bytes: usize) {
    tracing::info!(
        event = "save",
        doc = path_id(doc),
        ext = ext(Some(doc)),
        bytes
    );
}

/// `save.failed`: writing `doc` failed; the buffer stays modified. `failure` is how far the save got
/// (`read_only`, `not_regular`, `untouched`, `partial`, `not_durable`, `backup`).
pub(crate) fn save_failed(doc: &Path, e: &SaveError) {
    let (failure, io) = match e {
        SaveError::ReadOnly(_) => ("read_only", None),
        SaveError::NotRegular(_) => ("not_regular", None),
        SaveError::Open(err) | SaveError::Untouched(err) => ("untouched", Some(err)),
        SaveError::Partial { err, .. } => ("partial", Some(err)),
        SaveError::NotDurable { err, .. } => ("not_durable", Some(err)),
        SaveError::Backup(b) => ("backup", Some(&b.err)),
        SaveError::Kept { err, .. } => return save_failed(doc, err),
    };
    tracing::warn!(
        event = "save.failed",
        doc = path_id(doc),
        failure,
        error_kind = io.map_or_else(String::new, error_kind),
        os_error = io.map_or(0, os_error)
    );
}

/// `save.backup_failed`: a forced write (`:w!`) of `doc` went ahead without the backup it could not make.
pub(crate) fn backup_failed(doc: &Path, e: &io::Error) {
    tracing::warn!(
        event = "save.backup_failed",
        doc = path_id(doc),
        error_kind = error_kind(e),
        os_error = os_error(e)
    );
}

/// `save.stale_temp_removed`: a dead save's temp file beside `doc` was removed.
pub(crate) fn stale_temp_removed(temp: &Path) {
    tracing::info!(event = "save.stale_temp_removed", temp = path_id(temp));
}

/// `lsp.spawned`: the language server `server` (a fixed key such as `rust-analyzer`) started as `pid`.
pub(crate) fn lsp_spawned(server: &str, pid: u32) {
    tracing::info!(event = "lsp.spawned", server, pid);
}

/// `lsp.folder_added`: language server `server` was told about a workspace folder (RFC-0045 R1), found by
/// the marker `group` (`Cargo.toml`, `.git`, ... or `bound`); the root only as a `path_id`. Once per
/// project root a session, so `debug`.
pub(crate) fn lsp_folder_added(server: &str, group: &str, root: &Path) {
    tracing::debug!(
        event = "lsp.folder_added",
        server,
        group,
        root = path_id(root)
    );
}

/// `lsp.env`: the environment language server `server` is started with (D-077): how many received names
/// look like credentials and how many `lsp.env.drop` held back. Counts only: no field carries a variable's
/// name or value (`:checkhealth` shows the names on screen).
pub(crate) fn lsp_env(server: &str, received: usize, held_back: usize) {
    tracing::info!(event = "lsp.env", server, received, held_back);
}

/// `lsp.spawn_failed`: the language server `server` could not be started (most often: not installed).
/// The editor reports every such failure to the user (`LspCoordinator::spawn_server`, #773), so the event
/// carries that report's code as `error_code` and stays the one record.
pub(crate) fn lsp_spawn_failed(server: &str, e: &io::Error) {
    tracing::warn!(
        event = "lsp.spawn_failed",
        server,
        error_kind = error_kind(e),
        os_error = os_error(e),
        error_code = crate::ui::codes::LSP_SPAWN_FAILED.as_str()
    );
}

/// `lsp.exited`: the language server `server` (its key) ended on its own while the editor ran, written by
/// the coordinator once the end is recorded (RFC-0046 R5). A crash (a signal or a non-zero status) is an
/// `error`, a clean exit a `warn`. `shown` is the code of the report the user is given for it
/// (`lsp.server_crashed`, RFC-0041 slice 2), in the field `error_code` (`code` is the exit status's): this
/// event stays the one record of the failure.
pub(crate) fn lsp_exited(
    server: &str,
    status: std::process::ExitStatus,
    shown: Option<ruse_core::ErrorCode>,
) {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status).unwrap_or(0);
    #[cfg(not(unix))]
    let signal = 0;
    let code = status.code().unwrap_or(-1);
    let error_code = shown.map(ruse_core::ErrorCode::as_str);
    if status.success() {
        tracing::warn!(
            event = "lsp.exited",
            server,
            crashed = false,
            code,
            signal,
            error_code
        );
    } else {
        tracing::error!(
            event = "lsp.exited",
            server,
            crashed = true,
            code,
            signal,
            error_code
        );
    }
}

/// `lsp.exited` for a language server `server` (its key) whose stdout reached EOF and that did not exit
/// within the exit grace (RFC-0046 R2 case 3): `crashed = true` and no status. `shown` as for
/// [`lsp_exited`].
pub(crate) fn lsp_exited_silent(server: &str, shown: Option<ruse_core::ErrorCode>) {
    let error_code = shown.map(ruse_core::ErrorCode::as_str);
    tracing::error!(event = "lsp.exited", server, crashed = true, error_code);
}

/// `lsp.restarted`: the language server kind `server` was started again after its client ended (RFC-0046
/// R5): `attempt` is the crash count of its run (1-4), 0 for a restart the user asked for (`manual`), and
/// `delay_ms` the wait it served. An event, not an error code; nothing is shown.
pub(crate) fn lsp_restarted(server: &str, attempt: u32, delay: std::time::Duration, manual: bool) {
    let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
    tracing::info!(event = "lsp.restarted", server, attempt, delay_ms, manual);
}

/// `lsp.request_failed`: a request of `kind` (its consumer name, `lsp.formatting`) to language server
/// `server` failed: an error reply (`rpc_code` is its JSON-RPC code), or the server can no longer answer
/// (`rpc_code` is `None`). `shown` is the code of the report the user is given (`lsp.request_failed`), so
/// this event stays the one record; a request the user did not make is logged once per kind, unshown. No
/// field carries the server's message.
pub(crate) fn lsp_request_failed(
    server: &str,
    kind: &'static str,
    rpc_code: Option<i64>,
    shown: Option<ruse_core::ErrorCode>,
) {
    let error_code = shown.map(ruse_core::ErrorCode::as_str);
    tracing::warn!(
        event = "lsp.request_failed",
        server,
        kind,
        rpc_code,
        error_code
    );
}

/// `lsp.stopped`: the editor shut the language server `server` down.
pub(crate) fn lsp_stopped(server: &str) {
    tracing::info!(event = "lsp.stopped", server);
}

/// `lsp.spawn_held`: a start of language server kind `server` was refused because its old server is still
/// being stopped (RFC-0050, D-087: one live process per kind). A backstop: the coordinator's gates keep
/// every caller from asking, so this record means one of them was missed. The start waits for the stop.
pub(crate) fn lsp_spawn_held(server: &str) {
    tracing::warn!(event = "lsp.spawn_held", server);
}

/// `lsp.frame_dropped`: a message from a language server was over the size limit and was skipped.
pub(crate) fn lsp_frame_dropped(len: usize, limit: usize) {
    tracing::warn!(event = "lsp.frame_dropped", len, limit);
}

/// `lsp.frame_error`: language server `server` (its key) sent a message that could not be framed (a
/// missing or unparsable `Content-Length`, or an over-long header line). The stream cannot be
/// resynchronised, so its reader stopped and the server is retired as a crash (#2367, RFC-0046 R2);
/// `error_code` is the code it was shown with (`lsp.frame_error`, or `lsp.server_disabled` for the crash
/// that disables the kind), none when it was not shown. The coordinator writes it, the one record of the end
/// (D-082). No field carries the server's bytes.
pub(crate) fn lsp_frame_error(server: &str, shown: Option<ruse_core::ErrorCode>) {
    let error_code = shown.map(ruse_core::ErrorCode::as_str);
    tracing::error!(event = "lsp.frame_error", server, error_code);
}

/// `lsp.frame_unparsed`: a language server sent a message whose body (`len` bytes) is not JSON; it was
/// skipped. `count` is how many this server's reader has skipped, logged at the 1st, 2nd, 4th, 8th … (#2367).
/// No field carries the body.
pub(crate) fn lsp_frame_unparsed(len: usize, count: u64) {
    tracing::warn!(event = "lsp.frame_unparsed", len, count);
}

/// `lsp.sync_full`: a document's change went to server `server` as full text instead of a ranged change
/// (RFC-0044), for a fixed `reason` (`kind`, `kill_switch`, `no_sent`, `wide_span`, `lone_cr`, `queued_cap`, `pending_scan`,
/// `heal`, `burst`, `folders`); logged once per reason per document. Routine, so `debug`.
pub(crate) fn lsp_sync_full(server: &str, reason: &str) {
    tracing::debug!(event = "lsp.sync_full", server, reason);
}

/// `lsp.sync_mismatch`: a debug build's self-check found that a ranged change sent to server `server`
/// does not reproduce the buffer's text (RFC-0044 R7): the server's copy diverged. No field carries text.
#[cfg(debug_assertions)]
pub(crate) fn lsp_sync_mismatch(server: &str) {
    tracing::error!(event = "lsp.sync_mismatch", server);
}

/// `lsp.carry_without_edits`: a diagnostics set that came back `Behind` is carried to the current text with
/// no edits kept since the text it was mapped against (past the document's bound, or across a re-read,
/// RFC-0051), so it falls back to the span: a diagnostic between two edits is mapped again by its published
/// position. No field: how often it happens is what would justify a different bound. Routine, so `debug`.
pub(crate) fn lsp_carry_without_edits() {
    tracing::debug!(event = "lsp.carry_without_edits");
}

/// `query.stale_dropped`: an async result was dropped by the freshness rule (D-080, RFC-0039 R2), logged
/// where it is dropped. `consumer` is a fixed name (`lsp.definition`), `reason` a fixed word: `behind` (its
/// document changed since), `gone` (the document was closed), `superseded` (a newer one was taken),
/// `moved` (goto: its View lost focus or its cursor moved) or `lost` (`lsp.diagnostics`: its pool job
/// panicked, #2246). Routine while typing, so `debug`.
pub(crate) fn query_stale_dropped(consumer: &str, reason: &str) {
    tracing::debug!(event = "query.stale_dropped", consumer, reason);
}

/// `cache.stats`: one cache's size and lookup counts (RFC-0039 R3), by its fixed name (`highlight`,
/// `search`, `line_index`, `indent_folds`, `image_files`, `lsp_diagnostics`); the counts are since the
/// cache was made. Logged for every cache at most once a minute, after a paint. Routine, so `debug`.
pub(crate) fn cache_stats(cache: &str, s: &crate::observe::cache::CacheStats) {
    tracing::debug!(
        event = "cache.stats",
        cache,
        entries = s.entries,
        bytes = s.bytes,
        hits = s.counts.hits,
        misses = s.counts.misses,
        rebuilds = s.counts.rebuilds
    );
}

/// Whether the cause chain's `debug` events ([`input`], [`change`], [`frame`]; RFC-0040 R6, #949) are
/// wanted: the session records the buffers' change metadata only then. False with no `RUSE_LOG` or below
/// `debug`.
///
/// A test asks its thread's capture instead: under the test subscriber's per-layer filter, an
/// `enabled!` that answers yes leaves that thread's filter state set (no event follows to clear it), which
/// later events on the thread would read.
pub(crate) fn chain_enabled() -> bool {
    #[cfg(test)]
    {
        tests::capturing()
    }
    #[cfg(not(test))]
    {
        tracing::enabled!(tracing::Level::DEBUG)
    }
}

/// A cause for the log: its number, `0` for none (causes count from 1).
fn cause_no(cause: Option<ruse_core::Cause>) -> u64 {
    cause.map_or(0, ruse_core::Cause::get)
}

/// `input`: the session began one input, numbered `cause` (RFC-0040 R6). `kind` is a fixed word: `key`, a
/// typed key; `replayed_key`, a key of a macro replay; `paste`; `pass`, one pass of the event loop (the
/// lanes' output: a PTY chunk, a language server's messages and the edits they bring, a timer); `disk`,
/// the idle look at the files on disk. Never the key or the pasted text. Routine, so `debug`.
pub(crate) fn input(cause: ruse_core::Cause, kind: &'static str) {
    tracing::debug!(event = "input", cause = cause.get(), kind);
}

/// `change`: one revision bump of `doc` under its cause (RFC-0040 R6): the transaction id is the
/// document and its `result` revision. `origin` is the transaction's (`user_input`, `macro`, `lsp`,
/// `reload`, …; a re-read or a terminal snapshot that replaces the text is `reload` too). Every change has
/// one (INV-ORIGIN). Never the edits. Routine, so `debug`.
pub(crate) fn change(m: &ruse_core::ChangeMeta, doc: Option<&Path>) {
    let origin = match m.origin {
        ruse_core::TransactionOrigin::UserInput => "user_input",
        ruse_core::TransactionOrigin::Macro => "macro",
        ruse_core::TransactionOrigin::Plugin => "plugin",
        ruse_core::TransactionOrigin::Lsp => "lsp",
        ruse_core::TransactionOrigin::AiAgent => "ai_agent",
        ruse_core::TransactionOrigin::RemotePeer => "remote_peer",
        ruse_core::TransactionOrigin::Reload => "reload",
    };
    tracing::debug!(
        event = "change",
        cause = cause_no(m.cause),
        doc = doc_id(doc),
        base = m.base_revision.0,
        result = m.result_revision.0,
        origin
    );
}

/// `change.dropped`: `count` changes of `doc` were made past the record's bound between two drains
/// (`ruse_core::CHANGE_META_CAP`), so they have no `change` event.
pub(crate) fn change_dropped(doc: Option<&Path>, count: u64) {
    tracing::debug!(event = "change.dropped", doc = doc_id(doc), count);
}

/// `frame`: painted frame number `frame` (counting from 1), the newest cause when it was painted, and
/// the `doc:revision` pairs its windows showed, `,`-separated, each document once (RFC-0040 R6). With
/// the `change` events, this answers "which input put what is on screen". Routine, so `debug`.
pub(crate) fn frame(frame: u64, cause: Option<ruse_core::Cause>, shown: &[(Option<&Path>, u64)]) {
    tracing::debug!(
        event = "frame",
        frame,
        cause = cause_no(cause),
        shown = shown
            .iter()
            .map(|(doc, rev)| format!("{}:{rev}", doc_id(*doc)))
            .collect::<Vec<_>>()
            .join(",")
    );
}

/// `degrade`: a feature dropped to a lower level instead of failing (INV-CAP-DEGRADE). `component` is what
/// degraded (`syntax`, `terminal`, `lsp`, `config` in safe mode), `reason` a fixed word for why, `ext` the file type when it applies.
pub(crate) fn degrade(component: &str, reason: &str, ext: &str) {
    tracing::warn!(event = "degrade", component, reason, ext);
}

/// `config.diagnostic`: a config file problem, by its code (the message, which can quote a value or a path,
/// is shown on the status line, not logged).
pub(crate) fn config_diagnostic(code: &str) {
    tracing::warn!(event = "config.diagnostic", code);
}

/// A debug build's way for an end-to-end test to make the editor panic (#966): when `RUSE_DEBUG_PANIC_FILE`
/// names a file that exists, the main loop panics. Not compiled into a release build.
#[cfg(debug_assertions)]
pub(crate) fn debug_panic_if_requested() {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| std::env::var_os("RUSE_DEBUG_PANIC_FILE").map(Into::into));
    if file.as_deref().is_some_and(Path::exists) {
        panic!("RUSE_DEBUG_PANIC_FILE exists");
    }
}

/// The scheduler registered a lane (RFC-0038): its producer kind (`pty`, `lsp`), direction (`in`, `out`) and
/// overflow policy (scheduler.md §10's name). Never the buffer or the server: the paired `lsp.spawned` names
/// a server.
pub(crate) fn sched_lane_opened(kind: &str, dir: &str, policy: &str) {
    tracing::info!(event = "sched.lane.opened", kind, dir, policy);
}

/// The scheduler dropped a lane and tripped its token, for `reason` (`owner_gone`: its buffer was wiped;
/// `server_gone`: its language server ended).
pub(crate) fn sched_lane_closed(kind: &str, dir: &str, reason: &str) {
    tracing::info!(event = "sched.lane.closed", kind, dir, reason);
}

/// A task in flight was cancelled (RFC-0038): its kind (`lsp textDocument/hover`) and `reason`
/// (`owner_gone`: its document was wiped; `server_gone`: its language server can no longer answer;
/// `deadline`: its request went unanswered past its deadline, #2010; `superseded`: a newer request of its
/// kind replaced it, #1021; `dismissed`: the completion menu it was for closed, #1021).
pub(crate) fn sched_task_cancelled(kind: &str, reason: &str) {
    tracing::debug!(event = "sched.task.cancelled", kind, reason);
}

/// A pool job's result was dropped instead of applied (RFC-0038 slice 3): `reason` `cancelled` (its task
/// was cancelled while it ran: its document was wiped) or `superseded` (its consumer had moved on to
/// another job's result).
pub(crate) fn sched_completion_stale(reason: &str) {
    tracing::debug!(event = "sched.completion.stale", reason);
}

/// A debug build's pass counter for an end-to-end test (RFC-0038): when `RUSE_DEBUG_PASS_FILE` is set, the
/// main loop writes how many passes it has made into that file after each one, so a test can check that an
/// idle session does not wake. Not compiled into a release build.
#[cfg(debug_assertions)]
pub(crate) fn debug_count_pass() {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    static PASSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(file) =
        FILE.get_or_init(|| std::env::var_os("RUSE_DEBUG_PASS_FILE").map(Into::into))
    {
        let n = PASSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let _ = std::fs::write(file, n.to_string());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What a capturing thread logged: the lines `init`'s format writes, as bytes.
    #[derive(Clone, Default)]
    pub(crate) struct Capture(Arc<Mutex<Vec<u8>>>);

    std::thread_local! {
        /// The capture this thread writes into, while [`Capture::run`] runs on it.
        static SINK: std::cell::RefCell<Option<Capture>> = const { std::cell::RefCell::new(None) };
    }

    /// Whether this thread is inside [`Capture::run`] ([`super::chain_enabled`]'s test answer).
    pub(crate) fn capturing() -> bool {
        SINK.with(|s| s.borrow().is_some())
    }

    /// The writer of the process-wide test subscriber: this thread's capture, else nowhere.
    struct ThreadSink;

    impl std::io::Write for ThreadSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            SINK.with(|s| {
                if let Some(c) = s.borrow().as_ref() {
                    c.0.lock().expect("capture").extend_from_slice(buf);
                }
            });
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The test subscriber's filter: an event is recorded on a capturing thread only. It is decided per
    /// event (`Interest::sometimes`), never cached per callsite.
    struct Capturing;

    impl<S> tracing_subscriber::layer::Filter<S> for Capturing {
        fn enabled(
            &self,
            _: &tracing::Metadata<'_>,
            _: &tracing_subscriber::layer::Context<'_, S>,
        ) -> bool {
            SINK.with(|s| s.borrow().is_some())
        }

        fn callsite_enabled(
            &self,
            _: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::sometimes()
        }
    }

    /// One subscriber for the whole test process, in `init`'s format, that records an event only on a
    /// thread inside [`Capture::run`]. Its filter decides per event, so no callsite ever caches that no
    /// one listens: a thread-local subscriber could miss an event when another test thread registered
    /// the same callsite at the same time with none listening (#1371).
    fn install() {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        use tracing_subscriber::Layer;
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let layer = tracing_subscriber::fmt::layer()
                .with_writer(|| ThreadSink)
                .with_ansi(false)
                .with_target(false)
                .with_filter(Capturing);
            tracing_subscriber::registry()
                .with(layer)
                .try_init()
                .expect("the test subscriber is the first global one");
        });
    }

    impl Capture {
        /// Run `f` recording every event this thread logs at `trace` and above, in the format `init`
        /// uses; return the lines it logged.
        pub(crate) fn run(f: impl FnOnce()) -> Vec<String> {
            install();
            let cap = Capture::default();
            SINK.with(|s| *s.borrow_mut() = Some(cap.clone()));
            f();
            SINK.with(|s| *s.borrow_mut() = None);
            let bytes = cap.0.lock().expect("capture").clone();
            String::from_utf8_lossy(&bytes)
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    /// The one line naming `event`, or a panic listing what was logged.
    pub(crate) fn line<'a>(lines: &'a [String], event: &str) -> &'a str {
        let want = format!("event=\"{event}\"");
        lines
            .iter()
            .find(|l| l.contains(&want))
            .unwrap_or_else(|| panic!("no {event} event in {lines:#?}"))
    }

    fn eacces() -> io::Error {
        io::Error::from_raw_os_error(libc::EACCES)
    }

    #[test]
    fn an_unopenable_log_file_is_told_by_its_reason_never_its_path() {
        let msg = open_error_message(&eacces());
        assert_eq!(
            msg,
            format!(
                "ruse: RUSE_LOG: cannot open the log file: {}; logging is off",
                eacces()
            )
        );
        // A custom error's text can name a path: only its kind is shown.
        let custom = io::Error::new(io::ErrorKind::PermissionDenied, "/home/someone/secret.log");
        let msg = open_error_message(&custom);
        assert!(!msg.contains("/home/someone"), "{msg}");
        assert!(msg.contains("permission denied"), "{msg}");
    }

    #[test]
    fn path_id_is_stable_and_never_the_path() {
        let p = Path::new("/home/someone/secret-project/plan.txt");
        assert_eq!(path_id(p), path_id(p));
        assert_ne!(path_id(p), path_id(Path::new("/home/someone/other.txt")));
        assert_eq!(path_id(p).len(), 16);
        assert!(!path_id(p).contains("plan"));
        // FNV-1a's offset basis for the empty path: the hash is the documented one, not a per-build one.
        assert_eq!(path_id(Path::new("")), "cbf29ce484222325");
    }

    /// One call per event class, with buffer text, a message quoting it, and paths naming it as inputs.
    /// Every event comes out, and none of the secret, nor a path, is in any field.
    #[test]
    fn every_event_logs_its_fields_and_never_buffer_text_or_a_path() {
        const SECRET: &str = "hunter2-buffer-text";
        let doc = Path::new("/home/someone/hunter2-buffer-text/notes.rs");
        let journal = Path::new("/state/ruse/journal/notes.rs.0123456789abcdef.rj");
        let lines = Capture::run(|| {
            message(Kind::Error, "E486", SECRET.len());
            message(Kind::Warning, "W10", SECRET.len());
            message(Kind::Info, "-", SECRET.len());
            panic("index out of bounds", "core/src/x.rs:1:2", Some(1));
            recover_written("panic", Some(doc), journal);
            recover_failed("adopt", Some(doc), Some(journal), &eacces());
            recover_unreplayable(Some(doc));
            recover_found("available", Some(doc), journal, false);
            recover_chosen("recover", Some(doc));
            journal_failed(doc, &eacces());
            open_failed("edit", doc, &eacces());
            save(doc, 12);
            save_failed(
                doc,
                &SaveError::Partial {
                    path: doc.to_path_buf(),
                    err: io::Error::other(format!("cannot write {}", doc.display())),
                },
            );
            stale_temp_removed(doc);
            lsp_env("rust-analyzer", 2, 1);
            lsp_spawned("rust-analyzer", 42);
            lsp_spawn_failed("rust-analyzer", &io::Error::from(io::ErrorKind::NotFound));
            lsp_stopped("rust-analyzer");
            lsp_frame_dropped(10, 5);
            lsp_folder_added("rust-analyzer", "Cargo.toml", doc);
            degrade("syntax", "parse_failed", "rs");
            config_diagnostic("config.unknown_key");
            cache_stats(
                "highlight",
                &crate::observe::cache::CacheStats::one(
                    64,
                    crate::observe::cache::Counters::default(),
                ),
            );
        });
        for event in [
            "message",
            "panic",
            "recover.written",
            "recover.failed",
            "recover.unreplayable",
            "recover.found",
            "recover.chosen",
            "journal.failed",
            "open.failed",
            "save",
            "save.failed",
            "save.stale_temp_removed",
            "lsp.env",
            "lsp.spawned",
            "lsp.spawn_failed",
            "lsp.stopped",
            "lsp.frame_dropped",
            "lsp.folder_added",
            "degrade",
            "config.diagnostic",
            "cache.stats",
        ] {
            line(&lines, event);
        }
        // An info message is not logged: two `message` events, the error and the warning.
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("event=\"message\""))
                .count(),
            2
        );
        assert!(line(&lines, "message").contains("code=\"E486\""));
        let all = lines.join("\n");
        assert!(!all.contains(SECRET), "{all}");
        assert!(!all.contains("/home/someone"), "{all}");
        assert!(!all.contains("notes.rs.0123"), "{all}");
        assert!(line(&lines, "save").contains(&format!("doc=\"{}\"", path_id(doc))));
        assert!(line(&lines, "save").contains("ext=\"rs\""));
        assert!(line(&lines, "open.failed").contains("error_kind=\"PermissionDenied\""));
        assert!(line(&lines, "lsp.folder_added").contains(&format!(
            "server=\"rust-analyzer\" group=\"Cargo.toml\" root=\"{}\"",
            path_id(doc)
        )));
        assert!(
            line(&lines, "cache.stats").contains("cache=\"highlight\" entries=1 bytes=64 hits=0")
        );
    }

    #[test]
    fn a_panic_is_fatal_with_its_location_and_a_hash_of_its_message() {
        let message = "line held MARKER-1928 from the buffer";
        let lines = Capture::run(|| panic(message, "a.rs:1:2", None));
        let l = line(&lines, "panic");
        assert!(l.contains("ERROR"), "{l}");
        assert!(l.contains("severity=\"fatal\""), "{l}");
        assert!(l.contains("location=\"a.rs:1:2\""), "{l}");
        assert!(l.contains("store=\"busy\""), "{l}");
        assert!(l.contains(&format!("message_len={}", message.len())), "{l}");
        let id = text_id(message.as_bytes());
        assert!(l.contains(&format!("message_id=\"{id}\"")), "{l}");
        assert!(
            !l.contains("MARKER-1928"),
            "the message text is logged: {l}"
        );
    }

    /// A scratch directory of the test's own.
    #[cfg(unix)]
    fn scratch(tag: &str) -> crate::TestDir {
        crate::TestDir::new(&format!("log-{tag}"))
    }

    /// #1928: a new log file is owner-only whatever the umask leaves (`0644` under the usual `022`).
    #[cfg(unix)]
    #[test]
    fn a_new_log_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let p = dir.join("ruse.log");
        drop(open_log(&p).expect("open"));
        let mode = std::fs::metadata(&p).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
    }

    /// #1928: a symlink at the log path is refused, and its target is left untouched.
    #[cfg(unix)]
    #[test]
    fn a_symlink_at_the_log_path_is_refused() {
        let dir = scratch("link");
        let target = dir.join("target");
        std::fs::write(&target, b"keep").expect("target");
        let link = dir.join("ruse.log");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(open_log(&link).is_err(), "the log followed a symlink");
        assert_eq!(std::fs::read(&target).expect("read"), b"keep");
    }

    #[cfg(unix)]
    #[test]
    fn a_crashed_server_is_an_error_and_a_clean_exit_a_warning() {
        use std::os::unix::process::ExitStatusExt;
        let lines = Capture::run(|| {
            lsp_exited(
                "gopls",
                std::process::ExitStatus::from_raw(libc::SIGSEGV),
                Some(crate::ui::codes::LSP_SERVER_CRASHED),
            );
            lsp_exited("clangd", std::process::ExitStatus::from_raw(0), None);
        });
        let crash = lines.iter().find(|l| l.contains("gopls")).expect("gopls");
        assert!(
            crash.contains("ERROR") && crash.contains("crashed=true"),
            "{crash}"
        );
        assert!(
            crash.contains(&format!("signal={}", libc::SIGSEGV)),
            "{crash}"
        );
        // The report's code is logged with the crash it was shown for (#773), never with a clean exit.
        assert!(
            crash.contains("error_code=\"lsp.server_crashed\""),
            "{crash}"
        );
        let clean = lines.iter().find(|l| l.contains("clangd")).expect("clangd");
        assert!(
            clean.contains("WARN")
                && clean.contains("crashed=false")
                && !clean.contains("error_code"),
            "{clean}"
        );
    }

    /// With no subscriber a call computes nothing: a field whose value would panic is never evaluated.
    #[test]
    fn with_no_subscriber_no_field_is_computed() {
        struct Loud;
        impl std::fmt::Display for Loud {
            fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                panic!("formatted with no subscriber")
            }
        }
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            tracing::warn!(event = "probe", value = %Loud);
        });
    }
}
