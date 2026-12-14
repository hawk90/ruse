//! LSP snippet expansion (F-014, completion follow-up). A pure text transform over a snapshot of editor state
//! ([`Env`]), so it is exhaustively unit-tested. It expands an LSP snippet body into plain text, the cursor
//! position of the first tabstop, and every tabstop's range in the text ([`Tabstop`]); the snippet session
//! (`app/snippet_session.rs`, #1017) anchors those ranges and moves between them on `<Tab>`.
//!
//! Grammar (LSP 3.17 "Snippet Syntax", the TextMate-derived one):
//!
//! ```text
//! any         ::= tabstop | placeholder | choice | variable | text
//! tabstop     ::= '$' int | '${' int '}' | '${' int transform '}'
//! placeholder ::= '${' int ':' any '}'
//! choice      ::= '${' int '|' text (',' text)* '|}'
//! variable    ::= '$' var | '${' var '}' | '${' var ':' any '}' | '${' var transform '}'
//! transform   ::= '/' regex '/' (format | text)+ '/' options
//! format      ::= '$' int | '${' int '}' | '${' int ':' (modifier | '+if' | '?if:else' | '-else' | 'else') '}'
//! modifier    ::= '/upcase' | '/downcase' | '/capitalize' | '/camelcase' | '/pascalcase'
//! var         ::= [_a-zA-Z] [_a-zA-Z0-9]*
//! ```
//!
//! Rendering:
//! - a placeholder renders its body (which may nest); a choice renders its first option. A bare tabstop
//!   (`$N`, `${N}`) renders the text of the first placeholder (or choice) numbered `N`, so `${1:foo} $1`
//!   renders `foo foo`: a MIRROR (#2359), as nvim's `vim.snippet.expand` fills it; with no such
//!   placeholder it renders nothing. The snippet session keeps the mirrors equal to the tabstop typed in.
//! - a transform is parsed and DROPPED (#785): `${1/re/fmt/}` is a tabstop that renders nothing and is
//!   never filled or kept equal ([`Tabstop::transform`]), `${VAR/re/fmt/}` the variable's untransformed
//!   value. Applying one needs a JavaScript-regex engine (the spec's dialect, not ruse's Vim-dialect
//!   C-REGEX); nvim's `vim.snippet` drops variable transforms the same way, and its grammar refuses a
//!   tabstop transform.
//! - a variable nvim's `vim.snippet` knows (the `TM_*` set, see [`Env::resolve`]) renders its value, or its
//!   default when the value is empty. An unknown variable renders its default when it has one, else its NAME
//!   as a placeholder tabstop (the spec's rule; nvim numbers it one past the highest tabstop seen so far).
//! - escapes: `\$` `\}` `\\` everywhere, plus `\,` `\|` in a choice; any other `\x` stays literal.
//!
//! A construct that does not match the grammar (`${}`, `${1x}`, an unterminated transform or choice) renders
//! as literal text from its `$`, the way VS Code's parser backtracks; a missing final `}` of a placeholder or
//! variable default is tolerated (the body runs to the end). Parsing stays linear in the body: a transform's
//! regex scan stops only at an unescaped `/`, and its format scan at the next `/`, `$` or `}`, so each scan
//! is tied to its own `/`s and the next construct's `$`; a choice scan stops at the next `$`, `}` or `|`; and
//! a failure never re-parses a nested body. It never panics.
//!
//! The text is capped at [`MAX_EXPANSION`] bytes (a variable such as `$TM_CURRENT_LINE` repeated over a
//! long line multiplies the size); past it, the raw body is inserted instead.
//!
//! [`indent`] then lays the text out at the cursor line, as nvim's `vim.snippet.expand` does (#2359): every
//! line after the first starts with the cursor line's leading whitespace, and with `'expandtab'` each Tab
//! becomes `'shiftwidth'` spaces.
//!
//! Nesting is bounded: a `${` opened more than [`MAX_NESTING`] levels deep is kept as literal text, the way
//! other malformed syntax is, so the recursive parser's depth (and stack use) stays fixed whatever the body.

use std::path::Path;

/// The deepest `${...}` nesting expanded; a `${` deeper than this renders literally (#1925). Far above any
/// real snippet, and low enough that the recursion fits any thread stack.
pub const MAX_NESTING: usize = 64;

/// The largest expanded text, in bytes; a body that would expand past it inserts its raw text instead.
pub const MAX_EXPANSION: usize = 1 << 20;

/// The result of expanding a snippet: the plain `text` to insert, the `cursor` BYTE offset within it (the
/// first tabstop, else `$0`, else the end), and every tabstop in text order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    pub text: String,
    pub cursor: usize,
    /// Every tabstop the text holds, in the order the body names them (a nested one after the placeholder
    /// holding it). Empty when the raw body is inserted ([`MAX_EXPANSION`]).
    pub tabstops: Vec<Tabstop>,
}

/// One tabstop of an [`Expansion`]: its number and the BYTE range of `text` it covers (a placeholder's
/// default, a choice's first option, an unknown variable's name, a mirror's copy of its placeholder; empty
/// for a bare `$N` with no placeholder and for a transform).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tabstop {
    pub n: u32,
    pub start: usize,
    pub end: usize,
    /// A choice (`${N|a,b|}`), which shows its first option.
    pub choice: bool,
    /// A tabstop transform (`${N/re/fmt/}`), whose transformed text is not computed (#785): it renders
    /// nothing and is not kept equal to the other tabstops numbered `N`.
    pub transform: bool,
}

