//! `'wildmode'`, `'wildmenu'`, `'wildchar'` and `'wildcharm'` (#613, RFC-0032 slice 1): which key
//! completes on the `:` line, and what each press of it does with the matches.
//!
//! The state machine copies nvim v0.12.6's `command_line_wildchar_complete` and the keys around it in
//! `command_line_execute` (`ex_getln.c`): the first wildchar expands the word under the `'wildmode'` part
//! in effect, keeps the matches ([`super::cmdline::Wild`]), and inserts the first, the longest common part
//! or nothing; each later wildchar uses the next part (the last repeats). The menu, the listing and the
//! selection are the display nvim's `showmatches` and `get_next_or_prev_match` give. It consumes the
//! [`complete::Item`]s the sources return and never asks a source itself (RFC-0032 §2.3), so the sources
//! can change behind it.

use {
    super::{complete, CmdLine, Feed, InputEngine, KeyCode, KeyEvent, KeyModifiers, WildKey},
    crate::input::options::key as key_option,
};

/// The open wildmenu as the frontend paints it ([`InputEngine::cmdline_wild`]): its entries, the selected
/// one, the char column its text aligns with, and the first entry it showed (#2059).
pub type WildMenu<'a> = (
    Vec<&'a str>,
    Option<usize>,
    usize,
    &'a std::cell::Cell<usize>,
);

/// One `'wildmode'` part (nvim's `kOptWimFlag*`), the flags between two commas.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct WimPart {
    pub full: bool,
    pub longest: bool,
    pub list: bool,
    pub lastused: bool,
    pub noselect: bool,
}

/// The four parts of a `'wildmode'` value (a missing part repeats the last one), or `None` for a value
/// nvim refuses with `E474`: an unknown flag, an empty part, or a fifth part (nvim's `check_opt_wim`).
#[must_use]
pub fn parse_wildmode(value: &str) -> Option<[WimPart; 4]> {
    let mut parts = [WimPart::default(); 4];
    let mut idx = 0;
    let b = value.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let len = b[i..]
            .iter()
            .take_while(|c| c.is_ascii_alphabetic())
            .count();
        if !matches!(b.get(i + len), None | Some(b',' | b':')) {
            return None;
        }
        let p = &mut parts[idx];
        match &value[i..i + len] {
            "longest" => p.longest = true,
            "full" => p.full = true,
            "list" => p.list = true,
            "lastused" => p.lastused = true,
            "noselect" => p.noselect = true,
            _ => return None,
        }
        i += len;
        if b.get(i) == Some(&b',') {
            if idx == 3 {
                return None;
            }
            idx += 1;
        }
        i += 1;
    }
    for k in idx + 1..4 {
        parts[k] = parts[idx];
    }
    Some(parts)
}

/// The command-line completion options the input engine reads (RFC-0032 §7): the session pushes them
/// on `:set` and config load.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WildOptions {
    mode: String,
    parts: [WimPart; 4],
    /// `'wildmenu'`: show the matches in a menu and step through them there.
    pub menu: bool,
    /// `'wildchar'`: the key that completes, as nvim's key code ([`key_option`]).
    pub chr: i64,
    /// `'wildcharm'`: a second key that completes (nvim's is meant for mappings; a typed one completes
    /// too).
    pub chrm: i64,
}

/// nvim's default `'wildmode'`.
pub const WILDMODE: &str = "full";

impl Default for WildOptions {
    fn default() -> WildOptions {
        WildOptions {
            mode: WILDMODE.into(),
            parts: parse_wildmode(WILDMODE).expect("nvim's default parses"),
            menu: true,
            chr: 9,
            chrm: 0,
        }
    }
}

impl WildOptions {
    /// `'wildmode'` as set.
    #[must_use]
    pub fn mode(&self) -> &str {
        &self.mode
    }

    /// Set `'wildmode'`; `false` (and nothing changed) for a value nvim refuses.
    pub fn set_mode(&mut self, value: &str) -> bool {
        let Some(parts) = parse_wildmode(value) else {
            return false;
        };
        self.mode = value.to_string();
        self.parts = parts;
        true
    }

