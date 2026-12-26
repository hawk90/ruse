"""The INV exemption check (RFC-0049 R3, slice 0b): one planted violation per rule, and the forms it accepts."""
import os
import tempfile
import unittest

from . import _support  # noqa: F401
from rusekit.arch import exemptions  # noqa: E402

IDS = {"INV-CHILD", "INV-TXN"}
PROD = "apps/tui/src/platform/clipboard.rs"
ROOT = "apps/tui/src/lib.rs"
TEST = "apps/tui/tests/lifecycle/suspend_pty.rs"
OK = 'reason = "INV-CHILD: self-signal"'


def rules(rel: str, src: str) -> list[str]:
    """The rule name of each violation (`path:line: <rule>: …`)."""
    return [e.split(": ", 2)[1] for e in exemptions.check_source(rel, src, IDS)]


class TestReason(unittest.TestCase):
    def test_an_expect_with_an_inv_reason_passes(self):
        src = f"#[expect(clippy::disallowed_methods, {OK})]\nfn f() {{}}\n"
        self.assertEqual(rules(PROD, src), [])

    def test_a_missing_reason_fails(self):
        self.assertEqual(rules(PROD, "#[expect(clippy::disallowed_methods)]\nfn f() {}\n"), ["reason"])

    def test_a_reason_that_names_no_invariant_fails(self):
        src = '#[expect(clippy::disallowed_types, reason = "needed here")]\nfn f() {}\n'
        self.assertEqual(rules(PROD, src), ["reason"])

    def test_an_id_outside_the_registry_fails(self):
        src = '#[expect(clippy::disallowed_methods, reason = "INV-NOPE: why")]\nfn f() {}\n'
        self.assertEqual(rules(PROD, src), ["reason"])

    def test_an_id_with_no_why_fails(self):
        src = '#[expect(clippy::disallowed_methods, reason = "INV-CHILD")]\nfn f() {}\n'
        self.assertEqual(rules(PROD, src), ["reason"])

    def test_test_crates_need_a_reason_too(self):
        self.assertEqual(rules(TEST, "#![allow(clippy::disallowed_methods)]\n"), ["reason"])

    def test_a_comment_is_not_an_attribute(self):
        self.assertEqual(rules(PROD, "// #[expect(clippy::disallowed_methods)]\nfn f() {}\n"), [])

    def test_a_comma_inside_the_reason_does_not_split_it(self):
        src = '#[expect(clippy::disallowed_methods, reason = "INV-TXN: a, b (c)")]\nfn f() {}\n'
        self.assertEqual(rules(PROD, src), [])


class TestAllow(unittest.TestCase):
    def test_an_allow_in_production_code_fails(self):
        src = f"#[allow(clippy::disallowed_methods, {OK})]\nfn f() {{}}\n"
        self.assertEqual(rules(PROD, src), ["allow"])

    def test_an_allow_in_a_test_crate_passes(self):
        self.assertEqual(rules(TEST, f"#[allow(clippy::disallowed_methods, {OK})]\nfn f() {{}}\n"), [])

    def test_an_allow_in_a_test_item_passes(self):
        for cfg in ("#[cfg(test)]", "#[cfg(all(test, unix))]"):
            src = f"{cfg}\nmod tests {{\n    #[allow(clippy::disallowed_methods, {OK})]\n    fn f() {{}}\n}}\n"
            self.assertEqual(rules(PROD, src), [], cfg)

    def test_an_allow_in_a_not_test_item_fails(self):
        src = f"#[cfg(any(test, unix))]\nmod m {{\n    #[allow(clippy::disallowed_methods, {OK})]\n    fn f() {{}}\n}}\n"
        self.assertEqual(rules(PROD, src), ["allow"])

    def test_an_allow_in_a_test_file_passes(self):
        src = f"#[allow(clippy::disallowed_methods, {OK})]\nfn f() {{}}\n"
        self.assertEqual(rules("apps/tui/src/platform/pty/lifecycle_tests.rs", src), [])

    def test_a_cfg_attr_test_allow_passes(self):
        src = f"#[cfg_attr(test, allow(clippy::disallowed_methods, {OK}))]\nfn f() {{}}\n"
        self.assertEqual(rules(PROD, src), [])

    def test_a_cfg_attr_os_expect_passes(self):
        src = f'#[cfg_attr(target_os = "linux", expect(clippy::disallowed_methods, {OK}))]\nfn f() {{}}\n'
        self.assertEqual(rules(PROD, src), [])

    def test_a_cfg_attr_os_allow_fails(self):
        src = f"#[cfg_attr(unix, allow(clippy::disallowed_methods, {OK}))]\nfn f() {{}}\n"
        self.assertEqual(rules(PROD, src), ["allow"])

    def test_dupfind_is_production(self):
        src = f"#[allow(clippy::disallowed_methods, {OK})]\nfn f() {{}}\n"
        self.assertEqual(rules("tools/dupfind/src/main.rs", src), ["allow"])


