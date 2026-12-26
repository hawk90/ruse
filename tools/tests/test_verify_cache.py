"""The verify pass cache (#2783): a step that passed on the same inputs is skipped, and only then; and the
environment `verify` builds for a step (#2789): the step sees only it, and the key is exactly it."""
import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit import repo
from rusekit.verify import cache, run, stepenv

EXEC_PATH = "/git-core"
WHICH = shutil.which
STEP_ENV = """step_env:
  pass: [PATH, HOME, RUST*, CARGO_*, PROPTEST_*, RUSE_*]
  unkeyed: [CARGO_BUILD_JOBS, CARGO_TERM_*]
"""
# What git adds to a pre-push hook's environment (GIT_EDITOR comes from an agent's shell), and what macOS's
# /usr/bin/git xcrun shim adds on top; PATH gains EXEC_PATH in front.
HOOK_ENV = {"GIT_DIR": "/r/.git/worktrees/w", "GIT_INDEX_FILE": "/i", "GIT_WORK_TREE": "/w", "GIT_PREFIX": "",
            "GIT_EDITOR": "true", "GIT_EXEC_PATH": EXEC_PATH,
            "GIT_CONFIG_PARAMETERS": "'credential.helper'='' 'core.autocrlf'='true'",
            "SDKROOT": "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk", "CPATH": "/usr/local/include",
            "LIBRARY_PATH": "/usr/local/lib"}
OUTSIDE = {"TERM": "xterm-256color", "COLORTERM": "truecolor", "TMUX": "/s,1,0", "SSH_TTY": "/dev/ttys1",
           "SSH_CONNECTION": "a b", "DISPLAY": ":0", "NO_COLOR": "1", "CC": "clang", "CFLAGS": "-O0",
           "MACOSX_DEPLOYMENT_TARGET": "13.0", "XDG_CONFIG_HOME": "/x", "CLIPPY_CONF_DIR": "/c", "EDITOR": "vi",
           "LC_TERMINAL": "iTerm2", "LC_TERMINAL_VERSION": "3.5", "MISE_SHELL": "zsh"}
REGISTRY = "version: 1\n" + STEP_ENV + """steps:
  - { name: build, scope: rust, needs: cargo, cmd: [cargo, test], cache_exclude: ["docs/**", "*.md", "spec/**"] }
  - { name: msrv, scope: rust, needs: cargo, cmd: [cargo, "+1.97", check], cache_exclude: ["docs/**", "*.md", "spec/**"] }
  - { name: history, scope: spec_docs, needs: python3, cmd: [python3, h.py], cache_head: "reads the log",
      env_extra: [HISTORY_*] }
  - { name: online, scope: spec_docs, needs: python3, cmd: [python3, n.py], no_cache: "asks GitHub" }
"""
FILES = {"spec/verification.yaml": REGISTRY, "src/lib.rs": "pub fn f() {}\n", "Cargo.lock": "version = 4\n",
         "docs/guide.md": "# guide\n", "README.md": "# readme\n", ".gitignore": "dist/\n"}


def _load(path):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def _git(root, *args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                   cwd=root, check=True, capture_output=True)


def _hookless_environ():
    """A pre-push hook in a linked worktree exports GIT_DIR (and a commit hook GIT_INDEX_FILE); a temp
    repo's git would then write to the real repository. The user's global and system config (a
    core.hooksPath, an identity) are shut out too: git reads an empty global file and no system file."""
    env = mock.patch.dict(os.environ)
    env.start()
    for k in [k for k in os.environ if k.startswith("GIT_")]:
        del os.environ[k]
    os.environ["GIT_CONFIG_GLOBAL"] = _empty_config()
    os.environ["GIT_CONFIG_NOSYSTEM"] = "1"
    return env.stop


_EMPTY_CONFIG = []


def _empty_config() -> str:
    if not _EMPTY_CONFIG:
        fd, path = tempfile.mkstemp(prefix="verify-cache-gitconfig-")
        os.close(fd)
        unittest.addModuleCleanup(os.remove, path)
        _EMPTY_CONFIG.append(path)
    return _EMPTY_CONFIG[0]


_TEMPLATE = []


def _template() -> str:
    """One committed repo per process; each case copies it instead of running git init/add/commit."""
    if not _TEMPLATE:
        stop = _hookless_environ()
        try:
            d = tempfile.mkdtemp(prefix="verify-cache-template-")
            unittest.addModuleCleanup(shutil.rmtree, d)
            for rel, text in FILES.items():
                CacheRepo.write_abs(os.path.join(d, rel), text)
            _git(d, "init", "-q")
            _git(d, "add", "-A")
            _git(d, "commit", "-qm", "init")
            _TEMPLATE.append(d)
        finally:
            stop()
    return _TEMPLATE[0]


