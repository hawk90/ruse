//! Ex command lookup over nvim's whole command table (RFC-0033 R2, D-074): nvim's `find_ex_command`, run over
//! [`EX_TABLE`] (generated from the pinned `ex_cmds.lua`, `ex_table.rs`).
//!
//! The rule, as in `ex_docmd.c` (v0.12.6):
//! 1. `one_letter_cmd`: `k` not followed by `ee` is `:k` (`:ka` is `:k a`); `s` followed by `c`, `g`, `i`, `I`
//!    or `r` is `:substitute` with its flags, except `:sc[riptnames]`, `:scs[cope]`, `:sre[wind]`,
//!    `:sim[alt]`, `:sig[n]` and `:sil[ent]`.
//! 2. Otherwise the word is the run of letters. `d` + `l`/`p` where the rest spells a prefix of `delete` is
//!    `:delete` with the list/print flag (`:dl`, `:dell`, `:dp`), so the last letter is not part of the name.
//!    `:def` is forced unknown.
//! 3. A lowercase word starts at the first command sharing its first one or two letters and takes the FIRST
//!    name it is a prefix of, so each command's shortest abbreviation follows from the table order. An
//!    uppercase word starts at `:Next`, the only built-in with an uppercase letter.
//!
//! Which of these commands ruse implements is `ex_cmd`'s business; this module only answers "which nvim
//! command is this word".

use crate::input::ex::table::EX_TABLE;

/// One row of nvim's Ex command table.
#[derive(Debug)]
pub(crate) struct ExDef {
    /// The full command name (`substitute`, `!`, `Next`).
    pub(crate) name: &'static str,
    /// The shortest abbreviation nvim accepts (`fullcommand()`); a symbol command's is 1. Lookup does not
    /// need it (the table order decides); the tests check the order reproduces it.
    #[allow(dead_code)] // only the tests read it
    pub(crate) min: u8,
    /// What a range number means for the command (nvim's `addr_type`).
    #[allow(dead_code)] // read by `app::ex_range` from RFC-0033 slice 3a (address types)
    pub(crate) addr: Addr,
    /// nvim's `EX_*` flag bits ([`flag`]).
    pub(crate) flags: u32,
}

/// nvim's address types (`cmd_addr_T`): what the numbers in a command's range count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Addr {
    Lines,
    Windows,
    Arguments,
    LoadedBuffers,
    Buffers,
    Tabs,
    TabsRelative,
    QuickfixValid,
    Quickfix,
    Unsigned,
    Other,
    None,
}

/// nvim's `EX_*` command flags (`ex_cmds_defs.h`), with nvim's bit values.
pub(crate) mod flag {
    pub(crate) const RANGE: u32 = 0x001;
    pub(crate) const BANG: u32 = 0x002;
    pub(crate) const EXTRA: u32 = 0x004;
    pub(crate) const XFILE: u32 = 0x008;
    pub(crate) const NOSPC: u32 = 0x010;
    pub(crate) const DFLALL: u32 = 0x020;
    pub(crate) const WHOLEFOLD: u32 = 0x040;
    pub(crate) const NEEDARG: u32 = 0x080;
    pub(crate) const TRLBAR: u32 = 0x100;
    pub(crate) const REGSTR: u32 = 0x200;
    pub(crate) const COUNT: u32 = 0x400;
    pub(crate) const NOTRLCOM: u32 = 0x800;
    pub(crate) const ZEROR: u32 = 0x1000;
    pub(crate) const CTRLV: u32 = 0x2000;
    pub(crate) const CMDARG: u32 = 0x4000;
    pub(crate) const BUFNAME: u32 = 0x8000;
    pub(crate) const BUFUNL: u32 = 0x10000;
    pub(crate) const ARGOPT: u32 = 0x20000;
    pub(crate) const SBOXOK: u32 = 0x40000;
    pub(crate) const BUFLOCK_OK: u32 = 0x80000;
    pub(crate) const MODIFY: u32 = 0x100000;
    pub(crate) const FLAGS: u32 = 0x200000;
    pub(crate) const LOCK_OK: u32 = 0x1000000;
    pub(crate) const PREVIEW: u32 = 0x8000000;
}

/// A command of [`EX_TABLE`], by its index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct CmdId(u16);

impl CmdId {
    /// The command's table row.
    pub(crate) fn def(self) -> &'static ExDef {
        &EX_TABLE[usize::from(self.0)]
    }

    /// The command with the full name `name`, if nvim has one.
    pub(crate) fn named(name: &str) -> Option<CmdId> {
        EX_TABLE
            .iter()
            .position(|d| d.name == name)
            .and_then(|i| u16::try_from(i).ok())
            .map(CmdId)
    }
}

