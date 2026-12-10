//! Stable error codes (D-082, RFC-0041): the code an error or warning on the message line carries.
//!
//! A code is the Vim number where nvim v0.12.7 gives one for the condition (`E486`, `W10`), else a dotted
//! ruse name `<area>.<name>` (`config.unknown_key`). It is pure data: a spelling checked when the constant
//! is built, never a message text. Each crate declares the codes it emits in one table: this module holds
//! the type and the core's codes; the TUI's `codes` module holds the rest, so a name only the TUI emits
//! (`lsp.*`) never enters the core. A code is never reused for another condition; until a plugin API
//! exists one may be removed, and a Vim number corrected by a parity fix.
//!
//! Vim's internal-error numbers (`E315` family) are never used: that condition in ruse is a panic.

/// A stable error or warning code: `E<n>`, `W<n>` or `<area>.<name>`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ErrorCode(&'static str);

impl ErrorCode {
    /// The code spelled `s`. Panics (at compile time, in a `const`) unless `s` is `E<n>` or `W<n>` (1 to 4
    /// digits, no leading zero) or `<area>.<name>`: a lowercase ASCII area, one dot, and a snake_case name.
    #[must_use]
    pub const fn new(s: &'static str) -> ErrorCode {
        assert!(
            valid(s.as_bytes()),
            "an error code is E<n>, W<n> or <area>.<name>"
        );
        ErrorCode(s)
    }

    /// The code as spelled (`"E486"`, `"config.unknown_key"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// The number of an `E<n>` or `W<n>` code (`Some(486)` for `E486`, `Some(10)` for `W10`); `None` for a
    /// ruse name.
    #[must_use]
    pub fn vim_number(self) -> Option<u16> {
        match self.0.as_bytes().first() {
            Some(b'E' | b'W') => self.0[1..].parse().ok(),
            _ => None,
        }
    }

    /// The code is a Vim error number (`E<n>`), what nvim's `v:errmsg` starts with.
    #[must_use]
    pub fn is_vim_error(self) -> bool {
        self.0.starts_with('E')
    }

    /// The order tables are kept in: `E` numbers, then `W` numbers, each by number, then ruse names.
    #[must_use]
    pub fn sort_key(self) -> (u8, u16, &'static str) {
        let class = match self.0.as_bytes().first() {
            Some(b'E') => 0,
            Some(b'W') => 1,
            _ => 2,
        };
        (class, self.vim_number().unwrap_or(0), self.0)
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

const fn valid(s: &[u8]) -> bool {
    if s.is_empty() {
        return false;
    }
    if s[0] == b'E' || s[0] == b'W' {
        let n = s.len() - 1;
        if n == 0 || n > 4 || s[1] == b'0' {
            return false;
        }
        let mut i = 1;
        while i < s.len() {
            if !s[i].is_ascii_digit() {
                return false;
            }
            i += 1;
        }
        return true;
    }
    // `<area>.<name>`: area `[a-z]+`, name `[a-z][a-z0-9_]*`, not ending in `_`.
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_lowercase() {
        i += 1;
    }
    if i == 0 || i + 1 >= s.len() || s[i] != b'.' {
        return false;
    }
    i += 1;
    if !s[i].is_ascii_lowercase() || s[s.len() - 1] == b'_' {
        return false;
    }
    while i < s.len() {
        if !(s[i].is_ascii_lowercase() || s[i].is_ascii_digit() || s[i] == b'_') {
            return false;
        }
        i += 1;
    }
    true
}

/// What a code is about: a closed list (RFC-0041 § Reference). A ruse name's prefix is its area.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Area {
    Pattern,
    Expr,
    Cmdline,
    Search,
    File,
    Buffer,
    Window,
    Option,
    Register,
    Fold,
    Mark,
    Shell,
    Terminal,
    Config,
    Lsp,
    Journal,
    Trace,
    Remote,
}

impl Area {
    /// The area as a ruse name's prefix spells it (`config`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Area::Pattern => "pattern",
            Area::Expr => "expr",
            Area::Cmdline => "cmdline",
            Area::Search => "search",
            Area::File => "file",
            Area::Buffer => "buffer",
            Area::Window => "window",
            Area::Option => "option",
            Area::Register => "register",
            Area::Fold => "fold",
            Area::Mark => "mark",
            Area::Shell => "shell",
            Area::Terminal => "terminal",
            Area::Config => "config",
            Area::Lsp => "lsp",
            Area::Journal => "journal",
            Area::Trace => "trace",
            Area::Remote => "remote",
        }
    }
}