class CacheRepo(unittest.TestCase):
    def setUp(self):
        self.addCleanup(_hookless_environ())
        base = tempfile.mkdtemp(prefix="verify-cache-")
        self.addCleanup(shutil.rmtree, base)
        self.root = os.path.join(base, "repo")
        shutil.copytree(_template(), self.root, symlinks=True)
        self.cargo_home = os.path.join(base, "cargo-home")
        os.mkdir(self.cargo_home)
        self.versions = {"rustc -vV": "rustc 1.100.1", "cargo -vV": "cargo 1.100.1",
                         "rustc +1.97 -vV": "rustc 1.97.0", "cargo +1.97 -vV": "cargo 1.97.0",
                         "python3 --version": "Python 3.15.0"}
        self.env = {"HOME": "/h", "RUST_TEST_THREADS": "6", "CARGO_BUILD_JOBS": "6",
                    "CARGO_HOME": self.cargo_home, "PATH": "/usr/bin:/bin"}
        self.codes = {}
        self.ran = []
        self.step_envs = {}
        self.probe_envs = []
        self.during = {}
        changes = repo.ChangeSet(files=[], source="explicit")
        for target, attr, value in ((repo, "ROOT", self.root), (run.shutil, "which", lambda _t: "/usr/bin/true"),
                                    (repo, "active_issue", lambda: None),
                                    (repo, "resolve_changeset", lambda **_kw: changes)):
            patcher = mock.patch.object(target, attr, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def write(self, rel, text):
        self.write_abs(os.path.join(self.root, rel), text)

    @staticmethod
    def write_abs(p, text):
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(text)

    def commit(self, msg="change"):
        _git(self.root, "add", "-A")
        _git(self.root, "commit", "-qm", msg)

    def _probe(self, argv, _cwd, env):
        self.probe_envs.append(env)
        return self.versions.get(" ".join(argv))

    def _run_step(self, st, env):
        self.ran.append(st["name"])
        self.step_envs[st["name"]] = env
        if st["name"] in self.during:
            self.during[st["name"]]()
        return {"step": st["name"], "command": " ".join(st["cmd"]), "exit_code": self.codes.get(st["name"], 0),
                "duration_ms": 4321, "stderr_tail": "", "_excerpt": []}

    def keyer(self):
        return cache.Keyer(self.root, run_probe=self._probe, environ=dict(self.env), exec_path=lambda _e: EXEC_PATH)

    def verify(self, *args, root=None):
        self.ran = []
        out = io.StringIO()
        root = root or self.root
        factory = lambda: cache.Keyer(root, run_probe=self._probe, environ=dict(self.env),  # noqa: E731
                                      exec_path=lambda _e: EXEC_PATH)
        argv = ["--full", *args] if "--issue" in args else ["--full", "--no-record", *args]
        with mock.patch.object(repo, "ROOT", root), contextlib.redirect_stdout(out):
            code = run.main(argv, run_step=self._run_step, keyer_factory=factory)
        return code, list(self.ran), out.getvalue()

    def assert_cached(self, step, change=lambda: None):
        self.verify()
        change()
        code, ran, out = self.verify()
        self.assertEqual(code, 0, out)
        self.assertNotIn(step, ran)
        self.assertRegex(out, rf"{step}\s+cached \(passed at [0-9a-f]+(\+dirty)?, \d+ s ago\)")


class KeyCase(CacheRepo):
    """Key-level cases: the key a fresh Keyer computes before and after one change."""

    def steps(self):
        return {s["name"]: s for s in run._load_steps(os.path.join(self.root, "spec/verification.yaml"))}

    def keys(self):
        k = self.keyer()
        return {name: k.key(st) for name, st in self.steps().items()}

    def assert_key_changes(self, change, step="build"):
        before = self.keys()[step]
        self.assertIsNotNone(before)
        change()
        self.assertNotEqual(self.keys()[step], before)

    def assert_key_holds(self, change, step="build"):
        before = self.keys()[step]
        change()
        self.assertEqual(self.keys()[step], before)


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

    def test_a_changed_input_reruns_through_main(self):
        self.verify()
        self.write("src/lib.rs", "pub fn g() {}\n")
        self.assertEqual(self.verify()[1], ["build", "msrv", "history", "online"])


class TestWhatKeysHold(KeyCase):
    def test_a_job_count(self):
        self.assert_key_holds(lambda: self.env.update(CARGO_BUILD_JOBS="2", CARGO_TERM_COLOR="never"))

    def test_what_a_hook_adds(self):
        for step in ("build", "history"):
            with self.subTest(step=step):
                saved = dict(self.env)
                self.assert_key_holds(lambda: self.env.update(HOOK_ENV, PATH=EXEC_PATH + os.pathsep + self.env["PATH"]),
                                      step)
                self.env = saved

    def test_a_variable_outside_the_allowlist(self):
        self.assert_key_holds(lambda: self.env.update(OUTSIDE))

    def test_an_ignored_rust_file_under_target_or_a_dot_dir(self):
        self.write(".gitignore", "dist/\ntarget/\n.hidden/\n")
        self.commit()
        self.assert_key_holds(lambda: (self.write("target/x.rs", "1\n"), self.write(".hidden/y.rs", "2\n")))

    def test_a_docs_change(self):
        self.assert_key_holds(lambda: self.write("docs/guide.md", "# edited\n"))


class TestWhatReruns(KeyCase):
    def test_a_changed_rust_file(self):
        def rs():
            self.write("src/lib.rs", "pub fn g() {}\n")
            self.commit()
        self.assert_key_changes(rs)

    def test_a_changed_cargo_lock(self):
        self.assert_key_changes(lambda: self.write("Cargo.lock", "version = 4\n# changed\n"))

    def test_an_untracked_file(self):
        self.assert_key_changes(lambda: self.write("src/fixture.txt", "\n"))

    def test_a_file_git_starts_tracking(self):
        self.write("src/new.rs", "\n")
        self.assert_key_changes(lambda: _git(self.root, "add", "src/new.rs"))

    def test_an_executable_bit(self):
        self.assert_key_changes(lambda: os.chmod(os.path.join(self.root, "src/lib.rs"), 0o755))

    def test_a_deleted_file(self):
        self.assert_key_changes(lambda: os.remove(os.path.join(self.root, "Cargo.lock")))

    def test_a_changed_toolchain(self):
        self.assert_key_changes(lambda: self.versions.update({"rustc -vV": "rustc 1.101.0"}))

    def test_the_msrv_toolchain_keys_only_its_step(self):
        before = self.keys()
        self.versions["rustc +1.97 -vV"] = "rustc 1.97.1"
        after = self.keys()
        self.assertEqual([n for n in before if before[n] != after[n]], ["msrv"])

    def test_an_unreadable_toolchain_is_not_cached(self):
        del self.versions["cargo -vV"]
        self.assertIsNone(self.keys()["build"])

    def test_a_changed_allowlisted_variable(self):
        for var, value in (("RUST_TEST_THREADS", "1"), ("PROPTEST_CASES", "10"), ("RUSE_SCHED", "x"),
                           ("RUSTFLAGS", "-Cdebuginfo=0"), ("RUSTUP_TOOLCHAIN", "1.97"), ("HOME", "/other"),
                           ("PATH", "/opt/bin:/usr/bin"), ("PATH", "/usr/bin:/bin" + os.pathsep + EXEC_PATH),
                           ("CARGO_TARGET_DIR", "/t"), ("CARGO_BUILD_JOBSX", "1")):
            with self.subTest(var=var, value=value):
                saved = dict(self.env)
                self.assert_key_changes(lambda: self.env.update({var: value}))
                self.env = saved

    def test_a_step_keys_its_own_env_extra_only(self):
        before = self.keys()
        self.env["HISTORY_DEPTH"] = "9"
        after = self.keys()
        self.assertEqual([n for n in before if before[n] != after[n]], ["history"])

    def test_each_step_probes_its_tools_in_its_own_environment(self):
        self.env["HISTORY_X"] = "1"
        st = self.steps()["build"]
        wide = dict(st, env_extra=["HISTORY_*"])
        k = self.keyer()
        k.key(st)
        k.key(wide)
        self.assertEqual({e.get("HISTORY_X") for e in self.probe_envs}, {None, "1"})

    def test_the_key_changes_exactly_when_the_keyed_built_env_does(self):
        st = self.steps()["build"]
        changes = [dict(RUST_LOG="x"), dict(TERM="dumb"), dict(CARGO_BUILD_JOBS="1"), dict(GIT_DIR="/g"),
                   dict(PATH=EXEC_PATH + os.pathsep + "/usr/bin:/bin"), dict(PATH="/bin"), dict(CC="gcc"),
                   dict(CARGO_TERM_COLOR="always"), dict(HISTORY_X="1"), dict(PROPTEST_CASES="1")]
        for change in changes:
            with self.subTest(change=change):
                k = self.keyer()
                env_before = stepenv.keyed(st, k.env(st))
                key_before = k.key(st)
                saved = dict(self.env)
                self.env.update(change)
                k = self.keyer()
                self.assertEqual(k.key(st) != key_before, stepenv.keyed(st, k.env(st)) != env_before)
                self.env = saved

    def test_the_same_environment_in_another_order(self):
        before = self.keys()
        self.env = dict(reversed(list(self.env.items())))
        self.assertEqual(self.keys(), before)

    def test_a_changed_cargo_config_outside_the_tree(self):
        cfg = os.path.join(self.cargo_home, "config.toml")
        self.write_abs(cfg, "[build]\n")
        self.assert_key_changes(lambda: self.write_abs(cfg, "[build]\nrustflags = ['-Dwarnings']\n"))

    def test_a_cargo_config_in_the_root_is_keyed_even_when_ignored(self):
        self.write(".gitignore", "dist/\n.cargo/\n")
        self.write(".cargo/config.toml", "[build]\n")
        self.assert_key_changes(lambda: self.write(".cargo/config.toml", "[build]\njobs = 1\n"))

    def test_a_changed_python_reruns_a_python_step(self):
        before = self.keys()["history"]
        with mock.patch.object(cache, "python_version", return_value="python 9.9 pyyaml 1"):
            self.assertNotEqual(self.keys()["history"], before)

    def test_a_changed_python3_on_path_reruns_a_cargo_step(self):
        self.assert_key_changes(lambda: self.versions.update({"python3 --version": "Python 3.16.0"}))

    def test_a_rust_file_under_an_excluded_glob(self):
        self.assert_key_changes(lambda: self.write("docs/x.rs", "fn main() {}\n"))

    def test_an_ignored_rust_file_a_root_walker_reads(self):
        self.write("dist/x.rs", "fn a() {}\n")
        self.assert_key_changes(lambda: self.write("dist/x.rs", "fn b() {}\n"))

    def test_a_changed_command(self):
        def cmd():
            with open(os.path.join(self.root, "spec/verification.yaml"), encoding="utf-8") as fh:
                text = fh.read()
            self.write("spec/verification.yaml", text.replace("cmd: [cargo, test]", "cmd: [cargo, test, -q]"))
        self.assert_key_changes(cmd)

    def test_a_cache_head_step_reruns_on_a_new_commit_only(self):
        self.assert_key_holds(lambda: None, "history")
        self.assert_key_changes(lambda: _git(self.root, "commit", "-q", "--allow-empty", "-m", "next"), "history")

    def test_a_no_cache_step_has_no_key(self):
        self.assertIsNone(self.keys()["online"])


class TestWhatIsStored(CacheRepo):
    def test_an_uncommitted_edit_reruns(self):
        self.verify()
        self.write("src/lib.rs", "pub fn h() {}\n")
        self.assertIn("build", self.verify()[1])

    def test_a_no_cache_step_always_runs(self):
        self.verify()
        self.assertIn("online", self.verify()[1])

    def test_no_cache_runs_every_step_and_still_stores(self):
        self.verify()
        code, ran, out = self.verify("--no-cache")
        self.assertEqual(ran, ["build", "msrv", "history", "online"])
        self.assertNotIn("cached (passed", out)
        shutil.rmtree(cache.cache_dir())
        self.verify("--no-cache")
        self.assertNotIn("build", self.verify()[1])

    def test_a_failed_step_is_never_cached(self):
        self.codes["build"] = 1
        self.assertEqual(self.verify()[0], 1)
        code, ran, _ = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("build", ran)
        stored = [_load(os.path.join(cache.cache_dir(), f)) for f in os.listdir(cache.cache_dir())]
        self.assertNotIn("build", [r["step"] for r in stored])

    def test_prune_keeps_an_entry_past_the_ttl_and_drops_one_past_30_days(self):
        d = tempfile.mkdtemp(prefix="verify-prune-")
        self.addCleanup(shutil.rmtree, d)
        t0, h = 1_000_000_000, 3600
        rec = {"step": "s", "command": "c", "exit_code": 0, "duration_ms": 1, "commit": "abc"}
        with mock.patch.object(cache, "now", return_value=t0):
            cache.store(d, "late", rec)
            cache.store(d, "old", rec)
        os.utime(os.path.join(d, "late.json"), (t0, t0))
        os.utime(os.path.join(d, "old.json"), (t0 - 6 * 24 * h, t0 - 6 * 24 * h))
        with mock.patch.object(cache, "now", return_value=t0 + 25 * h):
            cache.store(d, "new", rec)
            self.assertTrue(os.path.exists(os.path.join(d, "late.json")))
            self.assertIsNone(cache.lookup(d, "late", 24 * h))
            self.assertIsNotNone(cache.lookup(d, "late", 26 * h))
        with mock.patch.object(cache, "now", return_value=t0 + 25 * 24 * h):
            cache.store(d, "newer", rec)
        self.assertEqual(sorted(os.listdir(d)), ["late.json", "new.json", "newer.json"])

    def test_a_failed_or_corrupt_entry_is_not_a_hit(self):
        self.verify()
        cdir = cache.cache_dir()
        names = sorted(os.listdir(cdir))
        self.assertTrue(names)
        self.assertFalse([n for n in names if n.startswith(".tmp-")])
        for name in names:
            p = os.path.join(cdir, name)
            rec = _load(p)
            self.assertEqual(rec["exit_code"], 0)
            rec["exit_code"] = 1
            with open(p, "w", encoding="utf-8") as fh:
                json.dump(rec, fh)
        self.assertIn("build", self.verify()[1])
        for name in os.listdir(cdir):
            with open(os.path.join(cdir, name), "w") as fh:
                fh.write("{")
        self.assertIn("build", self.verify()[1])

    def test_a_step_sees_only_the_environment_built_for_it(self):
        self.env.update(HOOK_ENV, **OUTSIDE, HISTORY_DEPTH="9", PATH=EXEC_PATH + os.pathsep + "/usr/bin:/bin")
        base = {"HOME": "/h", "RUST_TEST_THREADS": "6", "CARGO_BUILD_JOBS": "6", "CARGO_HOME": self.cargo_home,
                "PATH": "/usr/bin:/bin"}
        self.verify("--no-cache")
        self.assertEqual(self.step_envs, {"build": base, "msrv": base, "online": base,
                                          "history": dict(base, HISTORY_DEPTH="9")})
        self.assertTrue(self.probe_envs)
        for env in self.probe_envs:
            self.assertIn(env, (base, dict(base, HISTORY_DEPTH="9")))

    def test_a_step_run_without_a_cache_sees_only_the_built_environment(self):
        os.environ.update(HOOK_ENV, **OUTSIDE, RUSE_X="1", PATH=EXEC_PATH + os.pathsep + os.environ["PATH"])
        want = stepenv.build({"env_pass": ["PATH", "HOME", "RUST*", "CARGO_*", "PROPTEST_*", "RUSE_*"]},
                             dict(os.environ), EXEC_PATH)
        self.assertFalse(os.environ["PATH"].startswith(want["PATH"]))
        with mock.patch.object(cache, "cache_dir", return_value=None), \
                mock.patch.object(stepenv, "git_exec_path", return_value=EXEC_PATH):
            self.verify()
        self.assertEqual(self.step_envs, dict.fromkeys(("build", "msrv", "history", "online"), want))
        self.assertEqual(want["RUSE_X"], "1")

    def test_a_hook_run_hits_what_a_manual_run_stored(self):
        self.verify()
        self.env.update(HOOK_ENV, PATH=EXEC_PATH + os.pathsep + self.env["PATH"])
        self.assertEqual(self.verify()[1], ["online"])

    def at(self, seconds):
        return mock.patch.object(cache, "now", return_value=1_000_000_000 + seconds)

    def test_a_pass_is_reused_until_the_ttl_and_not_after(self):
        with self.at(0):
            self.verify()
        every = ["build", "msrv", "history", "online"]
        for age, ran in ((24 * 3600 - 1, ["online"]), (24 * 3600, every), (-1, every)):
            with self.subTest(age=age), self.at(age):
                self.assertEqual(self.verify()[1], ran)

    def test_the_ttl_comes_from_the_registry(self):
        with open(os.path.join(self.root, "spec/verification.yaml"), encoding="utf-8") as fh:
            text = fh.read()
        self.write("spec/verification.yaml", text.replace("step_env:", "cache_ttl_hours: 2\nstep_env:", 1))
        with self.at(0):
            self.verify()
        with self.at(2 * 3600 - 1):
            self.assertNotIn("build", self.verify()[1])
        with self.at(2 * 3600):
            self.assertIn("build", self.verify()[1])

    def test_the_ttl_is_checked(self):
        d = tempfile.mkdtemp(prefix="verify-ttl-")
        self.addCleanup(shutil.rmtree, d)
        for ttl in ("0", "-1", "721", "true", "'24'"):
            with self.subTest(ttl=ttl), self.assertRaises(run.RegistryError):
                path = os.path.join(d, "v.yaml")
                with open(path, "w", encoding="utf-8") as fh:
                    fh.write(f"cache_ttl_hours: {ttl}\n" + STEP_ENV + "steps:\n  - { name: s, cmd: [x] }\n")
                run._load_steps(path)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(STEP_ENV + "steps:\n  - { name: s, cmd: [x] }\n")
        self.assertEqual(run._load_steps(path)[0]["cache_ttl_s"], cache.DEFAULT_TTL_HOURS * 3600)

    def test_an_entry_without_a_stored_time_is_not_a_hit(self):
        self.verify()
        cdir = cache.cache_dir()
        for name in os.listdir(cdir):
            p = os.path.join(cdir, name)
            rec = _load(p)
            del rec["stored_at"]
            with open(p, "w", encoding="utf-8") as fh:
                json.dump(rec, fh)
        self.assertIn("build", self.verify()[1])

    def test_a_tree_changed_during_the_step_is_not_cached(self):
        self.during["build"] = lambda: self.write("src/lib.rs", "pub fn during() {}\n")
        self.verify()
        self.during.clear()
        self.write("src/lib.rs", "pub fn f() {}\n")
        self.assertIn("build", self.verify()[1])

    def test_a_real_push_hits_what_a_manual_run_stored(self):
        """#2789: `verify --full` run by hand in the main checkout, then a real `git -c credential.helper=… push`
        from a linked worktree whose pre-push hook runs lefthook.yml's own pre-push line: every cacheable step
        hits, through git's own binary and through macOS's /usr/bin/git xcrun shim (SDKROOT, CPATH,
        LIBRARY_PATH). The hook is lefthook when it is installed, else `sh -c` on the same line, as lefthook
        runs it. `python3` on PATH is this interpreter (a wrapper, not a symlink, so a venv's PyYAML stays
        importable), and the caller's LEFTHOOK* variables (LEFTHOOK=0 skips every hook) are dropped."""
        line = _lefthook_pre_push_line()
        base = os.path.dirname(self.root)
        bindir = os.path.join(base, "bin")
        os.mkdir(bindir)
        self.write_abs(os.path.join(bindir, "python3"), f'#!/bin/sh\nexec "{sys.executable}" "$@"\n')
        os.chmod(os.path.join(bindir, "python3"), 0o755)
        os.environ["PATH"] = bindir + os.pathsep + os.environ.get("PATH", "")
        for k in [k for k in os.environ if k.startswith("LEFTHOOK")]:
            del os.environ[k]
        os.symlink(_support.TOOLS, os.path.join(self.root, "tools"))
        self.write("spec/verification.yaml", "version: 1\n" + STEP_ENV + "steps:\n"
                   '  - { name: py, scope: spec_docs, needs: python3, cmd: [python3, -c, "pass"] }\n'
                   '  - { name: narrow, scope: spec_docs, needs: python3, cmd: [python3, -c, "0"],'
                   ' cache_exclude: ["docs/**/*.md"] }\n')
        env_dump, listing = os.path.join(base, "hook-env"), os.path.join(base, "hook-out")
        lefthook = WHICH("lefthook")
        if lefthook:
            self.write("lefthook.yml", "pre-push:\n  piped: true\n  commands:\n"
                       f"    a-env:\n      run: env > '{env_dump}'\n"
                       f"    b-verify:\n      run: {line} > '{listing}' 2>&1\n")
        self.commit()
        hooks = os.path.join(self.root, ".git", "hooks")
        if lefthook:
            subprocess.run([lefthook, "install"], cwd=self.root, check=True, capture_output=True)
        else:
            self.write_abs(os.path.join(hooks, "pre-push"), f"#!/bin/sh\nenv > '{env_dump}'\n"
                           f"exec sh -c '{line}' > '{listing}' 2>&1\n")
            os.chmod(os.path.join(hooks, "pre-push"), 0o755)
        wt = os.path.join(base, "wt")
        _git(self.root, "worktree", "add", "-q", "--detach", wt)
        _git(base, "init", "-q", "--bare", "remote.git")
        manual = subprocess.run(["sh", "-c", line], cwd=self.root, capture_output=True, text=True)
        self.assertEqual(manual.returncode, 0, manual.stdout + manual.stderr)
        self.assertNotIn("cached (passed", manual.stdout)
        exec_path = stepenv.git_exec_path(dict(os.environ))
        gits = [("git-core", os.path.join(exec_path or "", "git"), ()),
                ("xcrun shim", "/usr/bin/git", ("SDKROOT", "CPATH", "LIBRARY_PATH"))]
        for n, (name, git, shim_vars) in enumerate(gits):
            with self.subTest(git=name):
                if not os.path.isfile(git) or (shim_vars and sys.platform != "darwin"):
                    self.skipTest(f"no {name} git here")
                for stale in (listing, env_dump):
                    if os.path.exists(stale):
                        os.remove(stale)
                push = subprocess.run([git, "-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential",
                                       "-c", f"core.hooksPath={hooks}", "push", "-q", os.path.join(base, "remote.git"),
                                       f"HEAD:refs/heads/w{n}"], cwd=wt, capture_output=True, text=True)
                self.assertEqual(push.returncode, 0, push.stderr)
                self.assertTrue(os.path.isfile(listing), f"the hook did not run: {push.stdout}{push.stderr}")
                with open(listing, encoding="utf-8") as fh:
                    out = fh.read()
                with open(env_dump, encoding="utf-8") as fh:
                    hook_env = dict(ln.rstrip("\n").split("=", 1) for ln in fh if "=" in ln)
                self.assertIn("credential.helper", hook_env.get("GIT_CONFIG_PARAMETERS", ""))
                self.assertEqual(os.path.realpath(hook_env.get("GIT_DIR", "")),
                                 os.path.realpath(os.path.join(self.root, ".git", "worktrees", "wt")))
                self.assertTrue(hook_env["PATH"].startswith(exec_path + os.pathsep), hook_env["PATH"])
                if shim_vars and not all(v in hook_env for v in shim_vars):
                    self.skipTest("/usr/bin/git here is not the xcrun shim")
                for step in ("py", "narrow"):
                    self.assertRegex(out, rf"{step}\s+cached \(passed at [0-9a-f]+, \d+ s ago\)", out)


def _lefthook_pre_push_line() -> str:
    """The `run:` line lefthook.yml gives its pre-push `verify-full` command."""
    import yaml
    with open(os.path.join(os.path.dirname(_support.TOOLS), "lefthook.yml"), encoding="utf-8") as fh:
        return yaml.safe_load(fh)["pre-push"]["commands"]["verify-full"]["run"]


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
        self.assertIsInstance(cmds["build"]["cached_age_s"], int)
        self.assertIs(cmds["online"]["cached"], False)

    def test_a_pass_on_a_dirty_tree_says_so(self):
        self.write("src/lib.rs", "pub fn dirty() {}\n")
        self.verify()
        self.assertRegex(self.verify()[2], r"build\s+cached \(passed at [0-9a-f]+\+dirty, \d+ s ago\)")

    def test_list_shows_how_old_a_pass_is(self):
        with mock.patch.object(cache, "now", return_value=1_000_000_000):
            self.verify()
        for age, shown in ((59, "59 s ago"), (3 * 60, "3 min ago"), (3 * 3600 + 59, "3 h ago")):
            with self.subTest(age=age), mock.patch.object(cache, "now", return_value=1_000_000_000 + age):
                self.assertRegex(self.verify("--list")[2], rf"build: cached \(passed at [0-9a-f]+, {shown}\)")
        self.assertEqual(run._age(2 * 86400), "2 d ago")

    def test_list_shows_which_steps_are_cached(self):
        self.verify()
        code, ran, out = self.verify("--list")
        self.assertEqual(ran, [])
        self.assertRegex(out, r"build: cached \(passed at [0-9a-f]+, \d+ s ago\)")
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

    def test_build_filters_by_the_allowlist_and_never_passes_git(self):
        st = {"env_pass": ["PATH", "RUST*", "GITHUB_*"], "env_extra": ["X"]}
        env = {"PATH": "/bin", "RUSTFLAGS": "-x", "RUSTUP_HOME": "/r", "X": "1", "XY": "2", "TERM": "t",
               "GIT_DIR": "/g", "GITHUB_TOKEN": "t", "RUS": "no"}
        self.assertEqual(stepenv.build(st, env, None), {"PATH": "/bin", "RUSTFLAGS": "-x", "RUSTUP_HOME": "/r",
                                                        "X": "1", "GITHUB_TOKEN": "t"})
        self.assertEqual(stepenv.build({"env_pass": ["GIT_DIR"]}, env, None), {})

    def test_a_hook_path_prefix_is_dropped(self):
        st = {"env_pass": ["PATH"]}
        path = os.pathsep.join(["/git-core", "/git-core/", "/usr/bin", "/git-core"])
        self.assertEqual(stepenv.build(st, {"PATH": path}, "/git-core"), {"PATH": f"/usr/bin{os.pathsep}/git-core"})
        self.assertEqual(stepenv.build(st, {"PATH": "/usr/bin"}, "/git-core"), {"PATH": "/usr/bin"})
        self.assertEqual(stepenv.build(st, {"PATH": path}, None), {"PATH": path})

    def test_the_key_leaves_out_only_unkeyed(self):
        st = {"env_unkeyed": ["CARGO_BUILD_JOBS", "CARGO_TERM_*"]}
        env = {"CARGO_BUILD_JOBS": "6", "CARGO_TERM_COLOR": "never", "CARGO_HOME": "/c", "PATH": "/bin"}
        self.assertEqual(stepenv.keyed(st, env), ["CARGO_HOME=/c", "PATH=/bin"])

    def test_git_exec_path_ignores_an_exported_one(self):
        self.assertEqual(stepenv.git_exec_path({**os.environ, "GIT_EXEC_PATH": "/elsewhere"}),
                         stepenv.git_exec_path({k: v for k, v in os.environ.items() if k != "GIT_EXEC_PATH"}))

    def test_a_probe_runs_in_the_given_environment(self):
        code = "import os; print(os.environ.get('X'), os.environ.get('LEAK'))"
        with mock.patch.dict(os.environ, {"LEAK": "1"}):
            out = cache.probe([sys.executable, "-c", code], ".", {"PATH": os.environ.get("PATH", ""), "X": "1"})
        self.assertEqual(out, "1 None")

    def test_run_step_runs_in_the_given_environment(self):
        code = "import os, sys; sys.exit(0 if 'LEAK' not in os.environ and os.environ.get('X') == '1' else 3)"
        with mock.patch.dict(os.environ, {"LEAK": "1"}):
            r = run._run_step({"name": "e", "cmd": [sys.executable, "-c", code]},
                              {"PATH": os.environ.get("PATH", ""), "X": "1"})
        self.assertEqual(r["exit_code"], 0, r["stderr_tail"])

    def test_registry_step_env_is_checked(self):
        for spec in (None, {}, {"pass": []}, {"pass": ["PATH"], "other": []}, {"pass": ["GIT_DIR"]},
                     {"pass": ["GIT_*"]}, {"pass": ["G*"]}, {"pass": ["*"]}, {"pass": ["a-b"]},
                     {"pass": ["PATH"], "unkeyed": ["CARGO_BUILD_JOBS"]}, {"pass": "PATH"}):
            with self.subTest(spec=spec), self.assertRaises(run.RegistryError):
                run._step_env(spec)
        self.assertEqual(run._step_env({"pass": ["PATH", "CARGO_*", "GITHUB_*"], "unkeyed": ["CARGO_TERM_*"]}),
                         (["PATH", "CARGO_*", "GITHUB_*"], ["CARGO_TERM_*"]))
        d = tempfile.mkdtemp(prefix="verify-registry-")
        self.addCleanup(shutil.rmtree, d)
        for extra in ("[GIT_DIR]", "[GIT*]", "x"):
            with self.subTest(env_extra=extra), self.assertRaises(run.RegistryError):
                path = os.path.join(d, "v.yaml")
                with open(path, "w", encoding="utf-8") as fh:
                    fh.write(STEP_ENV + f"steps:\n  - {{ name: s, cmd: [x], env_extra: {extra} }}\n")
                run._load_steps(path)

    def test_the_real_registry_passes_no_variable_a_shim_or_a_hook_sets(self):
        for st in run._load_steps():
            with self.subTest(step=st["name"]):
                self.assertEqual(stepenv.build(st, HOOK_ENV, None), {})
                if not st["env_extra"]:
                    self.assertEqual(stepenv.build(st, OUTSIDE, None), {})

    def test_registry_cache_fields_are_checked(self):
        bad = ({"cache_exclude": "docs/**"}, {"cache_exclude": ["/abs"]}, {"cache_exclude": ["!neg"]},
               {"cache_head": ""}, {"no_cache": True}, {"no_cache": "r", "cache_exclude": ["docs/**"]})
        for extra in bad:
            with self.subTest(extra=extra):
                with self.assertRaises(run.RegistryError):
                    run._check_cache_fields({"name": "x", **extra})


class TestHookEnvironment(unittest.TestCase):
    """B1: under a hook's GIT_DIR the temp-repo tests must leave the repository GIT_DIR names untouched."""

    def test_a_case_run_under_git_dir_leaves_that_repo_alone(self):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        scratch = tempfile.mkdtemp(prefix="verify-hook-")
        self.addCleanup(shutil.rmtree, scratch)
        with open(os.path.join(scratch, "f"), "w", encoding="utf-8") as fh:
            fh.write("x\n")
        for args in (["init", "-q"], ["add", "f"], ["commit", "-qm", "base"]):
            subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                           cwd=scratch, env=env, check=True, capture_output=True)
        gitdir = os.path.join(scratch, ".git")

        def state():
            head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=scratch, env=env, capture_output=True,
                                  text=True, check=True).stdout
            with open(os.path.join(gitdir, "index"), "rb") as fh:
                return head, fh.read()

        before = state()
        p = subprocess.run([sys.executable, "-m", "unittest",
                            "tools.tests.test_verify_cache.TestWhatReruns.test_a_changed_rust_file"],
                           cwd=os.path.dirname(_support.TOOLS), env=dict(env, GIT_DIR=gitdir),
                           capture_output=True, text=True)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(state(), before)


