use super::*;
use tree_sitter::Parser;

fn parse_rust(src: &[u8]) -> Tree {
    let mut p = Parser::new();
    p.set_language(&tree_sitter_rust::LANGUAGE.into()).unwrap();
    p.parse(src, None).unwrap()
}

#[test]
fn node_depth_levels_are_tree_aware() {
    // A `{` inside the string on line 1 must NOT add a level (the bracket-depth `=` gets this wrong).
    let src = b"fn f() {\nlet s = \"x { y\";\nif a {\nb;\n}\n}\n";
    let tree = parse_rust(src);
    assert_eq!(
        indent_levels(&tree, src, 0, 5),
        vec![0, 1, 1, 2, 1, 0],
        "fn body = 1, if body = 2, closers dedent, string-brace ignored"
    );
}

#[test]
fn suggest_indent_uses_node_depth_at_insertion_point() {
    let src = b"fn f() {\nlet s = \"x { y\";\nif a {\nb;\n}\n}\n";
    let tree = parse_rust(src);
    let starts = line_starts(src);
    let eol = |row: usize| starts[row + 1] - 1; // the byte before the row's '\n'
                                                // `o` after `fn f() {` → the new row 1 is one level deep (the opener on row 0 counts).
    assert_eq!(suggest_indent(&tree, eol(0), 1), 1);
    // `o` after `if a {` → the new row 3 is two levels deep.
    assert_eq!(suggest_indent(&tree, eol(2), 3), 2);
    // `O` above `b;` (row 3) → the inserted row-3 line sits inside the if-block = level 2.
    assert_eq!(suggest_indent(&tree, starts[3], 3), 2);
    // The `{` inside the string on row 1 must NOT deepen: `o` there opens row 2 at level 1, not 2.
    assert_eq!(suggest_indent(&tree, eol(1), 2), 1);
}

fn parse(lang: tree_sitter::Language, src: &[u8]) -> Tree {
    let mut p = Parser::new();
    p.set_language(&lang).unwrap();
    p.parse(src, None).unwrap()
}

/// #818: the root node encloses every line, so it must not indent the top-level ones. The old walk
/// counted it, and a multi-line node starting on row 0 hid that in the tests above.
#[test]
fn top_level_lines_stay_at_level_zero() {
    let src = b"fn a() {}\nfn b() {\n    let x = 1;\n}\n\nstruct S;\n";
    let tree = parse_rust(src);
    assert_eq!(indent_levels(&tree, src, 0, 5), vec![0, 0, 1, 0, 0, 0]);
    // `o` after a closed top-level fn opens a top-level line.
    let src = b"fn a() {}\nfn b() {}\n";
    let tree = parse_rust(src);
    assert_eq!(suggest_indent(&tree, 9, 1), 0);
}

/// Python: a body is one level under its `def`; the statement-led `block` adds none (#818).
#[test]
fn python_bodies_are_one_level_deep() {
    let src = b"import os\ndef f():\n    x = 1\n    y = 2\n\nz = 3\n";
    let tree = parse(tree_sitter_python::LANGUAGE.into(), src);
    assert_eq!(indent_levels(&tree, src, 0, 5), vec![0, 0, 1, 1, 0, 0]);
}

