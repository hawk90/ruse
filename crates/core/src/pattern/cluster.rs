//! A class atom takes a whole character (#2519): the regex image of the core's grapheme cluster.
//!
//! nvim's NFA engine lets a class state (`.`, `\w`, `[a-z]`, `\_s`, …) test the char at the input and then
//! take `utfc_ptr2len` bytes, the char with every char that joins it (a combining mark, a ZWJ emoji
//! sequence, a flag pair, a Hangul syllable of jamo, an Indic conjunct), while a literal char takes one
//! code point (`utf_ptr2len`). So `:s/\w\+/-/g` on "café" (decomposed) gives `-`, and `:s/./X/g` on a ZWJ
//! family gives one `X`.
//!
//! The wrapped engine cannot call the core's segmenter, so [`whole`] spells a class atom as a regex that
//! takes the cluster the owner ([`crate::motion::next_grapheme`]) gives from the atom's first char, as if
//! the text began there (`utfc_ptr2len`'s fresh start). The categories it is built from are not Unicode
//! property names (`regex` has its own Unicode tables, of another version): they are derived from the
//! owner by asking it which chars join which (`cluster_table.rs`, generated; `table_is_the_owners`
//! fails when the segmenter's tables change). `whole_matches_the_owner` checks the image against the owner
//! on generated text.
//!
//! A byte that is not UTF-8 is a cell of its own in the buffer, and a combining mark after it does not
//! join it (#1232): its escape char ([`super::Hay`]) takes nothing after it.
//!
//! The image costs compile time (a few ms in a release build for `.`, which may start any cluster). A
//! class whose chars all lie below U+0300 (`\w`, `\a`, `[a-z]`) starts only plain, control or emoji
//! clusters and gets a smaller image ([`bounded`]).
//!
//! Known gaps (#2519 D3): nvim's class state is atomic, it never gives back the marks it took
//! (`.\%u0301` is E486 on "é"), while the wrapped engine backtracks into the tail; and after a Prepend
//! char (U+0600 ARABIC NUMBER SIGN) the image takes the next char and its marks, not the flag pair, emoji
//! sequence or jamo syllable the segmenter would join to it.

use std::sync::OnceLock;

use super::cluster_table as t;

/// The escape chars of bytes that are not UTF-8 ([`super::Hay`]).
const ESC: &str = r"[\x{10FF80}-\x{10FFFF}]";
const ESC_FIRST: u32 = 0x10_FF80;

/// Below it no char joins the char before it, and only controls and emoji start a cluster of their own
/// shape (`small_starts_are_controls_and_emoji`).
const SMALL: u32 = 0x300;

/// `ranges` as a Rust bracket class.
fn class(ranges: &[(u32, u32)]) -> String {
    let mut s = String::from("[");
    for &(a, b) in ranges {
        if a == b {
            s.push_str(&format!(r"\x{{{a:X}}}"));
        } else {
            s.push_str(&format!(r"\x{{{a:X}}}-\x{{{b:X}}}"));
        }
    }
    s.push(']');
    s
}

/// The part of `ranges` below [`SMALL`].
fn small(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    ranges
        .iter()
        .filter(|r| r.0 < SMALL)
        .map(|&(a, b)| (a, b.min(SMALL - 1)))
        .collect()
}

/// The categories as bracket classes, made once.
struct Classes {
    ctrl: String,
    prep: String,
    ri: String,
    ep: String,
    ext: String,
    l: String,
    v: String,
    t: String,
    lv: String,
    lvt: String,
    cons: String,
    link: String,
    after_link: String,
    /// Every first char with a cluster of its own shape (all but the plain base).
    special: String,
    /// What a Prepend char joins: anything but a control and an escape char.
    after_prep: String,
    /// The controls and the emoji below [`SMALL`].
    small_ctrl: String,
    small_ep: String,
    /// The tail of a cluster: its marks, a linker in them joining the consonant after it.
    tail: String,
}

