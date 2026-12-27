import os
import tempfile
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit import repo  # noqa: E402
from rusekit.arch import source_scan  # noqa: E402
from rusekit.arch.dependencies import _closure, _find_cycle  # noqa: E402

import yaml  # noqa: E402


class TestArchitectureContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.arch = yaml.safe_load(open(repo.path("spec/architecture.yaml")))
        cls.crates = cls.arch["crates"]

    def test_declared_crates_are_real(self):
        for c in self.crates:
            self.assertIn(c, repo.CRATES, f"architecture.yaml names unknown crate {c}")

    def test_kernel_depends_on_nothing(self):
        self.assertEqual(self.crates["core"].get("may_depend_on"), [])

    def test_collapsed_to_core_only(self):
        # D-039 / RFC-0012: the workspace is a single crate (core); deferred boundaries are not crates.
        self.assertEqual(set(self.crates), {"core"})

    def test_transitive_closure(self):
        cl = _closure(self.crates)
        self.assertEqual(cl["core"], set())

    def test_declared_contract_is_acyclic(self):
        g = {c: list(v.get("may_depend_on") or []) for c, v in self.crates.items()}
        self.assertIsNone(_find_cycle(g), "architecture.yaml declares a crate cycle")

    def test_forbidden_module_edges_present(self):
        self.assertTrue(self.arch.get("forbidden_module_edges"), "ARCH-FORBID-001 edges not encoded")

    def test_every_forbidden_edge_is_source_checked(self):
        # #983: an edge without a scan would be declared but never enforced.
        for e in self.arch["forbidden_module_edges"]:
            self.assertTrue((e.get("scan") or {}).get("forbid"), f"edge {e} has no scan")

    def test_the_tree_passes_the_source_rules(self):
        errors, _ = source_scan.check(self.arch)
        self.assertEqual(errors, [])