/// One row of a crate's code table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Row {
    pub code: ErrorCode,
    pub area: Area,
}

/// The row of `table` whose code is spelled `s`.
#[must_use]
pub fn find(table: &[Row], s: &str) -> Option<ErrorCode> {
    table.iter().find(|r| r.code.as_str() == s).map(|r| r.code)
}

/// Declare each code as a constant and list them all, with their areas, in `TABLE`.
macro_rules! codes {
    ($($name:ident $area:ident,)*) => {
        $(
            #[doc = concat!("`", stringify!($name), "`")]
            pub const $name: ErrorCode = ErrorCode::new(stringify!($name));
        )*
        /// The codes the core emits, sorted by [`ErrorCode::sort_key`].
        pub const TABLE: &[Row] = &[$(Row { code: $name, area: Area::$area }),*];
    };
}

codes! {
    E15 Expr,
    E19 Mark,
    E21 Buffer,
    E51 Pattern,
    E53 Pattern,
    E54 Pattern,
    E55 Pattern,
    E66 Pattern,
    E67 Pattern,
    E69 Pattern,
    E70 Pattern,
    E110 Expr,
    E114 Expr,
    E115 Expr,
    E117 Expr,
    E121 Expr,
    E488 Cmdline,
    E524 Option,
    E525 Option,
    E537 Option,
    E539 Option,
    E554 Pattern,
    E662 Mark,
    E663 Mark,
    E664 Mark,
    E678 Pattern,
    E804 Expr,
    E864 Pattern,
    E865 Pattern,
    E866 Pattern,
    E867 Pattern,
    E869 Pattern,
    E871 Pattern,
    E873 Pattern,
    E877 Pattern,
    E888 Pattern,
    E944 Pattern,
    E1169 Expr,
    E1281 Pattern,
    E1541 Pattern,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_are_checked() {
        for ok in [
            "E1",
            "E486",
            "E1541",
            "W10",
            "config.unknown_key",
            "lsp.spawn_failed",
            "a.b2",
        ] {
            assert!(valid(ok.as_bytes()), "{ok}");
        }
        for bad in [
            "",
            "E",
            "E0",
            "E01",
            "E12345",
            "E12x",
            "e486",
            "W",
            "config",
            "config.",
            ".x",
            "Config.x",
            "config.Unknown",
            "config.x_",
            "config.1x",
            "a.b.c",
            "lsp-x.y",
        ] {
            assert!(!valid(bad.as_bytes()), "{bad}");
        }
    }

    #[test]
    fn numbers_and_order() {
        assert_eq!(ErrorCode::new("E486").vim_number(), Some(486));
        assert_eq!(ErrorCode::new("W10").vim_number(), Some(10));
        assert_eq!(ErrorCode::new("config.migrated").vim_number(), None);
        assert!(E15.is_vim_error() && !ErrorCode::new("W10").is_vim_error());
        assert!(!ErrorCode::new("expr.overflow").is_vim_error());
        assert!(E15.sort_key() < E1541.sort_key());
        assert!(E1541.sort_key() < ErrorCode::new("W10").sort_key());
        assert!(ErrorCode::new("W12").sort_key() < ErrorCode::new("config.migrated").sort_key());
        assert_eq!(E21.to_string(), "E21");
    }

    /// The core's table is sorted, so duplicate-free; the TUI checks the union of both tables.
    #[test]
    fn the_table_is_sorted() {
        assert!(TABLE
            .windows(2)
            .all(|w| w[0].code.sort_key() < w[1].code.sort_key()));
        assert_eq!(find(TABLE, "E54"), Some(E54));
        assert_eq!(find(TABLE, "E486"), None);
    }
}
