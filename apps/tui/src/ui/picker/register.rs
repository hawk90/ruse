//! The `:registers` viewer overlay (F-029 / F-026): list the non-empty registers with a readable preview,
//! so a recorded macro or a yank can be inspected. A [`Picker`]`<char>` whose payload is the register name;
//! it is VIEW-ONLY (Vim's `:reg` does not act on a selection), so the session just closes it on Enter.

use crate::ui::picker::{PickItem, Picker};
use ruse_core::RegKind;

/// Vim's `:reg` Type column: charwise `c`, linewise `l`, blockwise `b`.
fn type_char(kind: RegKind) -> char {
    match kind {
        RegKind::Charwise => 'c',
        RegKind::Linewise => 'l',
        RegKind::Blockwise => 'b',
    }
}

/// Render register bytes as a one-line preview, as nvim v0.12.7's `:registers` shows them: text as is, what
/// nvim does not print transcribed (`Esc`→`^[`, `CR`→`^M`, `Tab`→`^I`, DEL→`^?`, a C1 control `<85>`, a
/// format char `<200b>`), and a byte that is not UTF-8 as `<xx>` (#836), so a macro like `iZ<Esc>` reads
/// `iZ^[` and a recorded `<Down>` (the macro codec's `0x80 'B'`) reads `<80>B`. Long values are truncated
/// with an ellipsis.
fn preview(bytes: &[u8]) -> String {
    use ruse_core::chars::cells::{glyphs, invalid_byte_text, transcribe, Glyph};
    const MAX: usize = 60;
    let mut s = String::new();
    for (_, g) in glyphs(bytes) {
        match g {
            Glyph::Text(t) => match transcribe(t, false) {
                Some(shown) => s.push_str(&shown),
                None => s.push_str(t),
            },
            Glyph::Byte(b) => s.push_str(&invalid_byte_text(b)),
        }
        if s.len() >= MAX {
            s.push('…');
            break;
        }
    }
    s
}

/// Open a register viewer over a `(name, kind, bytes)` snapshot (see `Workspace::register_snapshot`). Each
/// row mirrors Vim's `:reg` columns — `{type}  "{name}   {preview}` (type = `c`/`l`/`b`) — and is searchable
/// by name + preview text. Empty snapshot ⇒ an empty picker (shows nothing).
pub(crate) fn open(snapshot: Vec<(char, RegKind, Vec<u8>)>) -> Picker<char> {
    let items = snapshot
        .into_iter()
        .map(|(name, kind, bytes)| {
            let body = preview(&bytes);
            PickItem {
                display: format!("{}  \"{name}   {body}", type_char(kind)),
                search: format!("{name} {body}"),
                payload: name,
            }
        })
        .collect();
    Picker::new(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_shows_control_bytes_in_caret_notation() {
        assert_eq!(preview(b"iZ\x1b"), "iZ^[", "Esc as ^[");
        assert_eq!(preview(b"dd"), "dd");
        assert_eq!(preview(b"a\rb\t"), "a^Mb^I", "CR as ^M, Tab as ^I");
    }

    /// #836: nvim v0.12.7 `:registers` of `"B\x80Bx\x1b\u00e9\u0085\u200b\x7f\xffz"` shows
    /// `B<80>Bx^[é<85><200b>^?<ff>z`: a byte that is not UTF-8 as `<xx>`, the text around it kept.
    #[test]
    fn preview_shows_bytes_that_are_not_utf8_as_hex() {
        let bytes = b"B\x80Bx\x1b\xc3\xa9\xc2\x85\xe2\x80\x8b\x7f\xffz";
        assert_eq!(preview(bytes), "B<80>Bx^[é<85><200b>^?<ff>z");
        // A recorded `<Down>` (the macro codec's `0x80 'B'`) between two typed chars.
        assert_eq!(preview(&[b'a', 0x80, b'B', b'b']), "a<80>Bb");
    }

    #[test]
    fn open_lists_each_register_with_type_column() {
        let p = open(vec![
            ('a', RegKind::Charwise, b"dd".to_vec()),
            ('"', RegKind::Linewise, b"hello\n".to_vec()),
        ]);
        assert_eq!(p.rows().len(), 2);
        // Vim `:reg` layout: `{type}  "{name}   {preview}`; newlines render as ^J.
        assert_eq!(
            p.rows()[0].0,
            "c  \"a   dd",
            "charwise register a → type `c`; got {:?}",
            p.rows()
        );
        assert_eq!(
            p.rows()[1].0,
            "l  \"\"   hello^J",
            "linewise unnamed register → type `l`; got {:?}",
            p.rows()
        );
    }
}