class TestSourceScan(unittest.TestCase):
    def test_test_items_are_blanked_and_lines_kept(self):
        code = "fn a() {}\n#[cfg(test)]\nmod t {\n    fn b() { Transaction::new() }\n}\nfn c() {}\n"
        out = source_scan.blank_test_items(code)
        self.assertNotIn("Transaction", out)
        self.assertEqual(out.count("\n"), code.count("\n"))
        self.assertIn("fn c()", out)

    def test_a_cfg_test_declaration_is_blanked(self):
        out = source_scan.blank_test_items("#[cfg(test)]\nmod tests;\nfn keep() {}\n")
        self.assertNotIn("tests", out)
        self.assertIn("keep", out)

    def test_a_test_only_cfg_item_is_blanked(self):
        # RFC-0049 slice 0b: a `cfg` that implies `test` is test code, however it is spelled.
        for cfg in ("#[cfg(all(test, unix))]", "#[cfg(all(unix, test))]", "#[cfg( all( test , unix ) )]",
                    "#[cfg(all(unix, all(test, feature = \"x\")))]", "#[cfg(any(test, all(test, unix)))]",
                    "#[cfg(all(\n    test,\n    unix,\n))]", "    #[cfg(all(test, unix))]"):
            code = f"fn keep() {{}}\n{cfg}\nfn probe() {{ Command::new(\"x\"); }}\n"
            out = source_scan.blank_test_items(code)
            self.assertNotIn("Command", out, cfg)
            self.assertIn("keep", out, cfg)
            self.assertEqual(out.count("\n"), code.count("\n"), cfg)

    def test_a_test_only_field_variant_or_statement_covers_only_itself(self):
        # #2467 review: a `cfg(test)` on a field (no `;` or `{` before the struct's `}`) blanked the next
        # braced block, an `impl` of 400 lines in lsp_coordinator.rs.
        cases = {
            "field": "struct S {\n    #[cfg(test)]\n    probe: u8,\n    kept: u8,\n}\nimpl S {\n    fn KEEP() {}\n}\n",
            "last field": "struct S {\n    kept: u8,\n    #[cfg(test)]\n    probe: u8\n}\nimpl S { fn KEEP() {} }\n",
            "variant": "enum E {\n    #[cfg(test)]\n    V(u8),\n    W,\n}\nfn f() { KEEP(); }\n",
            "struct-literal field": "fn f() -> S {\n    S {\n        #[cfg(test)]\n        probe: PROBE(),\n"
                                    "        kept: { KEEP(); 0 },\n    }\n}\n",
            "statement": "fn f() {\n    #[cfg(test)]\n    let _x = PROBE();\n    KEEP();\n}\n",
            "if statement": "fn f() {\n    #[cfg(test)]\n    if x { PROBE(); }\n    KEEP();\n}\n",
            "match arm": "fn f() {\n    match x {\n        #[cfg(test)]\n        A => { PROBE() }\n"
                         "        B => KEEP(),\n    }\n}\n",
            "if-else statement": "fn f() {\n    #[cfg(test)]\n    if x { PROBE(); } else { PROBE(); }\n    KEEP();\n}\n",
            "item after a field-less attr": "#[cfg(test)]\n#[derive(Debug)]\npub(crate) struct P { a: PROBE }\nfn KEEP() {}\n",
            "contextual-keyword fields": "fn f() -> S {\n    S {\n        #[cfg(test)]\n        union: 0,\n"
                                         "        #[cfg(test)]\n        default: 0,\n        #[cfg(test)]\n"
                                         "        macro_rules : 0,\n        b: KEEP(),\n    }\n}\n",
            "generic item": "#[cfg(test)]\nfn t<A, B>() where A: X, B: Y { PROBE(); }\nfn KEEP() {}\n",
            "macro item": "#[cfg(test)]\nthread_local! { static PROBE: u8 = 0; }\nfn KEEP() {}\n",
        }
        for name, code in cases.items():
            out = source_scan.blank_test_items(code)
            self.assertIn("KEEP", out, name)
            self.assertNotIn("PROBE", out.replace("probe", ""), name)
            self.assertEqual(out.count("\n"), code.count("\n"), name)

    def test_an_inner_test_cfg_blanks_its_scope(self):
        code = "mod m {\n    #![cfg(test)]\n    fn t() { PROBE(); }\n}\nfn KEEP() {}\n"
        out = source_scan.blank_test_items(code)
        self.assertNotIn("PROBE", out)
        self.assertIn("KEEP", out)
        self.assertNotIn("PROBE", source_scan.blank_test_items("#![cfg(test)]\nfn t() { PROBE(); }\n"))

    def test_a_cfg_that_does_not_imply_test_is_kept(self):
        for cfg in ("#[cfg(any(test, unix))]", "#[cfg(not(test))]", "#[cfg(unix)]", "#[cfg(testing)]",
                    "#[cfg(feature = \"test\")]", "#[cfg_attr(test, allow(dead_code))]",
                    "#[cfg_attr(unix, cfg(test))]"):
            out = source_scan.blank_test_items(f"{cfg}\nfn probe() {{ Command::new(); }}\n")
            self.assertIn("Command", out, cfg)

    def test_the_scan_finds_a_mutation_outside_the_allowed_files(self):
        # `transaction.rs` builds the literal; without it on the allow list the rule must see it.
        t = yaml.safe_load(open(repo.path("spec/architecture.yaml")))["txn_only_mutation"]
        self.assertTrue(source_scan.scan(["crates/core/src/text/transaction.rs"], t["forbid"]))
        self.assertFalse(source_scan.scan(["crates/core/src/text/transaction.rs"], t["forbid"], t["allow"]))

    def test_the_scan_finds_a_planted_transaction_literal(self):
        # RFC-0049 slice 0c: the scan's one pattern catches a struct literal outside the allowed files.
        import re
        t = yaml.safe_load(open(repo.path("spec/architecture.yaml")))["txn_only_mutation"]
        plant = "let t = Transaction { base_revision, edits, origin, ..t };"
        self.assertTrue(any(re.search(p, plant) for p in t["forbid"]))
        self.assertFalse(any(re.search(p, "let t = Transaction::new(r, e, o);") for p in t["forbid"]))

    def test_comments_and_strings_do_not_count(self):
        # document.rs mentions "View" only in its docs.
        self.assertFalse(source_scan.scan(["crates/core/src/text/document/mod.rs"], [r"\bView\b"]))


