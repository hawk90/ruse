//! Options whose value is one key (`'wildchar'`, `'wildcharm'`; #613, RFC-0032 slice 1): nvim stores the
//! key as a number, a char's code or a negative code for a special key, takes it as a number or a key
//! name, and shows it as a key name. nvim v0.12.6 `string_to_key`, `did_set_wildchar` and
//! `wc_use_keyname` (`option.c`), probed with `--clean`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// nvim's `TERMCAP2KEY(a, b)`: the negative code of a special key.
const fn termcap(a: u8, b: u8) -> i64 {
    -((a as i64) + ((b as i64) << 8))
}

/// `<Nul>` (`K_ZERO`), what `<C-@>` and `^@` give.
const K_ZERO: i64 = termcap(255, b'X');
/// `<kEnter>`, refused like `<CR>`.
const K_KENTER: i64 = termcap(b'K', b'A');

/// The special keys ruse reads from the terminal, by nvim's name and code.
const SPECIAL: &[(&str, i64)] = &[
    ("S-Tab", termcap(b'k', b'B')),
    ("BS", termcap(b'k', b'b')),
    ("Del", termcap(b'k', b'D')),
    ("Insert", termcap(b'k', b'I')),
    ("Home", termcap(b'k', b'h')),
    ("End", termcap(b'@', b'7')),
    ("PageUp", termcap(b'k', b'P')),
    ("PageDown", termcap(b'k', b'N')),
    ("Up", termcap(b'k', b'u')),
    ("Down", termcap(b'k', b'd')),
    ("Left", termcap(b'k', b'l')),
    ("Right", termcap(b'k', b'r')),
    ("F1", termcap(b'k', b'1')),
    ("F2", termcap(b'k', b'2')),
    ("F3", termcap(b'k', b'3')),
    ("F4", termcap(b'k', b'4')),
    ("F5", termcap(b'k', b'5')),
    ("F6", termcap(b'k', b'6')),
    ("F7", termcap(b'k', b'7')),
    ("F8", termcap(b'k', b'8')),
    ("F9", termcap(b'k', b'9')),
    ("F10", termcap(b'k', b';')),
    ("F11", termcap(b'F', b'1')),
    ("F12", termcap(b'F', b'2')),
    ("Nul", K_ZERO),
];

/// The plain chars nvim names (`find_special_key_in_table`), shown as `<Name>`.
const NAMED: &[(&str, i64)] = &[
    ("Tab", 9),
    ("NL", 10),
    ("CR", 13),
    ("Esc", 27),
    ("Space", 32),
    ("lt", 60),
    ("Bslash", 92),
    ("Bar", 124),
];

/// Other names nvim takes for the same keys.
const ALIASES: &[(&str, i64)] = &[
    ("Return", 13),
    ("Enter", 13),
    ("NewLine", 10),
    ("LineFeed", 10),
    ("LF", 10),
];

/// Why a key value is refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyValueError {
    /// `E474: Invalid argument`: an unknown key name, or a key that cannot be the wildchar.
    Invalid,
    /// `E521: Number required after =`: neither a key nor a number.
    Number,
}

/// The code of a `:set wc=` value as nvim reads it: `<Name>` or `^x` or one non-digit char is a key, a
/// number is itself. `None` when the value is not of the key form (the caller reads a number).
///
/// # Errors
/// [`KeyValueError::Invalid`] for a key name nvim does not know.
pub fn parse_key(arg: &str) -> Result<Option<i64>, KeyValueError> {
    let mut chars = arg.chars();
    let Some(first) = chars.next() else {
        return Ok(None);
    };
    let rest = chars.as_str();
    let key = match first {
        '<' if !rest.is_empty() => name_code(rest).ok_or(KeyValueError::Invalid)?,
        '^' if !rest.is_empty() => {
            let c = rest.chars().next().expect("not empty");
            if !c.is_ascii() {
                return Err(KeyValueError::Invalid);
            }
            match (c.to_ascii_uppercase() as u8) ^ 0x40 {
                0 => K_ZERO,
                k => i64::from(k),
            }
        }
        c if rest.is_empty() && !c.is_ascii_digit() && c.is_ascii() => i64::from(c as u8),
        _ => return Ok(None),
    };
    Ok(Some(key))
}