/// #1142: `elif`/`else`/`except`/`finally` line up with the statement they continue, and their bodies
/// sit one level under it, as nvim's Python indent has them.
#[test]
fn python_clauses_line_up_with_their_statement() {
    let py = |src: &[u8]| parse(tree_sitter_python::LANGUAGE.into(), src);
    let src = b"if a:\n    x = 1\nelif b:\n    y = 2\nelse:\n    w = 0\nz = 3\n";
    assert_eq!(
        indent_levels(&py(src), src, 0, 6),
        vec![0, 1, 0, 1, 0, 1, 0]
    );
    let src = b"try:\n    x\nexcept E:\n    y\nelse:\n    v\nfinally:\n    w\n";
    assert_eq!(
        indent_levels(&py(src), src, 0, 7),
        vec![0, 1, 0, 1, 0, 1, 0, 1]
    );
    let src = b"def f():\n    for i in r:\n        x\n    else:\n        y\n    return 3\n";
    assert_eq!(indent_levels(&py(src), src, 0, 5), vec![0, 1, 2, 1, 2, 1]);
    // `o` on `else:` and in its body opens a body line; `O` above `else:` keeps its level, as nvim's
    // `O` copies the indent of the `else:` line.
    let src = b"if a:\n    x = 1\nelse:\n    y = 2\n    w = 3\nz = 3\n";
    let tree = py(src);
    let starts = line_starts(src);
    let eol = |row: usize| starts[row + 1] - 1;
    assert_eq!(suggest_indent(&tree, eol(2), 3), 1);
    assert_eq!(suggest_indent(&tree, eol(3), 4), 1);
    assert_eq!(suggest_indent(&tree, starts[2], 2), 0);
    // `o` on the block's LAST line (`w = 3`, then `z = 3` one level out) stays in the block.
    assert_eq!(suggest_open_below(&tree, src, starts[4], eol(4), 5), 1);
    assert_eq!(suggest_open_below(&tree, src, starts[5], eol(5), 6), 0);
    // Rust asks at the line end: `o` after a closing `}` opens outside its block.
    let src = b"fn a() {\n    x;\n}\nfn b() {}\n";
    let starts = line_starts(src);
    assert_eq!(
        suggest_open_below(&parse_rust(src), src, starts[2], starts[3] - 1, 3),
        0
    );
}

/// Rust's `else` body sits one level under the `if`, not two (#1142).
#[test]
fn rust_else_bodies_are_one_level_deep() {
    let src = b"fn f() {\nif a {\nx;\n} else {\ny;\n}\n}\n";
    let tree = parse_rust(src);
    assert_eq!(indent_levels(&tree, src, 0, 6), vec![0, 1, 2, 1, 2, 1, 0]);
}

/// Markdown is not indented by node depth: its sections nest per heading (#818).
#[test]
fn markdown_is_not_node_depth_indented() {
    let src = b"# Top\n\n## Sub\n\nSome paragraph\nmore\n";
    let tree = parse(tree_sitter_md::LANGUAGE.into(), src);
    assert!(!uses_node_depth(&tree));
    assert!(uses_node_depth(&parse_rust(b"fn a() {}\n")));
}

/// #1214: a block still being typed indents by the depth it will have once closed. Rust folds an
/// unclosed function into an `ERROR`, so the tree is parsed again with its closers appended.
#[test]
fn unclosed_blocks_indent_as_if_closed() {
    let src = b"fn f() {\n    x;\n    if a {";
    let tree = parse_rust(src);
    assert!(tree.root_node().has_error());
    assert_eq!(unclosed_blocks(&tree), vec!["}", "}"]);
    let closed = closed_tree(&tree, src);
    assert!(!closed.root_node().has_error());
    assert!(!broken_at(&closed, src, src.len()));
    let starts = line_starts(src);
    assert_eq!(suggest_open_below(&closed, src, starts[2], src.len(), 3), 2);
    assert_eq!(
        suggest_open_below(&closed, src, starts[1], starts[2] - 1, 2),
        1
    );
    // `=` over the unclosed function.
    let src = b"fn f() {\nif a {\nx;\n}\ny;";
    let tree = parse_rust(src);
    assert_eq!(
        indent_levels(&closed_tree(&tree, src), src, 0, 4),
        vec![0, 1, 2, 1, 1]
    );
    // A `{` in a string opens nothing.
    let src = b"int f() {\n    s = \"{\";";
    let tree = parse(tree_sitter_c::LANGUAGE.into(), src);
    assert_eq!(unclosed_blocks(&tree), vec!["}"]);
    // A clean tree is used as it is.
    let src = b"fn f() {}\n";
    let tree = parse_rust(src);
    assert!(matches!(closed_tree(&tree, src), Cow::Borrowed(_)));
}

