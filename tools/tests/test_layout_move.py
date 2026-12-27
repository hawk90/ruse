"""tools/layout_move.py (RFC-0054 R6, #2823): mapping validation, the R100 move, and the derived rewrite, on
fixture repositories built in a temp dir."""
import contextlib
import io
import os
import subprocess
import tempfile
import unittest

from . import _support  # noqa: F401
import layout_move as lm  # noqa: E402

CARGO = '[package]\nname = "ruse-tui"\nversion = "0.0.0"\n'

BASE = {
    "apps/tui/Cargo.toml": CARGO,
    "apps/tui/src/lib.rs": (
        "//! The crate.\n"
        "// The clipboard.\n"
        "pub mod clipboard;\n"
        "#[cfg(unix)]\n"
        "pub(crate) mod pty;\n"
        "mod ptyx;\n"
        "pub mod term_grid;\n"
        "pub mod input;\n"
        "pub use term_grid::Grid;\n"
        "pub use input::feed_cmdline::Feed;\n"
    ),
    "apps/tui/src/clipboard.rs": "pub fn copy() {}\n",
    "apps/tui/src/pty.rs": (
        "//! Uses [`crate::clipboard::copy`].\n"
        "pub(crate) mod spawn;\n"
        "pub fn open() { crate::clipboard::copy(); crate::ptyx::x(); }\n"
    ),
    "apps/tui/src/pty/spawn.rs": "pub fn go() { super::open(); super::super::clipboard::copy(); }\n",
    "apps/tui/src/ptyx.rs": 'pub fn x() { crate::pty::open(); }\nconst T: [&str; 2] = ["src/pty.rs", "src/pty/"];\n',
    "apps/tui/src/term_grid.rs": (
        "pub struct Grid;\n"
        "#[cfg(test)]\n"
        "mod tests {\n"
        "    use super::*;\n"
        "    proptest::proptest! {}\n"
        "}\n"
    ),
    "apps/tui/proptest-regressions/term_grid.txt": "cc 00\n",
    "apps/tui/src/input/mod.rs": (
        "pub mod feed_cmdline;\n"
        "pub mod feed_emacs;\n"
        "use feed_cmdline::Feed as F;\n"
        "use crate::{clipboard, term_grid::Grid};\n"
        "pub fn f(_: F, _: Grid) { clipboard::copy(); feed_emacs::e(); }\n"
    ),
    "apps/tui/src/input/feed_cmdline.rs": "pub struct Feed;\npub fn c() { super::feed_emacs::e(); }\n",
    "apps/tui/src/input/feed_emacs.rs": "pub fn e() {}\n",
    "apps/tui/tests/lsp_raw_boundary.rs": (
        'const SCAN: &[&str] = &["src/pty.rs", "src/pty/", "apps/tui/src/clipboard.rs", "src/ptyx.rs"];\n'
        "use ruse_tui::term_grid::Grid;\n"
        "#[test]\nfn t() { let _ = ruse_tui::clipboard::copy; let _: Grid; }\n"
    ),
    "apps/tui/tests/session_fuzz.rs": "#[test]\nfn f() {}\n",
    "apps/tui/tests/session_fuzz.proptest-regressions": "cc 11\n",
    "apps/tui/benches/c.rs": "use ruse_tui::term_grid;\nfn f() -> term_grid::Grid { term_grid::Grid }\n",
    "apps/tui/benches/b.rs": '#[path = "../src/clipboard.rs"]\nmod clip;\nconst S: &str = include_str!("../src/pty.rs");\n',
    "clippy.toml": 'disallowed-methods = [{ path = "ruse_tui::clipboard::copy" }, { path = "ruse_tui::clipboardx::y" }]\n',
    "spec/PRD.yaml": "verify: [../apps/tui/src/clipboard.rs, x/apps/tui/src/clipboard.rs]\n",
    "docs/design/x.md": "See `apps/tui/src/clipboard.rs:3` and `apps/tui/src/pty/**`, not apps/tui/src/clipboardx.rs.\n",
    "docs/reviews/old.md": "apps/tui/src/clipboard.rs\n",
}