LITERAL = re.compile(r'"((?:[^"\\\n]|\\.)*)"')
JOIN_CHAIN = re.compile(r'(?:\.join\(\s*"[^"\\\n]*"\s*\)\s*)+')
JOIN_PART = re.compile(r'\.join\(\s*"([^"\\\n]*)"\s*\)')

# Every Rust file that walks a directory under CARGO_MANIFEST_DIR (`read_dir`), and what it reads:
# (directory prefix from the repo root, extension; None = every file). Helpers called with a root path
# from another file (source_scan::rust_files, no_unregistered_threads' and lsp_raw_boundary's
# rust_files) read only `.rs`, which no exclusion removes.
WALKERS = {
    "apps/tui/tests/guards/scratch_dirs.rs": [("", "rs")],
    "crates/core/tests/guards/usize_coords.rs": [("crates/core/src/", "rs")],
    "crates/core/src/trace.rs": [("crates/core/src/command/", "rs")],
    "apps/tui/tests/guards/process_ids.rs": [("apps/tui/src/", "rs"), ("crates/core/src/", "rs")],
    "apps/tui/src/input/ex/cmd/tests/resolver.rs": [("apps/tui/src/", "rs"), ("apps/tui/tests/", "rs"),
                                                    ("tools/parity/fixtures/nvim/", None)],
    "apps/tui/tests/persist/roundtrip.rs": [("apps/tui/tests/fixtures/files/", None)],
    "apps/tui/src/input/ex/blank.rs": [("apps/tui/src/", None)],
}
PATTERN_EXT = re.compile(r"\.([A-Za-z0-9]+)\Z")


