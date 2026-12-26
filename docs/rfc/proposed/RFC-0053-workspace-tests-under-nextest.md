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
status: proposed
related:
  - ../../../spec/DECISIONS.md
  - ../../../spec/verification.yaml
  - ../../../spec/dependencies.yaml
  - ../../../.github/workflows/ci.yml
  - ../../../.github/workflows/fuzz.yml
  - ../../../tools/tests/test_ci_registry.py
  - ../../../apps/tui/tests/support/hygiene.rs
  - ../accepted/RFC-0029-spec-test-links.md
  - ../../operations/testing-and-benchmarks.md
---

# RFC-0053: Run the workspace tests under nextest

- **Status:** proposed
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-26
- **Decision link:** D-096 (open)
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
2. **Doctests** get their own step, `cargo test --doc --workspace` (1.96 s locally; 12 doctests, 10 of them
   `compile_fail` guards of the document and stamp types).
3. **Policy** in a new `.config/nextest.toml`:
   - no retries;
   - no fail-fast;
   - `slow-timeout` 60 s, with a terminate after 6 periods (360 s, past the longest in-test hang guard of 300 s);
   - `leak-timeout` 1 s with `result = "fail"`;
   - no test groups;
   - `nextest-version` required at the CI pin.
4. **Pin.** CI installs `cargo-nextest@0.9.152` through the `taiki-e/install-action` SHA already used for
   cargo-deny. Its manifest carries the SHA-256 of every asset. Without nextest, local verify fails
   loudly, as it does for a missing cargo-deny. It does not fall back to `cargo test`.
5. **Not in scope:** JUnit output. It is one config line, but nothing reads it yet. It becomes cheap here,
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
- **Doctests**: 12 in `ruse_core` (10 `compile_fail`: `document::guard`, `cause::ChangeMeta`,
  `stamped::Stamped`) and 0 in `ruse_tui`. They are type-level guards, so they are not optional.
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
  the 252.1 s, and the slowest binary takes 30.8 s.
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
| `rust` | ubuntu-24.04 (4 vCPU) | 37.0 s | 307 s (incl. doctests, 1.1 s) | 305.8 s over 132 lines, 4549 tests | 47.1 s (`ruse-tui` lib, 2054 tests), 20.7 s (`ruse-core` lib) | 7 m 40 s of 20 m |
| `rust-macos` | macos-latest | 88 s | 484 s | 479.9 s | 74.5 s, 31.6 s | **10 m 49 s of 15 m** |
| `rust-release` | ubuntu-24.04 | 175 s | 218 s | 217.2 s | 35.7 s, 14.8 s | 6 m 58 s of 30 m |

In the required `rust` job, the test step (344 s, build included) is 75 % of the job. `rust-macos` has
about 4 minutes of headroom left, and every slow PTY test added eats into it. #2791 measured the Linux test
run at 335 s on another run of the same day.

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
  cost is measured at 1.96 s locally and 1.1 s on Linux CI. Leaving them out would drop 10 `compile_fail`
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
| the controlling terminal | tests inherit the caller's foreground group and stdin | each test is a background process group | none found: `/dev/tty` is opened only in the editor under a test's PTY (`terminal/tty.rs`) and by the scripted LSP fixture, which also runs inside a PTY session |

The two suites passed in full both ways: nextest twice in #2791 plus once here, cargo test once here. So
no test depends on running in the same process as another, and none fails because of it.

The remaining risk runs the other way: a new test that touches process-wide state without the lock passes
under nextest but would race under a hand-run `cargo test`. That is the cost of the stricter model, and
review handles it as it does today.

### R3. Concurrency across binaries and test groups

- **Concurrency.** cargo test runs at most N threads, all from one binary. nextest runs N tests from any
  binaries, so PTY tests now overlap with the CPU-heavy lib tests (`cache_tests` 25.7 s,
  `a_huge_open_line_indent_level_is_clamped_to_the_ceiling` 16.3 s).