/// #1214, #1206: a shell script's `if`/`do`/`case` are closed by `fi`/`done`/`esac`, and those lines,
/// with `then` and `do` on lines of their own, line up with their statement.
#[test]
fn shell_blocks_close_and_line_up() {
    let sh = |src: &[u8]| parse(tree_sitter_bash::LANGUAGE.into(), src);
    let src = b"if a; then\n    for i in b; do\n        x";
    assert_eq!(unclosed_blocks(&sh(src)), vec!["fi", "done"]);
    let src = b"if a; then\nx\nfi\nfor i in a; do\ny\ndone\nwhile b\ndo\nz\ndone\n";
    assert_eq!(
        indent_levels(&sh(src), src, 0, 9),
        vec![0, 1, 0, 0, 1, 0, 0, 0, 1, 0]
    );
}

/// Go: a body line sits one level under its `func` (its `statement_list` opens none), and
/// `case`/`default` line up with their `switch`.
#[test]
fn go_bodies_and_cases() {
    let src = b"func f() {\n\tx()\n\ty()\n}\n";
    let tree = parse(tree_sitter_go::LANGUAGE.into(), src);
    let starts = line_starts(src);
    assert_eq!(
        suggest_open_below(&tree, src, starts[1], starts[2] - 1, 2),
        1
    );
    let src = b"func f() {\nswitch a {\ncase 1:\nx()\ndefault:\ny()\n}\n}\n";
    let tree = parse(tree_sitter_go::LANGUAGE.into(), src);
    assert_eq!(
        indent_levels(&tree, src, 0, 7),
        vec![0, 1, 1, 2, 1, 2, 1, 0]
    );
}

/// #1206: the keys of nvim's default 'indentkeys' / 'cinkeys' for the node-depth languages.
#[test]
fn indent_keys_of_the_node_depth_languages() {
    use KeyReindent::Depth;
    assert_eq!(key_reindent("javascript", '#', b"#", true), None);
    assert_eq!(
        key_reindent("javascript", 'e', b"    else", false),
        Some(Depth)
    );
    assert_eq!(
        key_reindent("javascript", 'e', b"    x = else", false),
        None
    );
    // C is cindent's (#1163), not a node-depth language.
    assert_eq!(key_reindent("c", 'e', b"    else", false), None);
    assert_eq!(
        key_reindent("go", ':', b"\tcase 2:", false),
        Some(KeyReindent::GoCase)
    );
    assert_eq!(
        key_reindent("go", ':', b"\tdefault:", false),
        Some(KeyReindent::GoCase)
    );
    assert_eq!(key_reindent("go", ':', b"\tx := 1", false), None);
    assert_eq!(key_reindent("bash", ':', b"    case a:", false), None);
    for w in [
        "then", "do", "elif", "fi", "esac", "done", "fin", "fix", ";;",
    ] {
        let line = format!("    {w}");
        let ch = w.chars().last().unwrap();
        assert_eq!(
            key_reindent("bash", ch, line.as_bytes(), false),
            Some(Depth),
            "{w}"
        );
    }
    assert_eq!(key_reindent("bash", 'd', b"    find", false), None);
    assert_eq!(key_reindent("rust", 'e', b"    else", false), None);
    use KeyReindent::Brace;
    for lang in ["javascript", "bash", "rust", "css"] {
        assert_eq!(
            key_reindent(lang, '{', b"    {", true),
            Some(Brace),
            "{lang}"
        );
        assert_eq!(key_reindent(lang, '{', b"    x {", false), None, "{lang}");
    }
    assert_eq!(key_reindent("go", '{', b"\t{", true), None);
    assert_eq!(key_reindent("json", '{', b"    {", true), None);
    assert_eq!(key_reindent("javascript", ':', b"    out:", false), None);
    assert_eq!(key_reindent("bash", ')', b"    c)", false), Some(Depth));
    assert_eq!(key_reindent("c", ')', b"    c)", false), None);
    assert_eq!(key_placeholder("bash", b"elif"), b" :; then :");
    assert_eq!(key_placeholder("go", b"else"), b"");
}

