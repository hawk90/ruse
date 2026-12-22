//! The TUI's error codes (D-082, RFC-0041): every `E<n>`/`W<n>` a TUI message starts with that the core
//! does not emit, and the six `config.*` names (`docs/design/config-model.md`). The type and the core's
//! codes live in `ruse_core::code`; a code is in one table only, and the union is checked here.
//!
//! [`of_message`] is the one place a message's text is read for its code (`Msg::new`), until each error
//! site names its code (RFC-0041 slice 4).

use ruse_core::code::{self, Area, ErrorCode, Row};

macro_rules! spelling {
    ($name:ident) => {
        stringify!($name)
    };
    ($name:ident $s:literal) => {
        $s
    };
}

/// Declare each code as a constant and list them all, with their areas, in `TABLE`.
macro_rules! codes {
    ($($name:ident $(= $s:literal)? $area:ident,)*) => {
        $(pub(crate) const $name: ErrorCode = ErrorCode::new(spelling!($name $($s)?));)*
        /// The codes only the TUI emits, sorted by [`ErrorCode::sort_key`].
        pub(crate) const TABLE: &[Row] = &[$(Row { code: $name, area: Area::$area }),*];
    };
}

codes! {
    E13 File,
    E16 Cmdline,
    E17 File,
    E20 Mark,
    E23 Buffer,
    E29 Register,
    E30 Cmdline,
    E32 File,
    E33 Search,
    E34 Cmdline,
    E35 Search,
    E36 Window,
    E37 File,
    E45 File,
    E49 Option,
    E86 Buffer,
    E89 File,
    E91 Shell,
    E99 Buffer,
    E134 Cmdline,
    E139 File,
    E140 File,
    E141 File,
    E142 File,
    E144 Cmdline,
    E146 Search,
    E147 Cmdline,
    E162 File,
    E172 Cmdline,
    E186 File,
    E187 File,
    E191 Mark,
    E192 Cmdline,
    E194 Cmdline,
    E211 File,
    E212 File,
    E303 Journal,
    E325 Journal,
    E344 File,
    E345 File,
    E348 Search,
    E349 Search,
    E350 Fold,
    E351 Fold,
    E352 Fold,
    E353 Register,
    E384 Search,
    E385 Search,
    E387 Search,
    E389 Search,
    E444 Window,
    E445 Window,
    E471 Cmdline,
    E474 Cmdline,
    E475 Cmdline,
    E476 Cmdline,
    E477 Cmdline,
    E481 Cmdline,
    E482 Shell,
    E484 File,
    E485 Shell,
    E486 Search,
    E487 Option,
    E490 Fold,
    E492 Cmdline,
    E499 Cmdline,
    E502 File,
    E505 File,
    E509 File,
    E510 File,
    E513 File,
    E514 File,
    E518 Option,
    E521 Option,
    E589 Option,
    E595 Option,
    E654 Search,
    E667 File,
    E748 Register,
    E749 Buffer,
    E764 Option,
    E870 Pattern,
    E939 Cmdline,
    E1240 Buffer,
    E1511 Option,
    E1512 Option,
    E1577 Option,
    E5800 Lsp,
    E5801 Lsp,
    E5802 Lsp,
    E5803 Lsp,
    E5804 Lsp,
    E5805 Lsp,
    E5806 Lsp,
    W10 File,
    W11 File,
    W12 File,
    CONFIG_INVALID_VALUE = "config.invalid_value" Config,
    CONFIG_LAYER_QUARANTINED = "config.layer_quarantined" Config,
    CONFIG_LOCKED_KEY_IGNORED = "config.locked_key_ignored" Config,
    CONFIG_MIGRATED = "config.migrated" Config,
    CONFIG_UNKNOWN_KEY = "config.unknown_key" Config,
    CONFIG_WORKSPACE_INERT = "config.workspace_inert" Config,
    LSP_EDIT_REFUSED = "lsp.edit_refused" Lsp,
    LSP_EDIT_STALE = "lsp.edit_stale" Lsp,
    LSP_FRAME_ERROR = "lsp.frame_error" Lsp,
    LSP_REQUEST_FAILED = "lsp.request_failed" Lsp,
    LSP_REQUEST_TIMEOUT = "lsp.request_timeout" Lsp,
    LSP_SERVER_CRASHED = "lsp.server_crashed" Lsp,
    LSP_SERVER_DISABLED = "lsp.server_disabled" Lsp,
    LSP_SPAWN_FAILED = "lsp.spawn_failed" Lsp,
}

/// The code spelled `s`, from either table.
pub(crate) fn find(s: &str) -> Option<ErrorCode> {
    code::find(code::TABLE, s).or_else(|| code::find(TABLE, s))
}

/// The code a message's text starts with (`E486: Pattern not found: x` is `E486`, `W10: …` is `W10`),
/// `None` when it starts with none. A number in neither table fails a `debug_assert!`: every number a
/// message is given with is in a table.
pub(crate) fn of_message(text: &str) -> Option<ErrorCode> {
    let b = text.as_bytes();
    if !matches!(b.first(), Some(b'E' | b'W')) {
        return None;
    }
    let n = b[1..].iter().take_while(|c| c.is_ascii_digit()).count();
    if n == 0 || b.get(1 + n) != Some(&b':') {
        return None;
    }
    let spelled = &text[..=n];
    let found = find(spelled);
    debug_assert!(found.is_some(), "{spelled} is in no error-code table");
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One set: each table sorted, no code in both, and a ruse name's prefix is its area (RFC-0041).
    #[test]
    fn the_tables_are_one_sorted_set() {
        for t in [code::TABLE, TABLE] {
            assert!(t
                .windows(2)
                .all(|w| w[0].code.sort_key() < w[1].code.sort_key()));
        }
        let mut all: Vec<Row> = code::TABLE.iter().chain(TABLE).copied().collect();
        all.sort_by_key(|r| r.code.sort_key());
        assert!(all.windows(2).all(|w| w[0].code != w[1].code));
        for r in &all {
            if r.code.vim_number().is_none() {
                let (area, _) = r.code.as_str().split_once('.').unwrap_or_default();
                assert_eq!(area, r.area.as_str(), "{}", r.code);
            }
        }
        let count = |p: char| {
            all.iter()
                .filter(|r| r.code.as_str().starts_with(p))
                .count()
        };
        assert_eq!(
            (count('E'), count('W'), count('c'), count('l')),
            (134, 3, 6, 8)
        );
    }

    #[test]
    fn a_message_gives_its_leading_code() {
        assert_eq!(of_message("E486: Pattern not found: x"), Some(E486));
        assert_eq!(of_message("E54: Unmatched \\("), Some(code::E54));
        assert_eq!(
            of_message("W10: Warning: Changing a readonly file"),
            Some(W10)
        );
        assert_eq!(of_message("E: bad pattern"), None);
        assert_eq!(of_message("E12x: not a code"), None);
        assert_eq!(of_message("E12 no colon"), None);
        assert_eq!(of_message("Every: thing else"), None);
        assert_eq!(of_message(""), None);
        assert_eq!(find("config.unknown_key"), Some(CONFIG_UNKNOWN_KEY));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "E9999 is in no error-code table")]
    fn an_unknown_number_fails_in_debug() {
        let _ = of_message("E9999: never given");
    }
}