PLATFORM = (
    "apps/tui/src/clipboard.rs\tapps/tui/src/platform/clipboard.rs\n"
    "apps/tui/src/pty.rs\tapps/tui/src/platform/pty.rs\n"
    "apps/tui/src/pty\tapps/tui/src/platform/pty\n"
)


def _git(d, *args):
    return subprocess.run(["git", "-C", d, *args], capture_output=True, text=True, check=True, timeout=60).stdout


def make_repo(d, files):
    for p, t in files.items():
        full = os.path.join(d, p)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "w") as fh:
            fh.write(t)
    _git(d, "init", "-q", "-b", "main")
    _git(d, "config", "user.name", "t")
    _git(d, "config", "user.email", "t@example.invalid")
    _git(d, "config", "commit.gpgsign", "false")
    hooks = os.path.join(d, ".git", "nohooks")
    os.makedirs(hooks, exist_ok=True)
    _git(d, "config", "core.hooksPath", hooks)
    _git(d, "add", "-A")
    _git(d, "commit", "-q", "-m", "base")


class Repo:
    def __init__(self, files=BASE, mapping=PLATFORM):
        self.tmp = tempfile.TemporaryDirectory()
        self.d = self.tmp.name
        make_repo(self.d, files)
        self.map = os.path.join(self.tmp.name, "..", os.path.basename(self.d) + ".tsv")
        self.map = os.path.join(self.d + "-map.tsv")
        with open(self.map, "w") as fh:
            fh.write(mapping)

    def run(self, *cmd):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = lm.main([*cmd, self.map, "--repo", self.d])
        return rc, out.getvalue()

    def read(self, p):
        with open(os.path.join(self.d, p)) as fh:
            return fh.read()

    def exists(self, p):
        return os.path.exists(os.path.join(self.d, p))

    def close(self):
        self.tmp.cleanup()
        if os.path.exists(self.map):
            os.remove(self.map)


class Case(unittest.TestCase):
    def repo(self, files=BASE, mapping=PLATFORM):
        r = Repo(files, mapping)
        self.addCleanup(r.close)
        return r

    def moved(self, files=BASE, mapping=PLATFORM):
        r = self.repo(files, mapping)
        rc, out = r.run("run")
        self.assertEqual(rc, 0, out)
        return r, out


class ValidationTest(Case):
    def fails(self, mapping, needle, files=BASE, untracked=None):
        r = self.repo(files, mapping)
        if untracked:
            with open(os.path.join(r.d, untracked), "w") as fh:
                fh.write("x")
        rc, out = r.run("check")
        self.assertEqual(rc, 1, out)
        self.assertIn(needle, out)
        self.assertEqual(_git(r.d, "log", "--oneline").count("\n"), 1)

    def test_missing_old_path(self):
        self.fails("apps/tui/src/nope.rs\tapps/tui/src/x.rs\n", "does not exist")

    def test_old_path_mapped_twice(self):
        self.fails("apps/tui/src/ptyx.rs\ta/x.rs\napps/tui/src/ptyx.rs\ta/y.rs\n", "mapped twice")

    def test_target_collision_between_rows(self):
        self.fails("apps/tui/src/ptyx.rs\ta/x.rs\napps/tui/src/clipboard.rs\ta/x.rs\n", "target collision")

    def test_target_exists_outside_mapping(self):
        self.fails("apps/tui/src/ptyx.rs\tapps/tui/src/clipboard.rs\n", "already exists outside")

    def test_unmapped_file_under_mapped_directory(self):
        self.fails("apps/tui/src/pty\tapps/tui/src/platform/pty\n", "not tracked", untracked="apps/tui/src/pty/stray.rs")

    def test_m1_pair_clash(self):
        self.fails("apps/tui/src/ptyx.rs\tapps/tui/src/pty/mod.rs\n", "M1 clash")

    def test_keyword_module_name(self):
        self.fails("apps/tui/src/ptyx.rs\tapps/tui/src/ref.rs\n", "Rust keyword")

    def test_malformed_row(self):
        self.fails("apps/tui/src/ptyx.rs apps/x.rs\n", "expected `old<TAB>new`")

    def test_resolved_list_and_sha_are_stable(self):
        r = self.repo()
        rc, out = r.run("check")
        self.assertEqual(rc, 0, out)
        self.assertIn("apps/tui/src/pty/spawn.rs\tapps/tui/src/platform/pty/spawn.rs\n", out)
        self.assertIn("resolved 3 rows", out)
        rc2, out2 = r.run("check")
        self.assertEqual(out, out2)

    def test_file_row_overrides_directory_row(self):
        r = self.repo(mapping=PLATFORM + "apps/tui/src/pty/spawn.rs\tapps/tui/src/platform/spawn.rs\n")
        rc, out = r.run("check")
        self.assertEqual(rc, 0, out)
        self.assertIn("apps/tui/src/pty/spawn.rs\tapps/tui/src/platform/spawn.rs\n", out)

    def test_seeds_follow_their_sources(self):
        r = self.repo(mapping="apps/tui/src/term_grid.rs\tapps/tui/src/vterm/grid.rs\n"
                              "apps/tui/tests/session_fuzz.rs\tapps/tui/tests/session/fuzz.rs\n")
        rc, out = r.run("check")
        self.assertEqual(rc, 0, out)
        self.assertIn("apps/tui/proptest-regressions/term_grid.txt\tapps/tui/proptest-regressions/vterm/grid.txt", out)
        self.assertIn("apps/tui/tests/session_fuzz.proptest-regressions\t"
                      "apps/tui/tests/session/fuzz.proptest-regressions", out)


