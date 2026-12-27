"""Stale repo paths fail loudly (RFC-0054 R7, #2822): a scan path that matches nothing, and a generator
whose output path is not its committed file."""
import contextlib
import glob
import io
import os
import re
import sys
import tempfile
import types
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit import live_paths, repo  # noqa: E402
from rusekit.arch import source_scan  # noqa: E402
from rusekit.gov import decision_consistency, rust_discipline, stale_paths  # noqa: E402


def _touch(root, rel, text=""):
    full = os.path.join(root, rel)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    with open(full, "w", encoding="utf-8") as fh:
        fh.write(text)


class TestDeadScanPaths(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        _touch(self.root, "src/live.rs")
        _touch(self.root, "src/deep/inner.rs")

    def tearDown(self):
        self.tmp.cleanup()

    def test_a_literal_path_that_does_not_exist_is_dead(self):
        self.assertEqual(live_paths.dead(self.root, ["src/live.rs", "src/gone.rs"]), ["src/gone.rs"])

    def test_a_glob_that_matches_nothing_is_dead_unless_optional(self):
        pats = ["src/**/*.rs", "gen/**/*.rs"]
        self.assertEqual(live_paths.dead(self.root, pats), ["gen/**/*.rs"])
        self.assertEqual(live_paths.dead(self.root, pats, optional=["gen/**/*.rs"]), [])

    def test_optional_never_excuses_a_literal_path(self):
        self.assertEqual(live_paths.dead(self.root, ["src/gone.rs"], optional=["src/gone.rs"]), ["src/gone.rs"])

    def test_source_scan_names_the_entry_of_a_planted_dead_path(self):
        arch = {"forbidden_module_edges": [{"from": "a", "to": "b", "scan": {
                    "paths": ["src/**/*.rs", "src/intercepts.rs"], "forbid": ["x"]}}],
                "txn_only_mutation": {"paths": ["src/**/*.rs"], "allow": ["src/moved.rs"], "forbid": ["y"]}}
        with mock.patch.object(repo, "ROOT", self.root):
            errors, _ = source_scan.check(arch)
        self.assertEqual(len(errors), 2, errors)
        self.assertIn("forbidden edge a → b: paths entry `src/intercepts.rs`: path does not exist", errors[0])
        self.assertIn("txn_only_mutation: allow entry `src/moved.rs`: path does not exist", errors[1])

    def test_rust_discipline_fails_on_a_dead_source_glob(self):
        with mock.patch.object(rust_discipline, "ROOT", self.root), \
                mock.patch.object(rust_discipline, "SRC_GLOBS", ["src/**/*.rs", "apps/*/src/**/*.rs"]):
            rules = [f["rule"] for f in rust_discipline.scan_source()]
        self.assertEqual(rules, ["dead-scan-path"])

    def test_decision_consistency_fails_on_a_dead_spec_glob(self):
        with mock.patch.object(decision_consistency, "SPEC_GLOBS", ("spec/**/*.nothing",)), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(decision_consistency.main([]), 1)
        self.assertIn("SPEC_GLOBS entry `spec/**/*.nothing`", out.getvalue())

    def test_verification_gate_and_cache_exclude(self):
        doc = {"steps": [{"name": "a", "gate_on": "Cargo.toml", "cache_exclude": ["src/*.rs", "docs/**/*.md"]}]}
        errors = stale_paths.verification(self.root, doc)
        self.assertEqual(len(errors), 2, errors)
        self.assertIn("gate_on `Cargo.toml`", errors[0])
        self.assertIn("cache_exclude `docs/**/*.md`", errors[1])

    def test_exemption_tables(self):
        errors = stale_paths.tables(self.root, {"src/live.rs": "", "src/old.rs": ""}, {("src/gone.rs", "f"): ""},
                                    {("docs/a.md", "x"): ""})
        self.assertEqual([e.split("`")[1] for e in errors], ["src/old.rs", "src/gone.rs", "docs/a.md"])

    def test_keyed_constants(self):
        mod = types.ModuleType("planted_keyed")
        mod.ONE, mod.MANY = "src/live.rs", ("src/live.rs", "src/gone.rs")
        mod.AXES = [{"corpus": "tests/corpus.yaml", "binary": "nvim", "argv": lambda: []}]
        with mock.patch.dict(sys.modules, {"planted_keyed": mod}):
            errors = stale_paths.keyed(self.root, [("planted_keyed", c) for c in ("ONE", "MANY", "AXES")])
        self.assertEqual([e.split("`")[1] for e in errors], ["src/gone.rs", "tests/corpus.yaml"])

    def test_generator_headers(self):
        _touch(self.root, "spec/a.yaml", "# GENERATED\ngenerator: tools/parity/gone.py\n")
        _touch(self.root, "tools/parity/here.py")
        _touch(self.root, "spec/b.yaml", "generator: tools/parity/here.py\n")
        self.assertEqual(len(stale_paths.generator_headers(self.root)), 1)

    def test_the_repository_has_no_stale_path(self):
        self.assertEqual(stale_paths.run(repo.ROOT), [])
        import yaml
        with open(repo.path("spec/architecture.yaml"), encoding="utf-8") as fh:
            arch = yaml.safe_load(fh)
        blocks = [e["scan"] for e in arch["forbidden_module_edges"] if e.get("scan")] + [arch["txn_only_mutation"]]
        self.assertEqual([e for b in blocks for e in source_scan.dead_paths("spec", b)], [])


class TestGeneratorOutputs(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        _touch(self.root, "src/table.rs", "old")

    def tearDown(self):
        self.tmp.cleanup()

    def test_the_committed_file_is_returned(self):
        p = os.path.join(self.root, "src/table.rs")
        self.assertEqual(str(live_paths.committed_output(p, "gen")), p)

    def test_a_missing_output_directory_fails(self):
        with self.assertRaises(live_paths.StaleOutput) as cm:
            live_paths.committed_output(os.path.join(self.root, "src/moved/table.rs"), "gen")
        self.assertIn("output directory", str(cm.exception))
        self.assertFalse(os.path.exists(os.path.join(self.root, "src/moved")))

    def test_a_missing_output_file_fails(self):
        with self.assertRaises(live_paths.StaleOutput) as cm:
            live_paths.committed_output(os.path.join(self.root, "src/new_table.rs"), "gen")
        self.assertIn("not a committed file", str(cm.exception))

    def test_an_override_needs_only_its_directory(self):
        default = os.path.join(self.root, "src/table.rs")
        self.assertTrue(live_paths.output(os.path.join(self.root, "src/scratch.json"), default, "gen"))
        with self.assertRaises(live_paths.StaleOutput):
            live_paths.output(os.path.join(self.root, "nowhere/scratch.json"), default, "gen")
        with self.assertRaises(live_paths.StaleOutput):
            live_paths.output(os.path.join(self.root, "src/table.rs.gone"), os.path.join(self.root, "src/table.rs.gone"), "gen")

    def test_a_generator_with_a_stale_constant_writes_nothing(self):
        sys.path.insert(0, os.path.join(_support.TOOLS, "parity"))
        try:
            import gen_ex_table
        finally:
            sys.path.pop(0)
        with mock.patch.object(repo, "ROOT", self.root), \
                mock.patch.object(gen_ex_table, "TABLE", "src/moved/table.rs"), \
                mock.patch.object(gen_ex_table, "load_inventory", return_value={"items": []}):
            with self.assertRaises(live_paths.StaleOutput):
                gen_ex_table.main([])
        self.assertFalse(os.path.exists(os.path.join(self.root, "src/moved")))

    def test_generator_table_reports_a_missing_output(self):
        mod = types.ModuleType("planted_gen")
        mod.OUT, mod.DIR = "src/gone.rs", "src"
        with mock.patch.dict(sys.modules, {"planted_gen": mod}):
            errors = stale_paths.generators(self.root, [("planted_gen", "OUT", "file"),
                                                         ("planted_gen", "DIR", "dir")])
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("planted_gen.py OUT `src/gone.rs`", errors[0])


class TestLoadersFailOnAMissingFile(unittest.TestCase):
    def test_each_fixed_file_loader_raises(self):
        from rusekit.gov import (constitution, contracts, fitness, implementable, parity_coverage,
                                 parity_discovery, perf, quarantine, ratchet, waivers)
        loaders = {
            "quarantine.load": quarantine.load,
            "parity_coverage.upstream_roles": parity_coverage.upstream_roles,
            "parity_coverage.backlog_ids": parity_coverage.backlog_ids,
            "implementable._load": lambda: implementable._load(implementable.PRD),
            "ratchet._load": lambda: ratchet._load(ratchet.BASELINE),
            "parity_discovery._load": lambda: parity_discovery._load(parity_discovery.UPSTREAMS),
            "parity_discovery._read": lambda: parity_discovery._read(parity_discovery.OPT_TABLE),
            "perf.registered_benches": perf.registered_benches,
            "constitution.load": constitution.load,
            "waivers.load": waivers.load,
            "fitness.load": fitness.load,
            "contracts.load": contracts.load,
        }
        with tempfile.TemporaryDirectory() as root, mock.patch.object(repo, "ROOT", root):
            for name, load in loaders.items():
                with self.subTest(loader=name), self.assertRaises(live_paths.StalePath):
                    load()

    def test_a_stale_path_fails_its_checker_and_the_next_one_still_runs(self):
        from rusekit.gov import constitution, quarantine
        rcs = []
        with contextlib.redirect_stdout(io.StringIO()) as out:
            with tempfile.TemporaryDirectory() as root, mock.patch.object(repo, "ROOT", root):
                rcs.append(quarantine.main([]))
            rcs.append(constitution.main([]))
        self.assertEqual(rcs, [1, 0])
        self.assertIn("tests/quarantine.yaml does not exist", out.getvalue())

    def test_every_checker_that_requires_a_path_reports_it(self):
        for path in glob.glob(os.path.join(_support.TOOLS, "rusekit", "gov", "*.py")):
            with open(path, encoding="utf-8") as fh:
                src = fh.read()
            if "live_paths.require(" in src:
                with self.subTest(checker=os.path.basename(path)):
                    self.assertIn("@live_paths.reports_stale\ndef main(", src)


class TestTablesMatchTheCode(unittest.TestCase):
    CALL = re.compile(r"\blive_paths\.(?:committed_output|committed_dir|output)\(")
    SKIP_SHAPES = (
        re.compile(r"except FileNotFoundError:\s*\n\s*return (?:\{\}|\"\"|''|\[\]|set\(\)|None)\s"),
        re.compile(r"if [^\n]*?(?:\bor\s+)?not os\.path\.(?:isfile|exists|isdir)\([^\n]*\):\s*\n\s*"
                   r"(?:return (?:\{\}|\"\"|\[\]|set\(\)|None)\s|continue\b)"),
    )

    def _modules(self, pattern):
        out = {}
        for path in glob.glob(os.path.join(_support.TOOLS, pattern), recursive=True):
            rel = os.path.relpath(path, _support.TOOLS).replace(os.sep, "/")
            if rel.startswith("tests/") or rel == "rusekit/live_paths.py":
                continue
            with open(path, encoding="utf-8") as fh:
                out[rel[:-3].replace("/", ".")] = fh.read()
        return out

    def test_every_generator_that_checks_its_output_is_listed_and_back(self):
        callers = {m for m, src in self._modules("**/*.py").items() if self.CALL.search(src)}
        self.assertEqual(callers, {m for m, _, _ in stale_paths.GENERATORS})

    def test_every_checker_that_skips_a_missing_path_has_its_constants_keyed(self):
        skippers = {m for m, src in self._modules("rusekit/gov/*.py").items()
                    if any(p.search(src) for p in self.SKIP_SHAPES)}
        self.assertTrue(skippers <= {m for m, _ in stale_paths.KEYED}, skippers)

    def test_the_skip_shapes_are_seen(self):
        self.assertTrue(self.SKIP_SHAPES[0].search("    except FileNotFoundError:\n        return {}\n"))
        self.assertTrue(self.SKIP_SHAPES[1].search("    if not os.path.isfile(p):\n        return []\n"))
        self.assertTrue(self.SKIP_SHAPES[1].search("    if yaml is None or not os.path.isfile(p):\n        return []\n"))
        self.assertTrue(self.SKIP_SHAPES[1].search("    if yaml is None or not os.path.isdir(d):\n        return []\n"))


class TestHeadersAndProfiles(unittest.TestCase):
    def test_a_rust_generated_header_names_a_live_generator(self):
        with tempfile.TemporaryDirectory() as root:
            _touch(root, "tools/parity/here.py")
            _touch(root, "crates/k/src/a.rs", "// @generated by tools/parity/gone.py. Do not edit.\n")
            _touch(root, "crates/k/src/live.rs", "// GENERATED by tools/parity/here.py — do not edit.\n")
            _touch(root, "crates/k/tests/b/cases.rs", "// GENERATED by tools/parity/old.py — do not edit.\n")
            _touch(root, "apps/t/tests/c.rs", "// @generated by tools/parity/old_app.py\n")
            _touch(root, "tests/parity/x/corpus.yaml", "# generator: tools/parity/old_corpus.py\n")
            errors = stale_paths.generator_headers(root)
        self.assertEqual([e.split(":")[0] for e in errors],
                         ["apps/t/tests/c.rs", "crates/k/src/a.rs", "crates/k/tests/b/cases.rs",
                          "tests/parity/x/corpus.yaml"])

    def test_context_profile_paths(self):
        with tempfile.TemporaryDirectory() as root:
            _touch(root, "spec/PROJECT.md")
            _touch(root, "docs/live.md")
            prof = {"always_include": ["PROJECT.md", "GONE.md"],
                    "profiles": {"p": {"include": ["F-001", "../docs/live.md#x", "../docs/moved.md#y", "Z-9"]}}}
            errors, warns = live_paths.context_profile_paths(prof, root, lambda inc: inc == "F-001")
        self.assertEqual(len(errors), 2, errors)
        self.assertIn("always_include 'GONE.md'", errors[0])
        self.assertIn("include '../docs/moved.md#y' names a path", errors[1])
        self.assertEqual(len(warns), 1)
        self.assertIn("'Z-9'", warns[0])


if __name__ == "__main__":
    unittest.main()
