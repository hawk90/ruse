"""The oracle binaries the scheduled recapture installs (#904): `tools/parity/install_pin.py` reads them from
spec/parity/upstreams.yaml and refuses a pin whose URL does not name the editor's version_label. The same
release installs side by side on a developer's machine, and the oracle runs it before PATH's nvim (#2208)."""
import importlib.util
import os
import sys
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401


def _load(name: str):
    path = os.path.join(_support.TOOLS, "parity", f"{name}.py")
    sys.path.insert(0, os.path.dirname(path))
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


install_pin = _load("install_pin")


class InstallPinTest(unittest.TestCase):
    def test_both_oracles_are_pinned_to_their_version(self):
        nvim = install_pin.pin("neovim")
        self.assertEqual(nvim["ORACLE_VERSION"], "v0.12.7")
        self.assertIn("/v0.12.7/", nvim["ORACLE_URL"])
        emacs = install_pin.pin("emacs")
        self.assertEqual(emacs["ORACLE_VERSION"], "31.1")
        self.assertTrue(emacs["ORACLE_URL"].endswith("emacs-31.1.tar.xz"))
        for p in (nvim, emacs):
            self.assertRegex(p["ORACLE_SHA256"], r"^[0-9a-f]{64}$")

    def test_every_side_by_side_platform_is_pinned_to_the_version(self):
        # #2208: a developer's machine installs the same release for its own platform.
        for suffix in ("macos_arm64", "macos_x86_64"):
            p = install_pin.pin("neovim", suffix)
            self.assertEqual(p["ORACLE_VERSION"], "v0.12.7")
            self.assertIn(f"/v0.12.7/nvim-{suffix.replace('_', '-', 1)}.tar.gz", p["ORACLE_URL"])
            self.assertRegex(p["ORACLE_SHA256"], r"^[0-9a-f]{64}$")

    def test_the_oracle_runs_the_side_by_side_install_before_path(self):
        oracle = _load("oracle")
        with tempfile.TemporaryDirectory() as cache:
            env = {k: v for k, v in os.environ.items() if k != "RUSE_NVIM"}
            env["XDG_CACHE_HOME"] = cache
            with mock.patch.dict(os.environ, env, clear=True):
                self.assertEqual(oracle.nvim_binary(), "nvim")
                label = oracle.read_pin()["version_label"]
                binary = os.path.join(cache, "ruse-dev", "parity", f"nvim-{label}", "nvim-macos-arm64", "bin", "nvim")
                os.makedirs(os.path.dirname(binary))
                open(binary, "w").close()
                self.assertEqual(oracle.nvim_binary(), binary)
                with mock.patch.dict(os.environ, {"RUSE_NVIM": "/opt/x/nvim"}):
                    self.assertEqual(oracle.nvim_binary(), "/opt/x/nvim")

    def test_a_url_for_another_version_is_refused(self):
        lines = [
            "upstreams:",
            "  neovim:",
            "    version_label: v0.12.7",
            "oracles:",
            "  neovim:",
            "    install_url: https://example.invalid/v0.12.6/nvim.tar.gz",
            "    install_sha256: " + "0" * 64,
        ]
        real = install_pin.UPSTREAMS
        try:
            install_pin.UPSTREAMS = _Fake("\n".join(lines))
            with self.assertRaises(SystemExit):
                install_pin.pin("neovim")
        finally:
            install_pin.UPSTREAMS = real


class _Fake:
    def __init__(self, text: str):
        self.text = text

    def read_text(self, encoding: str = "utf-8") -> str:
        return self.text


if __name__ == "__main__":
    unittest.main()
