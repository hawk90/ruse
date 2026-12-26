---
doc: rfc
project: ruse
title: "RFC-0053: Run the workspace tests under nextest"
summary: >
  `cargo test --workspace` runs its 129 test binaries one after another, so the suite waits on the slowest
  binaries in turn. Measured on the same warm tree: 343 s against 152-154 s at 6 threads, and 252 s against
  84 s at 12. This RFC runs the workspace tests with cargo-nextest (one process per test, binaries run
  side by side), keeps the 12 doctests as their own `cargo test --doc` step, sets the timeout, leak and
  retry policy, pins nextest in CI and locally, and lists every site the switch changes.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../../spec/DECISIONS.md
  - ../../../spec/verification.yaml
  - ../../../spec/dependencies.yaml
  - ../../../.github/workflows/ci.yml
  - ../../../.github/workflows/fuzz.yml
  - ../../../tools/tests/test_ci_registry.py
  - ../../../apps/tui/tests/support/hygiene.rs
  - RFC-0029-spec-test-links.md
  - ../../operations/testing-and-benchmarks.md
---

# RFC-0053: Run the workspace tests under nextest

- **Status:** accepted — D-096 decided, accepted by the maintainer 2026-12-26 with every recommendation
  (Q1-Q7); Q8, a run from a real terminal, gates slice 2
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-26
- **Decision link:** D-096
- **Issue:** #2791 (v0.2.18); related #2792 (the leaky test), #2786 (`resource_bounds` CPU bound)

<!-- Hard-to-reverse: the runner sets the execution model every test is written against (a process per
     test, not threads in one process), what CI and pre-push require to be installed, and the output the
     verify runner parses. New tests written under process isolation can come to rely on it. -->

<!-- code-blocks: illustrative — the TOML and YAML shown are NOT normative; the canonical home is the
     config files and spec/, per D-038. -->

## Summary

1. **Runner.** The workspace tests run under `cargo nextest run --workspace`: in the `cargo-test` step of
   `spec/verification.yaml` (pre-push), and in CI in `rust`, `rust-macos`, `rust-release` and the
   `deep-properties` job of `fuzz.yml`. `cargo test` stays usable by hand.
2. **Doctests** get their own step, `cargo test --doc --workspace` (1.96 s locally; 12 doctests, 9 of them
   `compile_fail` guards of the document, change-meta and stamp types).
3. **Policy** in a new `.config/nextest.toml`:
   - no retries;
   - no fail-fast;
   - `slow-timeout` 60 s, with a terminate after 6 periods (360 s, past the 60 s hang guards and the longest legitimate wait, 120 s);
   - `leak-timeout` 1 s with `result = "fail"`;
   - no test groups;
   - `nextest-version` required at the CI pin.
4. **Pin.** CI installs `cargo-nextest@0.9.152` through the `taiki-e/install-action` SHA already used for
   cargo-deny. Its manifest carries the SHA-256 of every asset. Without nextest, local verify fails
   loudly, as it does for a missing cargo-deny. It does not fall back to `cargo test`.
5. **What the decision rests on.** The local gain, the per-test hang and leak reports, and the CI gain are
   measured. CI run 51910014558 ran cargo test and nextest on the same runners. At 2× the cores nextest
   took 162 s against 361 s on Linux debug, 83 s against 213 s on Linux release, and 257 s against 503 s
   on macOS. So CI runs at **2× the cores** per job (§ Performance impact).
   **Prerequisite:** the switch is blocked on #2786, fixed at its root. One CPU-bound test fails under
   nextest on Linux debug at both `-j` values (R3), and no test group, retry or skip stands in for that
   fix. Rollback is a few lines and stays cheap only while a `cargo test` job keeps the
   in-process model exercised, or until tests start to rely on isolation (§ Rollback).
6. **Not in scope:** JUnit output. It is one config line, but nothing reads it yet. It becomes cheap here,
   which is RFC-0029's reopen trigger for its option 3C. Merging the integration-test binaries (option c)
   is also not in scope.

## Motivation / Problem

### What `cargo test --workspace` gives us today

- **One process per test binary, its tests on threads.** 129 binaries: 126 integration-test files (115 in
  `apps/tui/tests`, 11 in `crates/core/tests`), the two lib unit-test binaries and the `ruse` bin. Tests in
  one binary share process state: statics, signal dispositions, the child reaper, the cwd and the
  environment. The suite is written for that. Locks serialise the tests that touch process-wide state
  (`recover::STORE_TEST`, `child::signals::with_usr2_ignored_and_usr1_blocked`'s `LOCK`, the `ptsname`
  mutexes in `pty.rs` and `tests/support/mod.rs`). The tests that count fds, threads or children re-run
  themselves in a fresh copy of the binary (`--exact … --test-threads=1`: `pty/lifecycle_tests.rs`,
  `supervisor/lifecycle_tests.rs`, `child/spec.rs`, `signals.rs`, `decode/tests/smoke_tests.rs`), because
  the shared process makes their counts unreliable.
- **Doctests**: 12 in `ruse_core` (9 `compile_fail`: 6 in `document::guard`, 2 in `cause::ChangeMeta`,
  1 in `stamped::Stamped`) and 0 in `ruse_tui`. They are type-level guards, so they are not optional.
- **Zero extra tools**, the same command on every platform, and an output format that
  `tools/rusekit/verify/run.py::failure_excerpt` already parses (`---- name stdout ----` blocks on stdout).
- **Concurrency**: `RUST_TEST_THREADS` / `--test-threads` caps the threads inside one binary. Binaries run
  **one after another**.

### Where its time goes

The binaries run in series, so the wall time is the sum of the binary times. Within each binary, the run
waits on that binary's slowest test.

**Local measurements.** Apple M-series, 12 cores, 32 GB, macOS. Warm `ruse-pool-1` at `c1d79246`,
`CARGO_BUILD_JOBS=6`, build up to date before each run. The two runs were one after the other.

