//! File extension to tree-sitter grammar, highlights query and injections query.

/// A bundled grammar: the file extensions it serves, its language and its highlights query.
pub(crate) struct Grammar {
    pub(crate) exts: &'static [&'static str],
    pub(crate) language: fn() -> tree_sitter::Language,
    pub(crate) highlights: &'static str,
    /// Whether nvim's indent script for this filetype (`runtime/indent/<filetype>.vim`, nvim v0.12.6)
    /// sets `'indentexpr'` or `'cindent'`, which its `cindent_on()` reads (#1650).
    pub(crate) nvim_indenter: bool,
}

/// Every bundled grammar. Adding a language is one entry here plus its `tree-sitter-<lang>` dep, with its
/// `nvim_indenter` looked up in nvim's runtime — the rest of the pipeline is generic.
// Grammar crates disagree on the query const's name — some export HIGHLIGHTS_QUERY, some the singular
// HIGHLIGHT_QUERY — so each entry names its own.
pub(crate) const GRAMMARS: &[Grammar] = &[
    Grammar {
        exts: &["rs"],
        language: || tree_sitter_rust::LANGUAGE.into(),
        highlights: tree_sitter_rust::HIGHLIGHTS_QUERY,
        nvim_indenter: true, // cindent + indentexpr=GetRustIndent(v:lnum)
    },
    Grammar {
        exts: &["json"],
        language: || tree_sitter_json::LANGUAGE.into(),
        highlights: tree_sitter_json::HIGHLIGHTS_QUERY,
        nvim_indenter: true, // indentexpr=GetJSONIndent(v:lnum)
    },
    Grammar {
        exts: &["py"],
        language: || tree_sitter_python::LANGUAGE.into(),
        highlights: tree_sitter_python::HIGHLIGHTS_QUERY,
        nvim_indenter: true, // indentexpr=python#GetIndent(v:lnum)
    },
    Grammar {
        exts: &["sh", "bash"],
        language: || tree_sitter_bash::LANGUAGE.into(),
        highlights: tree_sitter_bash::HIGHLIGHT_QUERY,
        nvim_indenter: true, // indentexpr=GetShIndent()
    },
    Grammar {
        exts: &["c", "h"],
        language: || tree_sitter_c::LANGUAGE.into(),
        highlights: tree_sitter_c::HIGHLIGHT_QUERY,
        nvim_indenter: true, // cindent
    },
    Grammar {
        exts: &["go"],
        language: || tree_sitter_go::LANGUAGE.into(),
        highlights: tree_sitter_go::HIGHLIGHTS_QUERY,
        nvim_indenter: true, // indentexpr=GoIndent(v:lnum)
    },
    Grammar {
        exts: &["js", "mjs", "cjs", "jsx"],
        language: || tree_sitter_javascript::LANGUAGE.into(),
        highlights: tree_sitter_javascript::HIGHLIGHT_QUERY,
        nvim_indenter: true, // indentexpr=GetJavascriptIndent()
    },
    Grammar {
        exts: &["css"],
        language: || tree_sitter_css::LANGUAGE.into(),
        highlights: tree_sitter_css::HIGHLIGHTS_QUERY,
        nvim_indenter: true, // indentexpr=GetCSSIndent()
    },
    // Markdown (F-031): the BLOCK grammar only. Its decorations (conceal + heading faces) are produced by
    // a tree walk ([`markdown_decorations`]), not this query, so the query is empty — the parser is what
    // we need here. The inline grammar (emphasis/links) is a following slice.
    Grammar {
        exts: &["md", "markdown"],
        language: || tree_sitter_md::LANGUAGE.into(),
        highlights: "",
        nvim_indenter: false, // no runtime/indent/markdown.vim
    },
    // Org (F-031 slice 4) has NO tree-sitter grammar here (tree-sitter-org pins an incompatible
    // tree-sitter 0.20). This filler language/parser is never used — the org path is a hand-rolled line
    // scanner (`crate::highlight::org`) that `recompute` calls before any parse.
    Grammar {
        exts: &["org", "orgmode"],
        language: || tree_sitter_md::LANGUAGE.into(),
        highlights: "",
        nvim_indenter: false, // no runtime/indent/org.vim
    },
];

/// The grammar + highlights query for a file extension, or `None` for an unsupported type.
pub(crate) fn grammar_for(ext: &str) -> Option<(tree_sitter::Language, &'static str)> {
    GRAMMARS
        .iter()
        .find(|g| g.exts.contains(&ext))
        .map(|g| ((g.language)(), g.highlights))
}

/// The tree-sitter injections query for `ext`, or `None` if the grammar ships none. Rust injects Rust
/// into macro `token_tree` bodies; JavaScript injects into template literals / embedded regions. Both
/// re-highlight content the outer grammar leaves opaque — see [`crate::highlight::Highlight::injected_spans`].
pub(crate) fn injections_for(ext: &str) -> Option<&'static str> {
    match ext {
        "rs" => Some(tree_sitter_rust::INJECTIONS_QUERY),
        "js" | "mjs" | "cjs" | "jsx" => Some(tree_sitter_javascript::INJECTIONS_QUERY),
        _ => None,
    }
}

/// Map an `injection.language` name (as set by an `#set!` directive in an injections query) to the file
/// extension that [`grammar_for`] dispatches on. `None` for a language we don't bundle — the injected
/// region is then left with only its outer-grammar highlighting.
pub(crate) fn ext_for_injection_language(name: &str) -> Option<&'static str> {
    Some(match name {
        "rust" => "rs",
        "python" => "py",
        "json" => "json",
        "bash" => "sh",
        "c" => "c",
        "go" => "go",
        "javascript" => "js",
        "css" => "css",
        _ => return None,
    })
}
