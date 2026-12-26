//! The Ex commands that only show state (#1500): `:checkhealth`, `:inspect config`, and the
//! `:marks`, `:diagnostics` and `:registers` pickers.

use crate::app::session::disk_watch::journal_health;
// The pickers come through the session's own imports; this module is their only user.
use crate::app::health;
use crate::app::session::{diag_picker, marks_picker, register_picker, Editing, Session};
use crate::ui::overlay::Overlay;

/// How often the `cache.stats` events are logged at most.
const CACHE_LOG_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

impl Session {
    /// `:ls` / `:buffers` / `:files`: one row per buffer in nvim's columns, below the typed command line
    /// (RFC-0027 §3).
    pub(in crate::app::session) fn ex_buffers(&mut self) {
        let Session { ed, terminals, .. } = self;
        let rows = crate::app::dispatch::buffer_list_rows(&ed.ws, &ed.files, |id| {
            terminals
                .get(&id)
                .map(crate::vterm::buffer::Terminal::is_running)
        });
        ed.status.output(rows);
    }

    /// `:checkhealth` (F-030): gather the frontend snapshot (guard/profile/highlighter) and render
    /// the report's one-line summary into status.
    pub(in crate::app::session) fn ex_checkhealth(&mut self) {
        let caches = self.cache_report();
        let Session {
            ed:
                Editing {
                    ws,
                    files,
                    recorded,
                    status,
                    ..
                },
            highlighters,
            profile_name,
            emacs_profile,
            term,
            config,
            rescue,
            journals,
            journal_writers,
            lsp,
            sched,
            ..
        } = self;
        let (lsp_env, lsp_env_acknowledged) = lsp.env_health();
        let scheduler = scheduling(sched, lsp);
        let inputs = health::HealthInputs {
            profile: profile_name,
            caret: if *emacs_profile {
                "between-char"
            } else {
                "on-char"
            },
            sgr_mouse: term.sgr_mouse,
            sync_output: term.sync_output,
            bracketed_paste: term.bracketed_paste,
            focus_events: term.focus_events,
            input_reader: crate::platform::terminal::events::input_source(),
            file_ext: files
                .get(&ws.focused_buffer())
                .and_then(|bf| bf.path.extension())
                .map(|e| e.to_string_lossy().into_owned()),
            grammar_ok: highlighters.contains_key(&ws.focused_buffer()),
            buffers: ws.window_count(),
            trace_commands: recorded.len(),
            journaling: journal_health(*rescue, *journals, files, ws, journal_writers),
            config: crate::config::health_issue(config),
            lsp_env,
            lsp_env_acknowledged,
            lsp_sync: lsp.sync_health(),
            lsp_folders: lsp.folder_health(),
            lsp_servers: lsp.server_health(std::time::Instant::now()),
            lsp_root_switch: lsp.root_switch(),
            caches,
            freshness: lsp.freshness_report(),
            scheduler,
            anchors: Some((
                ws.buffer_name(ws.focused_buffer())
                    .unwrap_or("[No Name]")
                    .to_string(),
                crate::ui::window::anchor_ns::ALL
                    .iter()
                    .map(|&(name, ns)| (name, ws.focused().doc.anchor_count_in(ns)))
                    .collect(),
            )),
        };
        // Every check's line in the listing, the summary on the status line (RFC-0023 §8).
        status.output(health::lines(&health::report(&inputs)));
    }

    /// Every cache's stats by its fixed name, in inventory order (RFC-0039 R3, query-and-snapshot.md §8):
    /// the highlighters (C1), the painter's search spans (C2, as of its last paint), the line indexes
    /// (L1 through C3), the indent folds (C4), the painter's image files (C5) and the diagnostics (C6).
    pub(crate) fn cache_report(&self) -> crate::observe::cache::Report {
        use crate::observe::cache::{vec_bytes, CacheStats};
        let painter = |name: &str| {
            self.painter_caches
                .iter()
                .find(|(n, _)| *n == name)
                .map_or_else(CacheStats::default, |(_, s)| *s)
        };
        let mut lines = self.line_idx.stats();
        lines.add(self.pane_idx.stats());
        let folds = CacheStats {
            entries: self.fold_rev.len(),
            bytes: self
                .fold_rev
                .keys()
                .filter_map(|v| self.folds.get(v))
                .map(vec_bytes)
                .sum(),
            counts: self.fold_counts,
        };
        vec![
            (
                "highlight",
                CacheStats::sum(self.highlighters.values().map(|h| h.stats())),
            ),
            ("search", painter("search")),
            ("line_index", lines),
            ("indent_folds", folds),
            ("image_files", painter("image_files")),
            ("lsp_diagnostics", self.lsp.diagnostics_stats()),
        ]
    }

