"""The parity inventory extractors write no machine-specific value (#2838): home, temp, XDG, PATH and the
pinned-install cache are placeholders in `spec/parity/inventory/`, rewritten by one helper,
`tools/parity/machine_paths.py`, that both extractors call."""
import importlib.util
import os
import sys
import unittest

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
        self.assertEqual(self.n("/opt/planted/bin/fish"), "$SHELL")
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


class InventoryTest(unittest.TestCase):
    def test_no_inventory_holds_this_machines_home_or_temp_path(self):
        needles = mp.machine_needles()
        self.assertTrue(os.environ.get("HOME"), "HOME must be set for this check to mean anything")
        hits = []
        for dirpath, _dirs, files in os.walk(INVENTORY):
            for f in files:
                p = os.path.join(dirpath, f)
                with open(p, encoding="utf-8") as fh:
                    for lineno, line in enumerate(fh, 1):
                        for needle in needles:
                            if needle + "/" in line or needle + '"' in line or line.rstrip().endswith(needle):
                                hits.append(f"{os.path.relpath(p, REPO)}:{lineno}")
        self.assertEqual(hits, [], "a machine path reached a committed inventory; regenerate with the extractor")

    def test_the_scan_sees_a_planted_home(self):
        self.assertIn("/home/planted", mp.machine_needles({"HOME": "/home/planted"}))


if __name__ == "__main__":
    unittest.main()
