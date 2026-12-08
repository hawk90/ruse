//! `:s` and its repeats `:&`/`:&&`/bare `:s`/`&`/`g&` (#1500). [`Session::ex_substitute`] resolves
//! the range, the flags `&` keeps and the last-substitute and last-search state; every repeat goes
//! through [`Session::ex_repeat_substitute`]. Each `:s` then ends one of three ways, each its own
//! method: the `n` count, the `c` confirm loop, or the edit itself.

use ruse_core::{SubFlags, SubRange};

use crate::app::dispatch::{run_ex, sub_outcome, substitute_cmd};
use crate::app::messages::Msg;
// `match_count_message` comes through the session's own imports; this module is its only user.
use crate::app::session::{match_count_message, Editing, Session};
use crate::input::{Ex, PrintFlags};
use crate::ui::prompts::Confirm;

/// The flags of a `:s` that are not matching flags ([`SubFlags`]): how the `:s` ends and what it says.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(in crate::app::session) struct SubEnding {
    /// `c`: ask for each match.
    confirm: bool,
    /// `n`: count the matches, edit nothing.
    count_only: bool,
    /// `e`: no `E486` when nothing matches.
    quiet: bool,
    /// `p`, `#` or `l`: show the last substituted line.
    print: Option<PrintFlags>,
}

/// The last `:s`, kept so `&`, `:&&` and `g&` can repeat it (F-009). Like nvim's static `subflags` in
/// `do_sub`, it holds EVERY flag (#1648): a `:s///c` repeated with `:&&` asks again, a `:s///n` counts
/// again. A `:s` without the `&` flag, `:&` and a bare `:s` reset the flags they do not give.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::app::session) struct LastSubstitute {
    pub(in crate::app::session) pattern: String,
    replacement: String,
    flags: SubFlags,
    ending: SubEnding,
}

/// A `:s` as [`Session::ex_substitute`] or a repeat resolved it (range, pattern, flags), for the method
/// that ends it.
struct SubRun {
    range: SubRange,
    pattern: String,
    replacement: String,
    flags: SubFlags,
    ending: SubEnding,
}

/// The flags a `:s` runs with: those `given`, or (`keep`, the `&` flag) the stored ones changed by
/// those given, as nvim's `do_sub` does: `g`, `c` and `e` toggle, `n`, `p`, `#` and `l` add, `i`/`I`
/// replace.
fn resolve_flags(
    keep: bool,
    given_flags: SubFlags,
    given: SubEnding,
    stored: Option<&LastSubstitute>,
) -> (SubFlags, SubEnding) {
    let (flags, mut ending) = match stored.filter(|_| keep) {
        Some(last) => {
            let (f, e) = (last.flags, last.ending);
            let print = match (e.print, given.print) {
                (Some(a), Some(b)) => Some(PrintFlags {
                    number: a.number || b.number,
                    list: a.list || b.list,
                }),
                (a, b) => a.or(b),
            };
            (
                SubFlags {
                    global: f.global != given_flags.global,
                    ignore_case: given_flags.ignore_case.or(f.ignore_case),
                },
                SubEnding {
                    confirm: e.confirm != given.confirm,
                    count_only: e.count_only || given.count_only,
                    quiet: e.quiet != given.quiet,
                    print,
                },
            )
        }
        None => (given_flags, given),
    };
    // `n` reports only, so it never asks (and nvim stores it that way).
    if ending.count_only {
        ending.confirm = false;
    }
    (flags, ending)
}

impl Session {
    /// Bare `:s` / `:s {flags}` / `:&` / `:&&`, and `&` and `g&` — repeat the last `:s` against the
    /// frontend's substitute history (the core keeps none). `flags = None` (`:&&`, `&`, `g&`) KEEPS
    /// every stored flag, `c` and `n` included (#1648); `flags = Some(f)` REPLACES them, in the record
    /// too (bare `:s`/`:&` = default flags, `:s g` = the given flags). Verified vs nvim v0.12.6.
    pub(in crate::app::session) fn ex_repeat_substitute(
        &mut self,
        range: SubRange,
        flags: Option<SubFlags>,
    ) {
        let Some(last) = self.last_substitute.as_mut() else {
            self.ed
                .status
                .error("E33: No previous substitute regular expression");
            return;
        };
        if let Some(f) = flags {
            last.flags = f;
            last.ending = SubEnding::default();
        }
        let run = SubRun {
            range,
            pattern: last.pattern.clone(),
            replacement: last.replacement.clone(),
            flags: last.flags,
            ending: last.ending,
        };
        self.end_substitute(&run);
    }

