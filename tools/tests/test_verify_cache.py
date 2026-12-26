"""The verify pass cache (#2783): a step that passed on the same inputs is skipped, and only then."""
import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit import repo
from rusekit.verify import cache, run

REGISTRY = """version: 1
steps:
  - { name: build, scope: rust, needs: cargo, cmd: [cargo, test], cache_exclude: ["docs/**", "*.md", "spec/**"] }
  - { name: msrv, scope: rust, needs: cargo, cmd: [cargo, "+1.97", check], cache_exclude: ["docs/**", "*.md", "spec/**"] }
  - { name: history, scope: spec_docs, needs: python3, cmd: [python3, h.py], cache_head: "reads the log" }
  - { name: online, scope: spec_docs, needs: python3, cmd: [python3, n.py], no_cache: "asks GitHub" }
"""


def _load(path):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def _git(root, *args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                   cwd=root, check=True, capture_output=True)


class CacheRepo(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp(prefix="verify-cache-")
        self.addCleanup(shutil.rmtree, self.root)
        self.write("spec/verification.yaml", REGISTRY)
        self.write("src/lib.rs", "pub fn f() {}\n")
        self.write("Cargo.lock", "version = 4\n")
        self.write("docs/guide.md", "# guide\n")
        self.write("README.md", "# readme\n")
        _git(self.root, "init", "-q")
        _git(self.root, "add", "-A")
        _git(self.root, "commit", "-qm", "init")
        self.versions = {"rustc -vV": "rustc 1.100.1", "cargo -vV": "cargo 1.100.1",
                         "rustc +1.97 -vV": "rustc 1.97.0", "cargo +1.97 -vV": "cargo 1.97.0"}
        self.env = {"HOME": "/h", "RUST_TEST_THREADS": "6", "CARGO_BUILD_JOBS": "6"}
        self.codes = {}
        self.ran = []
        self.during = {}
        root = mock.patch.object(repo, "ROOT", self.root)
        root.start()
        self.addCleanup(root.stop)
        which = mock.patch.object(run.shutil, "which", return_value="/usr/bin/true")
        which.start()
        self.addCleanup(which.stop)

    def write(self, rel, text):
        p = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)

    def commit(self, msg="change"):
        _git(self.root, "add", "-A")
        _git(self.root, "commit", "-qm", msg)

    def _probe(self, argv, _cwd):
        return self.versions.get(" ".join(argv))

    def _run_step(self, st):
        self.ran.append(st["name"])
        if st["name"] in self.during:
            self.during[st["name"]]()
        return {"step": st["name"], "command": " ".join(st["cmd"]), "exit_code": self.codes.get(st["name"], 0),
                "duration_ms": 4321, "stderr_tail": "", "_excerpt": []}

    def verify(self, *args):
        self.ran = []
        out = io.StringIO()
        factory = lambda: cache.Keyer(self.root, run_probe=self._probe, environ=dict(self.env))  # noqa: E731
        argv = ["--full", *args] if "--issue" in args else ["--full", "--no-record", *args]
        with contextlib.redirect_stdout(out):
            code = run.main(argv, run_step=self._run_step, keyer_factory=factory)
        return code, list(self.ran), out.getvalue()

    def assert_reruns(self, step, change):
        self.verify()
        change()
        self.assertIn(step, self.verify()[1])

    def assert_cached(self, step, change=lambda: None):
        self.verify()
        change()
        code, ran, out = self.verify()
        self.assertEqual(code, 0, out)
        self.assertNotIn(step, ran)
        self.assertRegex(out, rf"{step}\s+cached \(passed at [0-9a-f]+\)")


class TestWhatSkips(CacheRepo):
    def test_a_docs_only_change_skips_the_cargo_step(self):
        def docs():
            self.write("docs/guide.md", "# guide, edited\n")
            self.write("README.md", "# readme, edited\n")
            self.commit()
        self.assert_cached("build", docs)
        self.assertNotIn("msrv", self.ran)

    def test_unchanged_inputs_skip_every_cacheable_step(self):
        self.assertEqual(self.verify()[1], ["build", "msrv", "history", "online"])
        self.assertEqual(self.verify()[1], ["online"])

    def test_a_job_count_does_not_change_the_key(self):
        self.assert_cached("build", lambda: self.env.update(CARGO_BUILD_JOBS="2", CARGO_TERM_COLOR="never"))