def _norm(path: str) -> str | None:
    p = os.path.normpath(path).replace(os.sep, "/")
    return None if p.startswith("..") or p in (".", "") else p


def _excluded(path: str, m) -> bool:
    return not path.endswith(".rs") and m(path)


def path_candidates(rel: str, text: str, crate_dir: str, top_level: set[str]) -> set[str]:
    """Repo-relative paths a Rust source may name: string literals and `.join("…")` chains, resolved
    against the root (leading `/`, `./`, `../` stripped), the crate directory and the file's directory,
    plus bare literals that are a top-level file's name."""
    raw = []
    for lit in LITERAL.findall(text):
        if any(c in lit for c in " \\{}\t"):
            continue
        if "/" in lit:
            raw.append(lit)
        elif lit in top_level:
            raw.append(lit)
    for chain in JOIN_CHAIN.findall(text):
        raw.append("/".join(JOIN_PART.findall(chain)))
    out = set()
    for lit in raw:
        for base in ("", crate_dir, os.path.dirname(rel)):
            target = re.sub(r"^(?:\.?/|\.\./)+", "", lit) if base == "" else os.path.join(base, lit.lstrip("/"))
            p = _norm(target)
            if p:
                out.add(p)
    return out


# Literals that name a file in the user's project, not in this repo (LSP root markers).
NOT_REPO_PATHS = {("apps/tui/src/lsp/roots/mod.rs", "pyproject.toml"),
                  ("apps/tui/src/app/lsp_coordinator/tests/folder.rs", "pyproject.toml")}