    /// `g&`: nvim's `:%s//~/&` (#1942). The pattern is the last SEARCH pattern, not the last `:s` one:
    /// after `:s/a/X/` and `/c`, `g&` replaces `c`. It keeps the previous replacement and every stored
    /// flag, and becomes the substitute pattern a later `&` repeats. With no `:s` before, the
    /// replacement is empty (`~` of nothing) and the flags are the defaults; with no search, `E35`.
    pub(in crate::app::session) fn repeat_substitute_last_search(&mut self) {
        let Some(pattern) = self.engine.last_search().map(str::to_owned) else {
            self.ed.status.error(super::super::E35);
            return;
        };
        let last = self.last_substitute.get_or_insert_with(|| LastSubstitute {
            pattern: String::new(),
            replacement: String::new(),
            flags: SubFlags::default(),
            ending: SubEnding::default(),
        });
        last.pattern = pattern;
        self.ex_repeat_substitute(SubRange::WholeFile, None);
    }

    /// `{count}&`: repeat the last `:s` on the cursor's line and the `count - 1` after it, KEEPING its
    /// flags. nvim's default mapping is `nnoremap & :&&<CR>` (`:help &-default`), so `{count}&` is
    /// `:.,.+{count-1}&&` and `j&` after `:s/a/b/g` replaces every match. A range past the last line is
    /// E16, as there. The typed key and the `RepeatSubstituteLine` command both come here.
    pub(in crate::app::session) fn repeat_substitute_lines(&mut self, count: usize) {
        let ws = &self.ed.ws;
        let bytes = ws.focused().doc.bytes();
        let first = ruse_core::pos::line_of(bytes, ws.focused().view.cursor()) + 1;
        let lines = bytes.split(|b| *b == b'\n').count() - usize::from(bytes.ends_with(b"\n"));
        let last = first + count.max(1) - 1;
        if self.last_substitute.is_some() && last > lines.max(1) {
            self.ed.status.error("E16: Invalid range");
            return;
        }
        self.ex_repeat_substitute(SubRange::Lines(first, last), None);
    }

    /// `:[range]s/pat/rep/flags` (F-009 #2). An empty pattern reuses the last search (`/`/`*`), as
    /// Vim does, and a non-empty one is remembered so `&` can repeat it. It also becomes the last
    /// search pattern (Vim's `save_re_pat`): `n` finds it next, and `:g//` or `:s//` reuse it.
    pub(in crate::app::session) fn ex_substitute(&mut self, mut ex: Ex) {
        let Session {
            ed: Editing { ws, status, .. },
            engine,
            search_hl,
            last_substitute,
            ..
        } = self;
        if let Err(msg) = crate::input::reuse_last_search(&mut ex, engine.last_search()) {
            status.error(msg.to_string());
            return;
        }
        let Ex::Substitute(mut spec) = ex else {
            unreachable!("bound by the arm's pattern")
        };
        // A count after the flags acts on that many lines from the range's last one (#1104).
        if let Some(n) = spec.count {
            let line2 = crate::app::dispatch::resolve_normal_range(ws, spec.range).1;
            let total = crate::app::dispatch::line_count(ws.focused().doc.bytes());
            spec.range = ruse_core::SubRange::Lines(line2, line2.saturating_add(n - 1).min(total));
        }
        // `&` starts from the previous substitute's flags; those given here change them.
        let given_flags = SubFlags {
            global: spec.global,
            ignore_case: spec.ignore_case,
        };
        let given = SubEnding {
            confirm: spec.confirm,
            count_only: spec.count_only,
            quiet: spec.quiet,
            print: spec.print,
        };
        let (flags, ending) = resolve_flags(
            spec.keep_flags,
            given_flags,
            given,
            last_substitute.as_ref(),
        );
        if !spec.pattern.is_empty() {
            *last_substitute = Some(LastSubstitute {
                pattern: spec.pattern.clone(),
                replacement: spec.replacement.clone(),
                flags,
                ending,
            });
            engine.set_last_search_pattern(spec.pattern.clone());
            *search_hl = Some(spec.pattern.clone());
        }
        let run = SubRun {
            range: spec.range,
            pattern: spec.pattern,
            replacement: spec.replacement,
            flags,
            ending,
        };
        self.end_substitute(&run);
    }