class MoveTest(Case):
    def test_commit_one_is_pure_r100(self):
        r = self.repo()
        rc, out = r.run("move")
        self.assertEqual(rc, 0, out)
        st = _git(r.d, "diff", "--name-status", "-M100%", "HEAD~1", "HEAD").splitlines()
        self.assertEqual(len(st), 3)
        self.assertTrue(all(ln.startswith("R100") for ln in st))
        self.assertFalse(r.exists("apps/tui/src/pty"))

    def test_dirty_tree_is_refused(self):
        r = self.repo()
        with open(os.path.join(r.d, "apps/tui/src/clipboard.rs"), "a") as fh:
            fh.write("// x\n")
        rc, out = r.run("move")
        self.assertEqual(rc, 1)
        self.assertIn("not clean", out)

    def test_r100_check_rejects_a_content_change(self):
        r = self.repo()
        plan = lm.resolve(lm.parse_mapping(r.map), lm.ls_files(r.d))
        _git(r.d, "mv", "apps/tui/src/clipboard.rs", "apps/tui/src/clip.rs")
        with self.assertRaises(lm.Fail):
            lm._check_r100(r.d, plan, "--cached")

    def test_r100_count_must_equal_the_mapping(self):
        r = self.repo()
        plan = lm.resolve(lm.parse_mapping(r.map), lm.ls_files(r.d))
        os.makedirs(os.path.join(r.d, "apps/tui/src/platform"))
        _git(r.d, "mv", "apps/tui/src/clipboard.rs", "apps/tui/src/platform/clipboard.rs")
        with self.assertRaises(lm.Fail) as cm:
            lm._check_r100(r.d, plan, "--cached")
        self.assertIn("count", str(cm.exception))