    /// Log every cache's stats as `cache.stats` events, at most once a minute (RFC-0039 R3): called after
    /// each paint, with the painter's caches as of that paint.
    pub(crate) fn log_caches(&mut self, painter: crate::observe::cache::Report) {
        self.painter_caches = painter;
        let now = std::time::Instant::now();
        if self
            .caches_logged
            .is_some_and(|t| now.duration_since(t) < CACHE_LOG_EVERY)
        {
            return;
        }
        self.caches_logged = Some(now);
        for (name, s) in self.cache_report() {
            crate::observe::log::cache_stats(name, &s);
        }
    }

    /// `:inspect config [key]` (CFG-PROV-001): the layers, their state, every value a layer set
    /// with its source, and the diagnostics; or one key's layer stack.
    pub(in crate::app::session) fn ex_inspect_config(&mut self, key: Option<String>) {
        let Session {
            config,
            ed: Editing { status, .. },
            ..
        } = self;
        let rows = match key.as_deref() {
            None => Some(crate::config::inspect_all(config)),
            Some(k) => crate::config::inspect_key(config, k),
        };
        match rows {
            Some(rows) => status.output(rows),
            None => {
                status.error(format!("unknown config key: {}", key.unwrap_or_default()));
            }
        }
    }

    /// `:marks` (F-003): open a picker over the set marks; Enter jumps to the selected one.
    pub(in crate::app::session) fn ex_marks(&mut self) {
        let Session {
            ed: Editing { ws, status, .. },
            overlay,
            ..
        } = self;
        let snapshot = ws.marks_snapshot();
        if snapshot.is_empty() {
            status.echo("no marks set");
        } else {
            status.echo(format!("{} mark(s)", snapshot.len()));
            *overlay = Some(Overlay::Marks(marks_picker::open(
                snapshot.into_iter().map(|(c, p)| (c, p.0)).collect(),
                ws.focused().doc.bytes(),
            )));
        }
    }

    /// `:diagnostics` (F-014): open a picker over the focused buffer's already-collected
    /// diagnostics (no server round-trip); Enter jumps to the selected one.
    pub(in crate::app::session) fn ex_diagnostics(&mut self) {
        let Session {
            ed: Editing { ws, status, .. },
            overlay,
            lsp,
            ..
        } = self;
        lsp.follow_diagnostics(ws);
        let snapshot = ws.focused().doc.bytes();
        let diags = lsp.diagnostics_for(ws.focused_buffer());
        if diags.is_empty() {
            status.echo("no diagnostics");
        } else {
            status.echo(format!("{} diagnostic(s)", diags.len()));
            *overlay = Some(Overlay::Diagnostics(diag_picker::open(diags, snapshot)));
        }
    }

    /// `:registers` (F-029): open a view-only picker over the non-empty registers, so a
    /// recorded macro (`"a`) or a yank is inspectable.
    pub(in crate::app::session) fn ex_registers(&mut self) {
        let Session {
            ed: Editing { ws, status, .. },
            overlay,
            ..
        } = self;
        let snapshot = ws.register_snapshot();
        if snapshot.is_empty() {
            status.echo("no registers set");
        } else {
            status.echo(format!("{} register(s)", snapshot.len()));
            *overlay = Some(Overlay::Registers(register_picker::open(snapshot)));
        }
    }
}

/// `:checkhealth`'s scheduler section (RFC-0038 slices 2-3): how the loop is woken, each lane with the
/// bytes queued in it where the lane counts them (a language server's), the worker pool, and the tasks in
/// flight (LSP requests and pool jobs).
fn scheduling(
    sched: &crate::sched::Scheduler,
    lsp: &crate::app::lsp_coordinator::LspCoordinator,
) -> health::Scheduling {
    use crate::sched::{Dir, LaneKey, Mode};
    let wakeup = match sched.mode() {
        Mode::Wake => health::Wakeup::Wake,
        Mode::Tick if cfg!(unix) => health::Wakeup::KillSwitch,
        Mode::Tick => health::Wakeup::NoWaker,
    };
    let lanes = sched
        .lanes()
        .iter()
        .map(|l| {
            let queued = match l.key {
                LaneKey::Lsp(server) => lsp.queued(server).map(|(inq, outq)| match l.dir {
                    Dir::Ingest => inq,
                    Dir::Egress => outq,
                }),
                LaneKey::Pty(_) => None,
            };
            health::LaneInput {
                name: format!("{} {}", l.key, l.dir.name()),
                policy: l.policy.name(),
                bound: l.bound.to_string(),
                queued,
            }
        })
        .collect();
    // The LSP requests (the coordinator's records) and the pool's jobs (the scheduler's), oldest first
    // within each.
    let (lsp_done, lsp_cancelled) = lsp.tasks().ended();
    let (pool_done, pool_cancelled) = sched.tasks().ended();
    let (started, in_flight, stale) = sched.pool_stats();
    health::Scheduling {
        wakeup,
        lanes,
        tasks: lsp
            .tasks()
            .running()
            .chain(sched.tasks().running())
            .map(|t| t.kind.label())
            .collect(),
        finished: lsp_done + pool_done,
        cancelled: lsp_cancelled + pool_cancelled,
        pool: health::PoolInput {
            started: started > 0,
            in_flight,
            stale,
        },
    }
}