class TestWhatReruns(CacheRepo):
    def test_a_changed_rust_file(self):
        def rs():
            self.write("src/lib.rs", "pub fn g() {}\n")
            self.commit()
        self.assert_reruns("build", rs)

    def test_a_changed_cargo_lock(self):
        self.assert_reruns("build", lambda: self.write("Cargo.lock", "version = 4\n# changed\n"))

    def test_an_uncommitted_edit(self):
        self.assert_reruns("build", lambda: self.write("src/lib.rs", "pub fn h() {}\n"))

    def test_an_untracked_file(self):
        self.assert_reruns("build", lambda: self.write("src/new.rs", "\n"))

    def test_a_file_git_starts_tracking(self):
        self.write("src/new.rs", "\n")
        self.assert_reruns("build", lambda: _git(self.root, "add", "src/new.rs"))

    def test_an_executable_bit(self):
        self.assert_reruns("build", lambda: os.chmod(os.path.join(self.root, "src/lib.rs"), 0o755))

    def test_a_deleted_file(self):
        self.assert_reruns("build", lambda: os.remove(os.path.join(self.root, "Cargo.lock")))

    def test_a_changed_toolchain(self):
        self.assert_reruns("build", lambda: self.versions.update({"rustc -vV": "rustc 1.101.0"}))

    def test_the_msrv_toolchain_keys_only_its_step(self):
        self.verify()
        self.versions["rustc +1.97 -vV"] = "rustc 1.97.1"
        self.assertEqual(self.verify()[1], ["msrv", "online"])

    def test_an_unreadable_toolchain_is_not_cached(self):
        del self.versions["cargo -vV"]
        self.verify()
        self.assertIn("build", self.verify()[1])

    def test_a_changed_key_env_var(self):
        for var, value in (("RUST_TEST_THREADS", "1"), ("PROPTEST_CASES", "10"), ("RUSE_SCHED", "x"),
                           ("RUSTFLAGS", "-Cdebuginfo=0"), ("HOME", "/other")):
            with self.subTest(var=var):
                self.assert_reruns("build", lambda: self.env.update({var: value}))

    def test_a_changed_command(self):
        def cmd():
            with open(os.path.join(self.root, "spec/verification.yaml"), encoding="utf-8") as fh:
                text = fh.read()
            self.write("spec/verification.yaml", text.replace("cmd: [cargo, test]", "cmd: [cargo, test, -q]"))
        self.verify()
        cmd()
        self.assertIn("build", self.verify()[1])

    def test_a_cache_head_step_reruns_on_a_new_commit_only(self):
        self.verify()
        self.assertNotIn("history", self.verify()[1])
        _git(self.root, "commit", "-q", "--allow-empty", "-m", "next")
        self.assertIn("history", self.verify()[1])

    def test_a_no_cache_step_always_runs(self):
        self.verify()
        self.assertIn("online", self.verify()[1])

    def test_no_cache_runs_every_step(self):
        self.verify()
        code, ran, out = self.verify("--no-cache")
        self.assertEqual(ran, ["build", "msrv", "history", "online"])
        self.assertNotIn("cached (passed", out)


class TestWhatIsStored(CacheRepo):
    def test_a_failed_step_is_never_cached(self):
        self.codes["build"] = 1
        self.assertEqual(self.verify()[0], 1)
        code, ran, _ = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("build", ran)
        stored = [_load(os.path.join(d, f)) for d, _, fs in os.walk(self.root) for f in fs
                  if "verify-cache" in d and f.endswith(".json")]
        self.assertNotIn("build", [r["step"] for r in stored])

    def test_a_failed_entry_on_disk_is_not_a_hit(self):
        self.verify()
        cdir = cache.cache_dir()
        for name in os.listdir(cdir):
            p = os.path.join(cdir, name)
            rec = _load(p)
            rec["exit_code"] = 1
            with open(p, "w", encoding="utf-8") as fh:
                json.dump(rec, fh)
        self.assertIn("build", self.verify()[1])

    def test_a_tree_changed_during_the_step_is_not_cached(self):
        self.during["build"] = lambda: self.write("src/lib.rs", "pub fn during() {}\n")
        self.verify()
        self.during.clear()
        self.write("src/lib.rs", "pub fn f() {}\n")
        self.assertIn("build", self.verify()[1])

    def test_a_no_cache_run_still_stores_its_passes(self):
        self.verify("--no-cache")
        self.assertNotIn("build", self.verify()[1])

    def test_the_cache_is_shared_by_worktrees(self):
        self.verify()
        wt = os.path.join(self.root, "..", os.path.basename(self.root) + "-wt")
        _git(self.root, "worktree", "add", "-q", "--detach", wt)
        self.addCleanup(shutil.rmtree, wt, True)
        with mock.patch.object(repo, "ROOT", wt):
            ran = []
            out = io.StringIO()
            factory = lambda: cache.Keyer(wt, run_probe=self._probe, environ=dict(self.env))  # noqa: E731
            with contextlib.redirect_stdout(out):
                run.main(["--full", "--no-record"], run_step=lambda st: ran.append(st["name"]) or
                         self._run_step(st), keyer_factory=factory)
        self.assertNotIn("build", ran, out.getvalue())

    def test_entries_are_written_whole(self):
        self.verify()
        names = os.listdir(cache.cache_dir())
        self.assertTrue(names)
        self.assertFalse([n for n in names if n.startswith(".tmp-")])
        for n in names:
            self.assertEqual(_load(os.path.join(cache.cache_dir(), n))["exit_code"], 0)

    def test_a_corrupt_entry_is_a_miss(self):
        self.verify()
        for n in os.listdir(cache.cache_dir()):
            with open(os.path.join(cache.cache_dir(), n), "w") as fh:
                fh.write("{")
        self.assertIn("build", self.verify()[1])