    /// End a resolved `:s` the way its flags say: the `n` count, the `c` loop, or the edit.
    fn end_substitute(&mut self, run: &SubRun) {
        if run.ending.count_only {
            self.substitute_count_only(run);
        } else if run.ending.confirm {
            self.substitute_confirm(run);
        } else {
            self.substitute_apply(run);
        }
    }

    /// `:s///n`: REPORT ONLY — count the matches and echo the tally, editing nothing (Vim `:s///n`).
    /// Overrides `c` (like Vim). `substitute_count` borrows `&`, so no edit / undo / cursor move.
    fn substitute_count_only(&mut self, run: &SubRun) {
        let Session {
            ed: Editing { ws, status, .. },
            global_busy,
            ..
        } = self;
        status.give(
            match ws.substitute_count(run.range, &run.pattern, run.flags) {
                Ok(out) if out.replacements == 0 && (run.ending.quiet || *global_busy) => {
                    Msg::echo("")
                }
                Ok(out) if out.replacements == 0 => {
                    Msg::error(format!("E486: Pattern not found: {}", run.pattern))
                }
                Ok(out) => Msg::info(match_count_message(out.replacements, out.lines)),
                Err(e) => Msg::error(crate::app::dispatch::invalid_command_msg(&e)),
            },
        );
    }

    /// `:s///c`: compute the matches and hand control to the interactive confirm loop (F-009 #2).
    fn substitute_confirm(&mut self, run: &SubRun) {
        let Session {
            ed: Editing { ws, status, .. },
            confirm,
            global_busy,
            ..
        } = self;
        match ws.substitute_preview(run.range, &run.pattern, &run.replacement, run.flags) {
            Ok(subs) if subs.is_empty() && (run.ending.quiet || *global_busy) => {
                status.give(Msg::echo(""));
            }
            Ok(subs) if subs.is_empty() => {
                status.error(format!("E486: Pattern not found: {}", run.pattern));
            }
            Ok(subs) => {
                // The confirm loop records the resolved `:s` with the answers when it ends;
                // that pushes the jump from where the cursor is now (nvim's `do_sub`, #1119).
                let ex = substitute_cmd(
                    ws,
                    run.range,
                    &run.pattern,
                    &run.replacement,
                    run.flags,
                    Some(Vec::new()),
                );
                let from = ws.focused().view.cursor().0;
                let mut c = Confirm::new(subs, ex, from);
                // Inside a `:g` the loop ends the `:g` (#1978 is the resume), so no rest may run after it.
                c.in_global = *global_busy;
                *confirm = Some(c);
            }
            Err(e) => status.error(crate::app::dispatch::invalid_command_msg(&e)),
        }
    }

    /// A plain `:s`: the edit, and its report (or the substituted line under `p`/`#`/`l`).
    fn substitute_apply(&mut self, run: &SubRun) {
        let Session {
            ed:
                Editing {
                    ws,
                    recorded,
                    status,
                    ..
                },
            ui_opts,
            global_busy,
            ..
        } = self;
        // Recorded resolved (RFC-0020); a `:s` that matched is a jump (#940).
        let ex = substitute_cmd(
            ws,
            run.range,
            &run.pattern,
            &run.replacement,
            run.flags,
            None,
        );
        status.give(match sub_outcome(run_ex(ex, ws, recorded)) {
            // Nor inside a `:g`, which says nothing for the lines `:s` misses (Vim's `do_sub`).
            Ok(out) if out.lines == 0 && (run.ending.quiet || *global_busy) => Msg::echo(""),
            Ok(out) if out.lines == 0 => {
                Msg::error(format!("E486: Pattern not found: {}", run.pattern))
            }
            // A `:s/\n//` join on the last line: nothing to join, not an error.
            Ok(out) if out.replacements == 0 => Msg::echo(""),
            Ok(out) => match run.ending.print {
                // `p`/`#`/`l`: show the last substituted line, where the cursor is.
                Some(pflags) => {
                    let pane = ws.focused();
                    let b = pane.doc.bytes();
                    let line = ruse_core::pos::line_of(b, pane.view.cursor()) + 1;
                    let uhex = ui_opts.display.uhex();
                    let ts = pane.view.tabs();
                    crate::app::ex_print::rows(b, line, line, pflags, ts, uhex, &|_| true)
                        .pop()
                        .map_or_else(|| Msg::echo(""), Msg::echo)
                }
                None => crate::app::dispatch::substituted_message(&out, ui_opts.report),
            },
            Err(e) => Msg::error(crate::app::dispatch::invalid_command_msg(&e)),
        });
    }
}