/// #1214: the window starts at the top-level line above, so a block left open far above does not
/// nest the lines below it, and the first line's own column (`fin` just dedented) is not read.
#[test]
fn indent_tree_windows_a_broken_buffer() {
    let src = b"fn open() {\n    let y = 1;\n\nfn g() {\n    x;\n}\n\nfn h() {\n    z;";
    let tree = parse_rust(src);
    let starts = line_starts(src);
    let le = |r: usize| starts[r + 1] - 1;
    let it = IndentTree::new(&tree, src, 4, starts[4], le(4));
    assert!(!it.broken_at(le(4)));
    assert_eq!(it.open_below(starts[4], le(4), 5), 1);
    let it = IndentTree::new(&tree, src, 8, starts[8], src.len());
    assert_eq!(it.open_below(starts[8], src.len(), 9), 1);
    assert_eq!(it.levels(8, 8), vec![1]);
    let src = b"if a; then\n    x\nfin";
    let tree = parse(tree_sitter_bash::LANGUAGE.into(), src);
    let it = IndentTree::window(&tree, src, 2, starts_of(src, 2), src.len()).unwrap();
    assert_eq!(it.levels(2, 2), vec![1]);
}

fn starts_of(src: &[u8], row: usize) -> usize {
    line_starts(src)[row]
}

/// #1214 cost of the indent tree on big files: clean, one block left open at the top, and the same
/// with no top-level line for the window to start at. Run with
/// `cargo test --release -p ruse-tui --lib indent_tree_cost -- --ignored --nocapture`.
#[test]
#[ignore = "timing probe; quarantined in tests/quarantine.yaml (#910)"]
#[allow(clippy::print_stdout)] // the timings are the output
fn indent_tree_cost() {
    use std::time::Instant;
    let item = |lang: &str, i: usize, pad: &str| {
        match lang {
        "rust" => format!(
            "{pad}fn f{i}(a: u32) -> u32 {{\n{pad}    let x = a + {i};\n{pad}    if x > 3 {{\n{pad}        return x * 2;\n{pad}    }}\n{pad}    x\n{pad}}}\n\n"
        ),
        _ => format!(
            "{pad}int f{i}(int a) {{\n{pad}    int x = a + {i};\n{pad}    if (x > 3) {{\n{pad}        return x * 2;\n{pad}    }}\n{pad}    return x;\n{pad}}}\n\n"
        ),
    }
    };
    let open = |lang: &str| match lang {
        "rust" => "fn open() {\n    let y = 1;\n",
        _ => "int open() {\n    int y = 1;\n",
    };
    for (lang, name) in [
        (
            tree_sitter::Language::from(tree_sitter_rust::LANGUAGE),
            "rust",
        ),
        (tree_sitter::Language::from(tree_sitter_c::LANGUAGE), "c"),
    ] {
        for lines in [20_000usize, 100_000] {
            // clean; one unclosed block at the top; the same with every later line indented (no
            // top-level line for the window to start at).
            for case in ["clean", "unclosed", "unclosed-indented"] {
                let pad = if case == "unclosed-indented" {
                    "    "
                } else {
                    ""
                };
                let mut src = String::new();
                if case != "clean" {
                    src.push_str(open(name));
                }
                let mut i = 0;
                while i * 8 < lines {
                    src.push_str(&item(name, i, pad));
                    i += 1;
                }
                let bytes = src.as_bytes();
                let starts = line_starts(bytes);
                let n = starts.len() - 1;
                let tree = parse(lang.clone(), bytes);
                let mut o_ms = Vec::new();
                let mut o_lv = Vec::new();
                for &row in &[1usize, n / 10, n / 2, n - 3] {
                    let ls = starts[row];
                    let le = starts[row + 1] - 1;
                    let t = Instant::now();
                    let it = IndentTree::new(&tree, bytes, row, ls, le);
                    let level = (!it.broken_at(le)).then(|| it.open_below(ls, le, row + 1));
                    o_ms.push((t.elapsed().as_secs_f64() * 1e5).round() / 100.0);
                    o_lv.push(level);
                }
                let t = Instant::now();
                let le50 = starts[n / 2 + 50] - 1;
                let it = IndentTree::new(&tree, bytes, n / 2, starts[n / 2], le50);
                let _ = it.levels(n / 2, n / 2 + 49);
                let eq = t.elapsed().as_secs_f64() * 1e3;
                println!(
                    "BENCH {name} {n} lines {case} has_error={} o_ms={o_ms:?} levels={o_lv:?} eq50_ms={eq:.2}",
                    tree.root_node().has_error(),
                );
            }
        }
    }
}