    /// The `'wildmode'` part `i` (0 to 3).
    #[must_use]
    pub fn part(&self, i: usize) -> WimPart {
        self.parts[i.min(3)]
    }

    /// Whether `key` is the wildchar or the wildcharm.
    #[must_use]
    pub fn is_wildchar(&self, key: KeyEvent) -> bool {
        key_option::key_code(key).is_some_and(|c| c == self.chr || (c == self.chrm && c != 0))
    }
}

/// What a wildchar types when there is nothing to complete: `<Tab>`/`CTRL-I` a `^I`, a printable key
/// itself, any other key nothing (ruse types no control chord, #599).
fn literal_of(key: KeyEvent) -> Option<char> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Tab => Some('\t'),
        KeyCode::Char('i') if ctrl => Some('\t'),
        KeyCode::Char(c) if !super::is_chord(key) => Some(c),
        _ => None,
    }
}

/// Show the kept matches as nvim's `showmatches(display_wildmenu, display_list)` does: the menu, or
/// the listing when `list`.
fn show(cl: &mut CmdLine, menu: bool, list: bool) {
    let Some(w) = cl.wild.as_mut() else {
        return;
    };
    if menu && !list {
        w.menu = true;
    } else if list {
        cl.listing = Some(w.items.clone());
    }
}

/// Step to the next or previous match (nvim's `get_next_or_prev_match`), opening the menu under
/// `'wildmenu'` (over a `list` listing, which stays, as nvim draws it).
fn step(cl: &mut CmdLine, forward: bool, menu: bool) {
    cl.wild_step(forward);
    if let Some(w) = cl.wild.as_mut().filter(|_| menu) {
        w.menu = true;
    }
}

/// The first wildchar on a word (nvim's "typed p_wc first time"). `false` when nothing completes there,
/// so the key is typed.
fn wild_first(
    cl: &mut CmdLine,
    completer: &complete::Completer,
    opts: &WildOptions,
    ctx: &dyn complete::CompletionContext,
) -> bool {
    let lastused = opts.part(cl.wim_index).lastused;
    cl.wim_index = 0;
    let before = cl.before_cursor().to_string();
    let Some(c) = completer.complete_with(&before, ctx, lastused) else {
        return false;
    };
    cl.listing = None;
    let (f0, f1, menu) = (opts.part(0), opts.part(1), opts.menu);
    let noselect0 = menu && f0.noselect;
    let word_len = before.len() - c.start;
    let mut items = c.matches.items;
    let n = items.len();
    if f0.longest {
        if n == 1 {
            cl.replace_word(c.start, &items.remove(0).text);
        }
        if n < 2 {
            return true;
        }
        let longest = complete::longest_common(&items, c.files);
        let found = longest.len() > word_len;
        cl.start_wild(c.start, items, c.matches.pum_at, c.files, None);
        if longest.len() >= word_len {
            cl.wild_longest(&longest);
        }
        if f0.list || (menu && f0.full) {
            show(cl, menu, f0.list);
        } else if !found && (f1.list || (menu && (f1.full || f1.noselect))) {
            // A `longest` that adds nothing goes on to the next part at once.
            if f1.full && !f1.noselect {
                step(cl, true, menu);
            } else {
                show(cl, menu, f1.list);
            }
            set_did_list(cl, f1.list);
        }
        set_did_list(cl, f0.list);
        return true;
    }
    let noselect = noselect0 || f0.list;
    if n == 0 {
        return true;
    }
    if n == 1 && !noselect {
        cl.replace_word(c.start, &items.remove(0).text);
        return true;
    }
    cl.start_wild(
        c.start,
        items,
        c.matches.pum_at,
        c.files,
        (!noselect).then_some(0),
    );
    if n > usize::from(!noselect0) {
        if f0.list || (menu && (f0.full || f0.noselect)) {
            show(cl, menu, f0.list);
        }
        set_did_list(cl, f0.list);
    }
    true
}

