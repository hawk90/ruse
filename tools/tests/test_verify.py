import os
import sys
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit.verify import run


CARGO_TEST_STDOUT = """
running 2 tests
test ok_one ... ok
test bad_one ... FAILED

failures:

---- bad_one stdout ----

thread 'bad_one' panicked at apps/tui/tests/x.rs:9:5:
no "LINE3 B" on screen: after 10.00s
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    bad_one

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
"""

CARGO_TEST_STDERR = """   Compiling ruse-tui v0.0.0
    Finished `test` profile [unoptimized + debuginfo] target(s) in 9.1s
     Running tests/x.rs (target/debug/deps/x-0123)
error: test failed, to rerun pass `-p ruse-tui --test x`
"""


class TestFailureExcerpt(unittest.TestCase):
    def test_a_failing_cargo_test_shows_its_panic_message(self):
        lines = run.failure_excerpt(CARGO_TEST_STDOUT, CARGO_TEST_STDERR)
        text = "\n".join(lines)
        self.assertIn("---- bad_one stdout ----", text)
        self.assertIn("thread 'bad_one' panicked at apps/tui/tests/x.rs:9:5:", text)
        self.assertIn('no "LINE3 B" on screen', text)
        self.assertIn("error: test failed", text)
        self.assertNotIn("test ok_one ... ok", text)

    def test_a_long_stderr_keeps_its_first_diagnostic_and_its_tail(self):
        err = ["    Checking ruse-tui"] * 3
        err += ["error: this loop never actually loops", "  --> apps/tui/src/a.rs:3:1"]
        err += [f"  | context {i}" for i in range(100)]
        err += [f"summary {i}" for i in range(8)]
        lines = run.failure_excerpt("", "\n".join(err))
        self.assertEqual(lines[0], "error: this loop never actually loops")
        self.assertIn("...", lines)
        self.assertEqual(lines[-8:], [f"summary {i}" for i in range(8)])
        self.assertLessEqual(len(lines), run.STDERR_HEAD_LINES + 1 + run.STDERR_TAIL_LINES)

    def test_a_short_stderr_is_shown_whole_once(self):
        lines = run.failure_excerpt("", "error: one\nsecond line")
        self.assertEqual(lines, ["error: one", "second line"])

    def test_the_test_report_is_bounded(self):
        out = "---- t stdout ----\n" + "\n".join(f"l{i}" for i in range(500)) + "\nfailures:\n"
        lines = run.failure_excerpt(out, "")
        self.assertEqual(len(lines), run.TEST_REPORT_LINES + 1)
        self.assertTrue(lines[-1].startswith("... (381 more lines"))

    def test_every_failing_binary_is_named_past_the_bounds(self):
        # #2197: with --no-fail-fast each failing binary prints its report; the bounds (report lines, stderr head
        # and tail) must not hide that later binaries failed too. Past 40 rerun lines the head cuts them.
        out = "".join(f"---- t{i} stdout ----\n" + "\n".join(f"l{j}" for j in range(200)) + "\nfailures:\n"
                      for i in range(3))
        err = [f"error: test failed, to rerun pass `-p ruse-tui --test b{i}`" for i in range(60)]
        # Cargo's own stderr shape (probed on cargo 1.100 with three failing binaries).
        err += ["error: 60 targets failed:"] + [f"    `-p ruse-tui --test b{i}`" for i in range(60)]
        text = "\n".join(run.failure_excerpt(out, "\n".join(err)))
        for i in range(60):
            self.assertIn(f"error: test failed, to rerun pass `-p ruse-tui --test b{i}`", text)

    def test_a_single_failing_binary_is_not_listed_twice(self):
        lines = run.failure_excerpt(CARGO_TEST_STDOUT, CARGO_TEST_STDERR)
        self.assertEqual(sum("to rerun pass" in ln for ln in lines), 1)
        self.assertNotIn("failing test binaries:", lines)


class TestStepTimeout(unittest.TestCase):
    """#2279: the per-step limit scales with how oversubscribed the machine is."""

    def test_an_idle_or_normally_loaded_machine_keeps_the_base_limit(self):
        self.assertEqual(run.step_timeout(0.5, 12), (600, ""))
        self.assertEqual(run.step_timeout(12.0, 12), (600, ""))

    def test_an_unknown_load_keeps_the_base_limit(self):
        self.assertEqual(run.step_timeout(None, 12), (600, ""))
        self.assertEqual(run.step_timeout(30.0, None), (600, ""))

    def test_an_oversubscribed_machine_scales_the_limit_and_says_why(self):
        self.assertEqual(run.step_timeout(24.0, 12), (1200, "load 24.0 on 12 CPUs"))

    def test_the_scale_is_capped(self):
        self.assertEqual(run.step_timeout(300.0, 12), (2400, "load 300.0 on 12 CPUs"))

    def test_a_raised_limit_is_recorded_and_named_on_timeout(self):
        st = {"name": "slow", "cmd": [sys.executable, "-c", "import time; time.sleep(5)"]}
        with mock.patch.object(run, "_current_load", return_value=(24.0, 12)), \
                mock.patch.object(run, "STEP_TIMEOUT_S", 1):
            r = run._run_step(st, dict(os.environ))
        self.assertEqual(r["exit_code"], 124)
        self.assertEqual((r["timeout_s"], r["timeout_reason"]), (2, "load 24.0 on 12 CPUs"))
        self.assertIn("timed out after 2s (load 24.0 on 12 CPUs)", r["stderr_tail"])


if __name__ == "__main__":
    unittest.main()
