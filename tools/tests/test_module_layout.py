"""rusekit.docs.module_layout: the layout rules P1-P5 and P7 and their ratchet (RFC-0054 R5, D-097)."""
import os
import shutil
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit import repo  # noqa: E402
from rusekit.arch import source_scan  # noqa: E402
from rusekit.docs import module_layout as ml  # noqa: E402

CHARTS = ("| Entry | Charter | Subfolders |\n| --- | --- | --- |\n"
          "| `apps/tui/src/lib.rs` | the crate root | |\n"
          "| `apps/tui/src/ui/` | drawing | `image` |\n")
ROWS = "| Path | Rule | Reason |\n| --- | --- | --- |\n"


def _touch(root, rel, text=""):
    p = os.path.join(root, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w", encoding="utf-8") as fh:
        fh.write(text)


def _ratchet(rows=""):
    return (f"{ml.RATCHET_BEGIN}\n| Path | Rule | Ceiling | Tracked in |\n| --- | --- | --- | --- |\n{rows}"
            f"{ml.RATCHET_END}\n")


class CheckTest(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root)
        files = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*", "apps/*"]\nexclude = ["apps/old"]\n',
            "apps/tui/Cargo.toml": "",
            "apps/tui/src/lib.rs": "pub mod ui;\n",
            "apps/tui/src/ui/mod.rs": "mod caret;\nmod image;\npub struct Ui;\n#[cfg(test)]\nmod tests;\n",
            "apps/tui/src/ui/caret.rs": "pub fn blink() {}\n",
            "apps/tui/src/ui/image/mod.rs": "mod files;\n",
            "apps/tui/src/ui/image/files.rs": "",
            "apps/tui/src/ui/tests/mod.rs": "mod render;\n",
            "apps/tui/src/ui/tests/render.rs": "",
            "apps/tui/tests/lsp.rs": "mod support;\nmod lsp {\n    mod stop;\n}\n",
            "apps/tui/tests/lsp/stop.rs": "",
            "apps/tui/tests/lsp/stop.proptest-regressions": "",
            "apps/tui/tests/support/mod.rs": "",
            "apps/tui/tests/fixtures/a.txt": "",
        }
        for rel, text in files.items():
            _touch(self.root, rel, text)

    def check(self, rows="", ratchet="", charts=CHARTS, base=None):
        return ml.check(charts + ROWS + rows + ratchet, self.root, base)

    def errors(self, rows="", ratchet="", charts=CHARTS, base=None):
        return self.check(rows, ratchet, charts, base)[0]

    def rules(self, **kw):
        return sorted(e.split(":")[0] for e in self.errors(**kw))

    def test_the_doc_on_main_is_current(self):
        errors, warns = ml.run(repo.ROOT)
        self.assertEqual(errors, [])
        self.assertTrue(all("not compared with a base" in w for w in warns), warns)

    def test_a_conforming_tree_passes(self):
        self.assertEqual(self.check(), ([], []))

    def test_dotfiles_are_skipped(self):
        for rel in ("apps/tui/src/.DS_Store", "apps/tui/src/ui/.DS_Store", "apps/tui/tests/.DS_Store",
                    "apps/tui/src/.cache/x.rs", "apps/tui/src/ui/.caret.rs"):
            _touch(self.root, rel)
        self.assertEqual(self.check(), ([], []))

    def test_p1_a_self_named_module_file_fails(self):
        _touch(self.root, "apps/tui/src/ui/caret/blink.rs")
        self.assertIn("P1", self.rules())

    def test_p1_an_undeclared_source_file_fails(self):
        _touch(self.root, "apps/tui/src/ui/stray.rs")
        self.assertEqual(self.rules(), ["P1 undeclared"])

    def test_p1_a_cfg_attr_path_declares_its_target(self):
        _touch(self.root, "apps/tui/src/ui/unix_caret.rs")
        _touch(self.root, "apps/tui/src/ui/mod.rs", 'mod image;\n#[cfg_attr(unix, path = "unix_caret.rs")]\n'
               "mod caret;\n#[cfg(test)]\nmod tests;\n")
        self.assertEqual(self.rules(), ["P7"])

    def test_p1_behaviour_in_a_mod_rs_fails(self):
        _touch(self.root, "apps/tui/src/ui/mod.rs",
               "mod caret;\nmod image;\n#[cfg(test)]\nmod tests;\nimpl Ui { fn f(&self) {} }\npub struct Ui;\n")
        errs = self.errors()
        self.assertEqual([e.split(":")[0] for e in errs], ["P1 behaviour"])
        self.assertIn("holds 2 behaviour items", errs[0])

    def test_behaviour_counts_bodies_and_blocks_but_not_declarations(self):
        self.assertEqual(ml.behaviour("pub trait T { fn f(&self) -> [u8; 2]; }\n"
                                      "pub fn g(x: impl T) -> impl T { x }\n"
                                      "// fn h() {}\nconst S: &str = \"fn i() {}\";\n"), 1)
        self.assertEqual(ml.behaviour("#[derive(Debug)]\nimpl A {}\nmacro_rules! m { () => {} }\n"
                                      "mod inline { }\nmod out;\n"), 3)

    def test_behaviour_counts_item_macros_but_not_those_in_a_fn_body(self):
        self.assertEqual(ml.behaviour('include!("x.rs");\nthread_local! { static A: u8 = 0; }\n'
                                      "proptest::proptest! {\n    fn p(x in 0..1u8) { prop_assert!(x < 1); }\n}\n"
                                      "foo! {}\n"), 5)
        self.assertEqual(ml.behaviour('fn f() { println!("x"); assert!(true); }\n'
                                      "const C: &str = concat!(\"a\", \"b\");\nmod out;\n"), 1)

    def test_p2_a_suffixed_test_file_or_unit_tests_hub_fails(self):
        _touch(self.root, "apps/tui/src/ui/unit_tests/a.rs")
        _touch(self.root, "apps/tui/src/ui/caret_tests.rs")
        self.assertIn("P2", self.rules())
        self.assertEqual(self.rules().count("P2"), 2)

    def test_p3_a_main_rs_or_a_stray_target_fails(self):
        _touch(self.root, "apps/tui/tests/vim/main.rs")
        _touch(self.root, "apps/tui/tests/loose.rs")
        errs = self.errors()
        self.assertTrue(any("vim/main.rs" in e for e in errs), errs)
        self.assertTrue(any("vim/` has no area root" in e for e in errs), errs)
        self.assertTrue(any("loose.rs` is a target" in e for e in errs), errs)

    def test_p4_an_entry_or_a_subfolder_without_a_row_fails(self):
        os.makedirs(os.path.join(self.root, "apps/tui/src/dap"))
        _touch(self.root, "apps/tui/src/ui/picker/mod.rs")
        _touch(self.root, "apps/tui/src/ui/mod.rs",
               "mod caret;\nmod image;\nmod picker;\n#[cfg(test)]\nmod tests;\n")
        errs = self.errors()
        self.assertEqual([e.split(":")[0] for e in errs], ["P4", "P4"], errs)
        self.assertTrue(any("apps/tui/src/dap/` has no row" in e for e in errs), errs)
        self.assertTrue(any("apps/tui/src/ui/picker/` is not a subfolder" in e for e in errs), errs)

    def test_p4_a_row_that_names_nothing_fails(self):
        charts = CHARTS + "| `apps/tui/src/gone/` | nothing | |\n"
        charts = charts.replace("`image` |", "`image`, `menu` |")
        errs = self.errors(charts=charts)
        self.assertTrue(any("`apps/tui/src/gone/` is not an entry" in e for e in errs), errs)
        self.assertTrue(any("lists `menu`" in e for e in errs), errs)

    def test_p5_n3_stutter_fails(self):
        _touch(self.root, "apps/tui/tests/lsp/lsp_cancel.rs")
        _touch(self.root, "apps/tui/src/ui/image/files_image.rs")
        self.assertEqual(self.rules().count("P5 N3"), 2)

    def test_p5_n4_a_generic_name_fails(self):
        _touch(self.root, "apps/tui/tests/lsp/helpers.rs")
        self.assertEqual(self.rules(), ["P5 N4"])

    def test_p5_n6_a_two_segment_collision_fails(self):
        _touch(self.root, "apps/tui/src/ui/image/mod.rs", "mod files;\nmod caret;\n")
        _touch(self.root, "apps/tui/src/ui/image/caret.rs")
        _touch(self.root, "apps/tui/src/ui/caret.rs", "")
        self.assertEqual(self.rules(), [])
        _touch(self.root, "apps/tui/src/ui/image/mod.rs", "mod files;\nmod ui;\n")
        os.remove(os.path.join(self.root, "apps/tui/src/ui/image/caret.rs"))
        _touch(self.root, "apps/tui/src/ui/image/ui/mod.rs", "mod caret;\n")
        _touch(self.root, "apps/tui/src/ui/image/ui/caret.rs")
        errs = self.errors()
        self.assertEqual([e.split(":")[0] for e in errs].count("P5 N6"), 2, errs)

    def test_p5_n6_ignores_test_files(self):
        _touch(self.root, "apps/tui/src/ui/image/mod.rs", "mod files;\n#[cfg(test)]\nmod tests;\n")
        _touch(self.root, "apps/tui/src/ui/image/tests/mod.rs", "")
        self.assertEqual(self.rules(), [])

    def test_p5_n7_three_siblings_sharing_a_token_fail(self):
        for f in ("hover_menu", "code_menu", "signature_menu_pty"):
            _touch(self.root, f"apps/tui/tests/lsp/{f}.rs")
        errs = self.errors()
        self.assertEqual([e.split(":")[0] for e in errs], ["P5 N7"] * 3, errs)
        self.assertIn("group them in `apps/tui/tests/lsp/menu/`", errs[0])

    def test_p5_n7_a_one_token_stem_counts_in_both_positions(self):
        for f in ("picker", "a_picker", "b_picker"):
            _touch(self.root, f"apps/tui/tests/lsp/{f}.rs")
        self.assertEqual(self.rules(), ["P5 N7"] * 3)

    def test_p5_n7_needs_the_same_position(self):
        for f in ("undo", "undo_cursor", "line_undo", "tests", "a_tests", "b_tests"):
            _touch(self.root, f"apps/tui/tests/lsp/{f}.rs")
        self.assertEqual(self.rules(), [])

    def test_p7_an_unlisted_path_site_fails_and_a_row_names_its_target(self):
        _touch(self.root, "apps/tui/tests/lsp.rs",
               '#[path = "../../../crates/core/tests/support/x.rs"]\nmod x;\nmod lsp {\n    mod stop;\n}\n')
        _touch(self.root, "apps/tui/benches/b.rs",
               '// #[path = "no.rs"]\n#[cfg_attr(unix, path = "../src/ui/caret.rs")]\nmod caret;\n')
        errs = self.errors()
        self.assertEqual([e.split(":")[0] for e in errs], ["P7", "P7"], errs)
        rows = ("| `apps/tui/tests/lsp.rs → crates/core/tests/support/x.rs` | P7 | cross-crate |\n"
                "| `apps/tui/benches/b.rs → apps/tui/src/ui/caret.rs` | P7 | bench |\n")
        self.assertEqual(self.errors(rows), [])
        self.assertIn("matches no violation",
                      self.errors(rows + "| `apps/tui/src/lib.rs → x.rs` | P7 | gone |\n")[0])

    def test_a_permanent_row_excuses_its_file_and_a_stale_row_fails(self):
        _touch(self.root, "apps/tui/tests/loose.rs")
        self.assertEqual(self.errors("| `apps/tui/tests/loose.rs` | P3 | runs alone |\n"), [])
        os.remove(os.path.join(self.root, "apps/tui/tests/loose.rs"))
        self.assertIn("matches no violation", self.errors("| `apps/tui/tests/loose.rs` | P3 | runs alone |\n")[0])

    def _grow(self, n):
        fns = "".join(f"fn f{i}() {{}}\n" for i in range(n))
        _touch(self.root, "apps/tui/src/ui/mod.rs", "mod caret;\nmod image;\n#[cfg(test)]\nmod tests;\n" + fns)

    def test_the_ratchet_holds_a_count_and_fails_above_or_below_it(self):
        row = "| `apps/tui/src/ui/mod.rs` | P1 behaviour | 2 | #2829 |\n"
        self._grow(2)
        self.assertEqual(self.check(ratchet=_ratchet(row)), ([], []))
        self._grow(3)
        self.assertIn("above its ratchet ceiling 2", self.errors(ratchet=_ratchet(row))[0])
        self._grow(1)
        self.assertIn("is 2, but the count is 1; lower it with `python3 tools/ruse.py docs check --write`",
                      self.errors(ratchet=_ratchet(row))[0])
        self._grow(0)
        self.assertIn("ratchet row `apps/tui/src/ui/mod.rs` | P1 behaviour matches no violation",
                      self.errors(ratchet=_ratchet(row))[0])

    def test_a_file_with_no_ratchet_row_fails(self):
        self._grow(1)
        self.assertEqual(self.rules(ratchet=_ratchet()), ["P1 behaviour"])

    def test_write_lowers_and_removes_rows_and_never_adds_one(self):
        rows = ("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 5 |\n"
                "| `apps/tui/tests/gone.rs` | P3 | 1 |\n")
        self._grow(2)
        _touch(self.root, "apps/tui/tests/loose.rs")
        out = ml.rewrite(CHARTS + ROWS + _ratchet(rows), self.root)
        self.assertIn("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 2 | |", out)
        self.assertNotIn("gone.rs", out)
        self.assertNotIn("loose.rs", out)
        self.assertIn("| `apps/tui/tests/loose.rs` | P3 | 1 |", ml.seed(out, self.root))

    def test_write_never_raises_a_ceiling(self):
        self._grow(4)
        out = ml.rewrite(CHARTS + ROWS + _ratchet("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 2 | #2829 |\n"),
                         self.root)
        self.assertIn("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 2 | #2829 |", out)
        self.assertIn("above its ratchet ceiling 2", ml.check(out, self.root)[0][0])

    def test_against_the_base_a_raised_ceiling_or_a_new_row_fails(self):
        self._grow(3)
        old = CHARTS + ROWS + _ratchet("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 2 | |\n")
        now = _ratchet("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 3 | |\n")
        self.assertEqual(self.errors(ratchet=now), [])
        errs = self.errors(ratchet=now, base=old)
        self.assertEqual(len(errs), 1, errs)
        self.assertIn("rose from 2 to 3 since the base", errs[0])

        _touch(self.root, "apps/tui/src/ui/image/mod.rs", "mod files;\nfn f() {}\n")
        self._grow(1)
        _touch(self.root, "apps/tui/tests/loose.rs")
        old = CHARTS + ROWS + _ratchet("| `apps/tui/src/ui/image/mod.rs` | P1 behaviour | 1 | |\n")
        now = _ratchet("| `apps/tui/src/ui/image/mod.rs` | P1 behaviour | 1 | |\n"
                       "| `apps/tui/src/ui/mod.rs` | P1 behaviour | 1 | |\n"
                       "| `apps/tui/tests/loose.rs` | P3 | 1 | |\n")
        errs = self.errors(ratchet=now, base=old)
        self.assertEqual(len(errs), 2, errs)
        self.assertIn("`apps/tui/src/ui/mod.rs` | P1 behaviour is new since the base", errs[0])
        self.assertIn("`apps/tui/tests/loose.rs` | P3 is new since the base", errs[1])

    def test_a_row_of_a_kind_the_base_has_no_row_for_still_fails(self):
        _touch(self.root, "apps/tui/src/ui/ui_extra.rs")
        _touch(self.root, "apps/tui/src/ui/mod.rs", "mod caret;\nmod image;\nmod ui_extra;\n#[cfg(test)]\nmod tests;\n"
               "fn f() {}\n")
        old = CHARTS + ROWS + _ratchet("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 1 | #2829 |\n")
        now = _ratchet("| `apps/tui/src/ui/mod.rs` | P1 behaviour | 1 | #2829 |\n"
                       "| `apps/tui/src/ui/ui_extra.rs` | P5 N3 | 1 | |\n")
        self.assertEqual(self.errors(ratchet=now), [])
        errs = self.errors(ratchet=now, base=old)
        self.assertEqual(len(errs), 1, errs)
        self.assertIn("`apps/tui/src/ui/ui_extra.rs` | P5 N3 is new since the base", errs[0])

    def test_rows_may_be_added_only_where_the_base_has_no_ratchet_block(self):
        _touch(self.root, "apps/tui/tests/loose.rs")
        seeded = ml.seed(CHARTS + ROWS + _ratchet(), self.root, "#1")
        self.assertIn("| `apps/tui/tests/loose.rs` | P3 | 1 | #1 |", seeded)
        self.assertEqual(ml.check(seeded, self.root, CHARTS + ROWS), ([], []))
        self.assertEqual(ml.check(seeded, self.root, ""), ([], []))
        self.assertIn("is new since the base", ml.check(seeded, self.root, CHARTS + ROWS + _ratchet())[0][0])

    def _run(self, env):
        _touch(self.root, ml.DOC, CHARTS + ROWS + _ratchet())
        with mock.patch.dict(os.environ, env, clear=False):
            if not env:
                os.environ.pop("GITHUB_BASE_REF", None)
            return ml.run(self.root)

    def test_no_base_fails_on_a_ci_pull_request_and_warns_locally(self):
        errs, warns = self._run({"GITHUB_BASE_REF": "main"})
        self.assertEqual(len(errs), 1, errs)
        self.assertIn("not compared with a base (no merge base with origin/main)", errs[0])
        self.assertEqual(warns, [])
        errs, warns = self._run({})
        self.assertEqual(errs, [])
        self.assertIn("not compared with a base", warns[0])

    def test_a_new_workspace_crate_is_checked_from_its_first_commit(self):
        _touch(self.root, "crates/dap/Cargo.toml")
        _touch(self.root, "crates/dap/src/lib.rs", "mod client;\n")
        _touch(self.root, "crates/dap/src/client.rs")
        _touch(self.root, "crates/dap/src/util.rs")
        _touch(self.root, "apps/old/Cargo.toml")
        _touch(self.root, "apps/old/src/stray.rs")
        errs = self.errors()
        self.assertEqual(sorted(e.split(":")[0] for e in errs), ["P1 undeclared", "P4", "P4", "P4", "P5 N4"], errs)
        self.assertTrue(all("crates/dap/" in e for e in errs), errs)

    def test_a_row_in_both_tables_fails(self):
        _touch(self.root, "apps/tui/tests/loose.rs")
        errs = self.errors("| `apps/tui/tests/loose.rs` | P3 | runs alone |\n",
                           _ratchet("| `apps/tui/tests/loose.rs` | P3 | 1 |\n"))
        self.assertTrue(any("both a permanent and a ratchet row" in e for e in errs), errs)


class FolderTallyTest(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.root)

    def test_the_tally_reports_the_cycle_and_skips_tests_and_comments(self):
        _touch(self.root, "Cargo.toml", '[workspace]\nmembers = ["apps/*"]\n')
        _touch(self.root, "apps/x/Cargo.toml")
        _touch(self.root, "apps/x/src/lib.rs", "mod a;\nmod b;\nmod c;\n")
        _touch(self.root, "apps/x/src/a/mod.rs", "use crate::{b::B, c};\n")
        _touch(self.root, "apps/x/src/b/mod.rs", "use crate::a::A;\n// crate::c\n")
        _touch(self.root, "apps/x/src/c/mod.rs", "#[cfg(test)]\nmod t { use crate::a; }\n")
        _touch(self.root, "apps/x/src/c/tests.rs", "use crate::b;\n")
        folders, edges = source_scan.folder_graph("apps/x/src", self.root)
        self.assertEqual(edges, {"a": {"b", "c"}, "b": {"a"}, "c": set()})
        self.assertEqual(source_scan.folder_tally(self.root),
                         ["apps/x/src: folder cycle of 2 of 3 folders, 2 edges (a, b); outside it: c"])
        _touch(self.root, "apps/x/src/b/mod.rs", "")
        self.assertEqual(source_scan.folder_tally(self.root),
                         ["apps/x/src: no folder cycle among 3 folders"])


if __name__ == "__main__":
    unittest.main()