fn set_did_list(cl: &mut CmdLine, list: bool) {
    if let Some(w) = cl.wild.as_mut().filter(|_| list) {
        w.did_list = true;
    }
}

/// A later wildchar on the kept matches (nvim's "typed p_wc at least twice"): the part in effect lists
/// them once (`list`), inserts their common part (`longest`) or steps to the next (`full`).
fn wild_again(cl: &mut CmdLine, opts: &WildOptions) {
    let f = opts.part(cl.wim_index);
    let Some(w) = cl.wild.as_mut() else {
        return;
    };
    if w.items.len() > 1 && !w.did_list && f.list {
        w.did_list = true;
        cl.listing = Some(w.items.clone());
    }
    if f.longest {
        let (longest, len) = match (cl.wild.as_ref(), cl.wild_word()) {
            (Some(w), Some((_, word))) => (complete::longest_common(&w.items, w.files), word.len()),
            _ => return,
        };
        if longest.len() >= len {
            cl.wild_longest(&longest);
        } else if let Some(w) = cl.wild.as_mut() {
            w.selected = None;
        }
    } else if f.full {
        step(cl, true, opts.menu);
    }
}

/// `<S-Tab>` with no kept matches (nvim's "goes to last match, in a clumsy way"): expand with no
/// `lastused`, show the matches, and select the last one.
fn s_tab_first(
    cl: &mut CmdLine,
    completer: &complete::Completer,
    opts: &WildOptions,
    ctx: &dyn complete::CompletionContext,
) {
    let before = cl.before_cursor().to_string();
    let Some(c) = completer.complete(&before, ctx) else {
        return;
    };
    cl.listing = None;
    let mut items = c.matches.items;
    match items.len() {
        0 => {}
        1 => cl.replace_word(c.start, &items.remove(0).text),
        _ => {
            cl.start_wild(c.start, items, c.matches.pum_at, c.files, Some(0));
            let list = opts.part(cl.wim_index).list;
            if list || opts.menu {
                show(cl, opts.menu, list);
            }
            step(cl, false, opts.menu);
            step(cl, false, opts.menu);
        }
    }
}

impl InputEngine {
    /// The command-line completion options (`'wildmode'`, `'wildmenu'`, `'wildchar'`, `'wildcharm'`).
    #[must_use]
    pub fn wild_options(&self) -> &WildOptions {
        &self.wild_opts
    }

    /// The command-line completion options, to change on `:set` or a config load.
    pub fn wild_options_mut(&mut self) -> &mut WildOptions {
        &mut self.wild_opts
    }

    /// Run completion key `key` on the open `:` line — the frontend's answer to [`Feed::CmdlineComplete`],
    /// with `ctx` for what lies outside the line. The wildchar follows `'wildmode'` and `'wildmenu'` (see
    /// the module doc); `<S-Tab>` selects the last match; `CTRL-D` lists, `CTRL-L` inserts the longest
    /// common part, `CTRL-A` every match. Where nothing completes (`:s/a/`), the wildchar is typed.
    pub fn cmdline_complete(&mut self, key: WildKey, ctx: &dyn complete::CompletionContext) {
        let Some(cl) = self.cmdline.as_mut() else {
            return;
        };
        let opts = &self.wild_opts;
        let literal = cl.wild_literal.take();
        match key {
            WildKey::Next if cl.wild.is_some() => {
                wild_again(cl, opts);
                cl.wim_index = (cl.wim_index + 1).min(3);
                return;
            }
            WildKey::Next => {
                if !wild_first(cl, &self.completer, opts, ctx) {
                    if let Some(c) = literal {
                        cl.insert(c.encode_utf8(&mut [0; 4]));
                    }
                }
                cl.wim_index = (cl.wim_index + 1).min(3);
                return;
            }
            WildKey::Prev => return s_tab_first(cl, &self.completer, opts, ctx),
            WildKey::List | WildKey::Longest | WildKey::All => {}
        }
        let before = cl.before_cursor().to_string();
        let Some(c) = self.completer.complete(&before, ctx) else {
            return;
        };
        let items = c.matches.items;
        let word = &before[c.start..];
        match key {
            WildKey::List => cl.listing = (!items.is_empty()).then_some(items),
            WildKey::Longest => {
                let longest = complete::longest_common(&items, c.files);
                if longest.len() > word.len() {
                    cl.replace_word(c.start, &longest);
                }
            }
            _ if !items.is_empty() => {
                let all: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
                cl.replace_word(c.start, &all.join(" "));
            }
            _ => {}
        }
    }