/// The editor state snippet variables read, taken when the item is accepted (with the replaced prefix
/// already removed). `Default` is an unnamed buffer on an empty first line.
#[derive(Clone, Copy, Debug, Default)]
pub struct Env<'a> {
    /// The buffer's file, if it has a local one.
    pub path: Option<&'a Path>,
    /// The cursor line's text (`TM_CURRENT_LINE`).
    pub line: &'a str,
    /// The zero-based cursor line (`TM_LINE_INDEX`).
    pub line_index: usize,
    /// The word at the cursor, nvim's `<cword>` (`TM_CURRENT_WORD`).
    pub word: &'a str,
}

impl Env<'_> {
    /// The value of the variable `name`, or `None` when it is unknown. The known set is nvim's
    /// `vim.snippet` one; `TM_SELECTED_TEXT` is always empty (snippets expand in Insert mode, as in nvim).
    /// `TM_DIRECTORY` is the full directory, as the spec and VS Code define it (nvim 0.13 does too; nvim
    /// 0.12, the pinned oracle, gives the last component only).
    pub fn resolve(&self, name: &str) -> Option<String> {
        let file = |f: fn(&Path) -> Option<&std::ffi::OsStr>| {
            self.path
                .and_then(f)
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        Some(match name {
            "TM_SELECTED_TEXT" => String::new(),
            "TM_CURRENT_LINE" => self.line.to_string(),
            "TM_CURRENT_WORD" => self.word.to_string(),
            "TM_LINE_INDEX" => self.line_index.to_string(),
            "TM_LINE_NUMBER" => (self.line_index + 1).to_string(),
            "TM_FILENAME" => file(Path::file_name),
            "TM_FILENAME_BASE" => file(Path::file_stem),
            "TM_DIRECTORY" => file(|p| p.parent().map(Path::as_os_str)),
            "TM_FILEPATH" => file(|p| Some(p.as_os_str())),
            _ => return None,
        })
    }
}

/// Expand an LSP snippet `body` into plain text + the first-tabstop cursor offset, reading variables from
/// `env` (see the module docs).
pub fn expand(body: &str, env: &Env<'_>) -> Expansion {
    let chars: Vec<char> = body.chars().collect();
    let mut p = Parser::new(chars, env, Vec::new());
    p.parse(false);
    // Mirrors (#2359): a second pass fills each bare tabstop with the first pass's text of the first
    // placeholder of its number. The fills are fixed before the pass, so it runs once.
    let mut fills: Vec<(u32, String)> = Vec::new();
    for &i in &p.placeholders {
        let t = p.tabs[i];
        if t.n > 0 && !fills.iter().any(|(n, _)| *n == t.n) {
            fills.push((t.n, p.out[t.start..t.end].to_string()));
        }
    }
    fills.retain(|(_, text)| !text.is_empty());
    if p.out.len() <= MAX_EXPANSION
        && p.bare
            .iter()
            .any(|&i| fills.iter().any(|(n, _)| *n == p.tabs[i].n))
    {
        p = Parser::new(p.chars, env, fills);
        p.parse(false);
    }
    if p.out.len() > MAX_EXPANSION {
        return Expansion {
            text: body.to_string(),
            cursor: body.len(),
            tabstops: Vec::new(),
        };
    }
    let cursor = pick_cursor(&p.tabs, p.out.len());
    Expansion {
        text: p.out,
        cursor,
        tabstops: p.tabs,
    }
}

struct Parser<'e> {
    chars: Vec<char>,
    i: usize,
    out: String,
    /// The tabstops so far; a placeholder's `end` is set once its body is parsed.
    tabs: Vec<Tabstop>,
    /// The indexes in `tabs` of the placeholders and choices (the tabstops a mirror copies), and of the
    /// bare tabstops (the mirrors), in body order.
    placeholders: Vec<usize>,
    bare: Vec<usize>,
    /// The text a bare tabstop renders, by number (#2359); empty in the first pass.
    fills: Vec<(u32, String)>,
    /// The highest number in `tabs` (0 when empty), kept so an unknown variable's number is O(1) (#785).
    max_tab: u32,
    /// How many `${...}` bodies enclose the current position.
    depth: usize,
    env: &'e Env<'e>,
}

fn is_var_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