class TestReporting(CacheRepo):
    def test_the_evidence_records_a_cached_step_with_its_original_duration(self):
        work = tempfile.mkdtemp(prefix="verify-work-")
        self.addCleanup(shutil.rmtree, work)
        with mock.patch.object(repo, "work_dir", return_value=work):
            self.verify("--issue", "1")
            self.verify("--issue", "1")
        with open(os.path.join(work, "evidence.json"), encoding="utf-8") as fh:
            cmds = {c["step"]: c for c in json.load(fh)["commands"]}
        self.assertIs(cmds["build"]["cached"], True)
        self.assertEqual(cmds["build"]["duration_ms"], 4321)
        self.assertEqual(cmds["build"]["exit_code"], 0)
        self.assertRegex(cmds["build"]["cached_commit"], r"^[0-9a-f]+$")
        self.assertIs(cmds["online"]["cached"], False)

    def test_list_shows_which_steps_are_cached(self):
        self.verify()
        code, ran, out = self.verify("--list")
        self.assertEqual(ran, [])
        self.assertRegex(out, r"build: cached \(passed at [0-9a-f]+\)")
        self.assertIn("online: runs (never cached: asks GitHub)", out)


class TestKeyParts(unittest.TestCase):
    def test_globs(self):
        m = cache.matcher(["*.md", "docs/**", "spec/*.yaml"])
        self.assertTrue(m("README.md"))
        self.assertFalse(m("apps/tui/tests/fixtures/journal/README.md"))
        self.assertTrue(m("docs/a/b.md"))
        self.assertFalse(m("docsx/a"))
        self.assertTrue(m("spec/PRD.yaml"))
        self.assertFalse(m("spec/parity/upstreams.yaml"))
        self.assertTrue(cache.matcher(["**/*.rs"])("a.rs"))
        self.assertFalse(cache.matcher([])("a"))

    def test_result_env(self):
        env = {"RUST_TEST_THREADS": "6", "CARGO_BUILD_JOBS": "6", "CARGO_TERM_COLOR": "always",
               "CARGO_HOME": "/c", "PROPTEST_CASES": "9", "RUSE_X": "1", "PATH": "/bin", "TMUX": "/s,1,0",
               "EDITOR": "vi"}
        self.assertEqual(cache.result_env(env), ["CARGO_HOME=/c", "PROPTEST_CASES=9", "RUSE_X=1",
                                                 "RUST_TEST_THREADS=6", "TMUX set"])

    def test_registry_cache_fields_are_checked(self):
        bad = ({"cache_exclude": "docs/**"}, {"cache_exclude": ["/abs"]}, {"cache_exclude": ["!neg"]},
               {"cache_head": ""}, {"no_cache": True}, {"no_cache": "r", "cache_exclude": ["docs/**"]})
        for extra in bad:
            with self.subTest(extra=extra):
                with self.assertRaises(run.RegistryError):
                    run._check_cache_fields({"name": "x", **extra})


LITERAL = re.compile(r'"((?:[^"\\\n]|\\.)*)"')


def excluded_names(rel: str, text: str, steps: list[dict]) -> list[str]:
    """String literals in a Rust source that name, as a repo path, a path some step's key excludes."""
    found = []
    matchers = [(st["name"], cache.matcher(st["cache_exclude"])) for st in steps]
    for lit in LITERAL.findall(text):
        if "/" not in lit or any(c in lit for c in " \\{}\t"):
            continue
        path = re.sub(r"^(?:\.?/|\.\./)+", "", lit)
        found += [f"{rel}: {lit!r} is excluded from {name}'s key" for name, m in matchers if m(path)]
    return found


class TestRustReadsNoExcludedPath(unittest.TestCase):
    """The cargo steps' exclusions hold only while no Rust source names an excluded path: a string literal
    that looks like a repo path (include_str!, a CARGO_MANIFEST_DIR join, a fixture name) is resolved to
    repo-relative form and must not match its step's `cache_exclude`."""

    def test_no_rust_literal_names_an_excluded_path(self):
        steps = [s for s in run._load_steps() if s["cache_exclude"]]
        self.assertTrue(steps)
        code, out = repo._git("ls-files", "-co", "--exclude-standard")
        if code != 0:
            self.skipTest("no git")
        found = []
        steps = list({json.dumps(s["cache_exclude"]): s for s in steps}.values())
        for rel in out.split("\n"):
            if rel.endswith(".rs") and os.path.isfile(repo.path(rel)):
                with open(repo.path(rel), encoding="utf-8", errors="replace") as fh:
                    found += excluded_names(rel, fh.read(), steps)
        self.assertEqual(found, [])

    def test_the_scan_finds_an_excluded_include_and_skips_prose(self):
        steps = [{"name": "t", "cache_exclude": ["docs/**", "*.md"]}]
        src = 'include_str!("../../../docs/x.md"); concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md");\n' \
              'let a = "see docs/x.md"; let b = "img.md"; let c = "../../spec/parity/upstreams.yaml";'
        self.assertEqual(len(excluded_names("a.rs", src, steps)), 2)


if __name__ == "__main__":
    unittest.main()