- **The CPU bounds (#2786).** The load-sensitive bounds in `resource_bounds.rs` measure thread CPU time,
  which overlap does not inflate the way it inflates wall time. #2786's failure happened under cargo test
  on CI, so it is not caused by cross-binary overlap.
- **No test groups in slice 1.** Three full nextest runs (at 6, 6 and 12 threads) passed with no group.
  A group (`[test-groups.<name>] max-threads = …` plus an `[[profile.default.overrides]]` filter) is added
  only for a test shown to fail when it overlaps another, with that issue named on the group. A group added
  by guess serialises tests and hides the fault it was meant to name.

### R4. Timeouts

```toml
[profile.default]
slow-timeout = { period = "60s", terminate-after = 6 }
```

- **The in-test guard fires first.** The in-test hang guards are 60 s (`tests/support/mod.rs::HANG_GUARD`
  and 18 file-local ones) and 300 s (`resource_bounds.rs`). Killing at 360 s leaves each guard to fail
  first, with its message. nextest's kill catches only a hang no guard covers (a deadlock in a `Drop`, a
  blocked join), and it names the test.
- **Today, nothing names the hung test.** Locally it hangs until verify's `STEP_TIMEOUT_S` (600 s);
  in CI it hangs until the job timeout (20 m Linux, 15 m macOS), and cargo prints only
  "has been running for over 60 seconds".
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

### R6. Retries: 0, with no exception

`retries = 0` in every profile, and `NEXTEST_RETRIES` / `--retries` is never set in CI or the registry. A
retry that passes turns a real flake into a green run. This repo's flakes are bugs with issues (#2786,
#1619, #2297), and the fix-the-rule practice depends on seeing them. No exception is justified now: no test
in the suite is a known flake kept on purpose, and a quarantined one is `#[ignore]`d with an entry in
`gov quarantine`, not retried.

### R7. Threads and load

- **Default concurrency.** nextest's default `test-threads` is the core count: 4 on the Linux runner,
  3 on `macos-latest`, 12 here. That matches cargo test's default, so CI concurrency does not change.
- **The cap variable changes.** nextest does not read `RUST_TEST_THREADS` (probed: with
  `RUST_TEST_THREADS=1` the four 500 ms probe tests still finished in 0.51 s; `NEXTEST_TEST_THREADS=1`
  took 2.13 s). The agent load cap (AGENTS.md, `ai-assisted-development.md`: `RUST_TEST_THREADS` ≤ ncpu/2)
  becomes `NEXTEST_TEST_THREADS` ≤ ncpu/2.
- **A stale cap must not be dropped silently.** `spec/verification.yaml` `step_env.pass` gains
  `NEXTEST_*`, keyed like `RUST_TEST_THREADS`, since the thread count can change whether a test passes.
  `verify` fails the `cargo-test` step, naming both variables, when `RUST_TEST_THREADS` is set and
  `NEXTEST_TEST_THREADS` is not. Without this, an agent's old cap would be ignored and the run would go to
  12 threads (Q3).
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
- **The pin is kept in step by a test.** `tools/tests/test_ci_registry.py` gains a check that every
  `tool: cargo-nextest@X` in the workflows equals `nextest-version.required`. The same pattern can cover
  `cargo-deny@0.22.3`, but that is out of scope. Renovate does not bump `tool:` pins (no custom manager),
  so they are bumped by hand, as for cargo-deny and cargo-fuzz.
