import unittest

from . import _support  # noqa: F401
from rusekit.gov import parity_discovery as pd  # noqa: E402

TABLE = '''
    def(
        Opt::ScrollOff,
        "scrolloff",
        "so",
    ),
    def(Opt::IgnoreCase, "ignorecase", "ic"),
    def(Opt::ExpandTab, "expandtab", "et"),
    def(Opt::WildChar, "wildchar", "wc"),
    def(Opt::Shell, "shell", "sh"),
'''
ARMS = '''
        Opt::ScrollOff => "editor.scrolloff",
        Opt::IgnoreCase => "editor.ignorecase",
        Opt::ExpandTab => "editor.indent_style",
        Opt::WildChar => "editor.wildchar",
        Opt::Shell => "editor.shell",
'''


def keys_src(extra=""):
    """A `config_key()` with ARMS and `extra` arms."""
    return "fn config_key(opt: Opt) -> Option<&str> {\n    Some(match opt {" + ARMS + extra \
        + "        _ => return None,\n    })\n}\n"


KEYS = keys_src()
SCHEMA = {
    "editor.scrolloff": {"default": 5},
    "editor.ignorecase": {"default": False},
    "editor.indent_style": {"default": "tab"},
    "editor.wildchar": {"default": "<Tab>"},
    "editor.shell": {"default": "$SHELL"},
}


def item(name, default, status="unclassified"):
    return {"id": f"nvim.opt.{name}", "option": name, "default": default, "status": status}


class TestOptionKeys(unittest.TestCase):
    def test_joins_the_table_name_to_the_config_key(self):
        mapping, problems = pd.option_keys(TABLE, KEYS, SCHEMA)
        self.assertEqual(problems, [])
        self.assertEqual(mapping["scrolloff"], "editor.scrolloff")
        self.assertEqual(mapping["expandtab"], "editor.indent_style")

    def test_an_unresolved_arm_is_a_problem(self):
        _, problems = pd.option_keys(TABLE, keys_src('        Opt::Nope => "editor.nope",\n'), SCHEMA)
        self.assertEqual(len(problems), 1)
        _, problems = pd.option_keys(TABLE + 'def(Opt::Nope, "nope", "np"),',
                                     keys_src('        Opt::Nope => "editor.nope",\n'), SCHEMA)
        self.assertIn("has no such key", problems[0])

    def test_an_or_arm_and_a_wrapped_arm_are_read(self):
        src = keys_src('        Opt::IgnoreCase | Opt::Shell => "editor.ignorecase",\n'
                       '        Opt::WildChar\n            => "editor.wildchar",\n')
        mapping, problems = pd.option_keys(TABLE, src, SCHEMA)
        self.assertEqual(problems, [])
        self.assertEqual(mapping["shell"], "editor.ignorecase")

    def test_an_arm_the_parse_cannot_read_is_a_problem(self):
        src = keys_src('        Opt::Shell if x => "editor.shell",\n')
        _, problems = pd.option_keys(TABLE, src, SCHEMA)
        self.assertTrue(any("cannot parse" in p for p in problems), problems)

    def test_an_empty_parse_is_a_problem(self):
        _, problems = pd.option_keys("", "", SCHEMA)
        self.assertEqual(len(problems), 1)


