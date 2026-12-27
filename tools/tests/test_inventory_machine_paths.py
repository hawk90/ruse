"""The parity inventory extractors write no machine-specific value (#2838): home, temp, XDG, PATH and the
pinned-install cache are placeholders in `spec/parity/inventory/`, rewritten by one helper,
`tools/parity/machine_paths.py`, that both extractors call."""
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401

REPO = os.path.dirname(_support.TOOLS)
INVENTORY = os.path.join(REPO, "spec", "parity", "inventory")


def _load(name: str):
    path = os.path.join(_support.TOOLS, "parity", f"{name}.py")
    sys.path.insert(0, os.path.dirname(path))
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


mp = _load("machine_paths")

PLANTED = {
    "HOME": "/home/planted",
    "TMPDIR": "/scratch/planted-tmp/",
    "XDG_DATA_DIRS": "/usr/local/share:/usr/share:/opt/planted-term/share",
    "XDG_CONFIG_HOME": "/home/planted/cfg",
    "PATH": "/home/planted/.cargo/bin:/opt/planted/bin:/usr/bin:/bin",
    "SHELL": "/opt/planted/bin/fish",
}


class HelperTest(unittest.TestCase):
    def n(self, value):
        return mp.neutralize(value, env=PLANTED)

    def test_home_temp_xdg_and_cache_become_placeholders(self):
        self.assertEqual(self.n(".,/home/planted/.local/state/nvim/backup//"), ".,$HOME/.local/state/nvim/backup//")
        self.assertEqual(self.n("/private/tmp/*,/scratch/planted-tmp/*"), "/private/tmp/*,$TMPDIR/*")
        self.assertEqual(self.n('"/scratch/planted-tmp/"'), '"$TMPDIR/"')
        self.assertEqual(self.n("/home/planted/cfg/nvim"), "$XDG_CONFIG_HOME/nvim")
        self.assertEqual(self.n("/usr/share/nvim/site,/opt/planted-term/share/nvim/site"),
                         "/usr/share/nvim/site,$XDG_DATA_DIRS/nvim/site")
        self.assertEqual(self.n("/home/planted/.cache/ruse-dev/parity/nvim-v1/share/nvim/runtime"),
                         "$RUSE_PARITY_CACHE/nvim-v1/share/nvim/runtime")

    def test_path_entries_collapse_and_shell_is_exact(self):
        self.assertEqual(self.n('("/home/planted/.cargo/bin" "/opt/planted/bin" "/usr/bin" "/bin" ...)'),
                         '("$PATH" ...)')
        self.assertEqual(self.n({"option": "shell", "default": "/opt/planted/bin/fish"}),
                         {"option": "shell", "default": "$SHELL"})
        self.assertEqual(self.n({"option": "makeprg", "default": "/opt/planted/bin/fish"}),
                         {"option": "makeprg", "default": "/opt/planted/bin/fish"})
        self.assertEqual(self.n("/opt/planted/bin/fish"), "/opt/planted/bin/fish")
        self.assertEqual(self.n("/usr/bin/env"), "/usr/bin/env")

    def test_a_path_boundary_is_respected_and_nesting_is_walked(self):
        self.assertEqual(self.n("/home/plantedx/a"), "/home/plantedx/a")
        self.assertEqual(self.n({"default": ["/home/planted/x", 3]}), {"default": ["$HOME/x", 3]})

    def test_resolved_macos_temp_forms_are_both_rewritten(self):
        env = {"TMPDIR": "/private/var/folders/zz/abc/T/"}
        self.assertEqual(mp.neutralize("/var/folders/zz/abc/T/x /private/var/folders/zz/abc/T/y", env=env),
                         "$TMPDIR/x $TMPDIR/y")

    def test_system_temp_stays_literal(self):
        self.assertEqual(mp.neutralize("/tmp/*", env={"TMPDIR": "/tmp/"}), "/tmp/*")

    def test_a_path_needs_a_left_boundary_too(self):
        self.assertEqual(self.n("/mnt/home/planted/foo"), "/mnt/home/planted/foo")
        self.assertEqual(self.n("x/home/planted"), "x/home/planted")
        for left, right in (("[", "]"), ("{", "}"), ("=", ""), ("(", ")"), ("|", "|"), ("<", ">"), (";", ";")):
            self.assertEqual(self.n(f"{left}/home/planted{right}"), f"{left}$HOME{right}")

    def test_an_install_prefix_and_the_cache_become_placeholders(self):
        n = mp.Neutralizer(env=PLANTED, cache="/c/ruse-dev/parity",
                           prefixes=[("/c/ruse-dev/parity/nvim-v1/nvim-linux-x86_64", "$NVIM_PREFIX")])
        self.assertEqual(n("/c/ruse-dev/parity/nvim-v1/nvim-linux-x86_64/share/nvim/runtime"),
                         "$NVIM_PREFIX/share/nvim/runtime")
        self.assertEqual(n("/c/ruse-dev/parity/neovim"), "$RUSE_PARITY_CACHE/neovim")
        n.extend([("/opt/e/libexec/emacs/31.1/aarch64-x", "$EMACS_EXEC_DIRECTORY")])
        self.assertEqual(n('("/usr/bin" "/opt/e/libexec/emacs/31.1/aarch64-x")'), '("$PATH" "$EMACS_EXEC_DIRECTORY")')