class TestGroup(unittest.TestCase):
    def test_a_group_exemption_in_production_code_fails(self):
        for attr in ("#[allow(clippy::style)]", "#[allow(clippy::all)]", "#[expect(clippy::style)]",
                     "#[expect(clippy::all, reason = \"x\")]", "#[allow(dead_code, clippy::all)]",
                     "#[cfg_attr(unix, allow(clippy::style))]", "#![allow(clippy::all)]"):
            self.assertEqual(rules(PROD, f"{attr}\nfn f() {{}}\n"), ["group"], attr)

    def test_a_test_only_field_does_not_hide_the_impl_after_it(self):
        # #2467 review: `#[cfg(test)] walks: u64,` in LspCoordinator blanked the next `impl`, so a group
        # exemption before `LspCoordinator::new` passed.
        src = ("struct C {\n    #[cfg(test)]\n    walks: u64,\n}\nimpl C {\n    #[allow(clippy::all)]\n"
               "    fn new() {}\n}\n")
        self.assertEqual(rules(PROD, src), ["group"])

    def test_a_group_exemption_in_test_code_passes(self):
        self.assertEqual(rules(TEST, "#[allow(clippy::all)]\nfn f() {}\n"), [])
        self.assertEqual(rules(PROD, "#[cfg_attr(test, allow(clippy::style))]\nfn f() {}\n"), [])

    def test_warnings_is_a_group(self):
        # #2467 review: `allow(warnings)` silences the ban wherever the crate root does not deny it by name.
        for attr in ("#[allow(warnings)]", "#![allow(warnings)]", "#[expect(warnings)]",
                     "#[cfg_attr(unix, allow(warnings))]"):
            self.assertEqual(rules(PROD, f"{attr}\nfn f() {{}}\n"), ["group"], attr)
        self.assertEqual(rules(TEST, "#![allow(warnings)]\n"), [])

    def test_a_contextual_keyword_field_does_not_hide_the_next_field(self):
        # #2467 re-review: `union: u8` read as a `union` item, so its blanking ran past the next field.
        for kw in ("union", "default", "macro_rules"):
            src = f"struct S {{\n    #[cfg(test)]\n    {kw}: u8,\n    #[allow(clippy::all)]\n    b: u8,\n}}\n"
            self.assertEqual(rules(PROD, src), ["group"], kw)

    def test_a_named_style_lint_is_not_the_group(self):
        self.assertEqual(rules(PROD, "#[allow(clippy::style_lint, clippy::all_x)]\nfn f() {}\n"), [])