impl<'e> Parser<'e> {
    fn new(chars: Vec<char>, env: &'e Env<'e>, fills: Vec<(u32, String)>) -> Parser<'e> {
        Parser {
            chars,
            i: 0,
            out: String::new(),
            tabs: Vec::new(),
            placeholders: Vec::new(),
            bare: Vec::new(),
            fills,
            max_tab: 0,
            depth: 0,
            env,
        }
    }

    /// Record tabstop `n` at byte `at` of the output, empty; returns its index in `tabs`.
    fn push_tab(&mut self, n: u32, at: usize) -> usize {
        self.tabs.push(Tabstop {
            n,
            start: at,
            end: at,
            choice: false,
            transform: false,
        });
        self.max_tab = self.max_tab.max(n);
        self.tabs.len() - 1
    }

    /// A bare tabstop `n` at the current end of the output: a mirror, filled with its placeholder's text.
    fn push_bare(&mut self, n: u32) {
        let tab = self.push_tab(n, self.out.len());
        self.bare.push(tab);
        if let Some((_, text)) = self.fills.iter().find(|(f, _)| *f == n) {
            self.out.push_str(text);
            self.end_tab(tab);
        }
    }

    /// Close tabstop `i` at the current end of the output.
    fn end_tab(&mut self, i: usize) {
        let end = self.out.len();
        if let Some(t) = self.tabs.get_mut(i) {
            t.end = end;
        }
    }

    /// The tabstop state to roll back to with [`Self::tabs_reset`].
    fn tabs_mark(&self) -> (usize, u32) {
        (self.tabs.len(), self.max_tab)
    }

    fn tabs_reset(&mut self, (len, max): (usize, u32)) {
        self.tabs.truncate(len);
        self.placeholders.retain(|&i| i < len);
        self.bare.retain(|&i| i < len);
        self.max_tab = max;
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    /// Step past an escaping `\` and the character after it; `false` at the end of the body.
    fn skip_escape(&mut self) -> bool {
        self.i += 1;
        if self.peek().is_none() {
            return false;
        }
        self.i += 1;
        true
    }

    /// Append rendered text until end (or, when `nested`, an unescaped `}` — which the caller consumes).
    fn parse(&mut self, nested: bool) {
        while let Some(c) = self.peek() {
            if self.out.len() > MAX_EXPANSION {
                return; // `expand` falls back to the raw body
            }
            match c {
                '}' if nested => return,
                '\\' => {
                    self.i += 1;
                    match self.peek() {
                        // Only `$ } \` are escapes; anything else keeps the backslash literally.
                        Some(e @ ('$' | '}' | '\\')) => {
                            self.out.push(e);
                            self.i += 1;
                        }
                        Some(e) => {
                            self.out.push('\\');
                            self.out.push(e);
                            self.i += 1;
                        }
                        None => self.out.push('\\'),
                    }
                }
                '$' => {
                    let (at, out, tabs) = (self.i, self.out.len(), self.tabs_mark());
                    if !self.parse_dollar() {
                        // Not a construct: the `$` is literal and the text after it is parsed as text.
                        self.i = at + 1;
                        self.out.truncate(out);
                        self.tabs_reset(tabs);
                        self.out.push('$');
                    }
                }
                _ => {
                    self.out.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// One `$...` construct; `false` (the caller rolls back) when the text there is not one.
    fn parse_dollar(&mut self) -> bool {
        self.i += 1; // past '$'
        match self.peek() {
            // Too deep: keep the `$` literally; the `{` and the rest follow as text (#1925).
            Some('{') if self.depth >= MAX_NESTING => false,
            Some('{') => {
                self.i += 1;
                self.parse_braced()
            }
            Some(c) if c.is_ascii_digit() => {
                let n = self.read_number().unwrap_or(0);
                self.push_bare(n);
                true
            }
            Some(c) if is_var_start(c) => {
                let name = self.read_var();
                self.variable(&name);
                true
            }
            _ => false,
        }
    }

    /// A nested body: `parse(true)` one level deeper.
    fn parse_nested(&mut self) {
        self.depth += 1;
        self.parse(true);
        self.depth -= 1;
    }

    /// The rest of a `${...}`, past the `{`.
    fn parse_braced(&mut self) -> bool {
        if let Some(n) = self.read_number() {
            let at = self.out.len();
            match self.peek() {
                Some('}') => {
                    self.i += 1;
                    self.push_bare(n);
                }
                Some(':') => {
                    self.i += 1;
                    let tab = self.push_tab(n, at); // cursor at the default's start
                    self.placeholders.push(tab);
                    self.parse_nested(); // the default may itself contain tabstops/text
                    self.consume('}');
                    self.end_tab(tab);
                }
                Some('|') => {
                    self.i += 1;
                    let Some(first) = self.read_choice() else {
                        return false;
                    };
                    let tab = self.push_tab(n, at);
                    self.out.push_str(&first);
                    self.end_tab(tab);
                    self.tabs[tab].choice = true;
                    self.placeholders.push(tab);
                }
                // A tabstop transform would show the tabstop's text transformed; it is dropped (#785).
                Some('/') if self.skip_transform() => {
                    let tab = self.push_tab(n, at);
                    self.tabs[tab].transform = true;
                }
                _ => return false,
            }
            return true;
        }
        if !matches!(self.peek(), Some(c) if is_var_start(c)) {
            return false;
        }
        let name = self.read_var();
        match self.peek() {
            Some('}') => {
                self.i += 1;
                self.variable(&name);
            }
            Some(':') => {
                self.i += 1;
                let (out, tabs) = (self.out.len(), self.tabs_mark());
                self.parse_nested();
                self.consume('}');
                // A non-empty value replaces the default; otherwise (empty or unknown) the default stays.
                if let Some(v) = self.env.resolve(&name).filter(|v| !v.is_empty()) {
                    self.out.truncate(out);
                    self.tabs_reset(tabs);
                    self.out.push_str(&v);
                }
            }
            // The value untransformed (see the module docs).
            Some('/') if self.skip_transform() => self.variable(&name),
            _ => return false,
        }
        true
    }

    /// Render a variable without a default: its value, or for an unknown one its name as a placeholder
    /// numbered one past the highest tabstop so far (nvim's `vim.snippet` numbering).
    fn variable(&mut self, name: &str) {
        match self.env.resolve(name) {
            Some(v) => self.out.push_str(&v),
            None => {
                let tab = self.push_tab(self.max_tab.saturating_add(1), self.out.len());
                self.out.push_str(name);
                self.end_tab(tab);
            }
        }
    }

    fn read_number(&mut self) -> Option<u32> {
        let mut n: Option<u32> = None;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = Some(n.unwrap_or(0).saturating_mul(10).saturating_add(d));
            self.i += 1;
        }
        n
    }

    /// A variable name; the caller checked [`is_var_start`] at `i`.
    fn read_var(&mut self) -> String {
        let mut s = String::new();
        while let Some(c) = self
            .peek()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            s.push(c);
            self.i += 1;
        }
        s
    }

    /// The rest of a choice past its first `|`, through the closing `|}`; returns the first option, or
    /// `None` when the choice is malformed (an unescaped `$` or `}` in an option, or the body ends).
    fn read_choice(&mut self) -> Option<String> {
        let mut first: Option<String> = None;
        let mut cur = String::new();
        loop {
            match self.peek()? {
                '\\' => {
                    self.i += 1;
                    let e = self.peek()?;
                    if !matches!(e, '$' | '}' | '\\' | ',' | '|') {
                        cur.push('\\');
                    }
                    cur.push(e);
                    self.i += 1;
                }
                ',' => {
                    self.i += 1;
                    let option = std::mem::take(&mut cur);
                    first.get_or_insert(option);
                }
                '|' => {
                    self.i += 1;
                    if self.peek() != Some('}') {
                        return None;
                    }
                    self.i += 1;
                    return Some(first.unwrap_or(cur));
                }
                '$' | '}' => return None,
                c => {
                    cur.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// Skip a transform `/regex/format/options}` starting at its first `/`; `false` when it is malformed.
    fn skip_transform(&mut self) -> bool {
        self.i += 1; // past the first '/'
                     // The regex runs to the next unescaped `/`.
        loop {
            match self.peek() {
                None => return false,
                Some('\\') => {
                    if !self.skip_escape() {
                        return false;
                    }
                }
                Some('/') => break,
                Some(_) => self.i += 1,
            }
        }
        self.i += 1;
        // The format: text and `$`-format elements up to the next unescaped `/`.
        loop {
            match self.peek() {
                None | Some('}') => return false,
                Some('\\') => {
                    if !self.skip_escape() {
                        return false;
                    }
                }
                Some('$') => {
                    if !self.skip_format_element() {
                        return false;
                    }
                }
                Some('/') => break,
                Some(_) => self.i += 1,
            }
        }
        self.i += 1;
        // The JavaScript regex flags, then the construct's closing `}`.
        while matches!(
            self.peek(),
            Some('d' | 'g' | 'i' | 'm' | 's' | 'u' | 'v' | 'y')
        ) {
            self.i += 1;
        }
        if self.peek() != Some('}') {
            return false;
        }
        self.i += 1;
        true
    }

    /// Skip one format element at a `$`: `$N`, `${N}`, or `${N:...}` (the `/upcase`, `+if`, `?if:else`,
    /// `-else` and `else` forms, whose text stops at an unescaped `}` and may not hold a `$`).
    fn skip_format_element(&mut self) -> bool {
        self.i += 1; // past '$'
        if self.peek() != Some('{') {
            return self.read_number().is_some();
        }
        self.i += 1;
        if self.read_number().is_none() {
            return false;
        }
        match self.peek() {
            Some('}') => {
                self.i += 1;
                true
            }
            Some(':') => {
                self.i += 1;
                loop {
                    match self.peek() {
                        None | Some('$') => return false,
                        Some('\\') => {
                            if !self.skip_escape() {
                                return false;
                            }
                        }
                        Some('}') => {
                            self.i += 1;
                            return true;
                        }
                        Some(_) => self.i += 1,
                    }
                }
            }
            _ => false,
        }
    }

    fn consume(&mut self, want: char) {
        if self.peek() == Some(want) {
            self.i += 1;
        }
    }
}

/// Lay `e` out at a line indented by `base` (that line's leading whitespace), as nvim's
/// `vim.snippet.expand` does (#2359): `base` goes at the start of every line after the first, and with
/// `spaces` (`'expandtab'` on; its `'shiftwidth'`) each Tab of the text becomes that many spaces. The
/// cursor and the tabstops move with their text: an offset at a line's start lands after its indent,
/// except a non-empty tabstop's end there, which stays before it (it ends with the line break, as nvim's
/// range does). A text this would grow past [`MAX_EXPANSION`] is returned as it is.
#[must_use]
pub fn indent(e: Expansion, base: &str, spaces: Option<usize>) -> Expansion {
    // `(at, added, after_indent)`: bytes added at offset `at` of the old text; an offset equal to `at`
    // moves past them only for an indent (`after_indent`) reached from the right side.
    let mut added: Vec<(usize, usize, bool)> = Vec::new();
    let mut len = e.text.len();
    for (i, b) in e.text.bytes().enumerate() {
        let grow = match b {
            b'\n' if !base.is_empty() => Some((i + 1, base.len(), true)),
            b'\t' => spaces.map(|n| (i, n.saturating_sub(1), false)),
            _ => None,
        };
        if let Some(g @ (_, n, _)) = grow {
            len = len.saturating_add(n);
            if len > MAX_EXPANSION {
                return e;
            }
            added.push(g);
        }
    }
    if added.is_empty() {
        return e;
    }
    let mut text = String::with_capacity(len);
    for c in e.text.chars() {
        match (c, spaces) {
            ('\t', Some(n)) => text.extend(std::iter::repeat_n(' ', n)),
            _ => text.push(c),
        }
        if c == '\n' {
            text.push_str(base);
        }
    }
    // `added` is in text order, an indent before a Tab at the same offset. An indent at `at` counts for an
    // offset `o == at` when `past` (the offset stands after it); a Tab at `at` widens what is after it, so
    // it counts for `o > at` only. Both are monotone over that order: a binary search per offset.
    let mut sums = Vec::with_capacity(added.len() + 1);
    sums.push(0usize);
    for &(_, n, _) in &added {
        sums.push(sums[sums.len() - 1] + n);
    }
    let map = |o: usize, past: bool| -> usize {
        let k = added.partition_point(|&(at, _, indent)| at < o || (at == o && indent && past));
        o + sums[k]
    };
    let tabstops = e
        .tabstops
        .iter()
        .map(|t| Tabstop {
            start: map(t.start, true),
            end: map(t.end, t.start == t.end),
            ..*t
        })
        .collect();
    Expansion {
        cursor: map(e.cursor, true),
        text,
        tabstops,
    }
}

/// The cursor: the lowest positive tabstop's offset, else `$0`, else the end of the text.
fn pick_cursor(tabs: &[Tabstop], end: usize) -> usize {
    tabs.iter()
        .filter(|t| t.n >= 1)
        .min_by_key(|t| t.n)
        .or_else(|| tabs.iter().find(|t| t.n == 0))
        .map_or(end, |t| t.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(body: &str) -> (String, usize) {
        let e = expand(body, &Env::default());
        (e.text, e.cursor)
    }

    #[test]
    fn final_tabstop_between_parens() {
        assert_eq!(ex("println!($0)"), ("println!()".to_string(), 9));
    }

    #[test]
    fn numbered_tabstop_with_default_renders_default_cursor_at_start() {
        // `${1:name}` → text "name", cursor at its START (byte 0).
        assert_eq!(ex("${1:name}"), ("name".to_string(), 0));
    }

    #[test]
    fn lowest_positive_tabstop_wins_over_zero() {
        // `if $1 {\n\t$0\n}` → cursor at `$1` (byte 3), not `$0`.
        let (text, cur) = ex("if $1 {\n\t$0\n}");
        assert_eq!(text, "if  {\n\t\n}");
        assert_eq!(cur, 3); // right after "if "
    }

    #[test]
    fn choice_uses_first_option() {
        assert_eq!(ex("${1|pub,pub(crate)|} fn"), ("pub fn".to_string(), 0));
    }

    #[test]
    fn escapes_are_literal() {
        assert_eq!(
            ex("cost: \\$5 \\} done"),
            ("cost: $5 } done".to_string(), 15)
        );
    }

    #[test]
    fn no_tabstop_places_cursor_at_end() {
        assert_eq!(ex("plain text"), ("plain text".to_string(), 10));
    }

    #[test]
    fn nested_default_flattens() {
        // `${1:${2:x}}` → text "x"; the lowest positive tabstop is $1 at offset 0.
        assert_eq!(ex("${1:${2:x}}"), ("x".to_string(), 0));
    }

    /// `(n, start, end, choice)` of every tabstop of `body`.
    fn tabs(body: &str) -> Vec<(u32, usize, usize, bool)> {
        expand(body, &Env::default())
            .tabstops
            .iter()
            .map(|t| (t.n, t.start, t.end, t.choice))
            .collect()
    }

    /// #1017: every tabstop's range in the text, in body order: a placeholder covers its default, a bare
    /// tabstop is empty, a choice covers its first option, an unknown variable its name, and a nested
    /// tabstop follows the placeholder holding it.
    #[test]
    fn tabstops_cover_what_they_render() {
        assert_eq!(
            tabs("f(${1:a}, ${2:bc})$0"),
            [(1, 2, 3, false), (2, 5, 7, false), (0, 8, 8, false)]
        );
        assert_eq!(
            tabs("${1|pub,x|} fn $2"),
            [(1, 0, 3, true), (2, 7, 7, false)]
        );
        assert_eq!(
            tabs("${1:a ${2:b} c}"),
            [(1, 0, 5, false), (2, 2, 3, false)]
        );
        assert_eq!(
            tabs("x $1 ${UNKNOWN}"),
            [(1, 2, 2, false), (2, 3, 10, false)]
        );
        // A mirror is a tabstop of its own number covering its copy of the placeholder.
        assert_eq!(tabs("${1:foo} $1"), [(1, 0, 3, false), (1, 4, 7, false)]);
        // A variable's value replaces its default, and the default's tabstops with it.
        let env = Env {
            line: "ln",
            ..Env::default()
        };
        let e = expand("${TM_CURRENT_LINE:${1:d}}$2", &env);
        assert_eq!((e.text.as_str(), e.tabstops.len()), ("ln", 1));
        assert!(tabs("plain").is_empty());
    }

    /// `depth` nested `${N:` (N = 1..=depth), then `x`, then the closing braces.
    fn nested(depth: usize) -> String {
        let open: String = (1..=depth).map(|n| format!("${{{n}:")).collect();
        format!("{open}x{}", "}".repeat(depth))
    }

    /// #1925: nesting up to `MAX_NESTING` expands every level; one level past it keeps that `${` and the
    /// rest of the innermost body as literal text, while the enclosing levels still expand.
    #[test]
    fn nesting_at_the_limit_expands_and_past_it_is_literal() {
        let at = expand(&nested(MAX_NESTING), &Env::default());
        assert_eq!(
            at,
            Expansion {
                text: "x".to_string(),
                cursor: 0,
                tabstops: (1..=MAX_NESTING as u32)
                    .map(|n| Tabstop {
                        n,
                        start: 0,
                        end: 1,
                        choice: false,
                        transform: false,
                    })
                    .collect(),
            }
        );

        let past = expand(&nested(MAX_NESTING + 1), &Env::default());
        let deepest = MAX_NESTING + 1;
        assert_eq!(past.text, format!("${{{deepest}:x}}"));
        assert_eq!(past.cursor, 0, "$1 still expands, at the start");

        // A variable's default nests the same way.
        let vars = format!(
            "{}x{}",
            "${V:".repeat(MAX_NESTING + 1),
            "}".repeat(MAX_NESTING + 1)
        );
        assert_eq!(expand(&vars, &Env::default()).text, "${V:x}");
    }

    /// #1925: a body nesting `${1:` 250,000 times parses on a small stack (no overflow) and renders the
    /// over-deep part as text (about 1 MB, under `MAX_EXPANSION`).
    #[test]
    fn very_deep_nesting_parses_on_a_small_stack() {
        let body = format!("{}x", "${1:".repeat(250_000));
        let text = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || expand(&body, &Env::default()).text)
            .expect("spawn")
            .join()
            .expect("no stack overflow");
        assert!(text.ends_with("${1:x"), "the over-deep part is literal");
        assert_eq!(text.len(), (250_000 - MAX_NESTING) * 4 + 1);
    }

    #[test]
    fn unresolved_variable_renders_default_or_empty() {
        assert_eq!(ex("$TM_FILENAME/x"), ("/x".to_string(), 2));
        assert_eq!(ex("${TM_SELECTED_TEXT:def}"), ("def".to_string(), 3));
    }

    /// #2359, nvim v0.13.0 (`vim.snippet.expand`): a bare tabstop renders the first placeholder of its
    /// number, before or after it (`${1:foo} $1` and `$1 ${1:foo}` are both `foo foo`, the cursor on the
    /// first); a choice fills its mirrors with the option it shows; with no placeholder, or an empty one, a
    /// mirror renders nothing; `$0` is never filled.
    #[test]
    fn a_bare_tabstop_mirrors_its_placeholder() {
        assert_eq!(ex("${1:foo} $1"), ("foo foo".to_string(), 0));
        assert_eq!(tabs("$1 ${1:foo}"), [(1, 0, 3, false), (1, 4, 7, false)]);
        assert_eq!(ex("a${1}b$1c${1:xy}"), ("axybxycxy".to_string(), 1));
        assert_eq!(
            tabs("${2:b} ${1|p,q|} $2 $1"),
            [
                (2, 0, 1, false),
                (1, 2, 3, true),
                (2, 4, 5, false),
                (1, 6, 7, false)
            ]
        );
        assert_eq!(ex("$1 $1 ${1:}."), ("  .".to_string(), 0));
        assert_eq!(ex("${0:end} $0"), ("end ".to_string(), 0));
        // The first placeholder of a number wins; a nested one counts once its placeholder is filled.
        assert_eq!(ex("${1:a} ${1:b} $1"), ("a b a".to_string(), 0));
        assert_eq!(ex("${1:x ${2:y}} $2"), ("x y y".to_string(), 0));
        // A placeholder holding its own mirror copies the first pass's text once: no recursion.
        assert_eq!(ex("${1:a$1}"), ("aa".to_string(), 0));
        // A transform is neither filled nor a fill.
        let e = expand("${1:v} ${1/v/w/}", &Env::default());
        assert_eq!(e.text, "v ");
        assert!(e.tabstops[1].transform && !e.tabstops[0].transform);
    }

    /// Mirrors count against [`MAX_EXPANSION`]: a body whose copies would pass it inserts its raw text.
    #[test]
    fn mirrors_past_the_cap_insert_the_raw_body() {
        let big = "x".repeat(MAX_EXPANSION / 2);
        let body = format!("${{1:{big}}}$1$1");
        let e = expand(&body, &Env::default());
        assert_eq!((e.text, e.tabstops.len()), (body, 0));
    }

    /// #2359, nvim v0.13.0 (`vim.snippet.expand('if x {\n\t$1\n}')` after `    foo`, with `A`): the later
    /// lines take the line's indent (`    \t`, `    }`), and with `'expandtab'` each Tab is `'shiftwidth'`
    /// spaces (`sw=2`: `      `); the cursor and the tabstops move with their text.
    #[test]
    fn indent_lays_the_later_lines_out_at_the_cursor_line() {
        let e = indent(expand("if x {\n\t$1\n}", &Env::default()), "    ", None);
        assert_eq!(e.text, "if x {\n    \t\n    }");
        assert_eq!(e.cursor, "if x {\n    \t".len());
        let e = indent(expand("if x {\n\t$1\n}", &Env::default()), "    ", Some(2));
        assert_eq!(e.text, "if x {\n      \n    }");
        assert_eq!(e.cursor, "if x {\n      ".len());
        // The first line's Tab is expanded too; no indent and no expandtab change nothing.
        let e = indent(expand("\t${1:a}\n$0", &Env::default()), "", Some(3));
        assert_eq!((e.text.as_str(), e.cursor), ("   a\n", 3));
        // A tabstop starting at an expanded Tab holds its spaces; one after it starts past them.
        let e = indent(expand("${1:\tx}$2", &Env::default()), "", Some(4));
        assert_eq!(e.text, "    x");
        let r: Vec<_> = e.tabstops.iter().map(|t| (t.n, t.start, t.end)).collect();
        assert_eq!(r, [(1, 0, 5), (2, 5, 5)]);
        let plain = expand("a\n\t${1:b}", &Env::default());
        assert_eq!(indent(plain.clone(), "", None), plain);
        // A tabstop at a line's start starts after the indent; a placeholder ending with the line break
        // ends before the next line's indent.
        let e = indent(expand("${1:a\n}${2:b}\n$3", &Env::default()), "\t", None);
        assert_eq!(e.text, "a\n\tb\n\t");
        let r: Vec<_> = e.tabstops.iter().map(|t| (t.n, t.start, t.end)).collect();
        assert_eq!(r, [(1, 0, 2), (2, 3, 4), (3, 6, 6)]);
    }

    /// An indent that would grow the text past [`MAX_EXPANSION`] leaves it as it is.
    #[test]
    fn indent_past_the_cap_leaves_the_text() {
        let e = expand(&"x\n".repeat(1000), &Env::default());
        let base = " ".repeat(MAX_EXPANSION / 999);
        assert_eq!(indent(e.clone(), &base, None), e);
    }

    fn ex_in(body: &str, env: &Env<'_>) -> (String, usize) {
        let e = expand(body, env);
        (e.text, e.cursor)
    }

    /// #785: a tabstop transform renders as its tabstop (nothing); none of its syntax reaches the text.
    #[test]
    fn tabstop_transform_is_dropped() {
        assert_eq!(ex("${1/(.*)/${1:/upcase}/}x"), ("x".to_string(), 0));
        assert_eq!(ex("a${2:b} ${2/b/c/g}!"), ("ab !".to_string(), 1));
        // Every format element form, escaped slashes in the regex and format, and the flags.
        let forms = r"${1/^(\w+)\/(.*)$/${1:+yes}${1:?a:b}${1:-no}${2:else}$1${1}\/\$/gim}z";
        assert_eq!(ex(forms), ("z".to_string(), 0));
        // A placeholder body holding a transform.
        assert_eq!(ex("${1:a${2/x/y/}b}"), ("ab".to_string(), 0));
    }

    /// #785: a variable transform renders the untransformed value (a JavaScript regex is not applied).
    #[test]
    fn variable_transform_renders_the_value() {
        let path = std::path::Path::new("/src/lib.rs");
        let env = Env {
            path: Some(path),
            ..Env::default()
        };
        assert_eq!(
            ex_in(r"mod ${TM_FILENAME/(.*)\..+$/$1/};", &env),
            ("mod lib.rs;".to_string(), 11)
        );
        // No file: the known variable is empty.
        assert_eq!(ex(r"<${TM_FILENAME/(.*)/$1/}>"), ("<>".to_string(), 2));
    }

    #[test]
    fn choice_escapes_and_first_option() {
        assert_eq!(ex(r"${1|a\,b,c|}"), ("a,b".to_string(), 0));
        assert_eq!(ex(r"${1|\|x\$\}\q,y|}"), (r"|x$}\q".to_string(), 0));
        assert_eq!(ex("${1|only|}"), ("only".to_string(), 0));
    }

    #[test]
    fn nested_placeholders_render_every_level() {
        assert_eq!(
            ex("f(${1:a, ${2:b, ${3:c}}})$0"),
            ("f(a, b, c)".to_string(), 2)
        );
        assert_eq!(ex(r"${1:x\}y} \$5"), ("x}y $5".to_string(), 0));
    }

    /// The spec's rule (and nvim's): an unknown variable without a default renders its name as a
    /// placeholder, numbered one past the highest tabstop so far; with a default it renders the default.
    #[test]
    fn unknown_variable_renders_its_name_as_a_placeholder() {
        assert_eq!(ex("x $UNKNOWN y"), ("x UNKNOWN y".to_string(), 2));
        assert_eq!(ex("${FOO_1} $0"), ("FOO_1 ".to_string(), 0));
        // `$3` is seen first, so the name is tabstop 4 and `$1` still wins.
        assert_eq!(ex("$3 $NAME $1."), (" NAME .".to_string(), 6));
        // A later `$5` is higher than the name's tabstop 1.
        assert_eq!(ex("$NAME $5"), ("NAME ".to_string(), 0));
        assert_eq!(ex("${CLIPBOARD:paste}!"), ("paste!".to_string(), 6));
        assert_eq!(ex("${UNK/a/b/}"), ("UNK".to_string(), 0));
    }

    #[test]
    fn known_variables_read_the_env() {
        let path = std::path::Path::new("/home/u/proj/main.rs");
        let env = Env {
            path: Some(path),
            line: "let x = ",
            line_index: 41,
            word: "foo",
        };
        let r = |name| env.resolve(name);
        assert_eq!(r("TM_FILENAME").as_deref(), Some("main.rs"));
        assert_eq!(r("TM_FILENAME_BASE").as_deref(), Some("main"));
        assert_eq!(r("TM_DIRECTORY").as_deref(), Some("/home/u/proj"));
        assert_eq!(r("TM_FILEPATH").as_deref(), Some("/home/u/proj/main.rs"));
        assert_eq!(r("TM_LINE_INDEX").as_deref(), Some("41"));
        assert_eq!(r("TM_LINE_NUMBER").as_deref(), Some("42"));
        assert_eq!(r("TM_CURRENT_LINE").as_deref(), Some("let x = "));
        assert_eq!(r("TM_CURRENT_WORD").as_deref(), Some("foo"));
        assert_eq!(r("TM_SELECTED_TEXT").as_deref(), Some(""));
        assert_eq!(r("CURRENT_YEAR"), None);
        // A non-empty value replaces the default; an empty one keeps it.
        assert_eq!(
            ex_in("${TM_FILENAME:x} ${TM_SELECTED_TEXT:sel}", &env),
            ("main.rs sel".to_string(), 11)
        );
        assert_eq!(ex_in("$TM_LINE_NUMBER", &env), ("42".to_string(), 2));
    }

    /// Text that is not a construct renders literally from its `$`.
    #[test]
    fn malformed_constructs_render_literally() {
        for body in [
            "${}",
            "${-}",
            "${1x}",
            "${1|a,b}",
            "${1|a}b|}",
            "${1/a}",
            "${1/a/b}",
            "${1/a/b/q}",
            "${V/a}",
            "${V!}",
            "$",
            "$é",
            "${1|a\\",
        ] {
            assert_eq!(ex(body).0, body, "{body:?}");
        }
        // A literal `$` before a real construct does not disturb it.
        assert_eq!(ex("${1/a} $2 ok"), ("${1/a}  ok".to_string(), 7));
        // An unterminated placeholder runs to the end, as before.
        assert_eq!(ex("${1:abc"), ("abc".to_string(), 0));
    }

    /// Bodies built to make a backtracking parser rescan: each must finish (the scans a failure retries
    /// stop at the next `/`, `$` or `}`) and give the literal text back.
    #[test]
    fn failing_constructs_do_not_rescan_the_body() {
        let started = thread_cpu();
        for unit in ["${1/", "${A/", "${1|a", "${1/${1/"] {
            let body = unit.repeat(20_000);
            assert_eq!(ex(&body).0, body, "{unit:?}");
        }
        let body = format!("${{1/${{1/{}", "a".repeat(200_000));
        assert_eq!(ex(&body).0, body);
        // Unknown variables, each numbered one past the highest tabstop so far: O(1) each, not a rescan of
        // the tabstops (#785 review: 200k of them took 4 s in release when each scanned).
        let (text, cursor) = ex(&"$U".repeat(200_000));
        assert_eq!((text.len(), cursor), (200_000, 0));
        // Linear work is milliseconds even unoptimized; a quadratic pass is tens of seconds.
        let cost = thread_cpu() - started;
        assert!(cost < std::time::Duration::from_secs(5), "{cost:?} CPU");
    }

    /// This thread's CPU time (immune to a loaded machine, unlike wall time).
    fn thread_cpu() -> std::time::Duration {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid, writable timespec.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
        let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
        let nanos = u32::try_from(ts.tv_nsec).unwrap_or(0);
        std::time::Duration::new(secs, nanos)
    }

    /// A body expanding past `MAX_EXPANSION` (a line variable repeated over a long line) inserts its raw
    /// text; one just inside the cap expands.
    #[test]
    fn expansion_past_the_cap_inserts_the_raw_body() {
        let line = "x".repeat(64 * 1024);
        let env = Env {
            line: &line,
            ..Env::default()
        };
        let over = "$TM_CURRENT_LINE".repeat(MAX_EXPANSION / line.len() + 1);
        assert_eq!(expand(&over, &env).text, over);
        assert_eq!(expand(&over, &env).cursor, over.len());
        assert!(
            expand(&over, &env).tabstops.is_empty(),
            "the raw body has no tabstops"
        );
        let within = "$TM_CURRENT_LINE".repeat(MAX_EXPANSION / line.len());
        assert_eq!(expand(&within, &env).text.len(), MAX_EXPANSION);
    }

    proptest::proptest! {
        #![proptest_config(crate::test_cases(512))]

        /// Any body over the grammar's alphabet expands without panicking, the cursor lands on a char
        /// boundary inside the text, and no transform syntax leaks: besides what the tabstops of a
        /// mirrored number hold, the text holds no more `/` than the body.
        #[test]
        fn expand_never_panics_and_the_cursor_is_in_range(
            body in "[${}:|,/\\\\a1_ ]{0,48}",
        ) {
            let e = expand(&body, &Env::default());
            proptest::prop_assert!(e.cursor <= e.text.len());
            proptest::prop_assert!(e.text.is_char_boundary(e.cursor));
            let copied: usize = e
                .tabstops
                .iter()
                .filter(|t| e.tabstops.iter().filter(|u| u.n == t.n).count() > 1)
                .map(|t| e.text[t.start..t.end].matches('/').count())
                .sum();
            proptest::prop_assert!(e.text.matches('/').count() <= body.matches('/').count() + copied);
            for t in &e.tabstops {
                proptest::prop_assert!(t.start <= t.end && t.end <= e.text.len());
                proptest::prop_assert!(e.text.is_char_boundary(t.start) && e.text.is_char_boundary(t.end));
            }
        }

        /// The indented text keeps every tabstop and the cursor on char boundaries over the same text: each
        /// range holds what it held, with the indent and the Tab spaces added inside it.
        #[test]
        fn indent_keeps_the_ranges_on_their_text(
            body in "[${}:\n\ta1 ]{0,40}",
            base in "[ \t]{0,4}",
            spaces in proptest::option::of(1usize..5),
        ) {
            let e = expand(&body, &Env::default());
            let i = indent(e.clone(), &base, spaces);
            let flat = |s: &str| s.replace(['\t', ' '], "");
            proptest::prop_assert_eq!(flat(&i.text), flat(&e.text));
            proptest::prop_assert!(i.cursor <= i.text.len() && i.text.is_char_boundary(i.cursor));
            for (t, u) in e.tabstops.iter().zip(&i.tabstops) {
                proptest::prop_assert!(u.start <= u.end && u.end <= i.text.len());
                proptest::prop_assert_eq!(flat(&i.text[u.start..u.end]), flat(&e.text[t.start..t.end]));
            }
        }

        /// A well-formed transform renders exactly what the same body renders with the bare tabstop.
        #[test]
        fn a_transform_renders_like_its_bare_tabstop(
            pre in "[a-z ]{0,8}",
            post in "[a-z ]{0,8}",
            regex in "[a-z.*()^$]{0,8}",
            format in "[a-z]{0,6}",
        ) {
            let with = format!("{pre}${{1/{regex}/{format}${{1:/upcase}}/g}}{post}");
            let bare = format!("{pre}${{1}}{post}");
            let (with, bare) = (expand(&with, &Env::default()), expand(&bare, &Env::default()));
            proptest::prop_assert_eq!((&with.text, with.cursor), (&bare.text, bare.cursor));
            let range = |e: &Expansion| e.tabstops.iter().map(|t| (t.n, t.start, t.end)).collect::<Vec<_>>();
            proptest::prop_assert_eq!(range(&with), range(&bare));
        }
    }
}
