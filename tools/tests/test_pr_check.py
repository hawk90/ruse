import io
import os
import tempfile
import unittest
from contextlib import redirect_stdout

from . import _support  # noqa: F401  (sys.path side effect)
from rusekit.change import pr_check  # noqa: E402


def _run(files, actor):
    """Run `pr check` in CI mode with a body that has NO gate block, over an explicit file list."""
    with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as fh:
        fh.write("Automated PR body — intentionally no ruse-gate:v1 block.\n")
        body = fh.name
    try:
        args = ["--pr-body", body, "--files", *files]
        if actor is not None:
            args += ["--actor", actor]
        with redirect_stdout(io.StringIO()):
            return pr_check.main(args)
    finally:
        os.remove(body)


class TestPrCheckBotGate(unittest.TestCase):
    def test_untrusted_author_without_block_fails(self):
        # A human PR with no gate block is rejected (the gate of record needs the declaration).
        self.assertEqual(_run([".github/labeler.yml"], actor="some-human"), 1)

    def test_missing_actor_without_block_fails(self):
        self.assertEqual(_run([".github/labeler.yml"], actor=None), 1)

    def test_trusted_bot_build_change_passes(self):
        # Dependabot bumping a CI action → derived kind 'build' (no required artifacts) → passes.
        self.assertEqual(_run([".github/workflows/ci.yml"], actor="dependabot[bot]"), 0)

    def test_trusted_renovate_build_change_passes(self):
        # Renovate (renovate.json replaces Dependabot) is trusted the same way.
        self.assertEqual(_run([".github/workflows/ci.yml"], actor="renovate[bot]"), 0)

    def test_trusted_bot_member_manifest_bump_passes(self):
        # A version bump in a member manifest is a build change, like the root manifest.
        files = ["Cargo.lock", "apps/tui/Cargo.toml", "crates/core/Cargo.toml", "pyproject.toml", "rust-toolchain.toml"]
        self.assertEqual(_run(files, actor="renovate[bot]"), 0)

    def test_trusted_bot_fuzz_lock_refresh_passes(self):
        # The fuzz crate is a separate workspace: a lock refresh touches both locks (#2040).
        files = ["Cargo.lock", "fuzz/Cargo.lock", "fuzz/Cargo.toml"]
        self.assertEqual(_run(files, actor="renovate[bot]"), 0)

    def test_trusted_bot_dupfind_lock_refresh_passes(self):
        # tools/dupfind is a separate workspace too (#2400): a lock refresh touches every lock.
        files = ["Cargo.lock", "fuzz/Cargo.lock", "tools/dupfind/Cargo.lock", "tools/dupfind/Cargo.toml"]
        self.assertEqual(_run(files, actor="renovate[bot]"), 0)

    def test_trusted_bot_dupfind_source_still_fails(self):
        self.assertEqual(_run(["tools/dupfind/Cargo.lock", "tools/dupfind/src/main.rs"], actor="renovate[bot]"), 1)

    def test_trusted_bot_fuzz_target_source_still_fails(self):
        self.assertEqual(_run(["fuzz/Cargo.lock", "fuzz/fuzz_targets/x.rs"], actor="renovate[bot]"), 1)

    def test_trusted_bot_manifest_and_source_still_fails(self):
        # The manifest exemption needs the WHOLE diff to be manifests.
        files = ["apps/tui/Cargo.toml", "apps/tui/src/main.rs"]
        self.assertEqual(_run(files, actor="renovate[bot]"), 1)

    def test_human_member_manifest_stays_gated(self):
        # Only trusted bots get the exemption.
        self.assertEqual(_run(["apps/tui/Cargo.toml"], actor="someone"), 1)

    def test_trusted_bot_straying_into_code_still_fails(self):
        # Safety: a bot diff that reaches implementation territory needs an `issue` artifact it
        # cannot supply, so the auto-declared contract still FAILS the artifact gate.
        self.assertEqual(_run(["crates/core/src/lib.rs"], actor="dependabot[bot]"), 1)


_GATE = """<!-- ruse-gate:v1 -->
```json
{"affected": {}, "allow_paths": [], "artifacts": {"issue": "#1"}, "contracts": {}, "forbid_paths": [],
 "goal": "test", "kind": "build", "v": 1}
```
"""


def _run_body(text, files, actor="some-human"):
    """Run `pr check` in CI mode over an explicit file list with the given PR body."""
    with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as fh:
        fh.write(text)
        body = fh.name
    try:
        with redirect_stdout(io.StringIO()):
            return pr_check.main(["--pr-body", body, "--files", *files, "--actor", actor])
    finally:
        os.remove(body)


class TestPrCheckAiDisclosure(unittest.TestCase):
    """#2266: a human PR body ticks exactly one AI-assistance line (ai-assisted-development.md)."""

    def test_one_line_ticked_passes(self):
        self.assertTrue(pr_check._ai_disclosure("- [x] AI-assisted\n")[0])
        self.assertTrue(pr_check._ai_disclosure("- [X] No significant AI assistance\n- [ ] AI-assisted\n")[0])

    def test_template_left_unticked_fails(self):
        ok, msg = pr_check._ai_disclosure("- [ ] No significant AI assistance\n- [ ] AI-assisted\n")
        self.assertFalse(ok)
        self.assertIn("neither", msg)

    def test_both_ticked_fails(self):
        ok, msg = pr_check._ai_disclosure("- [x] No significant AI assistance\n- [x] AI-assisted\n")
        self.assertFalse(ok)
        self.assertIn("both", msg)

    def test_a_mention_in_prose_is_not_a_tick(self):
        self.assertFalse(pr_check._ai_disclosure("We tick [x] AI-assisted below.\n")[0])

    def test_human_body_without_the_tick_fails_the_check(self):
        self.assertEqual(_run_body(_GATE, [".github/labeler.yml"]), 1)

    def test_human_body_with_the_tick_passes_the_check(self):
        self.assertEqual(_run_body(_GATE + "\n- [x] AI-assisted\n", [".github/labeler.yml"]), 0)

    def test_trusted_bot_is_exempt(self):
        self.assertEqual(_run_body(_GATE, [".github/labeler.yml"], actor="renovate[bot]"), 0)


if __name__ == "__main__":
    unittest.main()