| Run | Wall | CPU (user + sys) | Max RSS (one process) | Result |
| --- | --- | --- | --- | --- |
| `cargo test --workspace`, 6 threads (#2791) | 343 s | — | — | pass |
| `cargo nextest run --workspace -j 6` (#2791, two samples) | 154 s, 152 s | — | — | 4534 passed, 6 skipped; 1 leaky, then 0 |
| `RUST_TEST_THREADS=12 cargo test --workspace --no-fail-fast -- --test-threads 12` | **252.1 s** | 218.8 + 29.4 = 248 s | 1.87 GB | 4546 passed (4534 + 12 doctests), 131 result lines |
| `cargo nextest run --workspace -j 12` (leak-timeout 500 ms, `result = "fail"`) | **84.5 s** (summary 83.9 s) | 238.6 + 35.3 = 274 s | 0.72 GB | 4534 passed, 6 skipped, 0 leaky |
| `cargo test --doc --workspace` | 1.96 s | 1.6 + 0.8 s | 0.29 GB | 12 passed |

- **Under cargo test, the per-binary times add up to the wall time.** At 12 threads they sum to 249.8 s of
  the 252.1 s. The slowest binaries are the two lib unit-test binaries: `ruse-tui` (2055 tests) 30.8 s
  and `ruse-core` (1067 tests) 17.0 s.
- **Under nextest, the per-test times sum to 930.7 s.** In 83.9 s that is 11.1 of 12 slots busy on
  average, and the longest single test (`cache_tests::every_cache_equals_a_fresh_computation`, 25.7 s) is
  far from the critical path.
- **The tests mostly wait, they do not compute.** Over the nextest run, CPU averages 3.2 busy cores
  (274 CPU-s / 84.5 s). 279 tests of 1 s or more hold 652 s (70 %) of the test time: PTY round trips,
  deadlines and lifelines. That is why more slots help past the core count, and why cargo test, which
  leaves most of its slots idle while one binary drains, is slow.

**CI measurements.** Run 51812376367 (`main`, 2026-12-25), read with `gh run view --log`:

| Job | Runner | Test build | Test run | Per-binary sum | Slowest binaries | Job vs timeout |
| --- | --- | --- | --- | --- | --- | --- |
| `rust` | ubuntu-24.04 (4 vCPU) | 37.0 s | 307 s (incl. doctests, 1.1 s) | 305.8 s over 132 result lines, 4549 tests (the lines include the 2 doctest lines and the separate `dupfind tests` step's line) | 47.1 s (`ruse-tui` lib, 2054 tests), 20.7 s (`ruse-core` lib) | 7 m 40 s of 20 m |
| `rust-macos` | macos-latest | 88 s | 484 s | 479.9 s | 74.5 s, 31.6 s | **10 m 49 s of 15 m** |
| `rust-release` | ubuntu-24.04 | 175 s | 218 s | 217.2 s | 35.7 s, 14.8 s | 6 m 58 s of 30 m |

In the required `rust` job, the test step (344 s, build included) is 75 % of the job. `rust-macos` has
about 4 minutes of headroom left. Under nextest at 2× its 3 cores, its test run measured 257 s against
503 s for cargo test on the same runner (run 51910014558), which roughly doubles that headroom. #2791 measured the Linux test run at 335 s on another run of the same
day.

### Why `cargo test` was kept until now

RFC-0029 (D-070) weighed nextest for per-test pass evidence and deferred it as "a new tool (nextest) …;
redundant with `cargo test` failing the build" ([RFC-0029 l. 295](RFC-0029-spec-test-links.md)).
The reason was the cost of a new tool against a benefit that the build failure already gave. #2791 adds a
benefit that cargo cannot give: the wall time, plus per-test hang and leak reports. It also names D-070's
reopen trigger ("nextest … is adopted"). The cost side has not changed: one tier-0 tool.

## Guide-level explanation

A contributor runs, as before:

```sh
python3 tools/ruse.py verify --full      # pre-push; its cargo-test step is now nextest, plus cargo-doctest
```

or by hand:

```sh
cargo nextest run --workspace            # every test, one process each, binaries side by side
cargo test --doc --workspace             # the doctests (nextest does not run them)
cargo nextest run -p ruse-tui -E 'binary(pty_e2e)'   # a subset; `cargo test -p … --test …` still works too
```

- **Install once:** `cargo install --locked cargo-nextest --version 0.9.152`, or use the prebuilt
  binary. Without it, `verify` stops with
  `not run cargo-test (missing tool: cargo-nextest) — install it`.
- **Older version:** nextest refuses `.config/nextest.toml`'s `nextest-version` and names the version it
  needs.
- **Thread cap:** nextest reads `NEXTEST_TEST_THREADS` (`-j`). It does not read `RUST_TEST_THREADS`. The
  agent load cap moves to the new variable (§ R7).

A failing test is printed by nextest with its captured stdout and stderr. A hung test is reported as
`SLOW` every 60 s and killed at 360 s, with its name. A test that leaves a child holding its output pipes
fails as `LEAK`.

## Reference-level explanation

### R1. The runner and the doctest step

- `spec/verification.yaml`:
  - `cargo-test` becomes `cmd: [cargo, nextest, run, --workspace]` with `needs: cargo-nextest`;
  - a new step `cargo-doctest` runs `cmd: [cargo, test, --doc, --workspace]` with `needs: cargo` and
    `heavy: true`;
  - both keep `cache_exclude: *not_rust_inputs`.
- CI runs the same two lines, `cargo nextest run --workspace` then `cargo test --doc --workspace`, in `rust`
  and `rust-macos`.
- `rust-release` runs `cargo nextest run --workspace --release` and `cargo test --doc --workspace --release`.
  Both are `ci_only` keys that replace today's `cargo test --workspace --release` key.
- `fuzz.yml` `deep-properties` runs `cargo nextest run --workspace --profile deep`, with no doctest step:
  the doctests hold no proptest.
- **Doctests stay with cargo** because nextest cannot run them (rustdoc builds and runs them itself). The
  cost is measured at 1.96 s locally and 1.1 s on Linux CI. Leaving them out would drop 9 `compile_fail`
  type guards.

### R2. Execution model: a process per test

nextest runs each test as `<binary> --exact <name> --nocapture` in its own process, which leads its own
process group (probed: `getpgrp() == getpid()` under nextest, the shell's group under cargo test).
libtest still runs the test on a thread named after it, not on `main` (probed). That leaves
`thread_cpu_time`-based bounds (`resource_bounds.rs`) reading the test's own thread, as before.

The sites that hold process state, and what changes for each:

| Site | Today (shared process) | Under nextest | Decision |
| --- | --- | --- | --- |
| `recover::STORE` + `STORE_TEST`, `with_usr2_ignored_and_usr1_blocked`'s `LOCK`, `PTSNAME` (`pty.rs`, `tests/support/mod.rs`) | locks serialise tests in one process | each test is alone; the locks are uncontended | keep them: `cargo test` by hand still runs tests in one process |
| `TestDir`'s `SWEPT` (`tests/support/hygiene.rs`: one `sweep_stale` of `/tmp` per process) | once per binary | once per test, a `read_dir` of `/tmp` each (inside the 274 CPU-s measured) | keep. A sweep removes only dirs whose pid is dead, so a sibling test process's dir is never removed |
| `persist::journal::test_state_home` (a static `TestDir` removed by `atexit`) | one state home per binary | one per test | none: stricter isolation; `atexit` runs because the test process returns from `main` (0 `ruse-*` dirs in `/tmp` after both runs) |
| `RUSE_TEST_PID` (`TEST_PID_ENV`) and the `ALIVE` / `UNTIL_ORPHANED` lifelines | the pid of the whole binary: a lifeline child outlives its test until the binary ends | the pid of the one test: a lifeline child ends within one 50 ms nap of its test's end | none: the rule "no test child outlives its test" (#2562, #2610) now holds per test, not per binary |
| self-re-running probes (`--exact … --test-threads=1` over `current_exe()`) | needed for clean fd/thread/child counts | still work (same libtest binary); now a second process per probe | keep. Dropping them would tie those tests to nextest |
| `no_unregistered_threads.rs`, `no_stray_scratch_dirs.rs`, `term_grid_cell_store.rs` | source scans | source scans | unaffected |
| env mutation (`set_var` / `remove_var`) | none in test code (grep: 0 sites) | — | — |
| `parity_compare.rs:859` reads `RUST_TEST_THREADS` for its worker count | only in the `#[ignore]` `parity_generated_corpus_report`, run by `tools/parity/gen_sessions.py` with `cargo test` and `RUST_TEST_THREADS=6` | not in a nextest run (ignored); nextest does not set `RUST_TEST_THREADS` (probed) | unchanged; `gen_sessions.py` keeps `cargo test` |
| the process-wide panic hook: `recover::install_hook_with` (`recover.rs:133`), the hook-order test (`recover.rs:245`) | a test that swaps the global hook affects every test panicking at that moment in the same binary | the swap is the test's own | none: stricter isolation, same meaning |
| `ruse_core::interrupt::set_hook` (`breakcheck.rs:29`, `shell/tests.rs:506`) | thread-local (`HOOK.with`) | thread-local | unaffected: it was already per thread |
| `terminal/guard.rs:282-289` (`ARMED`, `OWNER`, `COOKED`) | one per binary, used by the tests that enter a terminal | one per test | none: no test relies on another's armed restore |
| `signals.rs` statics (`PENDING`, `WAKE_FD`, `EXIT`, `LOOP_WAKE_FD`, `WINCH_FD`, the `Once`s, `CRASH_PREVIOUS`) | installed once per binary | installed once per test that uses them | none: each user installs before use; the signal tests that need a clean process re-run in an `--exact` copy |
| `child/reap.rs:684-690` (`INBOX`, `PENDING`, `HURRY`: the reaper thread), `child/groups.rs:34` (`LIVE`) | one reaper and one group list per binary | one per test | none: the fd/thread/child baseline tests already re-run in a fresh `--exact` copy, because the shared reaper made their counts unreliable |
| `lsp/mod.rs:29-30` (`KEEP`, `KEPT`: detached pump threads kept for a join) | `keep_from_now` in one test keeps every later test's threads in the same binary | per test | none: its only user (`supervisor/lifecycle_tests.rs`) runs in its own `--exact` copy |
| `terminal/events.rs:20` (`SOURCE`), `terminal/tty.rs:22` (`DEV_TTY`) | set once per binary | once per test | none: set before use; see the controlling-terminal row |
| the controlling terminal | tests inherit the caller's foreground process group | each test leads a background process group | **untested from a real terminal.** Every measured run came from an agent shell with no controlling tty. A human's pre-push from a terminal has one. A test that reached `tty::fd()`'s `/dev/tty` fallback (`tty.rs:28`; used by `guard.rs:198`, `events.rs:293`, `input/reader.rs:48`, `capabilities.rs:129`) and called `tcsetattr` or `read` on it would be stopped by SIGTTOU or SIGTTIN until the 360 s kill. By grep, these paths run only inside the editor child under a test's PTY, whose controlling terminal is that PTY, so none is expected. `shell/tests.rs:716` reads `/dev/tty` from a `setsid` child with no controlling terminal, which fails at once (harmless). The scripted LSP fixture's `write_tty` also runs inside a PTY session. One run from a real terminal by the maintainer settles it; it gates slice 2 (Q8) |

None of these sites changes meaning. The baseline guards (fds, threads, children) already re-run in a
fresh `--exact` copy, and `no_unregistered_threads` is a source scan, not a run-time count. The suites
passed in full both ways: nextest twice in #2791 plus once here, cargo test once here. So no test depends
on running in the same process as another, and none fails because of it.

The remaining risk runs the other way: a new test that touches process-wide state without the lock passes
under nextest but would race under a hand-run `cargo test`. Once such tests exist, the in-process model is
no longer exercised and rollback stops being free. The weekly `cargo test --workspace` job (§ Rollback, Q6) keeps it exercised.

### R3. Concurrency across binaries and test groups

- **Concurrency.** cargo test runs at most N threads, all from one binary. nextest runs N tests from any
  binaries, so PTY tests now overlap with the CPU-heavy lib tests (`cache_tests` 25.7 s,
  `a_huge_open_line_indent_level_is_clamped_to_the_ceiling` 16.3 s).
- **The CPU bounds (#2786).** The bounds in `resource_bounds.rs` measure thread CPU time, which waiting
  for a core does not inflate. Overlap still inflates it on CI's 4-vCPU runners: two vCPUs share a physical
  core (SMT) and the cache, so a CPU-heavy test next to another runs slower in CPU time too. nextest raises
  that overlap, because the heavy lib tests now run beside PTY and `resource_bounds` tests.
- **Measured: it does.** In CI run 51910014558,
  `resource_bounds::a_self_invoking_macro_whose_length_divides_the_cap_stops` failed under nextest on
  Linux debug at both `-j 4` and `-j 8`. It took 10.279 s and 10.299 s of thread CPU against its 10 s bound.
  In the same job, cargo test passed it, and it passed under nextest on macOS debug and on Linux release.
  So a debug build's 100,000-key macro run sits right at the bound on the 4-vCPU SMT runner, and nextest's
  extra overlap pushes it over. That answers #2786's open question ("how close is a normal run to the
  cap?"): very close.
- **The fix is #2786's, at its root, and it comes before the switch.** Either the macro path's debug CPU
  cost comes down, or the bound is set from a measured distribution of normal runs. A test group that
  serialises `resource_bounds`, a retry, or a skip would hide a test that is one SMT neighbour away from
  failing under cargo test too. So none of these is used. The switch (slice 2) waits for #2786.
- **No test groups in the switch.** Three full local nextest runs (at 6, 6 and 12 threads) passed with no
  group, and in CI the only failure is #2786's, which is fixed at its root (above).
  A group (`[test-groups.<name>] max-threads = …` plus an `[[profile.default.overrides]]` filter) is added
  only for a test shown to fail when it overlaps another, with that issue named on the group. A group added
  by guess serialises tests and hides the fault it was meant to name.

### R4. Timeouts

```toml
[profile.default]
slow-timeout = { period = "60s", terminate-after = 6 }
```

- **Which waits the 360 s must clear.**
  - The live hang guards wait at most 60 s: `tests/support/mod.rs::HANG_GUARD` and 18 file-local ones.
    Each is a deadline in a wait loop, so it fails first, with its message.
  - The longest legitimate waits are the 120 s escalation graces in `pty/lifecycle_tests.rs:704,708`
    (SIGHUP, then SIGTERM) and the 120 s diagnostics loop in `lsp/client.rs:3058`. 360 s clears them.
  - `resource_bounds.rs`'s 300 s `HANG_GUARD` is checked **after** `h.keys(…)` returns (`measure`,
    l. 63-72). On a true hang it never fires; it only fails a call that came back too late. For that file
    the 360 s kill is the only net.
- **What nextest adds.** It kills the hung test and names it. A test that no guard covers (a deadlock in
  a `Drop`, a blocked join, a hung `h.keys`) ends at 360 s instead of running on.
- **Today, a hung test is named but never killed.** libtest prints "test X has been running for over 60
  seconds", on stdout. Nothing ends it: locally verify kills the whole step at `STEP_TIMEOUT_S` (600 s),
  and verify's `failure_excerpt` keeps only libtest's `---- … ----` blocks, so that line is dropped. In CI
  the job timeout ends it (20 m Linux, 15 m macOS).
- **A killed test skips `atexit`.** Its `test_state_home` dir and any static `TestDir` are left behind.
  That is acceptable: the next test process's `sweep_stale` removes them, since their pid is dead.
- **How the kill works.** nextest sends SIGTERM to the test's process group, then SIGKILL after its grace
  period. Children in the test's group go with it. Children ruse puts in their own session (`setsid`) end
  by the lifelines, as today.
- **`deep` profile** (fuzz.yml, proptests at 16x): `slow-timeout = { period = "300s", terminate-after = 8 }`.
  It terminates at 40 min, inside the 60-min job, so a hang is named rather than cut by the job timeout.

### R5. Leaks: `leak-timeout = { period = "1s", result = "fail" }`

- **What nextest checks.** After a test process exits, nextest waits up to `period` for its stdout and
  stderr to close. A child still holding them is a leak, and with `result = "fail"` the test fails.
  `result = "fail"` parsed and ran on the local nextest 0.9.122 (the 12-thread run above used it).
- **It enforces a subset of the rule.** "No test child outlives its test" (#2562, #2610) is enforced only
  for children that hold the test's own output pipes. A child with its stdio closed or on a PTY (the
  editor, the tether watcher with `</dev/null >/dev/null 2>&1`) is not seen. The enforcement of the whole
  rule stays where it is:
  - `test_children_end.rs` kills a copy of the test binary and checks every child kind;
  - the INV-CHILD clippy gate;
  - the `no_stray_scratch_dirs.rs` lifeline scan.

  `result = "fail"` makes nextest a run-time net over all 4534 tests, not a new choke point. That is
  #2792's "make leaks fail".
- **Why 1 s and not the 100 ms default.**
  - By design, a lifeline child outlives its test by up to one 50 ms `UNTIL_ORPHANED` nap plus a fork of
    `/bin/sleep`, which load stretches.
  - A 100 ms window would fail healthy tests under load. This is the likely shape of #2791's one
    intermittent leak: it did not recur in two later runs.
  - A real orphan never closes the pipe, so 1 s or 100 ms both catch it.
  - The window costs time only on a test that leaks.
- **#2792 stays open** to name its test: rerun under load with `period = "100ms"` to make it show itself,
  then fix the site and every site of the same spawn pattern.
- **The accepted risk, or a stage.** With `result = "fail"` in the switch, an intermittent leak that #2792 has
  not yet named can turn the required `rust` check red on an unrelated PR. The alternative was to stage it:
  `result = "pass"` (nextest marks the test `LEAK` and passes it) until #2792 is closed, then `"fail"`. The
  maintainer chose `"fail"` from the switch (Q7), because a red check names the leaking test, which is what
  #2792 needs, and the 1 s window removes the likely cause. The risk is accepted.

### R6. Retries: 0, with no exception

`retries = 0` in every profile, and `NEXTEST_RETRIES` / `--retries` is never set in CI or the registry. A
retry that passes turns a real flake into a green run. This repo's flakes are bugs with issues (#2786,
#1619, #2297), and the fix-the-rule practice depends on seeing them. No exception is justified now: no test
in the suite is a known flake kept on purpose, and a quarantined one is `#[ignore]`d with an entry in
`gov quarantine`, not retried.

### R7. Threads and load

- **Default concurrency.** nextest's default `test-threads` is the core count: 4 on the Linux runner,
  3 on `macos-latest`, 12 here. That matches cargo test's default.
- **CI runs 2× the cores (option a′, measured).** Each PR and push test job (`rust`, `rust-macos`,
  `rust-release`) sets `NEXTEST_TEST_THREADS` to twice the
  runner's core count with a one-line step, `echo "NEXTEST_TEST_THREADS=$(( $(getconf
  _NPROCESSORS_ONLN) * 2 ))" >> "$GITHUB_ENV"`. That follows a runner-size change, and the test command
  stays the registry's.
  - A nextest profile could not do this: its `test-threads` takes a number or `num-cpus`, not a multiple.
    It would also need `--profile`, which breaks the CI-equals-local command match.
  - `test_ci_registry.py` skips non-`cargo` one-liners, so the env step needs no `ci_only` entry.
  - `fuzz.yml`'s `deep-properties` gets no such step and keeps the core count. Its proptests at 16×
    cases are CPU-bound, so extra slots would add SMT overlap without a wait to fill. That was not
    measured.
  - Locally, the default stays the core count, and agents keep their ncpu/2 cap: 6 on this 12-core
    machine, against 8 slots on Linux CI and 6 on macOS CI.
  - **Thread counts differ by design.** RA-RUSE-006 matches commands, not thread counts or hardware, as it
    does today with `RUST_TEST_THREADS`.
  - **Some failures can only show on CI.** A CPU bound that is sensitive to SMT overlap (the #2786 kind)
    can only show on the CI runners, so it is a late failure that no local verify catches. That is why
    #2786 is fixed at its root before the switch, rather than left to a CI rerun.
- **The cap variable changes.** nextest does not read `RUST_TEST_THREADS` (probed: with
  `RUST_TEST_THREADS=1` the four 500 ms probe tests still finished in 0.51 s; `NEXTEST_TEST_THREADS=1`
  took 2.13 s). The agent load cap (AGENTS.md, `ai-assisted-development.md`: `RUST_TEST_THREADS` ≤ ncpu/2)
  becomes `NEXTEST_TEST_THREADS` ≤ ncpu/2.
- **Only the thread count passes, not the policy.** `spec/verification.yaml` `step_env.pass` gains
  `NEXTEST_TEST_THREADS` alone, keyed like `RUST_TEST_THREADS`, since the thread count can change whether
  a test passes. A `NEXTEST_*` prefix would let `NEXTEST_RETRIES`, `NEXTEST_PROFILE`, `NEXTEST_FAIL_FAST`
  or `NEXTEST_HIDE_PROGRESS_BAR` from the caller's shell override `.config/nextest.toml`, so a retry could
  come back through the environment. A step gets no variable it is not given (#2789), so the other
  `NEXTEST_*` never reach it.
- **A stale cap must not be dropped silently.** `verify` fails the `cargo-test` step, naming both
  variables, when `RUST_TEST_THREADS` is set and `NEXTEST_TEST_THREADS` is not. Without this, an agent's
  old cap would be ignored and the run would go to 12 threads (Q3). The out-of-repo push script sets
  exactly that today (R11), so it is updated first (Slice plan).
- **CPU and fan.**
  - nextest spends about 10 % more CPU than cargo test (274 against 248 CPU-s at 12 threads: 4534
    process spawns and per-test sweeps).
  - It packs that CPU into a third of the time: 3.2 busy cores on average, against 1.0 for cargo test.
  - The 1-minute load average went from about 4.5 (other sessions on the machine) to 6.0 during the nextest
    run, and to 6.5 during the cargo test run, on 12 cores.
  - Neither run saturated the machine. At the agent cap of 6, nextest takes 152-154 s.
  - Load was sampled every 10 s, so short peaks are not seen.

### R8. Version pin, locally and in CI

- **CI** installs the tool with
  `taiki-e/install-action@b1bff72f9b577aab3eca17ec2d85fb5926c2c457 # v2.90.19`, `tool: cargo-nextest@0.9.152`.
  - This is the newest version that the pinned action's manifest lists. 0.9.154 (2026-12-14) needs an
    action bump, which Renovate's `github-actions` group proposes.
  - The manifest holds the SHA-256 of each release asset, and the action checks it.
  - Linux uses the `x86_64-unknown-linux-gnu` asset. macOS uses `universal-apple-darwin`, which also covers
    the arm64 `macos-latest`.
  - The install step goes in `rust`, `rust-macos`, `rust-release` and `deep-properties`, before the test
    step.
- **Locally**, `.config/nextest.toml` sets `nextest-version = { required = "0.9.152" }`. An older nextest
  refuses to run with a message, and a newer one runs. The machine measured here has 0.9.122 and would
  have to upgrade.
- **Missing tool: a loud failure, no fallback.** verify's `needs:` check already fails a step whose tool is
  missing (`run.py`: "a step the change needs is never skipped silently"). A fallback to `cargo test` would
  run under a different model, without the leak and timeout policy, and would let local verify pass where
  CI fails. That is the late failure verify exists to prevent.
- **The policy cannot be overridden from a workflow.** R6's "never set `NEXTEST_RETRIES` in CI" and the
  single profile are enforced by a test beside the pin check in `tools/tests/test_ci_registry.py`. It reads
  `ci.yml`, `spec-check.yml` and `fuzz.yml`, and fails when any of them:
  - sets a `NEXTEST_*` variable other than `NEXTEST_TEST_THREADS`, in an `env:` map or written into
    `$GITHUB_ENV`;
  - passes `--retries` or `--profile` to `cargo nextest`. `fuzz.yml`'s `--profile deep` is the one listed
    exception, checked by its exact line.

  The registry match alone would not catch this: it skips the `echo … >> "$GITHUB_ENV"` one-liner.
- **The pin is kept in step by a test.** `tools/tests/test_ci_registry.py` gains a check that every
  `tool: cargo-nextest@X` in `ci.yml` and `fuzz.yml` equals `nextest-version.required`. Its `WORKFLOWS`
  (l. 21) holds only the PR workflows (`ci.yml`, `spec-check.yml`), so the pin check reads its own list,
  with `fuzz.yml` added; the CI-equals-local match keeps `WORKFLOWS` as it is. The same pattern can cover
  `cargo-deny@0.22.3`, but that is out of scope. Renovate does not bump `tool:` pins today (no custom
  manager). At acceptance (Q4) later nextest bumps were assigned to Renovate, so the switch adds a
  `customManagers` regex over `tool: cargo-nextest@<v>` in the workflows and `nextest-version` in
  `.config/nextest.toml`, as one dependency, so both move in one PR that the pin test checks.
  `renovate.json` is a merge-gate path, which the switch PR already is. Until then,
  so they are bumped by hand, as for cargo-deny and cargo-fuzz.
- **Verify cache** (#2783): `tools/rusekit/verify/cache.py` `TOOL_PROBES` gains
  `"cargo-nextest": [["cargo", "nextest", "--version"]]`, and the cargo-step rule counts `cargo-nextest`.
  Without that, `tool_versions` returns `None` for the step and it is never cached. `.config/nextest.toml`
  is a tree file, so it is already in the key. nextest's user config (`~/.config/nextest/`) is machine
  state, which the cache does not key; `cache_ttl_hours` bounds it, as for every other machine state.
- **CI gating.** Each install step carries the job's `detect` gate
  (`if: steps.detect.outputs.have == '1' && steps.detect.outputs.rust == '1'` in `rust`), like the
  cargo-deny install, so a PR with no Rust change does not download nextest.

### R9. Output the verify runner reads

nextest writes everything to stderr: each failing test's `stdout ───` and `stderr ───` blocks indented
under its `FAIL [ t ] binary name` line, a `Summary` line, and exit status 100 (probed). The current
`failure_excerpt` looks for libtest's `---- name stdout ----` on stdout and would keep only the stderr
tail, which loses the panic message of every failing test but the last.

`failure_excerpt` and `_failed_targets` learn the nextest form:
- keep each block under a failing status line up to the next status line, within `TEST_REPORT_LINES`.
  The labels are `FAIL`, `TIMEOUT`, `LEAK-FAIL`, `ABORT` and the signal labels (`SIGSEGV`, `SIGABRT`,
  `SIGKILL`, … : the `SIG*` family), matched as a family, not a fixed list;
- list the failing tests from the final summary.

Both get unit tests in `tools/tests/` from a recorded nextest failure.

### R10. JUnit and RFC-0029 3C

- **What it takes.** `[profile.ci.junit] path = "junit.xml"` writes one `<testcase>` per test with its
  time and result: the measurement run here wrote 4534 cases, 877 kB. That is per-test pass evidence,
  the 3C option RFC-0029 deferred ("a new tool (nextest) …"). This decision makes it cheap, which is
  D-070's reopen trigger.
- **Why it is out of scope here.** Closing 3C needs a consumer: a CI step that reads the file and checks
  that every `covers:`-linked test passed on both platforms. It also needs an artifact upload and a CI
  profile. None of that is "one line", so it goes with RFC-0029's runtime cross-check slice (3B, slice 4),
  which reads the same test list. D-070's record gets a note that its trigger has fired.

### R11. Sites

Every site that changes in the implementation PR. Paths are from the repo root.

| Site | Change |
| --- | --- |
| `.config/nextest.toml` (new) | `nextest-version`, `[profile.default]` (retries 0, `fail-fast = false`, slow and leak timeouts), `[profile.deep]` |
| `spec/verification.yaml` | `cargo-test` → nextest, `needs: cargo-nextest`; new `cargo-doctest`; `step_env.pass` + `NEXTEST_TEST_THREADS` (R7); the comments at l. 60 and l. 76 that name `RUST_TEST_THREADS` as the keyed thread count; `ci_only` keys for the release lines |
| `.github/workflows/ci.yml:74` (`rust`) | install step (with the `detect` gate) + the 2× cores `NEXTEST_TEST_THREADS` env step (R7) + `cargo nextest run --workspace` + `cargo test --doc --workspace` |
| `.github/workflows/ci.yml:146` (`rust-macos`) | the same |
| `.github/workflows/ci.yml:203` (`rust-release`) | install step + the 2× cores env step + `--release` forms of both |
| `.github/workflows/ci.yml` header comment (l. 9) | names the new commands |
| `.github/workflows/fuzz.yml:31` (`deep-properties`) | install step + `cargo nextest run --workspace --profile deep` |
| `.github/workflows/ci.yml` (new job, weekly schedule only) | the non-required `cargo test --workspace` job (Q6), a `ci_only` line in `spec/verification.yaml` |
| `renovate.json` | a `customManagers` regex for `cargo-nextest` over the workflows and `.config/nextest.toml` (Q4); merge-gated |
| `.github/workflows/README.md` (l. 11, 16) | the job descriptions |
| `tools/tests/test_ci_registry.py` | the pin-equality check over `ci.yml` and `fuzz.yml`, and the no-override check (no `NEXTEST_*` but `NEXTEST_TEST_THREADS`, no `--retries`, no `--profile` but `deep-properties`' line) (R8). The command match itself needs no change: nextest's lines are one-line `cargo` runs |
| `tools/rusekit/verify/run.py` | `failure_excerpt`, `_failed_targets` (R9); the `RUST_TEST_THREADS` without `NEXTEST_TEST_THREADS` refusal (R7) |
| `tools/rusekit/verify/cache.py` | `TOOL_PROBES`, the cargo-step rule (R8) |
| `tools/tests/` (verify tests) | cases for R7, R8 and R9 |
| `AGENTS.md` l. 28, l. 51 | the verify list; the load cap variable |
| `CONTRIBUTING.md` l. 87 | the test commands and the install line |
| `docs/contributing/ai-assisted-development.md` l. 139 | the load cap variable |
| `docs/contributing/quickstart.md`, `scripts/bootstrap.sh` | install nextest (CONTRIB-001); bootstrap prints the install command when it is missing, and does not install it |
| `docs/operations/github-workflow.md` l. 131, 158 | the `rust-macos` and `rust-release` descriptions |
| `docs/operations/ci-cd-and-release.md` l. 42, 68 | the same |
| `docs/operations/testing-and-benchmarks.md` | how the suite runs: process per test, the timeout, leak and retry policy |
| `spec/dependencies.yaml` | `DEP-NEXTEST` (in this RFC's PR) |
| `lefthook.yml` | **no change**: pre-push runs `ruse verify --full`, which reads the registry |
| `tools/parity/gen_sessions.py`, `tools/parity/vttest_record.py`, `docs/design/vim-regex.md`, `tools/parity/pattern_oracle.py` | **no change**: single-binary `cargo test` runs by hand, still valid |

**Out-of-repo sites** (the agent harness; not in the PR diff, but they break if not changed first):

| Site | Change |
| --- | --- |
| `~/.claude/projects/-Users-hawk-Workspaces-ruse/scripts/chain-pr.sh:22` | pushes with `CARGO_BUILD_JOBS=6 RUST_TEST_THREADS=6` and no `NEXTEST_TEST_THREADS`. Under R7's refusal every chained push would fail; it gains `NEXTEST_TEST_THREADS=6` before the switch merges |
| the agent briefs and memory notes that state the cap as `RUST_TEST_THREADS` | name `NEXTEST_TEST_THREADS` as well |

**Merge gate.** The diff touches `.github/workflows/**`, so under AGENTS.md the implementation PR goes to
the maintainer and is never merged by an agent or with `--admin`. Before the PR, a `workflow_dispatch` run
of the implementation branch re-checks on both platforms what the spike measured, now with the real
`.config/nextest.toml` and the real env step (§ CI measurement, what it did not exercise).

## Reference Invariants

- **No product invariant changes.** No editor code changes.
- **The governance invariant this depends on: RA-RUSE-006 (CI == local).** One registry line drives both,
  and `test_ci_registry.py` enforces it. The nextest pin joins it (R8).
- **The test-hygiene rule** ("every test child ends when its test process ends", `tests/support/hygiene.rs`,
  #2562, #2610) gets a run-time check over the whole suite (R5). Its scope becomes a single test instead of
  a whole binary (R2).
- **INV-CHILD.** The clippy gate and `test_children_end.rs` are unchanged and remain its enforcement.

## Failure modes & Recovery

- **nextest missing or too old locally.** The verify step fails with the install command, or nextest names
  the version it needs. Either way, nothing passes by accident.
- **The nextest release is broken, or the install action is down.** The required `rust` check fails for
  every Rust PR. Recovery is § Rollback, or a pin to the previous version. This is the main new risk, the same class as the cargo-deny install today.
- **A test that passes alone but fails in one process with others** is no longer caught by CI (R2). It still
  shows up when someone runs `cargo test` by hand. This is accepted: the default is the stricter model.
- **A healthy test flagged `LEAK` under heavy load.** The window is 1 s (R5). If it happens, raise the
  window with measured evidence in the PR, never turn `result` back to `pass` silently.
- **A hang.** The test is killed by name at 360 s (R4). Today libtest names it after 60 s but nothing
  kills it before the step or job timeout.

## Security impact

- **A new binary in CI and on developer machines.** It runs with the job's read-only token.
- **Trust.** In CI, the download is hash-checked by the SHA-pinned action. Locally, `cargo install --locked`
  builds from crates.io source with nextest's own lockfile.
- **What it is.** Apache-2.0 OR MIT, maintained by the nextest-rs organisation. Tier 0: it ships in nothing,
  is linked into nothing, and sees only the test binaries cargo built.
- **What it adds.** No new network access, beyond the install.

## Performance impact

### Measured locally

| Where | Today | Under nextest | Basis |
| --- | --- | --- | --- |
| local pre-push `cargo-test`, 6 threads | 343 s | 152-154 s + 1.96 s doctests | measured (#2791 and here) |
| local, 12 threads | 252.1 s | 84.5 s + 1.96 s | measured here |
| local CPU, 12 threads | 248 CPU-s | 274 CPU-s (+10 %) | measured here |

### Bounds for CI, from the per-test data

Under nextest the wall time is at least the larger of the longest test and Σ(per-test time) / slots. From
the 12-slot local run's JUnit file:
- Σ over all 4534 tests: **930.7 s**;
- Σ over the 279 tests of 1 s or more: **651.6 s**. These are mostly fixed waits (PTY round trips,
  deadlines, lifelines), which a faster CPU does not shorten;
- the longest test: 25.7 s, below every bound in the table.

Both bounds use the local per-test times. CI runs each test slower: cargo test's per-binary sum is 305.8 s
on Linux and 479.9 s on macOS, against 249.8 s here, at fewer threads. So the real CI times are at or above
the right-hand column, and macOS sits well above it.

| Platform, slots | Fixed-wait floor (651.6 s / slots) | All tests (930.7 s / slots) | Today (cargo test) |
| --- | --- | --- | --- |
| Linux `rust`, `-j 4` (core count) | 163 s | 233 s | 307 s |
| Linux `rust`, `-j 8` (option a′) | 81 s | 116 s | 307 s |
| macOS `rust-macos`, `-j 3` (core count) | 217 s | 310 s | 484 s |
| macOS `rust-macos`, `-j 6` (option a′) | 109 s | 155 s | 484 s |
| Linux `rust-release`, `-j 4` | ≥ 163 s (the release profile shortens only the compute part) | 233 s | 218 s |

What the bounds said before the measurement:
- at the core count, an uncertain gain on Linux and a likely one on macOS;
- a possible slowdown of `rust-release`;
- halved bounds above the core count.

Every debug measurement below falls within or above its bound:
- Linux debug at 4 slots took 254 s, at or above the 163-233 s range.
- Linux debug at 8 slots took 162 s, above 116 s.
- macOS at 3 slots took 410 s, above 310 s; at 6 slots, 257 s, above 155 s.
- Linux release at 4 slots took 158 s, just under the 163 s fixed-wait floor. That floor comes from debug
  per-test times, and the release build also shortens the 1 s+ tests (faster set-up between their waits),
  so it does not bound a release run.

The feared `rust-release` slowdown did not occur.

### CI measurement

Run 51910014558 (branch `spike/2791-nextest-ci` at `fd74f815`, since deleted; write-up in #2791's last
comment). Each job ran cargo test, then nextest at the core count, then nextest at 2× the core count, on
the same runner. The cargo test run time is the step time minus that step's own build time.

What it did and did not exercise:
- **No `.config/nextest.toml`.** The spike ran on nextest's defaults: a 100 ms leak window with
  `result = "pass"`, and no `terminate-after`. The 1 s `"fail"` leak policy (R5) and the 360 s kill (R4)
  never ran in CI.
- **No `LEAK` line appeared, at the stricter 100 ms window.** That is good evidence for R5: at 1 s, a
  healthy test has ten times the margin it had there.
- **Single samples.** Each figure is one run, and cargo test ran first on each runner. Cargo test's own run
  time varied from 307 s (run 51812376367) to 361 s (this run), +18 %, between runs. So the speed-ups
  below are single-sample ratios, not precise ones.
- **Not the exact mechanism.** The spike set the slots with `nproc` / `sysctl` into `--test-threads`, and
  the release profile with `--cargo-profile release`. The switch uses `getconf` into `$GITHUB_ENV`, and
  `--release`. Both are documented equivalents, so the risk is low, but this exact form is unmeasured; the
  pre-PR re-check runs it.

| Job (cores) | `cargo test` run | nextest at core count | nextest at 2× cores (a′) | Results |
| --- | --- | --- | --- | --- |
| `rust`, Linux debug (4) | 361 s (407 s step − 46 s build) | 254 s (1.42×) | **162 s (2.2×)** | nextest: 4533 passed, **1 failed** at both `-j` (#2786, below); cargo test passed |
| `rust-release`, Linux (4) | 213 s (388 s − 175 s build) | 158 s (1.35×) | **83 s (2.6×)** | 4489 passed, 47 skipped, at both `-j` |
| `rust-macos` (3) | 503 s (582 s − 79 s build) | 410 s (1.23×) | **257 s (1.96×)** | 4534 passed, at both `-j` |
| `resource_bounds::a_self_invoking_macro_whose_length_divides_the_cap_stops` | passed (Linux debug) | 10.279 s CPU, failed (Linux debug); passed elsewhere | 10.299 s CPU, failed (Linux debug); passed elsewhere | bound: 10 s of thread CPU (R3) |

What the measurement shows:
- **No job got slower,** at either `-j`, so the CI condition holds on all three jobs, `rust-release`
  included.
- **2× the cores is the faster setting on every job,** which fits tests that wait rather than compute.
- **The one failure is #2786.** A debug build's CPU-bound macro test sits at its bound on the SMT runner,
  and nextest's overlap pushes it over. It blocks the switch until it is fixed at its root (R3).

### What the decision rests on

- the measured local gain: 55 % at the agent cap of 6, and 66 % at 12;
- the measured CI gain at 2× the cores, one sample each: 2.2× on Linux debug, 2.6× on Linux release,
  1.96× on macOS;
- per-test hang kills and leak reports, which cargo test cannot give.

CI runs at 2× the cores in `rust`, `rust-macos` and `rust-release`; `deep-properties` keeps the core count
(R7). The switch waits for #2786 (Slice plan).

## Compatibility & Migration

- **No user-facing change, and no on-disk format changes.**
- **For contributors:** one new tool to install, and a new name for the thread-cap variable.
- **Tests run as before:** no test needs a change to run under nextest (R2), and no test is `harness = false`
  (only the 24 criterion benches are, and neither runner runs them).
- **The `cargo test` habit stays valid** for single binaries.

## Rollback

**What to revert.** The implementation PR's lines, all text; nothing is migrated.

| Site | Revert to |
| --- | --- |
| `spec/verification.yaml` `cargo-test` | `cmd: [cargo, test, --workspace, --no-fail-fast, -q]`, `needs: cargo` |
| `spec/verification.yaml` `cargo-doctest` | delete the step: `cargo test --workspace` runs the doctests again |
| `spec/verification.yaml` `step_env.pass`, `ci_only` | drop `NEXTEST_TEST_THREADS`; restore the `cargo test --workspace --release` key |
| `ci.yml` `rust`, `rust-macos`, `rust-release`; `fuzz.yml` `deep-properties` | drop the install step and the doctest line; the test line back to `cargo test --workspace` (`--release` in `rust-release`) |
| `tools/rusekit/verify/run.py` | drop the `RUST_TEST_THREADS` refusal (R7). The nextest branch of `failure_excerpt` can stay; it is inert |
| `tools/tests/test_ci_registry.py` | drop the pin check |
| `AGENTS.md`, `CONTRIBUTING.md`, `ai-assisted-development.md`, the harness script (R11) | the cap back to `RUST_TEST_THREADS` |
| `.config/nextest.toml`, `DEP-NEXTEST` | delete, or leave inert |

The CI lines are merge-gated, so a rollback is also a maintainer PR.

**How long it stays cheap.** As long as no test relies on running in its own process. Tests could start to
rely on it in two ways:
- a new test that changes process-wide state without the existing locks: the panic hook, a signal
  disposition, the env, the cwd, a static (R2);
- the self-re-running probes being dropped as redundant.

Each of these passes under nextest and fails or races under `cargo test`. Nothing in the switch detects
them, so the cost of a rollback grows silently with every such test. A rollback would then first have to
find and fix them, under the in-process model, before CI could go back.

**Keeping it cheap: one `cargo test --workspace` job.** One non-required job keeps the in-process model
exercised, so a reliance on isolation shows up the week it is introduced, not at rollback time:
- **Weekly:** in the existing weekly `ci.yml` schedule, beside `rust-release`. About 6 min of one Linux
  runner a week, with no PR latency. A failure files a scheduled-failure issue (`scheduled-failure.yml`
  already covers `ci`).
- **On push to `main`:** the same 6 min, on each merge. The reliance is found one merge after it lands.
- **Neither:** zero cost. The rollback cost is unbounded, and review is the only guard.

**Decided (Q6): the weekly job.** It is cheap, and it turns an unbounded rollback cost into a weekly
check. It is a `ci_only` line ("the in-process model, kept exercised: RFC-0053 § Rollback"), with no local
counterpart.

**A slower fallback.** If nextest has to go for supply-chain reasons and the serial 343 s is too slow,
option (f), a parallel libtest driver, is the fallback.

## Whole-project lens

- **Remote and agent-client tests** (`agent_client.rs`, `agent_mock_ssh.rs`; `agent_ssh.rs` is ignored):
  no effect. They start `ruse agent` through `CARGO_BIN_EXE_ruse`, which is set at compile time, and passed
  under both runners. Under nextest the test leads its own process group, so a signal to the test's group
  also reaches an agent child left in it. That is the R4 kill's intent. One fixture
  (`remote/client.rs:483`) leaves the group with `setsid` on purpose, to stand for a process outside it.
- **Platform-sensitive paths** (`github-workflow.md` §6):
  - The implementation PR touches `.github/**`, so it waits for `rust-macos`.
  - Tests under those paths (pty, signals, child, sched, terminal, persist, shell, the PTY, suspend and
    agent-client tests, `resource_bounds.rs`, `shell_options.rs`) run unchanged, but now each in its own
    process group (R2). That is new on both platforms.
  - §6 says every other PR relies on the local pre-push `verify --full` on the maintainer's macOS machine.
    That local run is now nextest, so the macOS proof of a non-sensitive PR becomes a nextest run. The
    controlling-terminal case in R2 is untested from a real terminal on that machine (Q8).
- **Vim and Emacs profiles:** no effect. The profile is chosen per editor or headless session, and the
  per-thread state (`breakcheck.rs`'s `EMACS` and interrupt hook) is thread-local. Both parity suites
  (`parity_compare.rs`, `emacs_parity_compare.rs`) and the PTY Emacs tests passed under both runners.
- **Plugin API:** no effect. It is deferred (D-039), and no plugin test exists.
- **Both build profiles:** the debug suite and `rust-release` change together. Both got faster under
  nextest (§ CI measurement). #2786's failure is debug-only, which is why it shows on `rust` and not on
  `rust-release`.
- **Fuzz workflow:** `deep-properties` gets the `deep` profile (R4). The `fuzz` job and `fuzz-smoke` use
  cargo-fuzz and do not change.
- **Design requirements** (`spec/design-requirements.yaml`):
  - **CONTRIB-001** ("builds and tests within 30 minutes"): one more install step. A prebuilt binary takes
    seconds; `cargo install --locked` compiles nextest, which was not timed. `quickstart.md` and
    `bootstrap.sh` name it (R11).
  - **OPS-003** (test quarantine): no effect. Quarantined tests are `#[ignore]`d, and nextest skips
    ignored tests as libtest does.
    - **Debug:** its 6 skipped are exactly `gov quarantine`'s 6.
    - **Release:** 47 skipped. The other 41 (by subtraction) are tests that ignore themselves outside debug builds with
      `#[cfg_attr(not(debug_assertions), ignore = …)]`, because they need debug-only hooks such as the
      editor's input log (`pty_tty_reader.rs:44`). These are not quarantined, and `cargo test --release`
      skips them the same way.
  - **OPS-001** (change-impact selection, `ruse impact`): no effect. `tools/rusekit/change/impact.py` emits
    no `cargo test` command. A selection run by hand works under either runner (`-E` filters in nextest).
  - **DET-006** (fuzz failures saved as replay seeds): proptest still writes `*.proptest-regressions`
    beside the source in each test's process, and `deep-properties` still collects them. Two failing
    proptests in one file, in two processes, could race on the write. That is rare, only on failure, and
    the next run rewrites the seed.
  - **SPEC-005, PAR-003** (parity tests): no effect. The corpora run the same tests under either runner.
  - **XPLAT-005** (macOS Unicode and watcher tests, todo): no effect.

## Observability

- **Per-test times in every run.** nextest prints each test's time, `SLOW` lines every 60 s, and a summary
  of the slowest tests with `final-status-level = "slow"`.
- **Leaks and timeouts are named per test.** Today they show only per binary, or not at all.
- **JUnit later** (R10).

## Alternatives

Each option is scored on these criteria:
- **wall time**, locally and in CI;
- **CPU load**, since the maintainer watches fan and CPU;
- **flake exposure**: does it hide or surface flakes;
- **semantic fidelity**: does every test still prove what it proved;
- **maintenance**;
- **supply chain**;
- **Linux/macOS parity**.

### (a) nextest (recommended)

- **Wall time:** 343 → 152-154 s at 6 threads and 252 → 84.5 s at 12, both measured. In CI at the core
  count, measured on the same runners: 361 → 254 s on Linux debug, 213 → 158 s on Linux release, and
  503 → 410 s on macOS. At 2× the cores, see (a′).
- **CPU:** +10 % CPU, packed into a third of the time: 3.2 busy cores on average at 12 slots, with a peak
  1-minute load of 6 on 12 cores.
- **Flakes:** retries are 0, so it hides nothing. It surfaces more than today: leaks per test (R5) and
  hangs by name (R4).
- **Fidelity:** every test still runs (4534 = 4546 − 12 doctests), and the doctests keep their own step.
  Process isolation is stricter than today (R2).
- **Maintenance:** one config file, one pin bumped by hand in two places that a test checks against each
  other, and the verify output parser (R9).
- **Supply chain:** one tier-0 binary, hash-checked in CI.
- **Parity:** the same model on both platforms, with the universal macOS binary. Process spawn costs more
  on macOS, and that cost is inside the measured +10 %.

### (a′) nextest with more slots than cores in CI

- **Wall time (measured, run 51910014558):**
  - Linux debug `-j 8`: 162 s against 361 s for cargo test;
  - Linux release `-j 8`: 83 s against 213 s;
  - macOS `-j 6`: 257 s against 503 s.

  Each is faster than at the core count. The tests wait rather than compute (3.2 busy cores at 12 slots
  locally), so the extra slots use idle cores.
- **CPU and flakes:** more overlap of CPU-heavy tests on SMT vCPUs inflates thread CPU time (R3).
  - The measured result is the same failure set as at the core count: only #2786's test, on Linux debug,
    at both `-j` values.
  - No new failure, `SLOW` or `LEAK` line appeared at 2× the cores.
- **Fidelity and maintenance:** the same as (a), plus one env step per job (R7).
- **Verdict: adopted** for `rust`, `rust-macos` and `rust-release` (Q5); `deep-properties` keeps the core
  count (R7). Locally the cap stays the agent rule (ncpu/2).

### (b) `cargo test` with more threads

- **Wall time:** 343 s at 6 threads, 252.1 s at 12 (measured). Threads help only inside a binary, and the
  binaries still run in series. The floor is the sum of each binary's slowest test, and the 12-thread run
  is already close to it: the per-binary sum of 249.8 s is the wall time.
- **CPU:** 248 CPU-s, 1.0 busy cores on average.
- **Fidelity:** unchanged.
- **Cost:** none.
- **CI:** raising `RUST_TEST_THREADS` above the runner's 3-4 cores was not measured, because it is the same
  serial shape. More threads inside each binary also put more load on the CPU-bounded tests (#2786),
  without fixing the series.
- **Verdict:** a 27 % gain from doubling the threads. At the same thread count, (a) gains 55 % (6 threads)
  and 66 % (12 threads).

### (c) fewer test binaries: merge `apps/tui/tests/*.rs` into one or a few binaries

- **What it saves at build time.** Rebuilding one small integration-test binary after an edit takes
  0.31-0.34 s here (`paste.rs`, `pty_e2e.rs`; macOS, unpacked debuginfo). Across the 115 `apps/tui/tests`
  binaries, a relink of all of them after a lib change is about 37 CPU-s, about 6 s of wall time at 6 jobs. That is an
  **estimate** from the one-binary probe: the full relink was not run, to stay within the measurement
  budget. The Linux CI linker was not measured. The ceiling is CI's whole test build: 37 s on Linux, 88 s
  on macOS.
- **What it would save at run time** (estimate from the per-test data; the merge itself was not done):
  - Merging `apps/tui/tests` puts 630.9 s of test time into one binary: 52.6 s at 12 threads,
    158 s at CI's 4.
  - **The decisive point: the two lib unit-test binaries still run in series around it.** They take
    30.8 s + 17.0 s locally and 47.1 s + 20.7 s on Linux CI. The 11 `crates/core/tests` binaries add
    13.0 s of test time.
  - That gives ≈ 100-113 s locally at 12 threads, against nextest's measured 84.5 s, and ≥ 226 s on
    Linux CI at 4 threads, against nextest's ≥ 233 s bound. So (c) gains about what (a) gains at CI's core
    count, and less with more slots: its floor keeps the serial lib binaries (47.8 s locally, 67.8 s on
    CI), which (a) spreads across slots.
- **Effort.** The 115 files of `apps/tui/tests` become modules of one crate:
  - 58 declare `mod support;`, and 17 use `#[path]` includes;
  - 61 carry a file-level `#![cfg(…)]` and 19 a file-level `#![allow(…)]`, which become module
    attributes;
  - 234 references to `apps/tui/tests/<file>.rs`, in 73 files, change. Among them are 40 path occurrences
    on 16 `verify:` lines in `spec/PRD.yaml`, and 19 evidence paths in `spec/design-requirements.yaml`;
  - the source-scan tests and `test_verify_cache.py` walk these files by path.
- **What it breaks.**
  - Today a test that aborts, overflows its stack or is SIGKILLed ends only its own binary. Merged, it ends
    every test in the merged binary.
  - The process statics (signal dispositions, the reaper, `PTSNAME`, the `TestDir` sweep, the journal
    state home) become shared by every PTY and remote test at once. That adds the contention the locks in
    R2 exist for.
  - A per-binary `harness` can no longer be chosen. None is used today, but a custom-harness test would
    need its own binary again.
  - `#[cfg]` gating moves from the binary to modules.
  - `test_children_end.rs`'s killed copy becomes a copy of the whole merged binary.
- **Verdict:** a large, error-prone change that weakens isolation. Its run-time gain matches (a) only at
  CI's core count, and it keeps a serial floor that (a) does not have. Rejected.

### (d) nextest plus (c)

nextest already removes the series, so on top of (a), (c) saves only build and link time: about 6 s of
wall time per full relink here (estimate above), plus 128 fewer `--list` calls at the start of a run, not
measured. All of (c)'s breakage applies, and its isolation loss partly undoes (a)'s. **Not worth it now.**
It is worth revisiting if the test build, not the test run, comes to dominate the CI job (Re-evaluation).

### (f) a parallel libtest driver

`cargo test --workspace --no-run --message-format=json` lists the built test binaries. A driver in
`tools/rusekit/` then runs k of them at once, each with `--test-threads=t`.

- **Wall time:** the floor is max(slowest binary, Σ binary times / k). That is max(30.8 s, 249.8 s / k)
  locally, so 62 s at k = 4, and max(47.1 s, 305.8 s / k) on Linux CI, so 76 s at k = 4. Each binary
  keeps its own threads, so the real time sits above the floor, and k × t threads oversubscribe the
  cores (48 threads at k = 4, t = 12). Not measured: it needs the driver written first.
- **For:**
  - no new tool, and no supply-chain entry;
  - the in-process model is kept, so every in-process interference stays exercised;
  - the doctests stay in the same `cargo test` family.
- **Against:**
  - The driver re-implements what nextest maintains: the scheduler, the per-test kill, and the leak
    check. A binary can be killed, but a single hung test cannot be killed by name.
  - The output of k concurrent libtest runs has to be demultiplexed for verify's excerpt.
  - Running a single binary still needs nextest-like filtering.
  - The lib binaries stay the floor: 30.8 s locally, 47.1 s on CI.
  - It is more Python that verify and CI both depend on. CI-equals-local then runs through the driver
    instead of a cargo command, so `test_ci_registry.py`'s command match needs a rule for it.
- **Verdict:** rejected as the runner. It keeps in-process fidelity, but trades a maintained tool for an
  in-repo scheduler without per-test kills or leak reports. It is the fallback, if nextest's supply chain
  ever forces a rollback and the serial cargo test is too slow (§ Rollback).

### (e) do nothing locally, leave the tests to CI

- **Local cost:** 0 s.
- **What it gives up:**
  - RA-RUSE-006 (CI == local);
  - the "full verify before READY" practice;
  - the macOS check: `rust-macos` is advisory, so a macOS-only failure would surface after merge.
- **The delay:** every test failure would be found 8-11 min after a push, instead of before it.
- **Possible as a narrower variant:** a fast local subset with the full suite in CI. That is `ruse impact`'s
  job (OPS-001), and it is orthogonal to the runner.

**Rejected.**

## Rejected approaches

- **Retries to absorb flakes** (R6): they hide the bugs this repo's practice is built to find.
- **Falling back to `cargo test` when nextest is missing** (R8): local verify could then pass under a
  different model than CI.
- **Test groups by guess** for PTY or CPU-heavy tests (R3): they would serialise without evidence, and
  three full runs passed without them.
- **Moving the doctests out of the gate.** They are 9 `compile_fail` type guards plus 3 runnable
  examples, and they cost 2 s.
- **A parallel libtest driver (f)** as the runner: an in-repo scheduler without per-test kills or leak
  reports. It is kept as a rollback fallback.
- **`leak-timeout` at the 100 ms default with `result = "fail"`.** The lifeline's own 50 ms nap, under
  load, would fail healthy tests (R5).

## Trade-offs

- **Gained:** 55-66 % of the test wall time measured locally (about 190 s per pre-push at the agent cap),
  per-test hang and leak reports, and stricter isolation.
- **Paid:**
  - one external tool to install and pin;
  - 10 % more CPU, in a shorter, denser burst;
  - a verify parser to maintain;
  - in-process interference between tests is no longer exercised by any required gate; the weekly
    non-required `cargo test --workspace` job keeps it exercised (§ Rollback, Q6).

## Re-evaluation conditions

- The test build (compile and link), not the test run, dominates the `rust` job. Then reopen (c)/(d).
- libtest gains stable JSON output with per-test timing and a cross-binary scheduler, which would make (a)
  redundant.
- A nextest release breaks the required check twice in a milestone. Then reconsider the supply-chain
  weight, or pin harder.
- A test appears that needs to share a process with another test. That is not expected; it would need its
  own binary or a `cargo test` step.
- JUnit gets a consumer: RFC-0029 3C (R10).

## Decisions at acceptance

The maintainer accepted the RFC on 2026-12-26 and took the recommended answer to each question:

1. **Leak window:** `leak-timeout` period 1 s (R5); revisited after #2792 names its test.
2. **Fuzz workflow:** `deep-properties` (fuzz.yml) switches in the same PR as the PR jobs, at the core
   count (R7).
3. **Stale cap:** verify fails the `cargo-test` step when `RUST_TEST_THREADS` is set without
   `NEXTEST_TEST_THREADS` (R7).
4. **Version:** pin `cargo-nextest@0.9.152` now, with the current install-action SHA. Later bumps go
   through Renovate (R8: the switch adds the custom manager).
5. **Slots:** 2× the cores in `rust`, `rust-macos` and `rust-release` (option a′, R7).
6. **In-process model:** a weekly, non-required `cargo test --workspace` job in `ci.yml`'s weekly schedule
   (§ Rollback), a `ci_only` line.
7. **Leak enforcement:** `result = "fail"` from the switch on (R5).
8. **A run from a real terminal (still open; gates slice 2):** the maintainer runs `verify --full` once
   from a real terminal before the switch PR, so a test that reaches the controlling terminal from a
   background process group (R2) would show. Slice 2 does not open its PR until that run passes.

## Slice plan

0. **The harness first** (out of repo, R11): `chain-pr.sh` and the agent briefs set
   `NEXTEST_TEST_THREADS`, so R7's refusal does not fail every chained push.
1. **#2786, fixed at its root** (prerequisite of the switch). Either the self-invoking macro's debug CPU
   cost comes down, or `BOUNDED` is set from a measured distribution of normal runs on the CI runners. It is
   not a test group, a retry or a skip. Done when the test passes under nextest at 2× the cores on Linux
   debug CI.
2. **The switch** (one PR to the maintainer, since it is merge-gated), after slice 1:
   - all of R11, plus the 2× cores env step (R7), the weekly `cargo test --workspace` job (Q6) and the
     Renovate custom manager (Q4);
   - before the PR, a `workflow_dispatch` run of the branch on both platforms, with every job green;
   - **gate:** one `verify --full` from a real terminal by the maintainer, passed (Q8; not yet run).
3. **#2792:** name the leaky test, fix its spawn pattern at every site, keep `result = "fail"` (Q7), and
   revisit the 1 s window (Q1).
4. **Later, with RFC-0029's 3B/3C slice:** JUnit in a CI profile, plus its consumer.