class TestInner(unittest.TestCase):
    def test_a_module_wide_expect_fails(self):
        self.assertEqual(rules(PROD, f"#![expect(clippy::disallowed_methods, {OK})]\n"), ["inner"])

    def test_a_module_wide_allow_at_the_crate_root_fails(self):
        self.assertEqual(rules(ROOT, f"#![allow(clippy::disallowed_methods, {OK})]\n"), ["inner"])

    def test_a_module_wide_cfg_attr_test_off_the_crate_root_fails(self):
        self.assertEqual(rules(PROD, f"#![cfg_attr(test, allow(clippy::disallowed_methods, {OK}))]\n"),
                         ["inner"])

    def test_the_crate_root_cfg_attr_test_allow_passes(self):
        src = f"#![deny(clippy::disallowed_methods)]\n#![cfg_attr(test, allow(clippy::disallowed_methods, {OK}))]\n"
        self.assertEqual(rules(ROOT, src), [])
        self.assertEqual(rules("crates/core/src/lib.rs", src), [])

    def test_a_test_crate_file_level_allow_passes(self):
        self.assertEqual(rules(TEST, f"#![allow(clippy::disallowed_methods, {OK})]\n"), [])
        self.assertEqual(rules("apps/tui/benches/sched_latency.rs",
                               f"#![allow(clippy::disallowed_methods, {OK})]\n"), [])


class TestRenamed(unittest.TestCase):
    def test_an_old_ban_name_is_the_ban(self):
        for lint in ("clippy::disallowed_method", "clippy::disallowed_type"):
            self.assertEqual(rules(PROD, f"#[allow({lint})]\nfn f() {{}}\n"), ["reason", "allow"], lint)
            self.assertEqual(rules(PROD, f"#[expect({lint}, {OK})]\nfn f() {{}}\n"), [], lint)

    def test_allowing_renamed_lints_fails_in_production_code(self):
        for attr in ("#![allow(renamed_and_removed_lints)]", "#[expect(renamed_and_removed_lints)]",
                     "#[allow(dead_code, renamed_and_removed_lints)]"):
            self.assertEqual(rules(PROD, f"{attr}\nfn f() {{}}\n"), ["renamed"], attr)
        self.assertEqual(rules(TEST, "#![allow(renamed_and_removed_lints)]\n"), [])


class TestScope(unittest.TestCase):
    def test_an_exemption_on_a_module_impl_or_trait_fails(self):
        for item in ("mod s { fn f() {} }", "pub(crate) mod spawner;", "impl S { fn f() {} }",
                     "unsafe impl Send for S {}", "pub trait T { fn f() {} }", "impl<T> X for Y<T> {}"):
            src = f"#[expect(clippy::disallowed_methods, {OK})]\n#[doc(hidden)]\n{item}\n"
            self.assertEqual(rules(PROD, src), ["scope"], item)

    def test_an_exemption_on_a_function_passes(self):
        for item in ("fn f() {}", "pub(crate) unsafe fn f() {}", "impl_helper();", "const fn f() {}"):
            src = f"#[expect(clippy::disallowed_methods, {OK})]\n{item}\n"
            self.assertEqual(rules(PROD, src), [], item)

    def test_test_code_may_exempt_a_module(self):
        self.assertEqual(rules(TEST, f"#[allow(clippy::disallowed_methods, {OK})]\nmod m {{}}\n"), [])


class TestMacro(unittest.TestCase):
    def test_a_metavariable_lint_fails_in_production_code(self):
        src = "macro_rules! a {\n    ($l:path) => {\n        #[allow($l)]\n        fn f() {}\n    };\n}\n"
        self.assertEqual(rules(PROD, src), ["macro"])

    def test_a_metavariable_attribute_fails_in_production_code(self):
        src = "macro_rules! a {\n    ($m:meta) => {\n        #[$m]\n        fn f() {}\n    };\n}\n"
        self.assertEqual(rules(PROD, src), ["macro"])

    def test_every_metavariable_form_fails_in_production_code(self):
        # #2467 re-review: each of these passed the per-lint check.
        for attr in ("#[cfg_attr(all(), $a)]", "#[allow($($l)*)]", "#[allow(clippy::$g)]",
                     "#[expect(clippy::disallowed_methods, $r)]", "#[cfg_attr($p, allow(clippy::all))]"):
            src = f"macro_rules! a {{\n    () => {{\n        {attr}\n        fn f() {{}}\n    }};\n}}\n"
            self.assertIn("macro", rules(PROD, src), attr)

    def test_a_dollar_in_a_reason_string_is_not_a_metavariable(self):
        src = 'fn f() {}\n#[expect(clippy::disallowed_methods, reason = "INV-CHILD: costs $5")]\nfn g() {}\n'
        self.assertEqual(rules(PROD, src), [])

    def test_test_code_may_forward_attributes(self):
        # term_grid_conformance.rs forwards `$(#[$attr])*`.
        src = "macro_rules! a {\n    ($(#[$attr:meta])*) => {\n        $(#[$attr])*\n        fn f() {}\n    };\n}\n"
        self.assertEqual(rules(TEST, src), [])