/// The code of the key named in `rest` (the text after `<`, up to its `>`), as nvim's `find_key_len`.
fn name_code(rest: &str) -> Option<i64> {
    let name = &rest[..rest.find('>')?];
    let find = |table: &[(&str, i64)]| {
        table
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|&(_, k)| k)
    };
    if let Some(k) = find(SPECIAL)
        .or_else(|| find(NAMED))
        .or_else(|| find(ALIASES))
    {
        return Some(k);
    }
    if let Some(n) = name
        .strip_prefix("Char-")
        .or_else(|| name.strip_prefix("char-"))
    {
        return n.parse::<i64>().ok().filter(|&n| n > 0);
    }
    let c = name
        .strip_prefix("C-")
        .or_else(|| name.strip_prefix("c-"))?;
    let mut cs = c.chars();
    let c = cs.next()?;
    if cs.next().is_some() || !c.is_ascii() {
        return None;
    }
    match c.to_ascii_uppercase() {
        '@' => Some(K_ZERO),
        '?' => Some(127),
        c @ ('A'..='Z' | '[' | '\\' | ']' | '^' | '_') => Some(i64::from(c as u8 ^ 0x40)),
        _ => None,
    }
}

/// Whether `code` may be the wildchar: nvim's `did_set_wildchar` refuses the keys that end or abandon
/// the line (`CTRL-C`, `<NL>`, `<CR>`, `<kEnter>`).
#[must_use]
pub fn wildchar_allowed(code: i64) -> bool {
    !matches!(code, 3 | 10 | 13) && code != K_KENTER
}

/// How `:set wc?` shows `code`: a named or special key as `<Name>`, a control char as `^X`, another
/// char as itself up to `~`, a code above as `<xx>` in hex, and 0 as `0` (nvim's `wc_use_keyname`).
#[must_use]
pub fn show_key(code: i64) -> String {
    if let Some((n, _)) = SPECIAL.iter().chain(NAMED).find(|(_, k)| *k == code) {
        return format!("<{n}>");
    }
    match code {
        0 => "0".into(),
        1..=31 => format!("^{}", char::from(u8::try_from(code + 64).expect("ASCII"))),
        127 => "^?".into(),
        32..=126 => char::from(u8::try_from(code).expect("ASCII")).to_string(),
        155 => "<CSI>".into(),
        128..=255 => format!("<{code:02x}>"),
        256.. => format!("<{code:04x}>"),
        _ => code.to_string(),
    }
}