class RewriteTest(Case):
    def test_grouping_mod_rs_takes_widest_visibility_and_common_cfg(self):
        r, out = self.moved()
        self.assertEqual(r.read("apps/tui/src/platform/mod.rs"),
                         "// The clipboard.\npub mod clipboard;\n#[cfg(unix)]\npub(crate) mod pty;\n")
        lib = r.read("apps/tui/src/lib.rs")
        self.assertIn("pub mod input;\npub mod platform;\n", lib)
        self.assertNotIn("The clipboard", lib)
        self.assertNotIn("mod clipboard;", lib)
        self.assertNotIn("mod pty;", lib)
        self.assertIn("mod ptyx;", lib)

    def test_cfg_unix_when_every_child_is_unix_only(self):
        r, _ = self.moved(mapping="apps/tui/src/pty.rs\tapps/tui/src/platform/pty.rs\n"
                                  "apps/tui/src/pty\tapps/tui/src/platform/pty\n")
        self.assertIn("#[cfg(unix)]\npub(crate) mod platform;", r.read("apps/tui/src/lib.rs"))

    def test_crate_paths_and_identifier_boundary(self):
        r, _ = self.moved()
        self.assertIn("crate::platform::clipboard::copy(); crate::ptyx::x();", r.read("apps/tui/src/platform/pty.rs"))
        self.assertIn("crate::platform::pty::open()", r.read("apps/tui/src/ptyx.rs"))
        # In src, a string is rewritten only when it names a mapped file exactly.
        self.assertIn('["src/platform/pty.rs", "src/pty/"]', r.read("apps/tui/src/ptyx.rs"))

    def test_super_depth_change(self):
        r, _ = self.moved(mapping="apps/tui/src/pty/spawn.rs\tapps/tui/src/platform/spawn.rs\n")
        s = r.read("apps/tui/src/platform/spawn.rs")
        self.assertIn("crate::pty::open()", s)
        # `super::super` from `platform::spawn` still names the root, so it is left alone.
        self.assertIn("super::super::clipboard::copy()", s)

    def test_super_kept_when_both_ends_move_together(self):
        r, _ = self.moved()
        self.assertIn("super::open(); super::super::clipboard::copy();", r.read("apps/tui/src/platform/pty/spawn.rs"))

    def test_doc_links(self):
        r, _ = self.moved()
        self.assertIn("[`crate::platform::clipboard::copy`]", r.read("apps/tui/src/platform/pty.rs"))

    def test_bare_segments_and_use_trees(self):
        m = ("apps/tui/src/input/feed_cmdline.rs\tapps/tui/src/input/feed/cmdline.rs\n"
             "apps/tui/src/input/feed_emacs.rs\tapps/tui/src/input/feed/emacs.rs\n"
             "apps/tui/src/clipboard.rs\tapps/tui/src/platform/clipboard.rs\n")
        r, _ = self.moved(mapping=m)
        inp = r.read("apps/tui/src/input/mod.rs")
        self.assertIn("pub mod feed;", inp)
        self.assertIn("use crate::input::feed::cmdline::Feed as F;", inp)
        self.assertIn("use crate::{platform::clipboard, term_grid::Grid};", inp)
        self.assertIn("crate::input::feed::emacs::e()", inp)
        self.assertIn("pub use crate::input::feed::cmdline::Feed;", r.read("apps/tui/src/lib.rs"))
        self.assertIn("crate::input::feed::emacs::e()", r.read("apps/tui/src/input/feed/cmdline.rs"))
        self.assertEqual(r.read("apps/tui/src/input/feed/mod.rs"), "pub mod cmdline;\npub mod emacs;\n")

    def test_renamed_module_binding_and_lib_paths_in_tests(self):
        m = "apps/tui/src/term_grid.rs\tapps/tui/src/vterm/grid.rs\n"
        r, _ = self.moved(mapping=m)
        self.assertIn("pub use crate::vterm::grid::Grid;", r.read("apps/tui/src/lib.rs"))
        self.assertIn("use ruse_tui::vterm::grid::Grid;", r.read("apps/tui/tests/lsp_raw_boundary.rs"))
        self.assertIn("use crate::{clipboard, vterm::grid::Grid};", r.read("apps/tui/src/input/mod.rs"))
        self.assertEqual(r.read("apps/tui/benches/c.rs"),
                         "use ruse_tui::vterm::grid as term_grid;\nfn f() -> term_grid::Grid { term_grid::Grid }\n")
        self.assertTrue(r.exists("apps/tui/proptest-regressions/vterm/grid.txt"))

    def test_strings_in_tests_and_guard_report(self):
        r, out = self.moved()
        g = r.read("apps/tui/tests/lsp_raw_boundary.rs")
        self.assertIn('"src/platform/pty.rs", "src/platform/pty/", "apps/tui/src/platform/clipboard.rs", "src/ptyx.rs"', g)
        self.assertIn("ruse_tui::platform::clipboard::copy", g)
        self.assertIn('strings rewritten inside guard files (review each): 3', out)

    def test_path_attr_and_include_rerelativized(self):
        m = "apps/tui/benches/b.rs\tapps/tui/benches/deep/b.rs\napps/tui/src/clipboard.rs\tapps/tui/src/platform/clipboard.rs\n"
        r, _ = self.moved(mapping=m)
        b = r.read("apps/tui/benches/deep/b.rs")
        self.assertIn('#[path = "../../src/platform/clipboard.rs"]', b)
        self.assertIn('include_str!("../../src/pty.rs")', b)

    def test_clippy_toml_and_doc_citations(self):
        r, _ = self.moved()
        c = r.read("clippy.toml")
        self.assertIn('"ruse_tui::platform::clipboard::copy"', c)
        self.assertIn('"ruse_tui::clipboardx::y"', c)
        d = r.read("docs/design/x.md")
        self.assertIn("`apps/tui/src/platform/clipboard.rs:3`", d)
        self.assertIn("`apps/tui/src/platform/pty/**`", d)
        self.assertIn("apps/tui/src/clipboardx.rs", d)
        self.assertEqual(r.read("docs/reviews/old.md"), "apps/tui/src/clipboard.rs\n")
        self.assertEqual(r.read("spec/PRD.yaml"),
                         "verify: [../apps/tui/src/platform/clipboard.rs, x/apps/tui/src/clipboard.rs]\n")

    def test_rewrite_is_staged_not_committed(self):
        r, _ = self.moved()
        self.assertEqual(_git(r.d, "log", "--oneline").count("\n"), 2)
        self.assertEqual(_git(r.d, "diff", "--name-only"), "")
        self.assertIn("apps/tui/src/platform/mod.rs", _git(r.d, "diff", "--cached", "--name-only"))

    def test_staged_move_rewrites_like_a_committed_one(self):
        r1, _ = self.moved()
        r2 = self.repo()
        rc, out = r2.run("run", "--no-commit")
        self.assertEqual(rc, 0, out)
        self.assertEqual(_git(r2.d, "log", "--oneline").count("\n"), 1)
        self.assertEqual(_git(r1.d, "write-tree"), _git(r2.d, "write-tree"))

    def test_rewrite_refuses_a_head_that_is_not_the_move(self):
        r = self.repo()
        rc, out = r.run("rewrite")
        self.assertEqual(rc, 1)

    def test_rerun_on_fresh_main_is_identical(self):
        r1, out1 = self.moved()
        r2, out2 = self.moved()
        self.assertEqual(_git(r1.d, "write-tree"), _git(r2.d, "write-tree"))
        sha = [ln for ln in out1.splitlines() if "sha256" in ln]
        self.assertEqual(sha, [ln for ln in out2.splitlines() if "sha256" in ln])