class TestConfig(unittest.TestCase):
    def _errors(self, files: dict[str, str]) -> list[str]:
        with tempfile.TemporaryDirectory() as root:
            for rel, text in files.items():
                os.makedirs(os.path.dirname(os.path.join(root, rel)) or root, exist_ok=True)
                with open(os.path.join(root, rel), "w") as fh:
                    fh.write(text)
            return [e.split(": ", 1)[0] for e in exemptions.config_errors(root)]

    def test_a_nested_clippy_config_fails(self):
        self.assertEqual(self._errors({"clippy.toml": "", "apps/x/clippy.toml": "", "tools/y/.clippy.toml": ""}),
                         ["apps/x/clippy.toml", "tools/y/.clippy.toml"])

    def test_a_cargo_lints_table_that_allows_a_ban_fails(self):
        for table in ('[lints.clippy]\ndisallowed_methods = "allow"\n',
                      '[lints.clippy]\nstyle = { level = "allow", priority = -1 }\n',
                      '[lints.rust]\nwarnings = "allow"\n',
                      '[lints.rust]\nrenamed_and_removed_lints = "allow"\n',
                      '[workspace.lints.clippy]\nall = "allow"\n'):
            self.assertEqual(self._errors({"apps/x/Cargo.toml": table}), ["apps/x/Cargo.toml"], table)

    def test_a_dashed_lint_name_is_the_same_lint(self):
        # #2467 re-review: rustc and Cargo accept `disallowed-methods`.
        for table in ('[lints.clippy]\ndisallowed-methods = "allow"\n',
                      '[lints.rust]\nrenamed-and-removed-lints = "allow"\n'):
            self.assertEqual(self._errors({"apps/x/Cargo.toml": table}), ["apps/x/Cargo.toml"], table)
        for flags in ('[build]\nrustflags = ["-A", "clippy::disallowed-methods"]\n',
                      '[build]\nrustflags = "--allow=renamed-and-removed-lints"\n'):
            self.assertEqual(self._errors({".cargo/config.toml": flags}), [".cargo/config.toml"], flags)

    def test_clippy_env_in_cargo_config_fails(self):
        for env in ('[env]\nCLIPPY_CONF_DIR = ".conf"\n',
                    '[env]\nCLIPPY_CONF_DIR = { value = "conf", relative = true }\n',
                    '[env]\nCLIPPY_ARGS = { value = "-Aclippy::all", force = true }\n'):
            self.assertEqual(self._errors({".cargo/config.toml": env}), [".cargo/config.toml"], env)
        self.assertEqual(self._errors({".cargo/config.toml": '[env]\nRUST_LOG = "info"\n'}), [])

    def test_a_clippy_config_in_a_dot_directory_fails(self):
        self.assertEqual(self._errors({".conf/clippy.toml": "", "a/.hidden/.clippy.toml": "",
                                       ".git/clippy.toml": "", ".claude/w/clippy.toml": "",
                                       "target/x/clippy.toml": ""}),
                         [".conf/clippy.toml", "a/.hidden/.clippy.toml"])

    def test_a_cargo_lints_table_that_keeps_the_bans_passes(self):
        # apps/tui/Cargo.toml's own table.
        table = ('[lints.rust]\nunexpected_cfgs = { level = "warn", check-cfg = ["cfg(fuzzing)"] }\n'
                 '[lints.clippy]\ndisallowed_methods = "deny"\nunwrap_used = "allow"\n')
        self.assertEqual(self._errors({"apps/x/Cargo.toml": table}), [])

    def test_rustflags_that_allow_or_cap_lints_fail(self):
        for flags in ('[build]\nrustflags = ["-A", "warnings"]\n',
                      '[build]\nrustflags = "-Aclippy::disallowed_methods"\n',
                      "[target.'cfg(unix)']\nrustflags = [\"--cap-lints\", \"warn\"]\n"):
            self.assertEqual(self._errors({".cargo/config.toml": flags}), [".cargo/config.toml"], flags)
        self.assertEqual(self._errors({".cargo/config.toml": '[build]\nrustflags = ["-C", "debuginfo=1"]\n'}), [])


