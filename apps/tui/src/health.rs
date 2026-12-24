//! Runtime health check (F-030 / CAP-HEALTHCHECK) — the `:checkhealth` report. A PURE builder (a plain
//! frontend snapshot in -> a report out), so it is unit-testable without a terminal; `:checkhealth` is a
//! thin wiring over it in `main.rs`. The Neovim `:checkhealth` analogue: an OK / WARN / absent list a user
//! reads to diagnose "why isn't X working" without the ntic log.

/// One check's outcome — the Neovim checkhealth shape. `Absent` is "feature not present yet" (not an error).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Absent,
}

impl Status {
    fn glyph(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Warn => "WARN",
            Status::Absent => "n/a",
        }
    }
}

/// One reported row: a label, its status, and a one-line human detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthRow {
    pub label: String,
    pub status: Status,
    pub detail: String,
}

/// A plain snapshot of the running frontend — deliberately carries NO frontend types, so the builder is
/// decoupled and fully testable; `main.rs` maps its live state into this.
pub struct HealthInputs {
    /// Active input profile, e.g. `"vim"` / `"emacs"`.
    pub profile: &'static str,
    /// Caret gravity, e.g. `"on-char"` / `"between-char"`.
    pub caret: &'static str,
    pub sgr_mouse: bool,
    pub sync_output: bool,
    pub bracketed_paste: bool,
    /// Focus reporting (mode 1004): a focus gain looks at the files on disk again (#1220).
    pub focus_events: bool,
    /// The terminal input reader (RFC-0030 R1, Observability): ruse's own or crossterm's, and why; `None`
    /// before the loop opened one (a headless session).
    pub input_reader: Option<(crate::terminal::events::InputSource, &'static str)>,
    /// The focused buffer's file extension (without the dot), or `None` for a nameless/extension-less buffer.
    pub file_ext: Option<String>,
    /// Whether a tree-sitter grammar is available for that extension.
    pub grammar_ok: bool,
    pub buffers: usize,
    /// Number of commands recorded on the replay trace so far.
    pub trace_commands: usize,
    /// The recovery journals (RFC-0023 §8, #938).
    pub journaling: Journaling,
    /// What is wrong with the config, `None` when every layer loaded cleanly
    /// ([`crate::config::health_issue`]: `safe-mode (…)` or `degraded (…)`).
    pub config: Option<String>,
    /// Per started language server, the names its environment was reported by (D-077).
    pub lsp_env: Vec<(String, crate::child::env::EnvReport)>,
    /// The user or machine config sets `lsp.env.drop` or `lsp.env.pass`.
    pub lsp_env_acknowledged: bool,
    /// Per started language server, how its documents are synced (RFC-0044).
    pub lsp_sync: Vec<LspSync>,
    /// Per started language server, its workspace folders (RFC-0045).
    pub lsp_folders: Vec<LspFolders>,
    /// Per server kind with state, its supervised state (RFC-0046 R9).
    pub lsp_servers: Vec<LspServer>,
    /// The `RUSE_LSP_ROOT=cwd` kill-switch is set (RFC-0045 R4).
    pub lsp_root_switch: bool,
    /// Each cache by its fixed name, in inventory order (RFC-0039 R3, CACHE-006).
    pub caches: crate::cache::Report,
    /// Each language-server reply kind that had a reply, with how the freshness rule judged its replies
    /// (D-080).
    pub freshness: Vec<(&'static str, ruse_core::FreshnessCounts)>,
    /// The central scheduler (RFC-0038): how it is woken, its lanes and its tasks.
    pub scheduler: Scheduling,
    /// The focused buffer's name and its live anchors per namespace, by name (RFC-0040 R5); `None`
    /// for no row.
    pub anchors: Option<(String, Vec<(&'static str, usize)>)>,
}

/// One language server's text sync (RFC-0044 § Observability): how it takes `didChange`, whether the
/// `RUSE_LSP_SYNC=full` kill-switch is set, and the counters.
pub struct LspSync {
    pub server: String,
    pub kind: crate::lsp::sync::SyncKind,
    pub kill_switch: bool,
    pub stats: crate::lsp::sync::SyncStats,
    /// Full texts the writer thread built, and their bytes.
    pub built: (u64, u64),
    /// Bytes of queued full texts no document backs any more (counted against the lane bound).
    pub pinned: usize,
}

/// One language server's workspace folders (RFC-0045 § Observability): each relative to the working
/// directory (`.` for it) or `~`-abbreviated, and whether the server takes folder changes.
pub struct LspFolders {
    pub server: String,
    pub folders: Vec<String>,
    /// The server declared `workspace.workspaceFolders` change notifications; `None` until it answered
    /// `initialize`.
    pub changes: Option<bool>,
}

/// One server kind's supervised state (RFC-0046 R9): the state's text, and whether it warns (recovering or
/// failed).
pub struct LspServer {
    pub server: String,
    pub detail: String,
    pub warn: bool,
}

/// One server kind's state row, `lsp server: <key>`.
fn lsp_server_row(s: &LspServer) -> HealthRow {
    let status = if s.warn { Status::Warn } else { Status::Ok };
    row(
        &format!("lsp server: {}", s.server),
        status,
        s.detail.clone(),
    )
}

/// One server's folder row. Informational (`OK`): a server without folder changes works as before.
fn lsp_folders_row(f: &LspFolders) -> HealthRow {
    let support = match f.changes {
        Some(true) => "takes folder changes",
        Some(false) => "does not take folder changes: no folder is added after start",
        None => "folder support not known yet",
    };
    row(
        &format!("lsp folders: {}", f.server),
        Status::Ok,
        format!("{}; {support}", f.folders.join(", ")),
    )
}

/// The `RUSE_LSP_ROOT=cwd` row, only while it is set (`WARN`, as the sync kill-switch).
fn lsp_root_switch_row(set: bool) -> Option<HealthRow> {
    set.then(|| {
        row(
            "lsp root",
            Status::Warn,
            "RUSE_LSP_ROOT=cwd: every server has the working directory as its root and no workspace \
             folders"
                .to_string(),
        )
    })
}

/// One server's sync row: `WARN` while the kill-switch is set; while sync is incremental the row names the
/// kill-switch, the way back to full text.
fn lsp_sync_row(s: &LspSync) -> HealthRow {
    use crate::lsp::sync::{Reason, SyncKind};
    let (status, mode) = if s.kill_switch {
        (
            Status::Warn,
            "RUSE_LSP_SYNC=full: every change sends the whole text".to_string(),
        )
    } else if s.kind == SyncKind::Incremental {
        (
            Status::Ok,
            "incremental (RUSE_LSP_SYNC=full sends the whole text instead)".to_string(),
        )
    } else {
        (
            Status::Ok,
            format!("whole text (the server announces {})", s.kind.name()),
        )
    };
    let reasons: Vec<String> = Reason::ALL
        .iter()
        .filter(|r| s.stats.full[r.index()] > 0)
        .map(|r| format!("{} {}", r.name(), s.stats.full[r.index()]))
        .collect();
    let full = if reasons.is_empty() {
        "0 full".to_string()
    } else {
        format!("{} full ({})", s.stats.full_total(), reasons.join(", "))
    };
    row(
        &format!("lsp sync: {}", s.server),
        status,
        format!(
            "{mode}; {} ranged, {full}; {} full texts built off the loop; {} B sent; {} B pinned",
            s.stats.ranged,
            s.built.0,
            s.stats.ranged_bytes + s.built.1,
            s.pinned
        ),
    )
}

/// How the scheduler learns of lane output (RFC-0038, D-079).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Wakeup {
    /// A pump wakes the loop; nothing arriving, the loop blocks (Unix).
    #[default]
    Wake,
    /// The `RUSE_SCHED=tick` kill-switch: the loop polls on a tick.
    KillSwitch,
    /// No waker on this platform: the loop polls on a tick.
    NoWaker,
}

/// The scheduler's section: its wake-up, each lane and the tasks in flight.
#[derive(Default)]
pub struct Scheduling {
    pub wakeup: Wakeup,
    pub lanes: Vec<LaneInput>,
    /// One label per task in flight, oldest first (`lsp textDocument/hover`).
    pub tasks: Vec<String>,
    /// Tasks that ended with a result this session.
    pub finished: u64,
    /// Tasks cancelled this session (their owner went).
    pub cancelled: u64,
    /// The worker pool (RFC-0038 slice 3).
    pub pool: PoolInput,
}

/// The worker pool: one worker, started by the first job.
#[derive(Default)]
pub struct PoolInput {
    /// The worker runs (a job was submitted this session).
    pub started: bool,
    /// Jobs submitted whose result the loop has not drained yet.
    pub in_flight: usize,
    /// Results dropped because their task was cancelled or their consumer had moved on.
    pub stale: u64,
}

/// One lane: its producer and direction (`lsp rust-analyzer in`), overflow policy, bound, and the bytes
/// queued in it when known.
pub struct LaneInput {
    pub name: String,
    pub policy: &'static str,
    pub bound: String,
    pub queued: Option<usize>,
}

/// The scheduler rows: how it is woken, one row per lane, and the tasks.
fn scheduler_rows(s: &Scheduling) -> Vec<HealthRow> {
    let wakeup = match s.wakeup {
        Wakeup::Wake => row(
            "scheduler",
            Status::Ok,
            "woken by its lanes, 8 ms ingest budget per pass".into(),
        ),
        Wakeup::KillSwitch => row(
            "scheduler",
            Status::Warn,
            "RUSE_SCHED=tick: polling on a tick instead of being woken".into(),
        ),
        Wakeup::NoWaker => row(
            "scheduler",
            Status::Ok,
            "polling on a tick (no waker on this platform)".into(),
        ),
    };
    let lanes = s.lanes.iter().map(|l| {
        let queued = l
            .queued
            .map_or_else(String::new, |n| format!(", {n} B queued"));
        row(
            &format!("lane: {}", l.name),
            Status::Ok,
            format!("{}, bound {}{queued}", l.policy, l.bound),
        )
    });
    let p = &s.pool;
    let pool = row(
        "pool",
        Status::Ok,
        if p.started {
            format!(
                "1 worker, {} job(s) in flight; {} result(s) dropped as stale",
                p.in_flight, p.stale
            )
        } else {
            "1 worker, not started (no job yet)".into()
        },
    );
    let running = if s.tasks.is_empty() {
        "none running".to_string()
    } else {
        let mut kinds: Vec<(&str, usize)> = Vec::new();
        for t in &s.tasks {
            match kinds.iter_mut().find(|(k, _)| k == t) {
                Some((_, n)) => *n += 1,
                None => kinds.push((t, 1)),
            }
        }
        let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{k} x{n}")).collect();
        format!("{} running ({})", s.tasks.len(), kinds.join(", "))
    };
    let tasks = row(
        "tasks",
        Status::Ok,
        format!("{running}; {} done, {} cancelled", s.finished, s.cancelled),
    );
    std::iter::once(wakeup)
        .chain(lanes)
        .chain([pool, tasks])
        .collect()
}

/// Where the session's recovery journals stand, for the journal rows.
pub enum Journaling {
    /// This session does not journal (a headless session).
    Off,
    /// Journaling is on but there is no state directory to write to.
    NoStateDir,
    /// The journal directory and one entry per file buffer.
    On {
        dir: String,
        /// The archive of discarded journals (RFC-0023 §9).
        archive: crate::persist::retention::ArchiveStats,
        buffers: Vec<JournalInput>,
    },
}

/// One file buffer's journal.
pub struct JournalInput {
    /// The buffer's file, as the session shows it.
    pub file: String,
    pub modified: bool,
    /// Its writer's health; `None` before the buffer's first frame.
    pub health: Option<crate::persist::journal::Health>,
}

fn journal_rows(j: &Journaling) -> Vec<HealthRow> {
    match j {
        Journaling::Off => vec![row(
            "recovery journal",
            Status::Absent,
            "not journaled in this session".into(),
        )],
        Journaling::NoStateDir => vec![row(
            "recovery journal",
            Status::Warn,
            "no state directory (set XDG_STATE_HOME or HOME): unsaved work is not journaled".into(),
        )],
        Journaling::On {
            dir,
            archive,
            buffers,
        } => {
            let mut rows = vec![row("recovery journal", Status::Ok, format!("in {dir}"))];
            rows.push(archive_row(archive));
            rows.extend(buffers.iter().map(journal_row));
            rows
        }
    }
}

/// The archive's size and when it was last swept (RFC-0023 §9, #934).
fn archive_row(a: &crate::persist::retention::ArchiveStats) -> HealthRow {
    let files = if a.count == 1 { "file" } else { "files" };
    let swept = a.last_sweep_ms.map_or_else(
        || "not swept yet".to_string(),
        |ms| format!("last swept {}", crate::persist::journal::date_time(ms)),
    );
    row(
        "journal archive",
        Status::Ok,
        format!("{} {files}, {} bytes, {swept}", a.count, a.bytes),
    )
}

fn journal_row(b: &JournalInput) -> HealthRow {
    let label = format!("journal: {}", b.file);
    let Some(h) = b.health.as_ref() else {
        return row(&label, Status::Ok, "no journal yet".into());
    };
    let failures = match h.failures {
        0 => String::new(),
        1 => ", 1 failed write".into(),
        n => format!(", {n} failed writes"),
    };
    if let Some(e) = &h.failing {
        return row(
            &label,
            Status::Warn,
            format!("last write failed: {e}{failures}, {}", h.journal.display()),
        );
    }
    if !b.modified && h.size == 0 {
        return row(&label, Status::Ok, format!("clean, no journal{failures}"));
    }
    let synced = h.synced_ago.map_or_else(
        || "not synced yet".to_string(),
        |d| format!("synced {}s ago", d.as_secs()),
    );
    let waiting = if h.unsynced { ", changes waiting" } else { "" };
    row(
        &label,
        Status::Ok,
        format!(
            "{} bytes, {synced}{waiting}{failures}, {}",
            h.size,
            h.journal.display()
        ),
    )
}

fn row(label: &str, status: Status, detail: String) -> HealthRow {
    HealthRow {
        label: label.into(),
        status,
        detail,
    }
}

/// Build the full report — one row per check.
pub fn report(i: &HealthInputs) -> Vec<HealthRow> {
    let cap = |name: &str, on: bool| {
        row(
            name,
            if on { Status::Ok } else { Status::Warn },
            if on {
                "enabled".into()
            } else {
                "not detected — degraded fallback".into()
            },
        )
    };
    vec![
        row(
            "input profile",
            Status::Ok,
            format!("{} (caret: {})", i.profile, i.caret),
        ),
        cap("term: sgr-mouse", i.sgr_mouse),
        cap("term: synchronized-output", i.sync_output),
        cap("term: bracketed-paste", i.bracketed_paste),
        cap("term: focus-events", i.focus_events),
        input_reader_row(i.input_reader),
        match &i.file_ext {
            Some(ext) if i.grammar_ok => row(
                "syntax grammar",
                Status::Ok,
                format!("tree-sitter grammar for .{ext}"),
            ),
            Some(ext) => row(
                "syntax grammar",
                Status::Absent,
                format!("no grammar for .{ext}"),
            ),
            None => row(
                "syntax grammar",
                Status::Absent,
                "buffer has no file extension".into(),
            ),
        },
        row("buffers", Status::Ok, format!("{} open", i.buffers)),
        row(
            "trace / replay",
            Status::Ok,
            format!("recording ({} commands)", i.trace_commands),
        ),
    ]
    .into_iter()
    .chain(journal_rows(&i.journaling))
    .chain(std::iter::once(match &i.config {
        None => row("config", Status::Ok, "ok".into()),
        Some(issue) => row("config", Status::Warn, issue.clone()),
    }))
    .chain(
        i.lsp_env
            .iter()
            .map(|(server, r)| lsp_env_row(server, r, i.lsp_env_acknowledged)),
    )
    .chain(i.lsp_servers.iter().map(lsp_server_row))
    .chain(i.lsp_sync.iter().map(lsp_sync_row))
    .chain(lsp_root_switch_row(i.lsp_root_switch))
    .chain(i.lsp_folders.iter().map(lsp_folders_row))
    .chain(cache_rows(&i.caches))
    .chain(i.freshness.iter().map(|(kind, c)| freshness_row(kind, c)))
    .chain(scheduler_rows(&i.scheduler))
    .chain(i.anchors.as_ref().map(|(buf, c)| anchors_row(buf, c)))
    .collect()
}

/// `term: input-reader` (RFC-0030 Observability): ruse's reader is OK; crossterm's (the rollback switch, off Unix,
/// or ruse's could not open) is a WARN on Unix, as the escape deadline's keys are inert under it.
fn input_reader_row(r: Option<(crate::terminal::events::InputSource, &'static str)>) -> HealthRow {
    use crate::terminal::events::InputSource;
    match r {
        Some((InputSource::Ruse, why)) => {
            row("term: input-reader", Status::Ok, format!("ruse ({why})"))
        }
        Some((InputSource::Crossterm, why)) => row(
            "term: input-reader",
            if cfg!(unix) { Status::Warn } else { Status::Ok },
            format!(
                "crossterm ({why}){}",
                if cfg!(unix) {
                    "; input.ttimeout/ttimeoutlen and emacs.read_key_delay/escape_sequence_timeout are inert"
                } else {
                    ""
                }
            ),
        ),
        None => row("term: input-reader", Status::Absent, "not opened".into()),
    }
}

/// The focused buffer's anchors by owner (RFC-0040 R5, anchor-store.md Observability): informational,
/// so `OK`; a count that keeps growing with no fold, `:g` or diagnostic behind it is a leak.
fn anchors_row(buffer: &str, counts: &[(&str, usize)]) -> HealthRow {
    let parts: Vec<String> = counts.iter().map(|(ns, n)| format!("{ns} {n}")).collect();
    row(&format!("anchors: {buffer}"), Status::Ok, parts.join(", "))
}

/// The cache section (RFC-0039 R3): one row per cache, its entries and bytes, then its hits, misses and
/// rebuilds. Informational: a cache is never wrong to hold or drop (CACHE-003), so every row is `OK`.
fn cache_rows(caches: &crate::cache::Report) -> impl Iterator<Item = HealthRow> + '_ {
    caches.iter().map(|(name, s)| {
        row(
            &format!("cache: {name}"),
            Status::Ok,
            format!(
                "{} {}, {} bytes; {} hits, {} misses, {} rebuilds",
                s.entries,
                if s.entries == 1 { "entry" } else { "entries" },
                s.bytes,
                s.counts.hits,
                s.counts.misses,
                s.counts.rebuilds
            ),
        )
    })
}

/// How one reply kind's results came out under the freshness rule (D-080): applied current, shown while
/// behind, rebased, dropped stale.
fn freshness_row(kind: &str, c: &ruse_core::FreshnessCounts) -> HealthRow {
    row(
        &format!("replies: {kind}"),
        Status::Ok,
        format!(
            "{} current, {} shown behind, {} rebased, {} dropped stale",
            c.current, c.shown_behind, c.rebased, c.stale_dropped
        ),
    )
}

/// One started language server's environment (D-077): the credential-shaped names it received, `WARN`
/// until the user sets `lsp.env.drop` / `lsp.env.pass`, and the names `lsp.env.drop` held back.
fn lsp_env_row(server: &str, r: &crate::child::env::EnvReport, acknowledged: bool) -> HealthRow {
    let mut parts = Vec::new();
    if !r.received.is_empty() {
        parts.push(format!(
            "received {} credential-shaped variable{}: {}",
            r.received.len(),
            if r.received.len() == 1 { "" } else { "s" },
            r.received.join(", ")
        ));
    }
    if !r.held_back.is_empty() {
        parts.push(format!(
            "held back by lsp.env.drop: {}",
            r.held_back.join(", ")
        ));
    }
    let status = if r.received.is_empty() || acknowledged {
        Status::Ok
    } else {
        parts.push("hold them back with lsp.env.drop".into());
        Status::Warn
    };
    if parts.is_empty() {
        parts.push("no credential-shaped variables".into());
    }
    row(&format!("lsp env: {server}"), status, parts.join("; "))
}

/// The report as the lines `:checkhealth` lists, the summary last: one `OK` / `WARN` / `n/a` line per check.
pub fn lines(rows: &[HealthRow]) -> Vec<String> {
    rows.iter()
        .map(|r| format!("{:<4} {}: {}", r.status.glyph(), r.label, r.detail))
        .chain(std::iter::once(summary_line(rows)))
        .collect()
}

/// A compact one-line summary for the status area, under the listing [`lines`] opens: the OK count plus
/// every non-OK check spelled out, so the actionable items are visible at a glance.
pub fn summary_line(rows: &[HealthRow]) -> String {
    let ok = rows.iter().filter(|r| r.status == Status::Ok).count();
    let issues: Vec<String> = rows
        .iter()
        .filter(|r| r.status != Status::Ok)
        .map(|r| format!("{} {}", r.label, r.status.glyph()))
        .collect();
    if issues.is_empty() {
        format!("checkhealth: all {ok} ok")
    } else {
        format!(
            "checkhealth: {ok} ok, {} issue(s) — {}",
            issues.len(),
            issues.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> HealthInputs {
        HealthInputs {
            lsp_env: Vec::new(),
            lsp_env_acknowledged: false,
            lsp_sync: Vec::new(),
            lsp_folders: Vec::new(),
            lsp_servers: Vec::new(),
            lsp_root_switch: false,
            profile: "emacs",
            caret: "between-char",
            sgr_mouse: true,
            sync_output: true,
            bracketed_paste: true,
            focus_events: true,
            input_reader: Some((crate::terminal::events::InputSource::Ruse, "default")),
            file_ext: Some("rs".into()),
            grammar_ok: true,
            buffers: 2,
            trace_commands: 7,
            journaling: Journaling::Off,
            config: None,
            caches: Vec::new(),
            freshness: Vec::new(),
            scheduler: Scheduling::default(),
            anchors: None,
        }
    }

    /// RFC-0039 R3: one `OK` row per cache with its size and counts, and one per reply kind the freshness
    /// rule judged (D-080); neither counts as an issue in the summary.
    #[test]
    fn the_cache_section_lists_each_cache_and_reply_kind() {
        use crate::cache::{CacheStats, Counters};
        let mut i = sample();
        i.caches = vec![
            (
                "highlight",
                CacheStats {
                    entries: 2,
                    bytes: 4096,
                    counts: Counters {
                        hits: 30,
                        misses: 4,
                        rebuilds: 3,
                    },
                },
            ),
            ("line_index", CacheStats::one(800, Counters::default())),
        ];
        i.freshness = vec![(
            "lsp.hover",
            ruse_core::FreshnessCounts {
                current: 5,
                shown_behind: 1,
                rebased: 0,
                stale_dropped: 2,
            },
        )];
        let l = lines(&report(&i));
        for want in [
            "OK   cache: highlight: 2 entries, 4096 bytes; 30 hits, 4 misses, 3 rebuilds",
            "OK   cache: line_index: 1 entry, 800 bytes; 0 hits, 0 misses, 0 rebuilds",
            "OK   replies: lsp.hover: 5 current, 1 shown behind, 0 rebased, 2 dropped stale",
        ] {
            assert!(l.contains(&want.to_string()), "{want} in {l:?}");
        }
        assert_eq!(
            l.last().unwrap(),
            // The 13 of `sample` (its scheduler, pool and tasks rows included), the 2 caches and 1 reply kind.
            "checkhealth: 16 ok, 1 issue(s) — recovery journal n/a"
        );
    }

    /// RFC-0040 R5: one `OK` row with the focused buffer's anchors per namespace.
    #[test]
    fn the_anchor_row_counts_each_namespace() {
        let mut i = sample();
        i.anchors = Some((
            "src/a.rs".into(),
            vec![("unowned", 2), ("folds", 6), ("global", 0)],
        ));
        let l = lines(&report(&i));
        let want = "OK   anchors: src/a.rs: unowned 2, folds 6, global 0".to_string();
        assert!(l.contains(&want), "{want} in {l:?}");
    }

    #[test]
    fn report_covers_every_check_and_all_ok_reads_clean() {
        let rows = report(&sample());
        // profile, 4 term caps, the input reader, grammar, buffers, trace, journal, config, scheduler, pool,
        // tasks = 14 rows.
        assert_eq!(rows.len(), 14);
        assert!(rows[..9].iter().all(|r| r.status == Status::Ok));
        assert_eq!(rows[5].label, "term: input-reader");
        assert_eq!(rows[9].status, Status::Absent, "a headless session");
        assert_eq!(rows[10].label, "config");
        assert_eq!(rows[10].status, Status::Ok);
        assert_eq!(
            summary_line(&rows),
            "checkhealth: 13 ok, 1 issue(s) — recovery journal n/a"
        );
    }

    /// The config row (`config-model.md` Observability): `ok`, else safe mode or degraded is a WARN.
    #[test]
    fn the_config_row_reports_safe_mode() {
        let mut i = sample();
        i.config = Some("safe-mode (--safe-mode)".into());
        let l = lines(&report(&i));
        assert!(
            l.contains(&"WARN config: safe-mode (--safe-mode)".to_string()),
            "{l:?}"
        );
        assert!(l.last().unwrap().contains("config WARN"));
    }

    #[test]
    fn warnings_and_absent_surface_in_the_summary() {
        let mut i = sample();
        i.sgr_mouse = false; // -> WARN
        i.file_ext = Some("xyz".into());
        i.grammar_ok = false; // -> Absent
        let rows = report(&i);
        let s = summary_line(&rows);
        assert!(s.starts_with("checkhealth: 11 ok, 3 issue(s)"), "{s}");
        assert!(s.contains("term: sgr-mouse WARN"), "{s}");
        assert!(s.contains("syntax grammar n/a"), "{s}");
    }

    #[test]
    fn no_extension_reports_grammar_absent() {
        let mut i = sample();
        i.file_ext = None;
        let rows = report(&i);
        let g = rows.iter().find(|r| r.label == "syntax grammar").unwrap();
        assert_eq!(g.status, Status::Absent);
        assert_eq!(g.detail, "buffer has no file extension");
    }

    /// RFC-0023 §8 (#938): each file buffer's journal path, size, last sync age and failures.
    #[test]
    fn journal_rows_report_each_buffer() {
        use crate::persist::journal::Health;
        use std::path::PathBuf;
        use std::time::Duration;
        let h = |size, failing: Option<&str>, failures| Health {
            journal: PathBuf::from("/s/f.txt.0123456789abcdef.rj"),
            size,
            unsynced: false,
            synced_ago: Some(Duration::from_secs(3)),
            failures,
            failing: failing.map(str::to_string),
        };
        let mut i = sample();
        i.journaling = Journaling::On {
            dir: "/s".into(),
            archive: crate::persist::retention::ArchiveStats {
                count: 3,
                bytes: 4096,
                last_sweep_ms: None,
            },
            buffers: vec![
                JournalInput {
                    file: "f.txt".into(),
                    modified: true,
                    health: Some(h(120, None, 1)),
                },
                JournalInput {
                    file: "g.txt".into(),
                    modified: true,
                    health: Some(h(0, Some("Permission denied (os error 13)"), 2)),
                },
                JournalInput {
                    file: "h.txt".into(),
                    modified: false,
                    health: Some(h(0, None, 0)),
                },
            ],
        };
        let l = lines(&report(&i));
        assert_eq!(l[9], "OK   recovery journal: in /s");
        assert_eq!(
            l[10],
            "OK   journal archive: 3 files, 4096 bytes, not swept yet"
        );
        assert_eq!(
            l[11],
            "OK   journal: f.txt: 120 bytes, synced 3s ago, 1 failed write, /s/f.txt.0123456789abcdef.rj"
        );
        assert_eq!(
            l[12],
            "WARN journal: g.txt: last write failed: Permission denied (os error 13), 2 failed \
             writes, /s/f.txt.0123456789abcdef.rj"
        );
        assert_eq!(l[13], "OK   journal: h.txt: clean, no journal");
        assert_eq!(
            l.last().unwrap(),
            "checkhealth: 17 ok, 1 issue(s) — journal: g.txt WARN"
        );
        i.journaling = Journaling::NoStateDir;
        assert!(summary_line(&report(&i)).contains("recovery journal WARN"));
    }

    fn env_report(received: &[&str], held_back: &[&str]) -> crate::child::env::EnvReport {
        crate::child::env::EnvReport {
            received: received.iter().map(|s| (*s).to_string()).collect(),
            held_back: held_back.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn a_server_with_credential_names_warns_until_the_user_decides() {
        let mut i = sample();
        i.lsp_env = vec![
            (
                "rust".into(),
                env_report(&["GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY"], &[]),
            ),
            ("c".into(), env_report(&[], &[])),
        ];
        let rows = report(&i);
        let ra = rows.iter().find(|r| r.label == "lsp env: rust").unwrap();
        assert_eq!(ra.status, Status::Warn);
        assert!(ra.detail.contains(
            "received 2 credential-shaped variables: GITHUB_TOKEN, AWS_SECRET_ACCESS_KEY"
        ));
        let c = rows.iter().find(|r| r.label == "lsp env: c").unwrap();
        assert_eq!(c.status, Status::Ok);
        assert_eq!(c.detail, "no credential-shaped variables");
        i.lsp_env_acknowledged = true;
        let rows = report(&i);
        let ra = rows.iter().find(|r| r.label == "lsp env: rust").unwrap();
        assert_eq!(ra.status, Status::Ok);
        assert!(!ra.detail.contains("hold them back"));
    }

    #[test]
    fn held_back_names_are_listed() {
        let mut i = sample();
        i.lsp_env = vec![("rust".into(), env_report(&[], &["RUSE_TEST_TOKEN"]))];
        let rows = report(&i);
        let ra = rows.iter().find(|r| r.label == "lsp env: rust").unwrap();
        assert_eq!(ra.status, Status::Ok);
        assert_eq!(ra.detail, "held back by lsp.env.drop: RUSE_TEST_TOKEN");
    }

    /// RFC-0038 slices 2-3: the scheduler section lists how the loop is woken (the kill-switch is a WARN),
    /// each lane with its policy, bound and queued bytes, the worker pool, and the tasks in flight by kind
    /// with how many ended.
    #[test]
    fn the_scheduler_section_lists_lanes_and_tasks() {
        let mut i = sample();
        i.scheduler = Scheduling {
            wakeup: Wakeup::Wake,
            lanes: vec![
                LaneInput {
                    name: "pty 3 in".into(),
                    policy: "NeverDrop",
                    bound: "64 x 4096 B".into(),
                    queued: None,
                },
                LaneInput {
                    name: "lsp rust-analyzer in".into(),
                    policy: "NeverDrop",
                    bound: "134217728 B".into(),
                    queued: Some(512),
                },
            ],
            tasks: vec![
                "lsp textDocument/hover".into(),
                "lsp textDocument/completion".into(),
                "lsp textDocument/hover".into(),
            ],
            finished: 10,
            cancelled: 1,
            pool: PoolInput {
                started: true,
                in_flight: 1,
                stale: 2,
            },
        };
        let l = lines(&report(&i));
        let tail: Vec<&str> = l[l.len() - 6..l.len() - 1]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            tail,
            [
                "OK   scheduler: woken by its lanes, 8 ms ingest budget per pass",
                "OK   lane: pty 3 in: NeverDrop, bound 64 x 4096 B",
                "OK   lane: lsp rust-analyzer in: NeverDrop, bound 134217728 B, 512 B queued",
                "OK   pool: 1 worker, 1 job(s) in flight; 2 result(s) dropped as stale",
                "OK   tasks: 3 running (lsp textDocument/hover x2, lsp textDocument/completion x1); \
                 10 done, 1 cancelled",
            ]
        );
        i.scheduler = Scheduling {
            wakeup: Wakeup::KillSwitch,
            ..Scheduling::default()
        };
        let rows = report(&i);
        let s = rows.iter().find(|r| r.label == "scheduler").unwrap();
        assert_eq!(s.status, Status::Warn);
        let t = rows.iter().find(|r| r.label == "tasks").unwrap();
        assert_eq!(t.detail, "none running; 0 done, 0 cancelled");
        let p = rows.iter().find(|r| r.label == "pool").unwrap();
        assert_eq!(p.detail, "1 worker, not started (no job yet)");
    }

    /// RFC-0045: a folder row per server, and the `RUSE_LSP_ROOT=cwd` row (WARN) only while it is set.
    #[test]
    fn lsp_folder_rows_and_the_root_kill_switch() {
        let mut i = sample();
        i.lsp_folders = vec![LspFolders {
            server: "rust-analyzer".into(),
            folders: vec![".".into(), "services/api".into(), "~/lib".into()],
            changes: Some(true),
        }];
        let rows = report(&i);
        let r = rows
            .iter()
            .find(|r| r.label == "lsp folders: rust-analyzer")
            .expect("a folder row");
        assert_eq!(r.status, Status::Ok);
        assert_eq!(r.detail, "., services/api, ~/lib; takes folder changes");
        assert!(
            rows.iter().all(|r| r.label != "lsp root"),
            "not set: no row"
        );
        i.lsp_folders[0].changes = Some(false);
        i.lsp_root_switch = true;
        let rows = report(&i);
        let r = rows.iter().find(|r| r.label == "lsp root").expect("named");
        assert_eq!(r.status, Status::Warn);
        assert!(r.detail.starts_with("RUSE_LSP_ROOT=cwd"), "{}", r.detail);
        let r = rows
            .iter()
            .find(|r| r.label == "lsp folders: rust-analyzer")
            .expect("a folder row");
        assert!(r
            .detail
            .ends_with("does not take folder changes: no folder is added after start"));
    }

    /// RFC-0044 § Observability: one row per server with its sync kind and counters; while sync is
    /// incremental it names the kill-switch, and while the kill-switch is set it is `WARN`.
    #[test]
    fn lsp_sync_rows_name_the_kill_switch() {
        use crate::lsp::sync::{Reason, SyncKind, SyncStats};
        let mut stats = SyncStats {
            ranged: 40,
            ranged_bytes: 9000,
            ..SyncStats::default()
        };
        stats.full[Reason::NoSent.index()] = 1;
        stats.full[Reason::Heal.index()] = 2;
        let mut i = sample();
        i.lsp_sync = vec![LspSync {
            server: "rust-analyzer".into(),
            kind: SyncKind::Incremental,
            kill_switch: false,
            stats,
            built: (3, 1000),
            pinned: 0,
        }];
        let rows = report(&i);
        let r = rows
            .iter()
            .find(|r| r.label == "lsp sync: rust-analyzer")
            .unwrap();
        assert_eq!(r.status, Status::Ok);
        assert_eq!(
            r.detail,
            "incremental (RUSE_LSP_SYNC=full sends the whole text instead); 40 ranged, 3 full \
             (no_sent 1, heal 2); 3 full texts built off the loop; 10000 B sent; 0 B pinned"
        );
        i.lsp_sync[0].kill_switch = true;
        let rows = report(&i);
        let r = rows
            .iter()
            .find(|r| r.label == "lsp sync: rust-analyzer")
            .unwrap();
        assert_eq!(r.status, Status::Warn);
        assert!(r.detail.starts_with("RUSE_LSP_SYNC=full"), "{}", r.detail);
        i.lsp_sync[0].kill_switch = false;
        i.lsp_sync[0].kind = SyncKind::Full;
        let rows = report(&i);
        let r = rows
            .iter()
            .find(|r| r.label == "lsp sync: rust-analyzer")
            .unwrap();
        assert!(
            r.detail
                .starts_with("whole text (the server announces full)"),
            "{}",
            r.detail
        );
    }
}
