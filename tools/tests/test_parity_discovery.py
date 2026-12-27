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
KEYS = '''
        Opt::ScrollOff => "editor.scrolloff",
        Opt::IgnoreCase => "editor.ignorecase",
        Opt::ExpandTab => "editor.indent_style",
        Opt::WildChar => "editor.wildchar",
        Opt::Shell => "editor.shell",
'''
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
        _, problems = pd.option_keys(TABLE, KEYS + '        Opt::Nope => "editor.nope",\n', SCHEMA)
        self.assertEqual(len(problems), 1)
        _, problems = pd.option_keys(TABLE + 'def(Opt::Nope, "nope", "np"),', KEYS
                                     + '        Opt::Nope => "editor.nope",\n', SCHEMA)
        self.assertIn("has no such key", problems[0])

    def test_an_empty_parse_is_a_problem(self):
        _, problems = pd.option_keys("", "", SCHEMA)
        self.assertEqual(len(problems), 1)


class TestUnjudgedDefaults(unittest.TestCase):
    def setUp(self):
        self.mapping, _ = pd.option_keys(TABLE, KEYS, SCHEMA)

    def run_on(self, items):
        return [row[1] for row in pd.unjudged_defaults(items, self.mapping, SCHEMA)]

    def test_an_unclassified_differing_default_fails(self):
        self.assertEqual(self.run_on([item("scrolloff", 0)]), ["scrolloff"])

    def test_a_recorded_deviation_passes(self):
        self.assertEqual(self.run_on([item("scrolloff", 0, "intentionally-different")]), [])

    def test_an_equal_default_passes(self):
        self.assertEqual(self.run_on([item("scrolloff", 5), item("ignorecase", False)]), [])

    def test_a_bool_is_not_an_int(self):
        self.assertEqual(self.run_on([item("ignorecase", 0)]), ["ignorecase"])

    def test_value_forms_name_the_same_value(self):
        self.assertEqual(self.run_on([item("expandtab", False), item("wildchar", 9)]), [])
        self.assertEqual(self.run_on([item("expandtab", True), item("wildchar", 26)]),
                         ["expandtab", "wildchar"])

    def test_machine_defaults_are_not_compared(self):
        self.assertEqual(self.run_on([item("shell", "/bin/zsh")]), [])

    def test_an_option_without_a_key_is_not_compared(self):
        self.assertEqual(self.run_on([item("aleph", 224)]), [])


class TestSameDefault(unittest.TestCase):
    def test_digit_string_equals_its_int(self):
        self.assertTrue(pd.same_default("editor.wildcharm", 0, "0"))
        self.assertFalse(pd.same_default("editor.wildcharm", 0, "1"))


class TestRepository(unittest.TestCase):
    """The shipped tree: every differing default is judged and the join resolves."""

    def test_the_tree_has_no_unjudged_default(self):
        unjudged, problems = pd.default_ratchet(pd.inventories())
        self.assertEqual((unjudged, problems), ([], []))

    def test_the_join_covers_the_shipped_keys(self):
        schema = pd._load(pd.CONFIG_SCHEMA).get("settings") or {}
        mapping, _ = pd.option_keys(pd._read(pd.OPT_TABLE), pd._read(pd.OPT_KEYS), schema)
        self.assertGreater(len(mapping), 90)
        self.assertEqual(mapping.get("scrolloff"), "editor.scrolloff")
        self.assertEqual(mapping.get("fixendofline"), "editor.fixeol")


if __name__ == "__main__":
    unittest.main()
