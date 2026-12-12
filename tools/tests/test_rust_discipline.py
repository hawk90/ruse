"""#2162: `gov rust_discipline` (D-041) finds `Result<_, String>` whatever the Ok type holds."""
import unittest

from . import _support  # noqa: F401
from rusekit.gov import rust_discipline  # noqa: E402


def lines(src: str) -> list[int]:
    return rust_discipline.string_errors(rust_discipline.strip_comments_strings(src))


class TestStringErrors(unittest.TestCase):
    def test_a_plain_string_error(self):
        self.assertEqual(lines("fn f() -> Result<u8, String> {}"), [1])

    def test_nested_generics_in_the_ok_type(self):
        # The old `[^>]*` stopped at the first `>`.
        self.assertEqual(lines("fn f() -> Result<Vec<u8>, String> {}"), [1])
        self.assertEqual(lines("fn f() -> Result<HashMap<String, Vec<u8>>, String> {}"), [1])
        self.assertEqual(lines("fn f() -> Result<Box<dyn Fn(u8, u8) -> u8>, String> {}"), [1])

    def test_arrays_and_const_generic_blocks_in_the_ok_type(self):
        # A `;` or brace inside the arguments is part of a type, not the end of one.
        self.assertEqual(lines("fn f() -> Result<[u8; 4], String> {}"), [1])
        self.assertEqual(lines("fn f() -> Result<Foo<{ N }>, String> {}"), [1])
        self.assertEqual(lines("fn f() -> Result<Vec<[u8; N + 1]>, Error> {}"), [])

    def test_option_vec_ok_type(self):
        self.assertEqual(lines("fn f() -> Result<Option<Vec<u8>>, String> {}"), [1])
        self.assertEqual(lines("fn f() -> Result<Option<codec::FileEncoding>, String> {}"), [1])

    def test_whitespace_and_newlines_inside_the_signature(self):
        src = "fn f(\n    a: u8,\n) -> Result<\n    Option<String>,\n    String,\n> {\n}\n"
        self.assertEqual(lines(src), [3])
        self.assertEqual(lines("fn f() -> Result < Vec < u8 > , std :: string :: String > {}"), [1])

    def test_io_result_has_no_error_argument(self):
        self.assertEqual(lines("fn f() -> io::Result<String> {}"), [])
        self.assertEqual(lines("fn f() -> io::Result<(PathBuf, std::ffi::OsString)> {}"), [])
        self.assertEqual(lines("fn f() -> std::fmt::Result {}"), [])

    def test_a_type_alias(self):
        self.assertEqual(lines("type Parsed = Result<(SetArg, usize, bool), String>;"), [1])

    def test_a_turbofish(self):
        self.assertEqual(lines("let v = it.collect::<Result<Vec<_>, String>>();"), [1])

    def test_a_string_in_the_ok_type_only_is_not_flagged(self):
        self.assertEqual(lines("fn f() -> Result<String, ShellError> {}"), [])
        self.assertEqual(lines("fn f() -> Result<Vec<String>, WriteFailure> {}"), [])
        self.assertEqual(lines("fn f() -> Result<Option<String>, Ex> {}"), [])
        self.assertEqual(lines("let v = it.collect::<Result<Vec<String>, _>>();"), [])

    def test_a_tuple_error_is_not_a_string_error(self):
        # D-041's rule is the one generic argument `String`; a tuple (or `&'static str`) error is outside it.
        self.assertEqual(lines("type Parsed = Result<(SetArg, usize, bool), (&'static str, usize)>;"), [])
        self.assertEqual(lines("fn f(s: &str) -> Result<Named<'_>, (&'static str, usize)> {}"), [])
        self.assertEqual(lines("fn f() -> Result<u8, (String, usize)> {}"), [])

    def test_other_names_and_prose_are_not_flagged(self):
        self.assertEqual(lines("fn f() -> ParseResult<u8, String> {}"), [])
        self.assertEqual(lines("// fn f() -> Result<u8, String>\nlet s = \"Result<u8, String>\";"), [])
        self.assertEqual(lines("fn f() -> Result<u8, StringError> {}"), [])

    def test_a_comparison_does_not_run_away(self):
        self.assertEqual(lines("if Result < 3 { x } fn g() -> Result<u8, String> {}"), [1])

    def test_the_line_is_where_result_starts(self):
        self.assertEqual(lines("a\nb\nfn f() -> Result<u8, String>;\nfn g() -> Result<u8, String>;"), [3, 4])


if __name__ == "__main__":
    unittest.main()
