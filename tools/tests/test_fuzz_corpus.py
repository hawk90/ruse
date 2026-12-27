"""Every cargo-fuzz target has a committed seed corpus and is in the weekly matrix (#1319).

The PR `fuzz-smoke` job (ci.yml) runs each target from `fuzz/corpus/<target>/`, and the weekly fuzz.yml
starts from the same directory; a target without seeds starts from nothing, and one missing from the matrix
never gets its long run.
"""
import os
import re
import tomllib
import unittest

import yaml

from . import _support  # noqa: F401

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
FUZZ = os.path.join(ROOT, "fuzz")


def _targets() -> list[str]:
    with open(os.path.join(FUZZ, "Cargo.toml"), "rb") as fh:
        return [b["name"] for b in tomllib.load(fh).get("bin", [])]


class TestFuzzCorpus(unittest.TestCase):
    def test_every_target_has_seeds(self):
        targets = _targets()
        self.assertTrue(targets, "fuzz/Cargo.toml declares no [[bin]] target")
        for t in targets:
            with self.subTest(target=t):
                d = os.path.join(FUZZ, "corpus", t)
                seeds = os.listdir(d) if os.path.isdir(d) else []
                self.assertTrue(seeds, f"fuzz/corpus/{t}/ has no seed")

    def test_every_corpus_belongs_to_a_target(self):
        d = os.path.join(FUZZ, "corpus")
        stale = sorted(set(os.listdir(d)) - set(_targets())) if os.path.isdir(d) else []
        self.assertEqual(stale, [], "fuzz/corpus/ holds a directory for no fuzz target")

    def test_the_weekly_matrix_runs_every_target(self):
        with open(os.path.join(ROOT, ".github", "workflows", "fuzz.yml"), encoding="utf-8") as fh:
            matrix = yaml.safe_load(fh)["jobs"]["fuzz"]["strategy"]["matrix"]["target"]
        self.assertEqual(sorted(matrix), sorted(_targets()))

    def test_every_tty_decode_seed_opens_the_reply_kinds_it_holds(self):
        # `fuzz_entry::tty_decode`: the first byte is the flags (8 dcs, 16 osc, 32 apc), the second the read size.
        # A string reply opens only while a query of its kind is out (#2680), so a seed that holds one under
        # flags without that kind runs it as keys and no longer reaches the reply path.
        bit = {b"P": 8, b"]": 16, b"_": 32}
        d = os.path.join(FUZZ, "corpus", "tty_decode")
        for name in sorted(os.listdir(d)):
            with open(os.path.join(d, name), "rb") as fh:
                data = fh.read()
            if not data:
                continue
            flags, body = data[0], data[2:]
            # `decode::opens_reply`: a digit after the introducer, or `G` after `ESC _`.
            for m in re.finditer(rb"\x1b([P\]_])([0-9G])", body):
                intro, first = m.group(1), m.group(2)
                if first == b"G" and intro != b"_":
                    continue
                with self.subTest(seed=name, at=m.start()):
                    self.assertTrue(flags & bit[intro], f"{name}: flags {flags:#04x} miss ESC {intro!r} replies")


if __name__ == "__main__":
    unittest.main()
