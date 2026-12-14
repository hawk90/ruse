"""Rust attributes read from source text: found, parsed into a meta tree, and `cfg` predicates judged.

Shared by `source_scan` (blanking test-only items, RFC-0049 slice 0b) and `exemptions` (the INV
exemption-reason check). Both work on the source with comments and literals blanked
(`strip_comments_strings`), which keeps every offset, so a span found in the blanked text reads the same
span of the original, string literals (an attribute's `reason = "…"`) included.
"""
from __future__ import annotations

import re
from dataclasses import dataclass

_ATTR = re.compile(r"#\s*(!?)\s*\[")


@dataclass
class Meta:
    """One meta item: `path`, `path(args…)` or `path = value`. `value` is the literal's text, unquoted."""
    path: str
    args: list["Meta"] | None = None
    value: str | None = None


@dataclass
class Attr:
    start: int  # offset of `#`
    end: int  # offset just past the closing `]`
    inner: bool  # `#![…]`
    meta: Meta


def _close(code: str, open_at: int, opener: str, closer: str) -> int:
    """The offset of the bracket that closes the one at `open_at`, or -1."""
    depth = 0
    for j in range(open_at, len(code)):
        c = code[j]
        if c == opener:
            depth += 1
        elif c == closer:
            depth -= 1
            if depth == 0:
                return j
    return -1


def _split_top(blank: str) -> list[tuple[int, int]]:
    """Spans of `blank` split at commas outside any bracket."""
    spans, depth, start = [], 0, 0
    for j, c in enumerate(blank):
        if c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
        elif c == "," and depth == 0:
            spans.append((start, j))
            start = j + 1
    spans.append((start, len(blank)))
    return [(a, b) for a, b in spans if blank[a:b].strip()]


def parse_meta(orig: str, blank: str) -> Meta:
    """Parse one meta item. `blank` is `orig` with literals blanked (same length): structure is read from
    it, so a comma or bracket inside a string never splits; a value is read from `orig`."""
    # Trimmed by `orig`: a string literal is blank in `blank`, and a trailing `"…"` must stay.
    lead = len(orig) - len(orig.lstrip())
    trail = len(orig.rstrip())
    orig, blank = orig[lead:trail], blank[lead:trail]
    paren, eq = blank.find("("), blank.find("=")
    if paren != -1 and (eq == -1 or paren < eq):
        close = _close(blank, paren, "(", ")")
        close = len(blank) if close == -1 else close
        path = re.sub(r"\s+", "", blank[:paren])
        inner_o, inner_b = orig[paren + 1:close], blank[paren + 1:close]
        args = [parse_meta(inner_o[a:b], inner_b[a:b]) for a, b in _split_top(inner_b)]
        return Meta(path, args=args)
    if eq != -1:
        path = re.sub(r"\s+", "", blank[:eq])
        raw = orig[eq + 1:].strip()
        m = re.fullmatch(r'r?#*"(.*)"#*', raw, re.S)
        return Meta(path, value=m.group(1) if m else raw)
    return Meta(re.sub(r"\s+", "", blank))


def attributes(orig: str, blank: str) -> list[Attr]:
    """Every attribute (`#[…]` and `#![…]`) in a source, found in `blank`, parsed from `orig`."""
    out = []
    for m in _ATTR.finditer(blank):
        open_at = m.end() - 1
        close = _close(blank, open_at, "[", "]")
        if close == -1:
            continue
        meta = parse_meta(orig[open_at + 1:close], blank[open_at + 1:close])
        out.append(Attr(m.start(), close + 1, bool(m.group(1)), meta))
    return out


def implies_test(pred: Meta) -> bool:
    """Whether a `cfg` predicate holds only under `test`: `test`, an `all(…)` with a conjunct that implies
    `test`, or an `any(…)` whose every alternative does. `not(…)` and anything else do not."""
    if pred.path == "test" and pred.args is None and pred.value is None:
        return True
    if pred.path == "all" and pred.args:
        return any(implies_test(a) for a in pred.args)
    if pred.path == "any" and pred.args:
        return all(implies_test(a) for a in pred.args)
    return False