fn classes() -> &'static Classes {
    static C: OnceLock<Classes> = OnceLock::new();
    C.get_or_init(|| {
        let ctrl = class(t::CTRL);
        let ri = class(t::RI);
        let ep = class(t::EP);
        let l = class(t::L);
        let v = class(t::V);
        let tt = class(t::T);
        let lv = class(t::LV);
        let lvt = class(t::LVT);
        let prep = class(t::PREP);
        let link = class(t::LINK);
        let post = class(t::POST);
        let cons = class(t::CONS);
        let after_link = class(t::AFTER_LINK);
        let special = format!("[{ri}{ep}{l}{v}{lv}{lvt}{tt}{prep}{ctrl}{link}{ESC}]");
        let after_prep = format!("[^{}{}]", &ctrl[1..ctrl.len() - 1], &ESC[1..ESC.len() - 1]);
        let tail = format!("(?:{link}{after_link}*{cons}|{post})*");
        Classes {
            small_ctrl: class(&small(t::CTRL)),
            small_ep: class(&small(t::EP)),
            ctrl,
            prep,
            ri,
            ep,
            ext: class(t::EXT),
            l,
            v,
            t: tt,
            lv,
            lvt,
            cons,
            link,
            after_link,
            special,
            after_prep,
            tail,
        }
    })
}

/// The class atom `class` (a Rust bracket class: `[^\n]`, `[0-9A-Za-z_]`, `[^a\n]`) taking the whole
/// cluster its first char starts: a flag pair, an emoji ZWJ sequence, a Hangul syllable of jamo, a
/// linker and the consonant it joins, Prepend chars and the char they join, else one char; then the marks
/// that join it. A control char, a line break and an escape char take nothing after them.
pub(super) fn whole(class: &str) -> String {
    let k = classes();
    let Classes {
        ctrl,
        prep,
        ri,
        ep,
        ext,
        l,
        v,
        t,
        lv,
        lvt,
        cons,
        link,
        after_link,
        special,
        after_prep,
        small_ctrl,
        small_ep,
        tail,
        ..
    } = k;
    let c = class;
    if bounded(c) {
        // A small class's emoji and controls, if it has any: their branches cost compile time.
        let has = |set: &str| {
            regex::Regex::new(&format!("[{c}&&{set}]")).map_or(true, |re| {
                set_chars(set).any(|ch| re.is_match(ch.encode_utf8(&mut [0; 4])))
            })
        };
        let mut out = format!("(?:(?:[{c}--[{small_ctrl}{ESC}]]");
        if has(small_ep) {
            out.push_str(&format!("|[{c}&&{small_ep}](?:{ext}*\\x{{200D}}{ep})*"));
        }
        out.push_str(&format!("){tail}|[{c}&&{ESC}]"));
        if has(small_ctrl) {
            out.push_str(&format!("|[{c}&&{small_ctrl}]"));
        }
        out.push(')');
        return out;
    }
    format!(
        "(?:(?:[{c}&&{ri}]{ri}?\
         |[{c}&&{ep}](?:{ext}*\\x{{200D}}{ep})*\
         |[{c}&&{l}]{l}*(?:(?:{v}+|{lv}{v}*|{lvt}){t}*)?\
         |[{c}&&[{v}{lv}]]{v}*{t}*\
         |[{c}&&[{lvt}{t}]]{t}*\
         |[{c}&&{link}](?:{after_link}*{cons})?\
         |[{c}&&{prep}]{prep}*{after_prep}?\
         |[{c}--{special}]){tail}\
         |[{c}&&{ctrl}]|[{c}&&{ESC}])"
    )
}

/// The chars of a small set as [`class`] spells it.
fn set_chars(set: &str) -> impl Iterator<Item = char> + '_ {
    let ranges = |tab: &'static [(u32, u32)]| small(tab);
    let tab = if std::ptr::eq(set, classes().small_ep.as_str()) {
        ranges(t::EP)
    } else {
        ranges(t::CTRL)
    };
    tab.into_iter()
        .flat_map(|(a, b)| a..=b)
        .filter_map(char::from_u32)
}