/// The code nvim gives the key `key`, when ruse reads that key from the terminal: a typed char its code,
/// a control chord its control char, a special key its negative code. `None` for a key with no code
/// here (an Alt chord, a key nvim names with a modifier).
#[must_use]
pub fn key_code(key: KeyEvent) -> Option<i64> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    if key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    let special = |name: &str| SPECIAL.iter().find(|(n, _)| *n == name).map(|&(_, k)| k);
    match key.code {
        KeyCode::Char(c) if ctrl => name_code(&format!("C-{c}>")),
        KeyCode::Char(c) => Some(i64::from(u32::from(c))),
        KeyCode::Tab if shift => special("S-Tab"),
        KeyCode::BackTab => special("S-Tab"),
        _ if ctrl || shift => None,
        KeyCode::Tab => Some(9),
        KeyCode::Esc => Some(27),
        KeyCode::Enter => Some(13),
        KeyCode::Backspace => special("BS"),
        KeyCode::Delete => special("Del"),
        KeyCode::Insert => special("Insert"),
        KeyCode::Home => special("Home"),
        KeyCode::End => special("End"),
        KeyCode::PageUp => special("PageUp"),
        KeyCode::PageDown => special("PageDown"),
        KeyCode::Up => special("Up"),
        KeyCode::Down => special("Down"),
        KeyCode::Left => special("Left"),
        KeyCode::Right => special("Right"),
        KeyCode::F(n @ 1..=12) => special(&format!("F{n}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// nvim v0.12.6 `:set wc=…` then `&wc` and `:set wc?`, probed with `--clean`.
    #[test]
    fn values_and_names_match_nvim() {
        for (arg, code, shown) in [
            ("<C-z>", 26, "^Z"),
            ("<c-z>", 26, "^Z"),
            ("^Z", 26, "^Z"),
            ("^a", 1, "^A"),
            ("^[", 27, "<Esc>"),
            ("^?", 127, "^?"),
            ("^1", 113, "q"),
            ("x", 120, "x"),
            ("<Esc>", 27, "<Esc>"),
            ("<C-[>", 27, "<Esc>"),
            ("<tab>", 9, "<Tab>"),
            ("<C-I>", 9, "<Tab>"),
            ("<S-Tab>", -17003, "<S-Tab>"),
            ("<F2>", -12907, "<F2>"),
            ("<F10>", -15211, "<F10>"),
            ("<F12>", -12870, "<F12>"),
            ("<Home>", -26731, "<Home>"),
            ("<End>", -14144, "<End>"),
            ("<Up>", -30059, "<Up>"),
            ("<Left>", -27755, "<Left>"),
            ("<BS>", -25195, "<BS>"),
            ("<Del>", -17515, "<Del>"),
            ("<C-@>", -22783, "<Nul>"),
            ("^@", -22783, "<Nul>"),
            ("<Space>", 32, "<Space>"),
            ("<lt>", 60, "<lt>"),
            ("<Bar>", 124, "<Bar>"),
            ("<Char-65>", 65, "A"),
        ] {
            assert_eq!(parse_key(arg), Ok(Some(code)), "{arg}");
            assert_eq!(show_key(code), shown, "{arg}");
        }
        for (code, shown) in [
            (0, "0"),
            (8, "^H"),
            (128, "<80>"),
            (160, "<a0>"),
            (255, "<ff>"),
            (300, "<012c>"),
            (8232, "<2028>"),
        ] {
            assert_eq!(show_key(code), shown, "{code}");
        }
    }

    #[test]
    fn refusals_match_nvim() {
        for bad in ["<x>", "<C-z", "<C-S-x>", "<C-Tab>"] {
            assert_eq!(parse_key(bad), Err(KeyValueError::Invalid), "{bad}");
        }
        for number in ["9", "-1", "foo", "ab", "é"] {
            assert_eq!(parse_key(number), Ok(None), "{number}");
        }
        for code in [3, 10, 13] {
            assert!(!wildchar_allowed(code));
        }
        assert_eq!(parse_key("<CR>"), Ok(Some(13)));
        assert_eq!(parse_key("<C-c>"), Ok(Some(3)));
        assert!(wildchar_allowed(26) && wildchar_allowed(-1) && wildchar_allowed(0));
    }

    #[test]
    fn terminal_keys_have_nvim_codes() {
        let k = |code, mods| KeyEvent::new(code, mods);
        assert_eq!(key_code(k(KeyCode::Tab, KeyModifiers::NONE)), Some(9));
        assert_eq!(
            key_code(k(KeyCode::Char('i'), KeyModifiers::CONTROL)),
            Some(9)
        );
        assert_eq!(
            key_code(k(KeyCode::Char('z'), KeyModifiers::CONTROL)),
            Some(26)
        );
        assert_eq!(
            key_code(k(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(-17003)
        );
        assert_eq!(
            key_code(k(KeyCode::Char('x'), KeyModifiers::NONE)),
            Some(120)
        );
        assert_eq!(key_code(k(KeyCode::F(2), KeyModifiers::NONE)), Some(-12907));
        assert_eq!(key_code(k(KeyCode::Char('x'), KeyModifiers::ALT)), None);
    }
}