class ProbeEnvTest(unittest.TestCase):
    CALLER = {"HOME": "/home/planted", "TMPDIR": "/scratch/x/", "XDG_DATA_DIRS": "/opt/term/share",
              "XDG_CONFIG_HOME": "/home/planted/cfg", "SHELL": "/bin/fish", "PATH": "/opt/x/bin", "LANG": "ko_KR.UTF-8",
              "LC_ALL": "C", "LC_CTYPE": "ko_KR.UTF-8", "LC_MESSAGES": "ko_KR.UTF-8"}

    def test_the_probe_environment_drops_the_callers_values(self):
        with tempfile.TemporaryDirectory() as scratch:
            with mock.patch.dict(os.environ, self.CALLER):
                env = mp.probe_env(scratch)
        self.assertFalse([k for k in env if k.startswith("XDG_")])
        self.assertEqual((env["SHELL"], env["PATH"], env["LANG"]), (mp.PROBE_SHELL, mp.PROBE_PATH, "C.UTF-8"))
        self.assertFalse([k for k in env if k.startswith("LC_")])
        self.assertFalse({env["HOME"], env["TMPDIR"]} & {"/home/planted", "/scratch/x/"})

    def test_fixed_probe_neutralizes_its_scratch_dirs_and_prefix(self):
        with mp.fixed_probe(sys.executable, "$PY_PREFIX") as (argv0, env, neutral):
            self.assertTrue(os.path.isabs(argv0))
            self.assertEqual(neutral(env["HOME"] + "/.config"), "$HOME/.config")
            self.assertEqual(neutral(env["TMPDIR"] + "x"), "$TMPDIR/x")
            prefix = mp.install_prefix(argv0)
            if prefix:
                self.assertEqual(neutral(prefix + "/lib"), "$PY_PREFIX/lib")


class InventoryTest(unittest.TestCase):
    def test_no_inventory_holds_this_machines_home_or_temp_path(self):
        needles = mp.machine_needles()
        self.assertTrue(os.environ.get("HOME"), "HOME must be set for this check to mean anything")
        hits = []
        # Committed files only: an untracked one (a Finder .DS_Store) is not an inventory.
        tracked = subprocess.run(["git", "-C", REPO, "ls-files", "-z", "--", INVENTORY],
                                 capture_output=True, text=True, timeout=30, check=True).stdout.split("\0")
        for rel in filter(None, tracked):
            with open(os.path.join(REPO, rel), encoding="utf-8") as fh:
                for lineno, line in enumerate(fh, 1):
                    if any(mp.contains_path(line, needle) for needle in needles):
                        hits.append(f"{rel}:{lineno}")
        self.assertEqual(hits, [], "a machine path reached a committed inventory; regenerate with the extractor")

    def test_the_scan_sees_a_planted_home(self):
        self.assertIn("/home/planted", mp.machine_needles({"HOME": "/home/planted"}))
        self.assertTrue(mp.contains_path("  default: [/home/planted]", "/home/planted"))
        self.assertFalse(mp.contains_path("  default: /mnt/home/planted/x", "/home/planted"))


# Machine-independent shapes: a user home on macOS or Linux, the macOS per-user temp root, the pin cache
# and a Homebrew prefix. None of them is ever a legitimate upstream default.
INVENTORY_SHAPES = re.compile(r"/Users/(?!Shared\b)[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+|/var/folders/"
                              r"|ruse-dev/parity|/opt/homebrew")
# The same rule for prose and spec: a user home path, or the `-Users-<name>-` slug a tool derives from it.
DOCS_SHAPES = re.compile(r"/Users/(?!Shared\b)[A-Za-z0-9._-]+|-Users-[A-Za-z0-9._]+-")


def _shape_hits(paths, shape) -> list[str]:
    hits = []
    for rel in paths:
        try:
            with open(os.path.join(REPO, rel), encoding="utf-8") as fh:
                for lineno, line in enumerate(fh, 1):
                    if shape.search(line):
                        hits.append(f"{rel}:{lineno}")  # the location only: never echo the matched name
        except (UnicodeDecodeError, FileNotFoundError):
            continue
    return hits


class StaticShapeTest(unittest.TestCase):
    def test_no_inventory_holds_a_machine_path_shape(self):
        out = subprocess.run(["git", "-C", REPO, "ls-files", "-z", "--", INVENTORY],
                             capture_output=True, text=True, timeout=30, check=True).stdout
        files = [f for f in out.split("\0") if f]
        self.assertTrue(files)
        self.assertEqual(_shape_hits(files, INVENTORY_SHAPES), [])

    def test_no_doc_or_spec_holds_a_user_home_path(self):
        out = subprocess.run(["git", "-C", REPO, "ls-files", "-z", "docs", "spec"],
                             capture_output=True, text=True, timeout=30, check=True).stdout
        files = [f for f in out.split("\0") if f]
        self.assertTrue(files)
        self.assertEqual(_shape_hits(files, DOCS_SHAPES), [])

    def test_the_shapes_catch_planted_values(self):
        for planted in ("/Users/someone/.cache", "/home/someone/x", "/var/folders/ab/T/", "/opt/homebrew/bin",
                        "/c/ruse-dev/parity/nvim"):
            self.assertRegex(planted, INVENTORY_SHAPES)
        self.assertRegex("~/.claude/projects/-Users-someone-repo/x", DOCS_SHAPES)
        self.assertNotRegex("/Users/Shared/x and $HOME/.config", INVENTORY_SHAPES)


if __name__ == "__main__":
    unittest.main()