def excluded_names(rel: str, candidates: set[str], steps: list[dict], excluded_files: dict) -> list[str]:
    """Candidates that are an excluded repo file, or a directory holding one."""
    found = []
    for st in steps:
        files = set(excluded_files[st["name"]])
        for c in sorted(candidates):
            if (rel, c) in NOT_REPO_PATHS:
                continue
            if c in files or any(f.startswith(c + "/") for f in files):
                found.append(f"{rel}: names {c!r}, excluded from {st['name']}'s key")
    return found


class TestRustReadsNoExcludedPath(unittest.TestCase):
    """The cargo steps' exclusions hold only while no Rust code reads an excluded path."""

    @classmethod
    def setUpClass(cls):
        cls.steps = list({json.dumps(s["cache_exclude"]): s for s in run._load_steps() if s["cache_exclude"]}.values())
        code, out = repo._git("ls-files", "-co", "--exclude-standard")
        cls.files = [f for f in out.split("\n") if f] if code == 0 else []

    def setUp(self):
        if not self.files:
            self.skipTest("no git")

    def _rust(self):
        for rel in self.files:
            if rel.endswith(".rs") and os.path.isfile(repo.path(rel)):
                with open(repo.path(rel), encoding="utf-8", errors="replace") as fh:
                    yield rel, fh.read()

    def test_every_exclusion_is_scoped_to_a_file_extension(self):
        for st in self.steps:
            for pat in st["cache_exclude"]:
                with self.subTest(step=st["name"], pattern=pat):
                    ext = PATTERN_EXT.search(pat)
                    self.assertTrue(ext and not any(c in ext.group(0) for c in "*?"), pat)
                    self.assertNotEqual(ext.group(1), "rs")

    def test_the_walker_table_lists_every_rust_directory_walk(self):
        found = {rel for rel, text in self._rust() if "read_dir" in text and "CARGO_MANIFEST_DIR" in text}
        self.assertEqual(found - set(WALKERS), set(), "a new Rust directory walk: add it to WALKERS")
        self.assertEqual(set(WALKERS) - found, set(), "a WALKERS entry no longer walks: drop it")

    def test_no_exclusion_matches_a_file_a_walker_reads(self):
        exts = sorted({PATTERN_EXT.search(p).group(1) for st in self.steps for p in st["cache_exclude"]})
        for walker, reads in WALKERS.items():
            for prefix, ext in reads:
                probes = [f"{prefix}{d}x.{e}" for e in ([ext] if ext else exts) for d in ("", "a/b/")]
                for st in self.steps:
                    m = cache.matcher(st["cache_exclude"])
                    hits = [p for p in probes if _excluded(p, m)]
                    self.assertEqual(hits, [], f"{walker} reads {prefix}*.{ext or '*'}: {st['name']} excludes it")

    def test_no_rust_source_names_an_excluded_path(self):
        top = {f for f in self.files if "/" not in f}
        excluded_files = {st["name"]: [f for f in self.files if _excluded(f, cache.matcher(st["cache_exclude"]))]
                          for st in self.steps}
        crates = sorted((os.path.dirname(f) for f in self.files if f.endswith("Cargo.toml")), key=len, reverse=True)
        found = []
        for rel, text in self._rust():
            crate = next((c for c in crates if c == "" or rel.startswith(c + "/")), "")
            found += excluded_names(rel, path_candidates(rel, text, crate, top), self.steps, excluded_files)
        self.assertEqual(found, [])

    def test_the_scan_sees_literals_joins_and_bare_names(self):
        steps = [{"name": "t", "cache_exclude": ["docs/**/*.md", "*.md"]}]
        files = {"t": ["docs/a/x.md", "docs/x.md", "README.md", "c.md.bak"]}
        src = ('include_str!("../../../docs/x.md"); concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md");\n'
               'root.join("../..").join("docs").join("a"); p.join("docs"); dir.join("c.md"); let r = "README.md";\n'
               'let a = "see docs/x.md"; let b = "img.md"; let c = "../../spec/parity/upstreams.yaml";\n'
               'let d = "docs/x.rs";')
        names = excluded_names("apps/tui/src/a.rs", path_candidates("apps/tui/src/a.rs", src, "apps/tui", {"README.md"}),
                               steps, files)
        named = {n.split("'")[1] for n in names}
        self.assertEqual(named, {"docs/x.md", "README.md", "docs", "docs/a"})


if __name__ == "__main__":
    unittest.main()