class TestTestNames(unittest.TestCase):
    """#2467 review: a file the scans skip by its name must really be test code."""

    def names(self, sources: dict[str, str]) -> list[str]:
        return sorted(e.split(": ")[0] for e in exemptions.test_name_errors(sources))

    def test_an_ungated_declaration_of_a_test_named_file_fails(self):
        src = {"apps/tui/src/a.rs": "mod a_tests;\n", "apps/tui/src/a/a_tests.rs": "fn f() {}\n"}
        self.assertEqual(self.names(src), ["apps/tui/src/a/a_tests.rs"])

    def test_a_gated_declaration_passes(self):
        for cfg in ("#[cfg(test)]", "#[cfg(all(test, unix))]", "#[cfg(test)]\n#[allow(dead_code)]"):
            src = {"apps/tui/src/a.rs": f"{cfg}\nmod a_tests;\n", "apps/tui/src/a/a_tests.rs": ""}
            self.assertEqual(self.names(src), [], cfg)

    def test_a_mod_rs_parent_and_a_dir_module_resolve(self):
        src = {"apps/tui/src/a/mod.rs": "#[cfg(test)]\nmod tests;\n", "apps/tui/src/a/tests/mod.rs": "",
               "apps/tui/src/a/tests.rs": ""}
        self.assertEqual(self.names(src), [])

    def test_a_path_attribute_resolves(self):
        src = {"apps/tui/src/lib.rs": '#[cfg(test)]\n#[path = "x/y_tests.rs"]\nmod t;\n',
               "apps/tui/src/x/y_tests.rs": ""}
        self.assertEqual(self.names(src), [])
        src["apps/tui/src/lib.rs"] = '#[path = "x/y_tests.rs"]\nmod t;\n'
        self.assertEqual(self.names(src), ["apps/tui/src/x/y_tests.rs"])

    def test_an_inline_parent_module_resolves(self):
        src = {"apps/tui/src/lib.rs": "mod outer {\n    #[cfg(test)]\n    mod t_tests;\n}\n",
               "apps/tui/src/outer/t_tests.rs": ""}
        self.assertEqual(self.names(src), [])

    def test_a_file_declared_by_test_code_is_test_code(self):
        src = {"apps/tui/src/input.rs": "#[cfg(test)]\nmod unit_tests;\n",
               "apps/tui/src/input/unit_tests.rs": "mod cmdline_tests;\n",
               "apps/tui/src/input/unit_tests/cmdline_tests.rs": ""}
        self.assertEqual(self.names(src), [])

    def test_a_production_file_under_a_src_tests_dir_fails(self):
        # RFC-0054 U4: a `src/**/tests/` hub is trusted as test code, so a file there needs a test-only parent.
        src = {"apps/tui/src/x/mod.rs": "mod tests;\n", "apps/tui/src/x/tests/mod.rs": "mod leak;\n",
               "apps/tui/src/x/tests/leak.rs": "pub fn f() {}\n"}
        self.assertEqual(self.names(src), ["apps/tui/src/x/tests/leak.rs", "apps/tui/src/x/tests/mod.rs"])
        src["apps/tui/src/x/mod.rs"] = "#[cfg(test)]\nmod tests;\n"
        self.assertEqual(self.names(src), [])

    def test_a_test_named_file_nothing_declares_fails(self):
        self.assertEqual(self.names({"apps/tui/src/stray_tests.rs": ""}), ["apps/tui/src/stray_tests.rs"])

    def test_a_path_with_a_visibility_resolves(self):
        # #2467 re-review: `#[path] pub mod x;` was read without its `#[path]`.
        src = {"apps/tui/src/lib.rs": '#[path = "../tests/helper.rs"]\npub mod helper;\n',
               "apps/tui/tests/helper.rs": ""}
        self.assertEqual(self.names(src), ["apps/tui/src/lib.rs:2"])
        src["apps/tui/src/lib.rs"] = '#[path = "../tests/helper.rs"]\npub(crate) mod helper;\n'
        self.assertEqual(self.names(src), ["apps/tui/src/lib.rs:2"])

    def test_a_path_inside_an_inline_module_of_a_named_file_resolves(self):
        # rustc: inside `mod inl {}` of `a/src/b.rs`, `#[path]` is relative to `a/src/b/inl/`.
        src = {"apps/tui/src/b.rs": 'mod inl {\n    #[path = "../../../tests/h.rs"]\n    mod h;\n}\n',
               "apps/tui/tests/h.rs": ""}
        self.assertEqual(self.names(src), ["apps/tui/src/b.rs:3"])

    def test_a_bin_root_declares_its_siblings(self):
        src = {"apps/tui/src/bin/tool.rs": "#[cfg(test)]\nmod tool_tests;\n",
               "apps/tui/src/bin/tool_tests.rs": ""}
        self.assertEqual(self.names(src), [])
        self.assertEqual(rules("apps/tui/src/bin/tool.rs",
                               f"#![cfg_attr(test, allow(clippy::disallowed_methods, {OK}))]\n"), [])

    def test_a_production_path_into_a_test_crate_fails(self):
        src = {"apps/tui/src/lib.rs": '#[path = "../tests/support/mod.rs"]\nmod support;\n',
               "apps/tui/tests/support/mod.rs": ""}
        self.assertEqual(self.names(src), ["apps/tui/src/lib.rs:2"])
        src["apps/tui/src/lib.rs"] = '#[cfg(test)]\n#[path = "../tests/support/mod.rs"]\nmod support;\n'
        self.assertEqual(self.names(src), [])