class RewriteRulesTest(Case):
    FILES = dict(BASE, **{
        "apps/tui/src/input/mod.rs": (
            "#![allow(dead_code)]\n"
            "use crate::term_grid;\n"
            "use crate::{clipboard as cb, term_grid::{self as tg}};\n"
            "mod ex_cmd;\n"
            "pub fn f() -> term_grid::Grid { ex_cmd::run(); term_grid::Grid }\n"
        ),
        "apps/tui/src/input/ex_cmd.rs": "pub fn run() {}\npub(super) fn near() {}\nmod t {\n    pub(super) fn x() {}\n}\n",
        "apps/tui/src/input/ex.rs": "//! Ex.\n#![allow(unused)]\nuse super::ex_cmd;\npub fn g() { ex_cmd::run() }\n",
    })

    def test_renamed_module_keeps_its_binding_name(self):
        r, _ = self.moved(self.FILES, "apps/tui/src/term_grid.rs\tapps/tui/src/vterm/grid.rs\n")
        inp = r.read("apps/tui/src/input/mod.rs")
        self.assertIn("use crate::vterm::grid as term_grid;", inp)
        self.assertIn("term_grid::Grid { ex_cmd::run(); term_grid::Grid }", inp)
        self.assertIn("use crate::{clipboard as cb, vterm::grid as tg};", inp)

    def test_private_child_moved_into_a_group_keeps_its_reach(self):
        m = "apps/tui/src/input/ex_cmd.rs\tapps/tui/src/input/cmds/ex_cmd.rs\n"
        r, _ = self.moved(self.FILES, m)
        self.assertEqual(r.read("apps/tui/src/input/cmds/mod.rs"), "pub(super) mod ex_cmd;\n")
        inp = r.read("apps/tui/src/input/mod.rs")
        self.assertIn("}};\nmod cmds;\npub fn", inp)
        self.assertIn("crate::input::cmds::ex_cmd::run()", inp)

    def test_pub_super_keeps_aiming_at_the_old_parent(self):
        m = "apps/tui/src/input/ex_cmd.rs\tapps/tui/src/input/ex/cmd.rs\n"
        r, _ = self.moved(self.FILES, m)
        c = r.read("apps/tui/src/input/ex/cmd.rs")
        self.assertIn("pub(in crate::input) fn near()", c)
        self.assertIn("    pub(super) fn x()", c)

    def test_child_inserted_after_inner_attributes(self):
        m = "apps/tui/src/input/ex_cmd.rs\tapps/tui/src/input/ex/cmd.rs\n"
        r, _ = self.moved(self.FILES, m)
        ex = r.read("apps/tui/src/input/ex.rs")
        self.assertTrue(ex.startswith("//! Ex.\n#![allow(unused)]\npub(super) mod cmd;\n"), ex)
        self.assertIn("use crate::input::ex::cmd as ex_cmd;", ex)