# One planted use per `forbid` pattern of each forbidden edge (ARCH-FORBID-001, RFC-0049 slice 0b): the
# line each pattern must catch. A pattern without a sample, or a sample its pattern misses, fails the test.
PLANTED = {
    ("document", "view"): {
        r"crate::editor\b": "use crate::editor::EditorState as E;",
        r"crate::workspace\b": "use crate::workspace::Buffers;",
        r"\bViewId\b": "fn a(v: ViewId) {}",
        r"\bView\b": "fn b(v: &View) {}",
        r"\bWorkspace\b": "fn c(w: &Workspace) {}",
        r"\bEditorState\b": "fn d(e: &EditorState) {}",
        r"\bMode\b": "fn e(m: Mode) {}",
    },
    ("kernel", "terminal-backend"): {
        r"\bcrossterm\b": "use crossterm::event::KeyEvent;",
        r"\bratatui\b": "use ratatui::Frame;",
        r"\bruse_tui\b": "use ruse_tui::run;",
        r"\blibc::": "fn a() { unsafe { libc::getpid() }; }",
        r"std::(fs|net|process)\b": "use std::fs::File;",
        r"std::io::(stdin|stdout|stderr)\b": "fn b() { std::io::stdout(); }",
    },
    ("input", "frontend"): {
        r"crate::(?!input\b)[a-z_]+": "use crate::app::Session;",
        r"crossterm::(?!event\b)[a-z_]+": "use crossterm::terminal::size;",
        r"\bWorkspace\b": "fn a(w: &Workspace) {}",
        r"\bDocument\b": "fn b(d: &Document) {}",
        r"\bEditorState\b": "fn c(e: &EditorState) {}",
        r"\bTransaction\b": "fn d(t: Transaction) {}",
    },
    ("key-intercepts", "command-path"): {
        r"\.run\(": "fn a(s: &mut Session) { s.ed.run(Command::EnterNormal); }",
        r"\.run_reported\(": "fn b(s: &mut Session) { s.ed.run_reported(Command::Undo, 2); }",
        r"\bdispatch_resolved\(": "fn c(s: &mut Session) { s.dispatch_resolved(cmd, Via::Typed); }",
        r"\bdispatch_repeat\(": "fn d(s: &mut Session, r: Repeat) { s.dispatch_repeat(r); }",
        r"\brun_resolved_cmd\(": "fn e(s: &mut Session) { s.run_resolved_cmd(cmd, frame); }",
        r"\bfinish_owned\(": "fn f(s: &mut Session) { s.finish_owned(acts, frame, 1); }",
        r"\bfeed_engine\(": "fn g(s: &mut Session) { s.feed_engine(key, frame); }",
    },
}
# What each edge allows, planted beside the violations so an over-broad pattern fails too.
CLEAN = {
    ("document", "view"): "use crate::transaction::Change;\nfn ok(v: Viewport) {}\n",
    ("kernel", "terminal-backend"): "use std::io::Write;\nfn ok() {}\n",
    ("input", "frontend"): "use crate::input::keys;\nuse crossterm::event::KeyCode;\nfn ok() {}\n",
    ("key-intercepts", "command-path"): (
        "fn ok(s: &mut Session) -> Decision { s.ed.step(Step::Normal); run_ex(ex, ws, rec); s.engine.feed(k, m);"
        " Decision::typed(cmd) }\n"
    ),
}


class TestForbiddenEdgesPlanted(unittest.TestCase):
    """Each forbidden edge, through `check`, catches a planted use of every pattern it declares."""

    @classmethod
    def setUpClass(cls):
        cls.arch = yaml.safe_load(open(repo.path("spec/architecture.yaml")))

    def test_every_edge_has_planted_cases(self):
        edges = {(e["from"], e["to"]) for e in self.arch["forbidden_module_edges"]}
        self.assertEqual(edges, set(PLANTED), "an edge without planted cases (or cases for a removed edge)")

    def _plant(self, edge: dict, src: str) -> list[str]:
        """`check` errors for `src` planted at the edge's first path (a glob's `**/*.rs` made a file)."""
        rels = [p.replace("**/*.rs", "planted.rs") for p in edge["scan"]["paths"]]
        arch = {"forbidden_module_edges": [edge]}
        with tempfile.TemporaryDirectory() as root:
            for i, rel in enumerate(rels):
                os.makedirs(os.path.dirname(os.path.join(root, rel)), exist_ok=True)
                with open(os.path.join(root, rel), "w") as fh:
                    fh.write(src if i == 0 else "")
            with mock.patch.object(repo, "ROOT", root):
                errors, _ = source_scan.check(arch)
        return errors

    def test_each_edge_catches_a_planted_use_of_each_pattern(self):
        for edge in self.arch["forbidden_module_edges"]:
            key = (edge["from"], edge["to"])
            with self.subTest(edge=key):
                samples = PLANTED[key]
                self.assertEqual(set(edge["scan"]["forbid"]), set(samples), "a pattern without a sample")
                lines = list(samples.values())
                errors = self._plant(edge, CLEAN[key] + "\n".join(lines) + "\n")
                offset = CLEAN[key].count("\n")
                for n, (pat, line) in enumerate(samples.items(), offset + 1):
                    self.assertTrue(any(f":{n} matches `{pat}`" in e for e in errors),
                                    f"{key}: `{pat}` missed its planted line {line!r}:\n" + "\n".join(errors))
                self.assertFalse([e for e in errors if any(f":{n} " in e for n in range(1, offset + 1))],
                                 f"{key}: a pattern flags what the edge allows")
                self.assertTrue(all(f"forbidden edge {key[0]} → {key[1]}" in e for e in errors))
                self.assertEqual(self._plant(edge, CLEAN[key]), [])


if __name__ == "__main__":
    unittest.main()