/// #1206: in the Allman layout a `{` lines up with the statement whose body it opens, and the body
/// sits one level under both, in every brace language, as cindent puts them; a bare block keeps its
/// depth.
#[test]
fn allman_braces_line_up_with_their_statement() {
    let c = |src: &[u8]| parse(tree_sitter_c::LANGUAGE.into(), src);
    let src =
        b"int f()\n{\nif (a)\n{\nx;\n}\nelse\n{\ny;\n}\n{\nz;\n}\n}\nstruct s\n{\nint a;\n};\n";
    assert_eq!(
        indent_levels(&c(src), src, 0, 17),
        vec![0, 0, 1, 1, 2, 1, 1, 1, 2, 1, 1, 2, 1, 0, 0, 0, 1, 0]
    );
    let src = b"fn f()\n{\nif a\n{\nx;\n}\n}\n";
    assert_eq!(
        indent_levels(&parse_rust(src), src, 0, 6),
        vec![0, 0, 1, 1, 2, 1, 0]
    );
    let js = b"function f()\n{\nif (a)\n{\nx;\n}\n}\n";
    let tree = parse(tree_sitter_javascript::LANGUAGE.into(), js);
    assert_eq!(indent_levels(&tree, js, 0, 6), vec![0, 0, 1, 1, 2, 1, 0]);
    let css = b"a\n{\ncolor: red;\n}\n";
    let tree = parse(tree_sitter_css::LANGUAGE.into(), css);
    assert_eq!(indent_levels(&tree, css, 0, 3), vec![0, 0, 1, 0]);
    let sh = b"f()\n{\nx\n}\nif a; then\n{\ny\n}\nfi\n";
    let tree = parse(tree_sitter_bash::LANGUAGE.into(), sh);
    assert_eq!(
        indent_levels(&tree, sh, 0, 8),
        vec![0, 0, 1, 0, 0, 1, 2, 1, 0]
    );
    // The `0{` key: a body `{` copies its header's row, a bare block takes its depth, an initializer
    // is left alone.
    let src = b"int f() {\n    if (a)\n    {\n    }\n    {\n    }\n}\nint b[] =\n{1};\n";
    let tree = c(src);
    let starts = line_starts(src);
    let it = IndentTree::new(&tree, src, 0, 0, src.len());
    assert_eq!(it.brace_align(starts[2] + 4), Some(Some(1)));
    assert_eq!(it.brace_align(starts[4] + 4), Some(None));
    assert_eq!(it.brace_align(starts[8]), None);
}

/// #1206: a C jump label sits in column 0 and its statement at the label's level; JavaScript keeps the
/// label at its statement's level.
#[test]
fn labels_and_case_alignment() {
    let src = b"int f() {\nx;\nout:\ny;\nif (a) {\nin:\nz;\n}\n}\n";
    let tree = parse(tree_sitter_c::LANGUAGE.into(), src);
    assert_eq!(
        indent_levels(&tree, src, 0, 8),
        vec![0, 1, 0, 1, 1, 0, 2, 1, 0]
    );
    let js = b"function f() {\nx;\nout:\nfor (;;) {}\n}\n";
    let tree = parse(tree_sitter_javascript::LANGUAGE.into(), js);
    assert_eq!(indent_levels(&tree, js, 0, 4), vec![0, 1, 1, 1, 0]);
}

#[test]
fn comment_braces_do_not_indent() {
    // A brace in a line comment is inside a `line_comment` node, not a block.
    let src = b"fn f() {\n// nope {\nx;\n}\n";
    let tree = parse_rust(src);
    assert_eq!(indent_levels(&tree, src, 0, 3), vec![0, 1, 1, 0]);
}