def is_test_cfg(meta: Meta) -> bool:
    """Whether an attribute is `cfg(P)` with `P` implying `test` (`#[cfg(test)]`, `#[cfg(all(test, unix))]`).

    `cfg_attr(P, cfg(Q))` is not: it is `cfg(any(not(P), Q))`, so the item is compiled wherever `P` fails,
    and `not(P)` never implies `test`."""
    return meta.path == "cfg" and bool(meta.args) and len(meta.args) == 1 and implies_test(meta.args[0])


# What an attribute can cover (#2467 review): an item when an item keyword follows it, else a field, a
# variant, a struct-literal field, a statement, a match arm or an expression.
ITEM_KEYWORDS = {"mod", "fn", "impl", "struct", "enum", "use", "const", "static", "trait", "type",
                 "macro_rules", "union", "extern", "async", "unsafe", "default"}
CONTEXTUAL = {"default", "union", "macro_rules"}
_VIS = re.compile(r"pub\s*(\([^)]*\))?\s*")
_WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_OPEN, _CLOSE = "([{", ")]}"


def _ws(code: str, i: int) -> int:
    while i < len(code) and code[i].isspace():
        i += 1
    return i


def item_start(code: str, i: int) -> int:
    """The offset of what the attributes ending at `i` cover: whitespace and further outer attributes
    skipped."""
    while True:
        i = _ws(code, i)
        m = _ATTR.match(code, i)
        if not m or m.group(1):
            return i
        close = _close(code, m.end() - 1, "[", "]")
        if close == -1:
            return i
        i = close + 1


def item_keyword(code: str, i: int) -> str | None:
    """The item keyword at `i` (after a visibility), else `None`. A macro invocation needs none: its `;` or
    braced body ends it either way."""
    v = _VIS.match(code, i)
    if v and re.match(r"pub\b", code[i:i + 4]):
        i = v.end()
    m = _WORD.match(code, i)
    if not m or m.group(0) not in ITEM_KEYWORDS:
        return None
    # `default`, `union` and `macro_rules` are contextual: a field may be named so (`union: u8`).
    if m.group(0) in CONTEXTUAL and code[_ws(code, m.end()):_ws(code, m.end()) + 1] == ":":
        return None
    return m.group(0)


def _block_end(code: str, i: int) -> int:
    close = _close(code, i, "{", "}")
    return len(code) if close == -1 else close + 1


def item_end(code: str, i: int) -> int:
    """The end (exclusive) of what the outer attribute ending at `i` covers. `code` has its comments and
    literals blanked.

    An item (an item keyword follows) runs to its `;` or its braced body, commas included (`fn f<A, B>`). Anything
    else (a field, a variant, a struct-literal field, a statement, a match arm) stops at the first `,` or `;`
    outside brackets, before a closer it did not open, or after a braced group that nothing continues
    (`else`, `.`, `?`, `as`)."""
    start = item_start(code, i)
    is_item = item_keyword(code, start) is not None
    if not is_item and code[start:start + 1] == "{":
        return _block_end(code, start)
    depth, k = 0, start
    while k < len(code):
        c = code[k]
        if c in _OPEN:
            if c == "{" and depth == 0:
                end = _block_end(code, k)
                if is_item:
                    return end
                nxt = _ws(code, end)
                if not (code.startswith(("else", "as "), nxt) or code[nxt:nxt + 1] in (".", "?")):
                    return end
                k = end
                continue
            depth += 1
        elif c in _CLOSE:
            if depth == 0:
                return k
            depth -= 1
        elif depth == 0 and c == ";":
            return k + 1
        elif depth == 0 and c == "," and not is_item:
            return k + 1
        k += 1
    return len(code)


def scope_end(code: str, i: int) -> int:
    """The end of the block enclosing offset `i` (an inner attribute's scope): its unmatched `}`, or the end
    of the file."""
    depth = 0
    for k in range(i, len(code)):
        if code[k] == "{":
            depth += 1
        elif code[k] == "}":
            if depth == 0:
                return k
            depth -= 1
    return len(code)


def test_spans(code: str) -> list[tuple[int, int]]:
    """The spans of test-only code in `code` (comments and literals blanked): each item, field, variant or
    statement under a test-only `cfg` (its attribute included), and the scope of an inner `#![cfg(test)]`."""
    spans = []
    for a in attributes(code, code):
        if is_test_cfg(a.meta):
            spans.append((a.start, scope_end(code, a.end) if a.inner else item_end(code, a.end)))
    return spans