class TestDefaultFindings(unittest.TestCase):
    def setUp(self):
        mapping, _ = pd.option_keys(TABLE, KEYS, SCHEMA)
        self.defaults, _ = pd.ruse_defaults(mapping, SCHEMA, {})

    def run_on(self, items, defaults=None):
        return [iid.rsplit(".", 1)[-1] for iid, _ in pd.default_findings(items, defaults or self.defaults)]

    def test_an_unclassified_differing_default_fails(self):
        self.assertEqual(self.run_on([item("scrolloff", 0)]), ["scrolloff"])

    def test_a_recorded_deviation_passes(self):
        self.assertEqual(self.run_on([item("scrolloff", 0, "intentionally-different")]), [])

    def test_a_targeted_option_with_another_default_fails(self):
        # The reviewer's probe: editor.fixeol false against nvim's fixendofline on, marked targeted.
        defaults = {"fixendofline": ("editor.fixeol", False)}
        self.assertEqual(self.run_on([item("fixendofline", True, "targeted")], defaults), ["fixendofline"])
        self.assertEqual(self.run_on([item("fixendofline", True, "targeted")],
                                     {"fixendofline": ("editor.fixeol", True)}), [])
        for st in ("deferred", "unsupported"):
            self.assertEqual(self.run_on([item("scrolloff", 0, st)]), ["scrolloff"], st)

    def test_a_deviation_with_nvims_default_is_stale(self):
        self.assertEqual(self.run_on([item("scrolloff", 5, "intentionally-different")]), ["scrolloff"])

    def test_an_equal_default_passes(self):
        self.assertEqual(self.run_on([item("scrolloff", 5), item("ignorecase", False)]), [])

    def test_a_bool_is_not_an_int(self):
        self.assertEqual(self.run_on([item("ignorecase", 0)]), ["ignorecase"])

    def test_value_forms_name_the_same_value(self):
        self.assertEqual(self.run_on([item("expandtab", False), item("wildchar", 9)]), [])
        self.assertEqual(self.run_on([item("expandtab", True), item("wildchar", 26)]),
                         ["expandtab", "wildchar"])

    def test_a_machine_default_is_pinned_not_compared(self):
        self.assertEqual(self.run_on([item("shell", "/bin/zsh")]), [])
        self.assertEqual(self.run_on([item("shell", "/bin/zsh")], {"shell": ("editor.shell", "/bin/sh")}),
                         ["shell"])

    def test_an_option_without_a_ruse_default_is_not_compared(self):
        self.assertEqual(self.run_on([item("aleph", 224)]), [])

    def test_only_listed_options_without_a_ruse_default_may_be_classified(self):
        self.assertEqual(self.run_on([item("aleph", 224, "targeted")]), ["aleph"])
        self.assertEqual(self.run_on([item("splitbelow", False, "intentionally-different")]), [])

    def test_a_keyless_option_compares_its_table_default(self):
        table, problems = pd.table_defaults(
            'const BRK: &str = " \\t!";\n'
            'def(Opt::BreakAt, "breakat", "brk", OptKind::Text, OptVal::text(BRK), OptVal::text(BRK)),\n'
            'def(Opt::Report, "report", "", OptKind::Num, OptVal::Num(2), OptVal::Num(3)),\n')
        self.assertEqual((table, problems), ({"breakat": " \t!", "report": 3}, []))
        defaults, problems = pd.ruse_defaults({}, {}, table)
        self.assertEqual(problems, [])
        self.assertEqual(self.run_on([item("breakat", " \t!"), item("report", 2)], defaults), ["report"])

    def test_a_keyless_default_that_does_not_parse_is_a_problem(self):
        table, _ = pd.table_defaults('def(Opt::Report, "report", "", OptVal::Num(f()), OptVal::Num(g()))')
        self.assertIn("does not parse", pd.ruse_defaults({}, {}, table)[1][0])


class TestTableParse(unittest.TestCase):
    def test_an_entry_whose_name_is_not_a_literal_is_a_problem(self):
        # The reviewer's mutant: `def(Opt::Report, REPORT_NAME, …` was dropped without a word.
        src = ('const fn def(opt: Opt, name: &str) {}\n'
               '    def(Opt::Scroll, "scroll", "scr", OptVal::Num(0), OptVal::Num(0)),\n'
               '    def(Opt::Report, REPORT_NAME, "", OptVal::Num(2), OptVal::Num(2)),\n')
        table, problems = pd.table_defaults(src)
        self.assertEqual(list(table), ["scroll"])
        self.assertEqual(len(problems), 1)
        self.assertIn("cannot parse", problems[0])

    def test_string_escapes(self):
        self.assertEqual(pd._literal('"a\\tb\\\\c\\"d\\n"', {}), 'a\tb\\c"d\n')
        self.assertEqual(pd._literal('"é→x"', {}), "é→x")
        self.assertIsNone(pd._literal('"\\u{41}"', {}))


class TestListedAndMachine(unittest.TestCase):
    def test_a_classified_machine_default_fails(self):
        defaults = {"shell": ("editor.shell", "$SHELL")}
        found = pd.default_findings([item("shell", "/bin/zsh", "intentionally-different")], defaults)
        self.assertEqual(len(found), 1)
        self.assertEqual(pd.default_findings([item("shell", "/bin/zsh")], defaults), [])

    def test_a_listed_option_with_a_ruse_default_is_stale(self):
        defaults = {"splitbelow": ("editor.splitbelow", True)}
        found = pd.default_findings([item("splitbelow", False, "intentionally-different")], defaults)
        self.assertEqual(len(found), 1)
        self.assertIn("RATCHET_LISTED", found[0][1])


class TestSameDefault(unittest.TestCase):
    def test_digit_string_equals_its_int(self):
        self.assertTrue(pd.same_default("editor.wildcharm", 0, "0"))
        self.assertFalse(pd.same_default("editor.wildcharm", 0, "1"))


class TestRepository(unittest.TestCase):
    """The shipped tree: every differing default is judged and the join resolves."""

    def test_the_tree_has_no_unjudged_default(self):
        findings, problems = pd.default_ratchet(pd.inventories())
        self.assertEqual((findings, problems), ([], []))

    def test_the_join_covers_the_shipped_keys(self):
        schema = pd._load(pd.CONFIG_SCHEMA).get("settings") or {}
        mapping, _ = pd.option_keys(pd._read(pd.OPT_TABLE), pd._read(pd.OPT_KEYS), schema)
        self.assertGreater(len(mapping), 90)
        self.assertEqual(mapping.get("scrolloff"), "editor.scrolloff")
        self.assertEqual(mapping.get("fixendofline"), "editor.fixeol")


if __name__ == "__main__":
    unittest.main()