class TestFuzz(unittest.TestCase):
    def test_any_exemption_under_fuzz_fails(self):
        src = f"#[expect(clippy::disallowed_methods, {OK})]\nfn f() {{}}\n"
        self.assertEqual(rules("fuzz/fuzz_targets/codec.rs", src), ["fuzz"])


class TestTree(unittest.TestCase):
    def test_the_tree_passes(self):
        errors, scanned = exemptions.check()
        self.assertEqual(errors, [])
        self.assertGreater(scanned, 500)

    def test_the_walk_reads_every_tree_by_content_and_skips_build_output(self):
        with tempfile.TemporaryDirectory() as root:
            os.makedirs(os.path.join(root, "docs/invariants"))
            with open(os.path.join(root, exemptions.REGISTRY), "w") as fh:
                fh.write("- **INV-CHILD** — a rule\n")
            bad = "#[allow(clippy::disallowed_methods)]\nfn f() {}\n"
            for rel in ("crates/x/src/a.rs", "target/debug/b.rs", ".claude/worktrees/w/c.rs", "build.rs"):
                os.makedirs(os.path.dirname(os.path.join(root, rel)) or root, exist_ok=True)
                with open(os.path.join(root, rel), "w") as fh:
                    fh.write(bad)
            with open(os.path.join(root, "crates/x/src/stray_tests.rs"), "w") as fh:
                fh.write("fn f() {}\n")
            with open(os.path.join(root, "crates/x/src/clippy.toml"), "w") as fh:
                fh.write("")
            errors, scanned = exemptions.check(root)
            self.assertEqual(scanned, 3)
            self.assertEqual(sorted({e.split(":")[0] for e in errors}),
                             ["build.rs", "crates/x/src/a.rs", "crates/x/src/clippy.toml",
                              "crates/x/src/stray_tests.rs"])
            self.assertTrue(any(e.startswith("crates/x/src/stray_tests.rs: test-name") for e in errors))
            self.assertEqual(exemptions.registry_ids(root), {"INV-CHILD"})


if __name__ == "__main__":
    unittest.main()
