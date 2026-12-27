---
doc: rfc-evidence
project: ruse
title: "RFC-0055 evidence"
summary: >
  The scripts, data and tty recordings behind RFC-0055's measurements (D-098), dated 2026-12-27. Kept as the
  RFC's record and for re-measuring; not maintained and not built by the workspace.
audience: [maintainers, llm-agents]
status: accepted
related:
  - ../../accepted/RFC-0055-terminal-and-os-boundary.md
---

# RFC-0055 evidence

Measured on 2026-12-27; see [RFC-0055 § Evidence](../../accepted/RFC-0055-terminal-and-os-boundary.md#evidence-and-re-measuring)
for what each figure is and how it is re-measured. Run every script from this folder.

| File | What it is |
| --- | --- |
| `classify.py` | the classification table and its totals. With no argument it prints the totals; given the raw issue list (`gh issue list --state closed --search 'fix in:title' --limit 1000 --json number,title,body,closedAt`) it also checks every row's number and title. `--table` prints the Markdown table. |
| `classification.md` | `classify.py`'s output, with the table |
| `select_issues.py` | the keyword selection: `python3 -I select_issues.py <raw> <out.json>` (it keeps the first 1500 characters of each body; the committed `candidates.json` has them removed) |
| `found_by.py` | how each issue was found, by keywords in its body (crude): `python3 -I found_by.py <raw> classify.py` |
| `leak_census.py` | the per-file platform conditionals and OS calls (§ 3): `python3 -I leak_census.py <repo>` |
| `cfg_reasons.py` | why each `cfg` exists (heuristic): `python3 -I cfg_reasons.py <repo>/apps/tui/src` |
| `platform_callers.py` | the upper modules that name `platform::`: `python3 -I platform_callers.py <repo>/apps/tui/src` |
| `dump_tty.py`, `probe_tmux_extkeys.sh` | the tmux recorder: `sh probe_tmux_extkeys.sh recordings` |
| `candidates.json` | the 112 issues the keyword selection found (number, title, scope, why); the issue bodies are left out |
| `recordings/*.rec` | tty recordings from tmux 3.8a on macOS: one `read(2)` per line, `<ms> <hex>`. `tmux-xterm.rec` is tmux's `extended-keys-format xterm`, `tmux-csi-u.rec` its `csi-u`, and `tmux-partial.rec` an escape split across reads. The keys, in order: C-h C-i C-S-a M-x BTab C-Enter (`tmux-partial.rec`: `A`, `ESC [` held, `x y z`). |
| `replay/recordings.rs.txt` | the replay probe: each recording through crossterm 0.29's loop and through ruse's `Decoder`. Named `.rs.txt` so it is not Rust source in this tree (`spec/change-kinds.yaml`). |
| `replay/run_when_quiet.sh` | runs the probe in a scratch worktree once the load is below 8 |
| `replay/results.txt` | the probe's output on 2026-12-27 (§ 5 of the RFC) |
| `dyn_vs_static.rs.txt`, `run_dvs_when_quiet.sh` | a plain, a generic and a `dyn` call beside one `poll(2)`; not yet run under a valid load (§ 6 is [reasoned]) |