    /// The open popup menu: its entries, the selected one, the char column of the line where the
    /// entries' text aligns, and the first entry the menu showed (the frontend keeps its window there,
    /// #2059). `None` when no menu is shown (no matches kept, or kept with no menu).
    #[must_use]
    pub fn cmdline_wild(&self) -> Option<WildMenu<'_>> {
        let w = self.cmdline.as_ref()?.wild.as_ref().filter(|w| w.menu)?;
        Some((
            w.items.iter().map(|i| i.pum.as_str()).collect(),
            w.selected,
            w.pum_char_col(),
            &w.pum_top,
        ))
    }

    /// The matches `c_CTRL-D` or `'wildmode'` `list` listed on the open line, for the frontend to lay
    /// out in columns ([`complete::list_columns`]).
    #[must_use]
    pub fn cmdline_listing(&self) -> Option<&[complete::Item]> {
        self.cmdline.as_ref()?.listing.as_deref()
    }

    /// The completion keys on the `:` line (`:help cmdline-completion`), before the line editor: the
    /// wildchar, the keys on kept matches, `<S-Tab>`, `CTRL-D`/`CTRL-L`/`CTRL-A`, and a `<Tab>` that is
    /// not the wildchar (typed as `^I`). `None` when the key is not completion's.
    pub(super) fn cmdline_completion_key(&mut self, key: KeyEvent) -> Option<Feed> {
        let cl = self.cmdline.as_mut()?;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let colon = cl.prefix == ':' && !cl.mx && cl.expr.is_none();
        let wildchar = colon && self.wild_opts.is_wildchar(key);
        // nvim's `command_line_end_wildmenu`: a key that does not complete starts `'wildmode'` over.
        if !wildchar && !(ctrl && matches!(key.code, KeyCode::Char('n' | 'p' | 'a' | 'l'))) {
            cl.wim_index = 0;
        }
        if wildchar {
            cl.wild_literal = literal_of(key);
            return Some(Feed::CmdlineComplete(WildKey::Next));
        }
        // The kept matches take their keys first (`CTRL-N`/`CTRL-P` step there instead of recalling
        // history).
        if cl.wild.is_some() {
            if let Some(feed) = self.feed_wild(key) {
                return Some(feed);
            }
        }
        let cl = self.cmdline.as_mut()?;
        // An `input()` prompt with no completion types the `<Tab>` (`CTRL-I`) as a tab, as nvim's
        // `input()` does (#1019).
        if cl.input.is_some()
            && (key.code == KeyCode::Tab && !key.modifiers.contains(KeyModifiers::SHIFT)
                || ctrl && key.code == KeyCode::Char('i'))
        {
            cl.insert("\t");
            return Some(Feed::Pending);
        }
        // The `/` line completes nothing (nvim v0.12.6 neither inserts nor completes a `<Tab>` there).
        if !colon {
            return None;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let wild_key = match key.code {
            KeyCode::BackTab => WildKey::Prev,
            KeyCode::Tab if shift => WildKey::Prev,
            KeyCode::Tab => {
                cl.insert("\t");
                return Some(Feed::Pending);
            }
            KeyCode::Char('i') if ctrl => {
                cl.insert("\t");
                return Some(Feed::Pending);
            }
            KeyCode::Char('d') if ctrl => WildKey::List,
            KeyCode::Char('l') if ctrl => WildKey::Longest,
            KeyCode::Char('a') if ctrl => WildKey::All,
            _ => return None,
        };
        Some(Feed::CmdlineComplete(wild_key))
    }

    /// Keys on kept matches (`:help wildmenu`): `<S-Tab>`/`CTRL-P` and `CTRL-N` step (opening the menu
    /// under `'wildmenu'`); with the menu or a `list` listing shown, `<Left>`/`<Right>` step too and
    /// `CTRL-E` restores the typed text, `CTRL-Y` keeps the match. `<Up>`/`<Down>` keep it too; on file
    /// names `<Down>` descends into a selected directory and `<Up>` completes the parent directory
    /// (nvim v0.12.6). `<Esc>` abandons the line as ever; any other key keeps the match and then acts.
    /// `None` when the key is not for the matches to take.
    fn feed_wild(&mut self, key: KeyEvent) -> Option<Feed> {
        let menu = self.wild_opts.menu;
        let cl = self.cmdline.as_mut()?;
        let (shown, has_menu, files) = cl
            .wild
            .as_ref()
            .map(|w| (menu && (w.menu || w.did_list), w.menu, w.files))?;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::BackTab => step(cl, false, menu),
            KeyCode::Tab if shift => step(cl, false, menu),
            KeyCode::Right if shown => step(cl, true, menu),
            KeyCode::Left if shown => step(cl, false, menu),
            KeyCode::Char('n') if ctrl => step(cl, true, menu),
            KeyCode::Char('p') if ctrl => step(cl, false, menu),
            KeyCode::Char('e') if ctrl && shown => cl.wild_cancel(),
            KeyCode::Char('y') if ctrl && shown => cl.wild = None,
            KeyCode::PageUp | KeyCode::PageDown if has_menu => cl.wild = None,
            KeyCode::Up | KeyCode::Down if menu => {
                let word = cl.wild_word().map(|(s, w)| (s, w.to_string()));
                cl.wild = None;
                let (Some((start, word)), true) = (word, files) else {
                    return Some(Feed::Pending);
                };
                if key.code == KeyCode::Down {
                    return Some(if word.ends_with('/') {
                        Feed::CmdlineComplete(WildKey::Next)
                    } else {
                        Feed::Pending
                    });
                }
                cl.replace_word(start, &complete::parent_word(&word));
                return Some(Feed::CmdlineComplete(WildKey::Next));
            }
            KeyCode::Esc => return None,
            _ => {
                cl.wild = None;
                return None;
            }
        }
        Some(Feed::Pending)
    }
}