/// Whether the bracket class `class` (as the lowering spells one: `\x{…}` escapes, plain chars,
/// escaped punctuation, ranges, `--` / `&&` and nested classes) holds only chars below [`SMALL`] and
/// escape chars. Unsure is `false`: a negation, a Unicode class, a range across [`SMALL`].
fn bounded(class: &str) -> bool {
    let mut it = class.chars().peekable();
    let mut last: Option<u32> = None;
    let mut range = false;
    let ok = |n: u32| !(SMALL..ESC_FIRST).contains(&n);
    while let Some(ch) = it.next() {
        let n = match ch {
            '[' => {
                if it.peek() == Some(&'^') {
                    return false;
                }
                last = None;
                continue;
            }
            ']' => {
                last = None;
                continue;
            }
            '-' | '&' if it.peek() == Some(&ch) => {
                it.next();
                last = None;
                continue;
            }
            '-' if last.is_some() => {
                range = true;
                continue;
            }
            '\\' => match it.next() {
                Some('x') => {
                    if it.next() != Some('{') {
                        return false;
                    }
                    let hex: String = it.by_ref().take_while(|&c| c != '}').collect();
                    match u32::from_str_radix(&hex, 16) {
                        Ok(n) => n,
                        Err(_) => return false,
                    }
                }
                Some('n') => 0x0A,
                Some('t') => 0x09,
                Some('r') => 0x0D,
                Some(c) if c.is_ascii_punctuation() => u32::from(c),
                _ => return false,
            },
            c => u32::from(c),
        };
        if range {
            let lo = last.unwrap_or(n);
            if !(n < SMALL || lo >= ESC_FIRST) {
                return false;
            }
            range = false;
            last = None;
        } else {
            if !ok(n) {
                return false;
            }
            last = Some(n);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Whether `s` is one cluster to the owner.
    fn one(s: &str) -> bool {
        crate::motion::next_grapheme(s.as_bytes(), 0) == s.len()
    }

    fn joins(before: &str, c: char, after: &str) -> bool {
        one(&format!("{before}{c}{after}"))
    }

    /// The categories, asked of the owner char by char: `(name, ranges)` in the table's order.
    fn derive() -> Vec<(&'static str, Vec<(u32, u32)>)> {
        #[derive(Default)]
        struct Sets {
            sets: [Vec<(u32, u32)>; 14],
        }
        impl Sets {
            fn add(&mut self, i: usize, n: u32) {
                let v = &mut self.sets[i];
                match v.last_mut() {
                    Some(r) if r.1 + 1 == n => r.1 = n,
                    _ => v.push((n, n)),
                }
            }
        }
        const NAMES: [&str; 14] = [
            "POST",
            "CTRL",
            "PREP",
            "RI",
            "EP",
            "EXT",
            "L",
            "V",
            "T",
            "LV",
            "LVT",
            "CONS",
            "LINK",
            "AFTER_LINK",
        ];
        let mut s = Sets::default();
        // Planes 4-13 and 15-16 hold no char of any category (checked: plain chars there).
        let assigned = |n: u32| n < 0x4_0000 || (0xE_0000..0xF_0000).contains(&n);
        for n in 0..=0x10_FFFFu32 {
            let Some(c) = char::from_u32(n) else {
                continue;
            };
            let post = joins("a", c, "");
            let ctrl = !joins("", c, "\u{300}");
            let prep = !ctrl && joins("", c, "a");
            if !assigned(n) {
                assert!(!post && !ctrl && !prep, "U+{n:04X} has a category");
                continue;
            }
            let (l, vlv, tlvt) = if prep || ctrl || post {
                (false, false, false)
            } else {
                let l = joins("", c, "\u{1100}");
                let vlv = !l && joins("", c, "\u{1161}");
                let tlvt = !l && !vlv && joins("", c, "\u{11A8}");
                (l, vlv, tlvt)
            };
            let follows = |before: &str| !post && joins(before, c, "");
            let t = follows("\u{11A8}");
            let v = follows("\u{1161}") && !t;
            let flags = [
                post,
                ctrl,
                prep,
                follows("\u{1F1E6}"),
                follows("\u{1F600}\u{200D}"),
                post && c != '\u{200D}' && joins("\u{1F600}", c, "\u{200D}\u{1F600}"),
                l,
                v,
                t,
                vlv && !v,
                tlvt && !t,
                follows("\u{915}\u{94D}"),
                post && joins("\u{915}", c, "\u{915}"),
                post && joins("\u{915}\u{94D}", c, "\u{915}"),
            ];
            for (i, &on) in flags.iter().enumerate() {
                if on {
                    s.add(i, n);
                }
            }
        }
        NAMES.into_iter().zip(s.sets).collect()
    }

    fn render(sets: &[(&str, Vec<(u32, u32)>)]) -> String {
        let (a, b, c) = unicode_segmentation::UNICODE_VERSION;
        let mut out = format!(
            "//! @generated by `RUSE_UPDATE_CLUSTER_TABLE=1 cargo test -p ruse-core table_is_the_owners`, then\n\
             //! `cargo fmt`; do not edit. The grapheme-cluster categories the core's segmenter\n\
             //! (unicode-segmentation, Unicode {a}.{b}.{c}) answers, char by char (see `cluster.rs`).\n\n\
             #[cfg(test)]\npub(super) const UNICODE_VERSION: (u64, u64, u64) = ({a}, {b}, {c});\n"
        );
        for (name, ranges) in sets {
            out.push_str(&format!("\npub(super) const {name}: &[(u32, u32)] = &[\n"));
            for &(lo, hi) in ranges {
                out.push_str(&format!("    (0x{lo:X}, 0x{hi:X}),\n"));
            }
            out.push_str("];\n");
        }
        out
    }

    /// The table is what the owner answers today: a segmenter update that moves a char fails here
    /// (regenerate the table with `RUSE_UPDATE_CLUSTER_TABLE=1`).
    #[test]
    fn table_is_the_owners() {
        if std::env::var_os("RUSE_UPDATE_CLUSTER_TABLE").is_some() {
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/pattern/cluster_table.rs");
            std::fs::write(path, render(&derive())).expect("write the table");
            return;
        }
        let have: Vec<(&str, Vec<(u32, u32)>)> = vec![
            ("POST", t::POST.to_vec()),
            ("CTRL", t::CTRL.to_vec()),
            ("PREP", t::PREP.to_vec()),
            ("RI", t::RI.to_vec()),
            ("EP", t::EP.to_vec()),
            ("EXT", t::EXT.to_vec()),
            ("L", t::L.to_vec()),
            ("V", t::V.to_vec()),
            ("T", t::T.to_vec()),
            ("LV", t::LV.to_vec()),
            ("LVT", t::LVT.to_vec()),
            ("CONS", t::CONS.to_vec()),
            ("LINK", t::LINK.to_vec()),
            ("AFTER_LINK", t::AFTER_LINK.to_vec()),
        ];
        assert!(
            have == derive(),
            "cluster_table.rs is not the segmenter's: rerun with RUSE_UPDATE_CLUSTER_TABLE=1"
        );
    }

    /// Chars of every category, and plain ones.
    const PIECES: &[&str] = &[
        "a",
        "e",
        " ",
        "\t",
        "\r",
        "\u{1}",
        "\u{AD}",
        "\u{301}",
        "\u{302}",
        "\u{200D}",
        "\u{FE0F}",
        "\u{1F3FB}",
        "\u{E0067}",
        "\u{1F468}",
        "\u{1F469}",
        "\u{1F3F3}",
        "\u{2764}",
        "\u{1F1F0}",
        "\u{1F1F7}",
        "\u{1100}",
        "\u{1161}",
        "\u{11A8}",
        "\u{AC00}",
        "\u{AC01}",
        "\u{915}",
        "\u{94D}",
        "\u{937}",
        "\u{93F}",
        "\u{600}",
        "\u{661}",
        "漢",
    ];

    fn text() -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop_oneof![
                4 => (0..PIECES.len()).prop_map(|i| PIECES[i].to_string()),
                1 => any::<char>()
                    .prop_filter("not an escape char", |c| super::super::escaped_byte(*c).is_none())
                    .prop_map(String::from),
            ],
            1..8,
        )
        .prop_map(|v| v.concat())
    }

    /// Whether `s` starts with Prepend chars and then a char that starts a cluster of its own shape: the
    /// image's known gap.
    fn prepend_gap(s: &str) -> bool {
        let inside =
            |tab: &[(u32, u32)], c: char| tab.iter().any(|r| (r.0..=r.1).contains(&u32::from(c)));
        let mut chars = s.chars().skip_while(|&c| inside(t::PREP, c));
        s.chars().next().is_some_and(|c| inside(t::PREP, c))
            && chars.next().is_some_and(|c| {
                [t::RI, t::EP, t::L, t::V, t::T, t::LV, t::LVT, t::LINK]
                    .iter()
                    .any(|tab| inside(tab, c))
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]
        /// `.` and `\w` as [`whole`] spells them take the cluster the owner gives from their first char,
        /// as if the text began there.
        #[test]
        fn whole_matches_the_owner(s in text()) {
            static RE: OnceLock<(regex::Regex, regex::Regex)> = OnceLock::new();
            let (dot, word) = RE.get_or_init(|| {
                let re = |c: &str| regex::Regex::new(&format!("^{}", whole(c))).unwrap();
                (re(r"[^\n]"), re("[0-9A-Za-z_]"))
            });
            prop_assume!(!prepend_gap(&s));
            let want = if s.starts_with('\n') { 0 } else { crate::motion::next_grapheme(s.as_bytes(), 0) };
            prop_assert_eq!(dot.find(&s).map_or(0, |m| m.end()), want, "{:?}", s);
            let word_want = if s.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') { want } else { 0 };
            prop_assert_eq!(word.find(&s).map_or(0, |m| m.end()), word_want, "{:?}", s);
        }
    }

    /// Below [`SMALL`], only controls and emoji start a cluster of their own shape, and nothing joins the
    /// char before it: what the [`bounded`] image assumes.
    #[test]
    fn small_starts_are_controls_and_emoji() {
        for tab in [
            t::POST,
            t::PREP,
            t::RI,
            t::L,
            t::V,
            t::T,
            t::LV,
            t::LVT,
            t::CONS,
            t::LINK,
            t::AFTER_LINK,
        ] {
            assert!(tab.iter().all(|r| r.0 >= SMALL), "{tab:?}");
        }
    }

    #[test]
    fn bounded_reads_the_lowered_classes() {
        for c in [
            "[0-9A-Za-z_]",
            r"[\x{B5}\x{C0}-\x{FF}\x{10FFB5}]",
            r"[a\-z\]]",
            r"[[a-z]--[q]]",
            "[é]",
        ] {
            assert!(bounded(c), "{c}");
        }
        for c in [
            r"[^\n]",
            r"[\x{A0}-\x{10FFFF}]",
            "[\u{301}]",
            r"[\p{L}]",
            r"[\w]",
            r"[a-\x{300}]",
        ] {
            assert!(!bounded(c), "{c}");
        }
    }

    /// An escape char is a cell of its own: a mark after it is not taken with it.
    #[test]
    fn an_escape_char_takes_no_mark() {
        let re = regex::Regex::new(&format!("^{}", whole(r"[^\n]"))).unwrap();
        let s = format!("{}\u{301}", super::super::bytes::escape_char(0xFF));
        assert_eq!(re.find(&s).map(|m| m.end()), Some(4));
    }

    #[test]
    fn the_table_is_this_segmenters() {
        assert_eq!(t::UNICODE_VERSION, unicode_segmentation::UNICODE_VERSION);
    }
}