/// The nvim command that the command word `word` names, and how many bytes of `word` its name takes:
/// `word.len()` for a whole-word match, fewer for `:k{x}`, `:s{flags}` and `:d{l,p}`. `None` when nvim has
/// no such command (`E492`). `word` is the command word only (letters, without the range).
pub(crate) fn resolve(word: &str) -> Option<(CmdId, usize)> {
    let w = word.as_bytes();
    let at = |i: usize| w.get(i).copied().unwrap_or(0);
    if at(0) == b'k' && (at(1) != b'e' || at(2) != b'e') {
        return CmdId::named("k").map(|id| (id, 1));
    }
    if is_one_letter_substitute(w) {
        return CmdId::named("substitute").map(|id| (id, 1));
    }
    let mut len = w.len();
    if len == 0 {
        return None;
    }
    // `:dl`, `:dell`, `:deletep`: `:delete` with a flag letter glued on.
    if w[0] == b'd' && matches!(w[len - 1], b'l' | b'p') {
        let same = w.iter().zip(b"delete").take_while(|(a, b)| a == b).count();
        if same == len - 1 {
            len -= 1;
        }
    }
    let name = &word[..len];
    if name == "def" {
        return None;
    }
    let start = if w[0].is_ascii_lowercase() {
        let first = EX_TABLE.iter().position(|d| d.name.as_bytes()[0] == w[0])?;
        let second = (len > 1 && w[1].is_ascii_lowercase())
            .then(|| {
                EX_TABLE
                    .iter()
                    .position(|d| d.name.as_bytes().get(..2) == Some(&w[..2]))
            })
            .flatten();
        second.unwrap_or(first)
    } else if w[0].is_ascii_uppercase() {
        EX_TABLE.iter().position(|d| d.name == "Next")?
    } else {
        return None;
    };
    let id = EX_TABLE[start..]
        .iter()
        .position(|d| d.name.starts_with(name))
        .and_then(|i| u16::try_from(start + i).ok())?;
    // nvim v0.13.0 forces `:ho` unknown: the `:horizontal` modifier needs 3 chars (`ex_docmd.c:3179`).
    if len == 2 && EX_TABLE[usize::from(id)].name == "horizontal" {
        return None;
    }
    Some((CmdId(id), len))
}

/// nvim's `one_letter_cmd` for `s`: `s` followed by `c`, `g`, `i`, `I` or `r` is `:substitute` with flags,
/// except where that spells `:sc[riptnames]`, `:scs[cope]`, `:sre[wind]`, `:sim[alt]`, `:sig[n]` or
/// `:sil[ent]`.
pub(crate) fn is_one_letter_substitute(word: &[u8]) -> bool {
    let at = |i: usize| word.get(i).copied().unwrap_or(0);
    at(0) == b's'
        && match at(1) {
            b'c' => {
                at(2) == 0
                    || (at(2) != b's'
                        && at(2) != b'r'
                        && (at(3) == 0 || (at(3) != b'i' && at(4) != b'p')))
            }
            b'g' | b'I' => true,
            b'i' => !matches!(at(2), b'm' | b'l' | b'g'),
            b'r' => at(2) != b'e',
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(word: &str) -> Option<&'static str> {
        resolve(word).map(|(id, _)| id.def().name)
    }

    #[test]
    fn every_command_resolves_from_its_minimum_and_not_shorter() {
        // The table's minima are nvim's `fullcommand()` (cross-checked by the extractor against the pinned
        // nvim); the resolver must reproduce them from the table order alone.
        for d in &EX_TABLE {
            if !d.name.as_bytes()[0].is_ascii_alphabetic() {
                continue;
            }
            let min = usize::from(d.min);
            for k in min..=d.name.len() {
                assert_eq!(full(&d.name[..k]), Some(d.name), ":{}", &d.name[..k]);
            }
            if min > 1 {
                assert_ne!(
                    full(&d.name[..min - 1]),
                    Some(d.name),
                    ":{}",
                    &d.name[..min - 1]
                );
            }
        }
    }

    #[test]
    fn measured_words_resolve_like_fullcommand() {
        // `fullcommand()` of nvim v0.12.6 --clean (RFC-0033 § 3.1).
        for (word, want) in [
            ("ca", Some("cabbrev")),
            ("sig", Some("sign")),
            ("si", Some("substitute")),
            ("sil", Some("silent")),
            ("keep", Some("keepmarks")),
            ("kee", Some("keepmarks")),
            ("ke", Some("k")),
            ("ka", Some("k")),
            ("cl", Some("clist")),
            ("mar", Some("mark")),
            ("no", Some("noremap")),
            ("go", Some("goto")),
            ("ce", Some("center")),
            ("ip", Some("iput")),
            ("uni", Some("uniq")),
            ("sm", Some("smagic")),
            ("sno", Some("snomagic")),
            ("a", Some("append")),
            ("c", Some("change")),
            ("tr", Some("trewind")),
            ("tru", Some("trust")),
            ("N", Some("Next")),
            ("bN", Some("bNext")),
            ("dl", Some("delete")),
            ("deletep", Some("delete")),
            ("X", None),
            ("def", None),
            ("ho", None),
            ("hor", Some("horizontal")),
            ("fmt", None),
            ("writex", None),
        ] {
            assert_eq!(full(word), want, ":{word}");
        }
        assert_eq!(resolve("dl").map(|r| r.1), Some(1));
        assert_eq!(resolve("ka").map(|r| r.1), Some(1));
        assert_eq!(resolve("clos").map(|r| r.1), Some(4));
    }
}