#[cfg(test)]
mod tests {
    use super::super::plain as key;
    use super::*;

    #[test]
    fn wildmode_values_match_nvim() {
        // nvim v0.12.6 `:set wim=…`: accepted, or E474.
        for ok in [
            "full",
            "",
            "longest:full,full",
            "full,full,full,full",
            "full,",
            "full:",
            "lastused",
            "list:longest,list:full",
        ] {
            assert!(parse_wildmode(ok).is_some(), "{ok}");
        }
        for bad in [
            "foo",
            "FULL",
            ",full",
            "full,,list",
            "full,full,full,full,full",
        ] {
            assert!(parse_wildmode(bad).is_none(), "{bad}");
        }
        let p = parse_wildmode("longest:full,list").unwrap();
        assert!(p[0].longest && p[0].full && !p[0].list);
        assert!(p[1].list && p[3].list && !p[3].full);
        assert_eq!(parse_wildmode("").unwrap(), [WimPart::default(); 4]);
    }

    #[test]
    fn defaults_are_nvims() {
        let o = WildOptions::default();
        assert_eq!(o.mode(), "full");
        assert!(o.menu && o.part(0).full && o.part(3).full);
        assert!(o.is_wildchar(key(KeyCode::Tab)));
        assert!(!o.is_wildchar(key(KeyCode::Char('x'))));
    }
}