- **Verify cache** (#2783): `tools/rusekit/verify/cache.py` `TOOL_PROBES` gains
  `"cargo-nextest": [["cargo", "nextest", "--version"]]`, and the cargo-step rule counts `cargo-nextest`.
  Without that, `tool_versions` returns `None` for the step and it is never cached. `.config/nextest.toml`
  is a tree file, so it is already in the key.

### R9. Output the verify runner reads

nextest writes everything to stderr: each failing test's `stdout ───` and `stderr ───` blocks indented
under its `FAIL [ t ] binary name` line, a `Summary` line, and exit status 100 (probed). The current
`failure_excerpt` looks for libtest's `---- name stdout ----` on stdout and would keep only the stderr
tail, which loses the panic message of every failing test but the last.

`failure_excerpt` and `_failed_targets` learn the nextest form:
- keep each `FAIL`, `SIGSEGV`, `TIMEOUT` or `LEAK` block up to the next status line, within
  `TEST_REPORT_LINES`;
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
| `spec/verification.yaml` | `cargo-test` → nextest, `needs: cargo-nextest`; new `cargo-doctest`; `step_env.pass` + `NEXTEST_*`; `ci_only` keys for the release lines |
| `.github/workflows/ci.yml:74` (`rust`) | install step + `cargo nextest run --workspace` + `cargo test --doc --workspace` |
| `.github/workflows/ci.yml:146` (`rust-macos`) | the same |
| `.github/workflows/ci.yml:203` (`rust-release`) | install step + `--release` forms of both |
| `.github/workflows/ci.yml` header comment (l. 9) | names the new commands |
| `.github/workflows/fuzz.yml:31` (`deep-properties`) | install step + `cargo nextest run --workspace --profile deep` |
| `.github/workflows/README.md` (l. 11, 16) | the job descriptions |
| `tools/tests/test_ci_registry.py` | the pin-equality check (R8). The command match itself needs no change: nextest's lines are one-line `cargo` runs |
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

**Merge gate.** The diff touches `.github/workflows/**`, so under AGENTS.md the implementation PR goes to
the maintainer and is never merged by an agent or with `--admin`. Before the PR, a `workflow_dispatch` run
of the branch measures the CI numbers this RFC can only estimate (§ Performance impact).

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
  every Rust PR. Recovery is the rollback below (one registry line and the CI lines), or a pin to the
  previous version. This is the main new risk, the same class as the cargo-deny install today.
- **A test that passes alone but fails in one process with others** is no longer caught by CI (R2). It still
  shows up when someone runs `cargo test` by hand. This is accepted: the default is the stricter model.
- **A healthy test flagged `LEAK` under heavy load.** The window is 1 s (R5). If it happens, raise the
  window with measured evidence in the PR, never turn `result` back to `pass` silently.
- **A hang.** The test is killed by name at 360 s (R4), instead of an unnamed job timeout.

## Security impact

- **A new binary in CI and on developer machines.** It runs with the job's read-only token.
- **Trust.** In CI, the download is hash-checked by the SHA-pinned action. Locally, `cargo install --locked`
  builds from crates.io source with nextest's own lockfile.
- **What it is.** Apache-2.0 OR MIT, maintained by the nextest-rs organisation. Tier 0: it ships in nothing,
  is linked into nothing, and sees only the test binaries cargo built.
- **What it adds.** No new network access, beyond the install.

## Performance impact

| Where | Today | Under nextest | Basis |
| --- | --- | --- | --- |
| local pre-push `cargo-test`, 6 threads | 343 s | 152-154 s + 1.96 s doctests | measured (#2791 and here) |
| local, 12 threads | 252.1 s | 84.5 s + 1.96 s | measured here |
| local CPU, 12 threads | 248 CPU-s | 274 CPU-s (+10 %) | measured here |
| CI `rust` test run (4 vCPU) | 307 s | ~150 s | **estimate**: the local ratio at a matched thread count (2.2× at 6) applied to 307 s, plus 1.1 s doctests and ~5 s for the install. Measured by the `workflow_dispatch` run before the implementation PR |
| CI `rust-macos` test run | 484 s of a 15-min job | ~220 s | **estimate**, same basis; measured with the same run |
| CI `rust-release` test run | 218 s | ~100 s | **estimate**, same basis |

The 4 and 3 CI cores spend most of the time waiting, as here (3.2 busy cores at 12 slots locally). So CI
could later raise `-j` above the core count. That is not part of this decision: it would change load on a
shared runner, and needs its own measurement.

## Compatibility & Migration

- **No user-facing change, and no on-disk format changes.**
- **For contributors:** one new tool to install, and a new name for the thread-cap variable.
- **Tests run as before:** no test needs a change to run under nextest (R2), and no test is `harness = false`
  (only the 24 criterion benches are, and neither runner runs them).
- **The `cargo test` habit stays valid** for single binaries.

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

- **Wall time:** 343 → 152-154 s at 6 threads and 252 → 84.5 s at 12, both measured. CI is estimated at
  ~2× (above).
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
  0.31-0.34 s here (`paste.rs`, `pty_e2e.rs`; macOS, unpacked debuginfo). Across 126 binaries, a relink of
  all of them after a lib change is about 40 CPU-s, about 7 s of wall time at 6 jobs. That is an
  **estimate** from the one-binary probe: the full relink was not run, to stay within the measurement
  budget. The Linux CI linker was not measured. The ceiling is CI's whole test build: 37 s on Linux, 88 s
  on macOS.
- **What it would save at run time.** Under `cargo test`, one merged binary would remove the series, and
  could come near nextest's slot schedule. **Not measured**, because the merge itself is the measurement,
  and that is the effort below.
- **Effort.** 126 files become modules of one crate:
  - 58 declare `mod support;`, and 17 use `#[path]` includes;
  - 61 carry a file-level `#![cfg(…)]` and 19 a file-level `#![allow(…)]`, which become module
    attributes;
  - 234 references to `apps/tui/tests/<file>.rs`, in 73 files, change, among them 18 `trace.verify` paths
    in `spec/PRD.yaml` and 19 evidence paths in `spec/design-requirements.yaml`;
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
- **Verdict:** a large, error-prone change that weakens isolation, for a saving that (a) gets without it.

### (d) nextest plus (c)

nextest already removes the series, so on top of (a), (c) saves only build and link time: about 7 s of
wall time per full relink here (estimate above), plus 128 fewer `--list` calls at the start of a run, not
measured. All of (c)'s breakage applies, and its isolation loss partly undoes (a)'s. **Not worth it now.**
It is worth revisiting if the test build, not the test run, comes to dominate the CI job (Re-evaluation).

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
- **Moving the doctests out of the gate.** They are 10 `compile_fail` type guards, and they cost 2 s.
- **`leak-timeout` at the 100 ms default with `result = "fail"`.** The lifeline's own 50 ms nap, under
  load, would fail healthy tests (R5).

## Trade-offs

- **Gained:** 55-66 % of the test wall time measured locally (about 190 s per pre-push at the agent cap),
  per-test hang and leak reports, and stricter isolation.
- **Paid:**
  - one external tool to install and pin;
  - 10 % more CPU, in a shorter, denser burst;
  - a verify parser to maintain;
  - in-process interference between tests is no longer exercised by any gate.

## Re-evaluation conditions

- The test build (compile and link), not the test run, dominates the `rust` job. Then reopen (c)/(d).
- libtest gains stable JSON output with per-test timing and a cross-binary scheduler, which would make (a)
  redundant.
- A nextest release breaks the required check twice in a milestone. Then reconsider the supply-chain
  weight, or pin harder.
- A test appears that needs to share a process with another test. That is not expected; it would need its
  own binary or a `cargo test` step.
- JUnit gets a consumer: RFC-0029 3C (R10).

## Open questions

1. **Leak window.** Is 1 s the right `leak-timeout` period (R5)? It could instead be 500 ms, measured under
   load once #2792 names its test.
2. **Fuzz workflow.** Should `deep-properties` (fuzz.yml) switch in the same PR, as proposed, or stay on
   `cargo test` until the PR jobs have run under nextest for one milestone?
3. **Stale cap.** Should verify **fail** when `RUST_TEST_THREADS` is set without `NEXTEST_TEST_THREADS`
   (proposed, R7), only warn, or copy the value across? Failing is loud but stops a run. Copying is quiet
   but hides the rename.
4. **Version.** Pin 0.9.152 now with the current install-action SHA, or bump the action first to reach
   0.9.154?
5. **Parallelism above the core count in CI** (Performance impact): leave it at the core count, as
   proposed, and measure it separately?

## Slice plan

1. **The switch** (one PR to the maintainer, since it is merge-gated):
   - all of R11;
   - before the PR, a `workflow_dispatch` run of the branch on both platforms;
   - the measured CI numbers recorded in the PR body and in this RFC's Performance table.
2. **#2792:** name the leaky test, fix its spawn pattern at every site, and keep `result = "fail"`.
3. **Later, with RFC-0029's 3B/3C slice:** JUnit in a CI profile, plus its consumer.