class AreaTest(Case):
    def test_a_test_root_joins_a_generated_area_root(self):
        files = dict(BASE, **{"apps/tui/tests/session_fuzz.rs": "#![cfg(unix)]\nfn h() {}\n#[test]\nfn f() { crate::h(); }\n"})
        r, _ = self.moved(files, "apps/tui/tests/session_fuzz.rs\tapps/tui/tests/session/fuzz.rs\n")
        self.assertEqual(r.read("apps/tui/tests/session.rs"), "#![cfg(unix)]\nmod session {\n    mod fuzz;\n}\n")
        self.assertIn("crate::session::fuzz::h()", r.read("apps/tui/tests/session/fuzz.rs"))
        self.assertTrue(r.exists("apps/tui/tests/session/fuzz.proptest-regressions"))


    def test_a_comment_naming_a_library_module_as_crate_path_keeps_it(self):
        src = "//! The raw `Value` functions are `pub(in crate::lsp)`.\nfn h() {}\n#[test]\nfn f() {}\n"
        r, _ = self.moved(dict(BASE, **{"apps/tui/tests/boundary.rs": src}),
                          "apps/tui/tests/boundary.rs\tapps/tui/tests/guards/boundary.rs\n")
        text = r.read("apps/tui/tests/guards/boundary.rs")
        self.assertIn("`pub(in crate::lsp)`", text)


    def test_a_comment_naming_the_test_crates_own_module_is_rewritten(self):
        files = dict(BASE, **{
            "apps/tui/tests/guards.rs": "mod guards {\n    mod a;\n    mod b;\n}\n",
            "apps/tui/tests/guards/a.rs": "//! Uses `crate::guards::b::f`.\n#[test]\nfn t() {\n    crate::guards::b::f();\n}\n",
            "apps/tui/tests/guards/b.rs": "pub fn f() {}\n"})
        r, _ = self.moved(files, "apps/tui/tests/guards/b.rs\tapps/tui/tests/guards/sub/b.rs\n")
        self.assertIn("//! Uses `crate::guards::sub::b::f`.", r.read("apps/tui/tests/guards/a.rs"))


class LexTest(unittest.TestCase):
    def test_strings_comments_and_lifetimes(self):
        toks = lm.lex("fn f<'a>(x: &'a str) -> char { let s = r#\"crate::a\"#; 'x' } // crate::b\n")
        kinds = [(t.kind, t.text) for t in toks if t.kind in ("str", "char", "lifetime", "comment")]
        self.assertEqual(kinds, [("lifetime", "'a"), ("lifetime", "'a"), ("str", 'r#"crate::a"#'),
                                 ("char", "'x'"), ("comment", "// crate::b")])

    def test_render_use(self):
        self.assertEqual(lm.render_use([(["crate", "a", "b"], None, False), (["crate", "c"], "d", False)]),
                         "crate::{a::b, c as d}")
        self.assertEqual(lm.render_use([(["super", "x"], None, True), (["crate", "y"], None, False)]),
                         "{crate::y, super::x::*}")


if __name__ == "__main__":
    unittest.main()
