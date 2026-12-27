#!/usr/bin/env python3
"""gov parity_discovery — the spec must be answerable to external reality (enforces D-043).

Every other governance checker validates the spec's INTERNAL consistency: parity_coverage proves the
PRD derives from the parity catalog, capability_coverage proves ruse-native surface is not orphaned,
design_backing proves the derivation is not shallow. All three were green while the hand-authored
parity catalog was missing an entire dimension of the Vim input model, because none of them could
see outside spec/. This checker closes that: the machine-derived inventory under
spec/parity/inventory/ is the census of upstream FACT, and it is checkable against its pin.

The load-bearing rule is DISCOVERY STRICT / CLASSIFICATION LAZY:

  discovery       every item in the declared census scope is enumerated, at the pinned revision.
                  Blocking. This is what makes "we didn't know Select mode existed" impossible.
  classification  what ruse intends for an item. `unclassified` is a legitimate resting state and
                  is NOT a finding — forcing it to zero is how a census consumes a year.

...but classification is locked at SURFACE granularity, which is the rule that would have caught the
original failure. The hand-written VIM-MODE table listed all nine modes and still missed that each
mode is a keymap namespace with its own unmatched-key policy. Classifying five items of a surface
while leaving the rest untouched reproduces exactly that: the omission lives in the part you did not
look at. So once a surface is opened, it is opened whole.

FAILS on: inventory/pin drift, an unknown status value, a silently empty surface, a partially
classified surface, or an upstream-removed item that ruse had already committed to without a
`superseded_by`. WARNS on the legacy hand-authored catalog still acting as a PRD source.

THE DEFAULT RATCHET (#2576), a sibling rule: every shipped default that differs from the pinned nvim has
one owner, a recorded decision. ruse's default for an nvim option is its config key's in
`spec/config-schema.yaml` (the `:set` table's long name, `input/options/set/table.rs`, joined to
`config_key()` in `app/set_exec/config.rs`, the explicit option -> key mapping), else the `:set` table's own
default for an option with no key. Against the inventory's default:
  - differs and `unclassified`      FAILS: record the deviation or follow nvim;
  - differs and any status but `intentionally-different` (a `targeted` option ships nvim's default) FAILS;
  - equal and `intentionally-different` FAILS: a deviation with nothing left to deviate is stale.
Value forms that name the same value (VALUE_FORMS, KEY_CODES, `0` against "0") are equal. Defaults nvim
computes from the machine it ran on (MACHINE_DEFAULTS) are not compared with nvim until #2838 normalises
them; ruse's value for each is pinned instead, so changing one fails until it is judged again. A join that
does not resolve fails too: an arm the parse cannot read (its `Opt::` count differs from the arms read), an
option with no long name, a key the schema lacks, a keyless option whose table default does not parse, an
empty parse.

D-043 rule (2), as amended 2026-12-27: a surface is opened whole or not at all, except `neovim/option`
(RULE_OPENED), which the default ratchet opens item by item until #2840 classifies it whole. On it an item
may be classified only where the ratchet compares it (an option with a ruse default), or by RATCHET_LISTED,
the decided options the ratchet cannot see (no config key and no `:set` option yet), each citing its record.

One upstream cannot be checked the same way. Neovim publishes its surfaces as tables in-tree, so
its census is a parse and `revision` is a real check. Emacs publishes nothing equivalent — its
surfaces exist only in a running image — so its census is a probe against an installed binary, and
`revision` alone would be decorative: the document could name any sha. Such documents declare
`derived_from: runtime-binary` + `binary_version`, and that version must match the pin's
`version_label`. Same discipline ("a census is answerable to its pin"), applied to the artifact
that actually produced the numbers.
Auto-discovered into `ruse gov check`.
"""
from __future__ import annotations

import argparse
import glob
import os
import re
import sys
from collections import Counter, defaultdict

import yaml

from rusekit import render, repo  # noqa: E402

UPSTREAMS = "spec/parity/upstreams.yaml"
FAMILIES = "spec/parity/families.yaml"
INV_GLOB = "spec/parity/inventory/*/*.yaml"
PRD = "spec/PRD.yaml"
LEGACY_GLOB = "docs/parity/*.md"

STATUSES = {"unclassified", "targeted", "deferred", "unsupported", "intentionally-different"}
CONFIG_SCHEMA = "spec/config-schema.yaml"
OPT_TABLE = "apps/tui/src/input/options/set/table.rs"
OPT_KEYS = "apps/tui/src/app/set_exec/config.rs"
# The files whose `const NAME: T = literal;` a `:set` table default may name.
OPT_CONSTS = ("apps/tui/src/input/options/set/table.rs", "apps/tui/src/input/options/display.rs")
# Surfaces the default ratchet opens item by item (D-043 as amended 2026-12-27), until #2840.
RULE_OPENED = {"neovim/option"}
# Classified options of a rule-opened surface that the ratchet cannot compare, and the record of each.
RATCHET_LISTED = {
    "splitbelow": "docs/parity/neovim.md, shipped defaults (#2576); the option is #2836",
    "splitright": "docs/parity/neovim.md, shipped defaults (#2576); the option is #2836",
}
# nvim options whose inventory default is the capturing machine's (its $HOME, $TMPDIR, $SHELL), or derived
# at startup ('shellredir' from 'shell'): not compared with nvim until #2838 normalises both sides. ruse's
# value is pinned here, so a change to it fails until someone judges it against nvim again.
MACHINE_DEFAULTS = {
    "backupdir": ".,$XDG_STATE_HOME/ruse/backup//",
    "backupskip": "/tmp/*,$TMPDIR/*,$TMP/*,$TEMP/*",
    "directory": "",
    "shell": "$SHELL",
    "shellredir": ">%s 2>&1",
}
# A config key whose value names an option value in another form (`editor.indent_style` is 'expandtab').
VALUE_FORMS = {"editor.indent_style": {"space": True, "tab": False}}
# Key names a config default spells where nvim's inventory has the key code ('wildchar').
KEY_CODES = {"<tab>": 9, "<c-z>": 26, "<esc>": 27}
_TABLE_DEF = re.compile(r'\bdef\(\s*Opt::(\w+),\s*"([a-z]+)"')
_KEY_ARM = re.compile(r'((?:Opt::\w+\s*\|\s*)*Opt::\w+)\s*=>\s*"([a-z_]+\.[a-z_.]+)"')
_OPT_VAL = re.compile(r'OptVal::(Bool|Num|Str|text|Text)\(\s*([^()]*?)\s*\)')
_CONST = re.compile(r'\bconst (\w+): [^=]+= ("(?:[^"\\]|\\.)*"|[^;]+);')
# Statuses that mean "ruse committed to this item" — losing one upstream is a migration event.
COMMITTED = {"targeted", "intentionally-different"}
LEGACY_ID_RE = re.compile(r"^(?:VIM|NVIM|EMACS|COM|TERM|WS|REM|ECO|NAT)-[A-Z0-9][A-Z0-9-]*$")


def _norm_version(s: str) -> str:
    """`emacs-30.2`, `v30.2` and `30.2` name the same release; compare the numeric core only."""
    m = re.search(r"\d+(?:\.\d+)*", str(s))
    return m.group(0) if m else str(s)


def _load(path: str) -> dict:
    try:
        with open(repo.path(path), encoding="utf-8") as fh:
            return yaml.safe_load(fh) or {}
    except FileNotFoundError:
        return {}


def inventories() -> list[tuple[str, str, dict]]:
    """(editor, file, parsed) for every generated inventory."""
    out = []
    for path in sorted(glob.glob(repo.path(INV_GLOB))):
        out.append((os.path.basename(os.path.dirname(path)),
                    repo.rel(path),
                    yaml.safe_load(open(path, encoding="utf-8")) or {}))
    return out


def _prd_parity_refs() -> set[str]:
    """Every value under any `parity:` key in the PRD (trace.parity)."""
    acc: set[str] = set()

    def walk(node):
        if isinstance(node, dict):
            for k, v in node.items():
                if k == "parity" and isinstance(v, list):
                    acc.update(str(x) for x in v)
                else:
                    walk(v)
        elif isinstance(node, list):
            for v in node:
                walk(v)

    walk(_load(PRD))
    return acc


def same_default(key: str, nvim, ruse) -> bool:
    """Whether a default `ruse` (of config key `key`, or None) names the nvim default `nvim`."""
    if key in VALUE_FORMS and ruse in VALUE_FORMS[key]:
        ruse = VALUE_FORMS[key][ruse]
    if isinstance(nvim, bool) or isinstance(ruse, bool):
        return nvim is ruse
    if isinstance(nvim, int) and isinstance(ruse, str):
        return KEY_CODES.get(ruse.lower()) == nvim or ruse == str(nvim)
    return nvim == ruse


def _config_key_body(keys_src: str) -> str:
    """The match of `config_key()`, where its arms are: from the fn to its `_ =>` arm."""
    start = keys_src.find("fn config_key")
    if start < 0:
        return ""
    end = keys_src.find("_ =>", start)
    return keys_src[start:end if end > 0 else len(keys_src)]


def option_keys(table_src: str, keys_src: str, schema: dict) -> tuple[dict[str, str], list[str]]:
    """The nvim long name -> config key mapping ruse ships, and why any arm of it does not resolve."""
    names = dict(_TABLE_DEF.findall(table_src))
    out, problems = {}, []
    body = _config_key_body(keys_src)
    read = 0
    for opts, key in _KEY_ARM.findall(body):
        for opt in re.findall(r"Opt::(\w+)", opts):
            read += 1
            if opt not in names:
                problems.append(f"Opt::{opt} -> {key}: no `def(Opt::{opt}, \"name\"` in {OPT_TABLE}")
            elif key not in schema:
                problems.append(f"Opt::{opt} -> {key}: {CONFIG_SCHEMA} has no such key")
            else:
                out[names[opt]] = key
    if (tokens := len(re.findall(r"Opt::\w+", body))) != read:
        problems.append(f"{OPT_KEYS}: config_key() names {tokens} Opt:: but {read} were read as arms: "
                        f"an arm in a shape the ratchet cannot parse")
    if not out:
        problems.append(f"no option -> key mapping parsed from {OPT_KEYS} and {OPT_TABLE}")
    return out, problems


def _literal(raw: str, consts: dict[str, str]):
    """A Rust literal (or a `const` naming one, through one path) as Python, or None."""
    raw = raw.strip()
    for _ in range(3):
        name = raw.rsplit("::", 1)[-1]
        if name in consts:
            raw = consts[name].strip()
            continue
        break
    if raw in ("true", "false"):
        return raw == "true"
    if re.fullmatch(r"-?[0-9_]+", raw):
        return int(raw.replace("_", ""))
    if len(raw) >= 2 and raw[0] == raw[-1] == '"':
        return _unescape(raw[1:-1])
    return None


_ESCAPES = {"\\\\": "\\", '\\"': '"', "\\t": "\t", "\\n": "\n"}


def _unescape(body: str):
    """A Rust string literal's text, for the escapes a `:set` default uses (\\\\ \\" \\t \\n); None on any
    other escape, which this parse does not read rather than misread."""
    out, k = [], 0
    while k < len(body):
        if body[k] != "\\":
            out.append(body[k])
            k += 1
            continue
        esc = body[k:k + 2]
        if esc not in _ESCAPES:
            return None
        out.append(_ESCAPES[esc])
        k += 2
    return "".join(out)


def table_defaults(table_src: str, consts_src: str = "") -> tuple[dict[str, object], list[str]]:
    """Each `:set` option's ruse default (the second OptVal of its `def(`), None where it does not parse; and
    a problem when an entry's `def(` is in a shape the parse cannot read (its name not a literal)."""
    consts = dict(_CONST.findall(table_src + "\n" + consts_src))
    starts = [m for m in _TABLE_DEF.finditer(table_src)]
    problems = []
    if (entries := len(re.findall(r"(?m)^\s*def\(", table_src))) != len(starts):
        problems.append(f"{OPT_TABLE}: {entries} `def(` entries but {len(starts)} were read: an entry in a "
                        f"shape the ratchet cannot parse")
    out = {}
    for k, m in enumerate(starts):
        end = starts[k + 1].start() if k + 1 < len(starts) else len(table_src)
        vals = _OPT_VAL.findall(table_src[m.start():end])
        out[m.group(2)] = _literal(vals[1][1], consts) if len(vals) >= 2 else None
    return out, problems


def ruse_defaults(mapping: dict[str, str], schema: dict, table: dict[str, object]) -> tuple[dict, list[str]]:
    """{nvim name: (where ruse's default lives, the value)}: its config key's, else the `:set` table's."""
    out, problems = {}, []
    for name, value in table.items():
        if name in mapping:
            out[name] = (mapping[name], (schema.get(mapping[name]) or {}).get("default"))
        elif value is None and name not in MACHINE_DEFAULTS:
            problems.append(f"{OPT_TABLE}: the default of '{name}' (no config key) does not parse")
        else:
            out[name] = (OPT_TABLE, value)
    for name, key in mapping.items():
        out.setdefault(name, (key, (schema.get(key) or {}).get("default")))
    return out, problems


def default_findings(items: list[dict], defaults: dict[str, tuple]) -> list[tuple]:
    """(id, why) of each option the ratchet fails, see the module docstring."""
    out = []
    for i in items:
        name, st = i.get("option"), i.get("status", "unclassified")
        if name in RATCHET_LISTED and name in defaults:
            out.append((i.get("id"), f"is in RATCHET_LISTED, but ruse now has a default for it "
                                     f"({defaults[name][0]}): drop it from the list, the ratchet compares it"))
            continue
        if name not in defaults:
            if st != "unclassified" and name not in RATCHET_LISTED:
                out.append((i.get("id"), f"is '{st}', but ruse has no default for it to compare and "
                                         f"RATCHET_LISTED does not name it (D-043, rule-opened surface)"))
            continue
        where, ruse = defaults[name]
        nvim = i.get("default")
        if name in MACHINE_DEFAULTS:
            if st != "unclassified":
                out.append((i.get("id"), f"is '{st}', but a machine-form default is not compared until #2838, "
                                         f"so nothing backs its classification (D-043 as amended)"))
            elif ruse != MACHINE_DEFAULTS[name]:
                out.append((i.get("id"), f"ruse's machine-form default {ruse!r} ({where}) is not the judged "
                                         f"{MACHINE_DEFAULTS[name]!r}: judge it against nvim's (#2838)"))
            continue
        same = same_default(where, nvim, ruse)
        if not same and st == "unclassified":
            out.append((i.get("id"), f"ruse ships {ruse!r} ({where}), nvim {nvim!r}, and the option is "
                                     f"unclassified: record the deviation (intentionally-different, a row in "
                                     f"docs/parity/neovim.md) or follow nvim (#2576)"))
        elif not same and st != "intentionally-different":
            out.append((i.get("id"), f"is '{st}', but ruse ships {ruse!r} ({where}) and nvim {nvim!r}"))
        elif same and st == "intentionally-different":
            out.append((i.get("id"), f"is intentionally-different, but ruse ships nvim's {nvim!r} ({where}): "
                                     f"the deviation is stale"))
    return out


def _read(path: str) -> str:
    try:
        with open(repo.path(path), encoding="utf-8") as fh:
            return fh.read()
    except FileNotFoundError:
        return ""


def default_ratchet(invs: list[tuple[str, str, dict]]) -> tuple[list[tuple], list[str]]:
    """The default ratchet over the nvim option inventory: (findings, mapping problems)."""
    doc = next((d for e, _, d in invs if e == "neovim" and d.get("surface") == "option"), None)
    if doc is None:
        return [], []
    schema = _load(CONFIG_SCHEMA).get("settings") or {}
    table_src = _read(OPT_TABLE)
    mapping, problems = option_keys(table_src, _read(OPT_KEYS), schema)
    table, parse = table_defaults(table_src, "\n".join(_read(f) for f in OPT_CONSTS[1:]))
    defaults, more = ruse_defaults(mapping, schema, table)
    return default_findings(doc.get("items") or [], defaults), problems + parse + more


def check() -> dict:
    ups = (_load(UPSTREAMS).get("upstreams") or {})
    invs = inventories()

    pin_drift, bad_status, empty_surface, partial, orphan_gone = [], [], [], [], []
    binary_drift = []
    totals = Counter()
    per_surface: dict[str, Counter] = defaultdict(Counter)

    for editor, relpath, doc in invs:
        want = (ups.get(editor) or {}).get("revision")
        got = doc.get("revision")
        if want and got and want != got:
            pin_drift.append((relpath, str(got)[:12], str(want)[:12]))

        # A RUNTIME-DERIVED census has no tree to diff against, so `revision` alone proves nothing:
        # the document could name any sha and be probed from any build. Emacs is censused this way
        # (its surfaces exist only in a running image — upstreams.yaml#source_of_record). So such a
        # document must declare the binary it came from, and that binary must be the pinned release.
        # Without this, the pin discipline that catches Neovim drift is decorative for Emacs.
        if doc.get("derived_from") == "runtime-binary":
            label = (ups.get(editor) or {}).get("version_label") or doc.get("version_label") or ""
            binver = doc.get("binary_version")
            if not binver:
                binary_drift.append((relpath, "(absent)", label))
            elif _norm_version(binver) != _norm_version(label):
                binary_drift.append((relpath, str(binver), label))

        items = doc.get("items") or []
        surface = doc.get("surface") or relpath
        if not items:
            empty_surface.append(relpath)
            continue

        # A surface may be enumerated OR explicitly declared non-enumerable (upstream states the
        # namespace as a rule, not a table — terminal mode). Both are honest; silence is not.
        real = [i for i in items if i.get("enumerable") is not False]
        if not real and not any(i.get("enumerable") is False for i in items):
            empty_surface.append(relpath)

        for i in items:
            st = i.get("status", "unclassified")
            if st not in STATUSES:
                bad_status.append((relpath, i.get("id"), st))
            totals[st] += 1
            key = f"{editor}/{i.get('surface') or surface}"
            per_surface[key][st] += 1
            if i.get("upstream_gone") and st in COMMITTED and not i.get("superseded_by"):
                orphan_gone.append((relpath, i.get("id"), st))

    # Surface-granularity classification lock: opened whole, or not opened.
    for key, counts in sorted(per_surface.items()):
        classified = sum(v for k, v in counts.items() if k != "unclassified")
        unclassified = counts.get("unclassified", 0)
        if classified and unclassified and key not in RULE_OPENED:
            partial.append((key, classified, unclassified))
    unjudged, mapping_problems = default_ratchet(invs)

    # families.yaml declares, per family, what census state each upstream is in. That claim is what a
    # reader trusts when they see `census_status: measured` — and it drifted: six families said
    # `vim: pinned` while coverage.yaml said `not-surveyed`, because nothing compared the two files.
    # A family asserting an upstream is surveyed when no inventory exists is the same defect class as
    # the catalog reporting 100% coverage of a surface it never enumerated, one level up.
    surveyed = {e for e, _, _ in invs}
    family_claims = []
    fam_doc = _load(FAMILIES)
    for fid, fam in sorted((fam_doc.get("families") or {}).items()):
        for editor, claim in sorted((fam.get("upstreams") or {}).items()):
            if editor in ups:
                want = "pinned" if editor in surveyed else "not-surveyed"
            else:
                want = "not-in-census"
            if claim != want:
                family_claims.append((fid, editor, str(claim), want))

    legacy_ids = set()
    for path in sorted(glob.glob(repo.path(LEGACY_GLOB))):
        for line in open(path, encoding="utf-8"):
            line = line.strip()
            if line.startswith("|") and "---" not in line:
                first = line.strip("|").split("|")[0].strip()
                if LEGACY_ID_RE.match(first):
                    legacy_ids.add(first)
    legacy_in_prd = legacy_ids & _prd_parity_refs()

    return {
        "editors": sorted({e for e, _, _ in invs}),
        "files": len(invs),
        "totals": totals,
        "pin_drift": pin_drift,
        "binary_drift": binary_drift,
        "family_claims": family_claims,
        "bad_status": bad_status,
        "empty_surface": empty_surface,
        "partial": partial,
        "orphan_gone": orphan_gone,
        "unjudged_defaults": unjudged,
        "mapping_problems": mapping_problems,
        "legacy_in_prd": legacy_in_prd,
        "surfaces": len(per_surface),
    }


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="gov parity_discovery")
    ap.add_argument("--list-unclassified", action="store_true",
                    help="print surfaces with unclassified items (the lazy-classification backlog)")
    args = ap.parse_args(argv or [])

    r = check()
    t = r["totals"]
    discovered = sum(t.values())

    if args.list_unclassified:
        for editor, _, doc in inventories():
            for i in doc.get("items") or []:
                if i.get("status", "unclassified") == "unclassified":
                    print(f"{editor}\t{i.get('surface')}\t{i.get('id')}")
        return 0

    render.heading("gov parity_discovery (upstream census -> spec)")
    if not r["files"]:
        render.warn("no inventory yet — run tools/parity/fetch.py then tools/parity/extract_*.py")
        return 0

    render.field("Surveyed upstreams", ", ".join(r["editors"]) or "none")
    render.field("Items discovered", str(discovered))
    render.field("Classified", f"{discovered - t.get('unclassified', 0)} "
                               f"(unclassified {t.get('unclassified', 0)} — expected, not a finding)")
    render.field("Surfaces", str(r["surfaces"]))

    for relpath, got, want in r["pin_drift"]:
        render.bullet(f"{relpath}: generated from {got} but upstreams.yaml pins {want} — "
                      f"regenerate; a census against an unpinned revision proves nothing", mark="!")
    for relpath, got, want in r["binary_drift"]:
        render.bullet(f"{relpath}: runtime-derived census probed from binary {got} but the pin is "
                      f"{want} — an R-primary surface is only as pinned as the binary it came from; "
                      f"install {want} and regenerate, or bump the pin", mark="!")
    for relpath, iid, st in r["bad_status"]:
        render.bullet(f"{relpath}: {iid} has status '{st}' — must be one of {sorted(STATUSES)}", mark="!")
    for relpath in r["empty_surface"]:
        render.bullet(f"{relpath}: surface enumerated 0 items and is not declared non-enumerable — "
                      f"upstream restructured or the extractor drifted", mark="!")
    for key, c, u in r["partial"]:
        render.bullet(f"{key}: partially classified ({c} classified, {u} unclassified) — a surface is "
                      f"opened whole or not at all; the omission always lives in the part you skipped",
                      mark="!")
    for fid, editor, claim, want in r["family_claims"]:
        render.bullet(f"families.yaml {fid}: claims `{editor}: {claim}` but the evidence layer says "
                      f"`{want}` — a family's upstreams map states the UPSTREAM's census state, and a "
                      f"reader takes census_status: measured on faith from it", mark="!")
    for relpath, iid, st in r["orphan_gone"]:
        render.bullet(f"{relpath}: {iid} is '{st}' but vanished upstream and has no superseded_by", mark="!")

    for iid, why in r["unjudged_defaults"]:
        render.bullet(f"{iid}: {why}", mark="!")
    for problem in r["mapping_problems"]:
        render.bullet(f"default ratchet: {problem}", mark="!")

    blocking = (r["pin_drift"] or r["binary_drift"] or r["bad_status"] or r["empty_surface"]
                or r["partial"] or r["orphan_gone"] or r["family_claims"] or r["unjudged_defaults"]
                or r["mapping_problems"])
    if blocking:
        render.fail("the census is not answerable to its pin")
        return 1

    if r["legacy_in_prd"]:
        render.warn(f"migration debt: {len(r['legacy_in_prd'])} hand-authored parity ID(s) in "
                    f"docs/parity/*.md are still cited by PRD trace.parity. They are unverified "
                    f"against any upstream pin (D-043). Burn down per pillar: classify the census "
                    f"surface, write its contract, repoint trace.parity, drop the legacy row. This "
                    f"becomes blocking per-surface once that surface is classified — not globally, so "
                    f"the first contract does not turn the whole build red")
    render.ok(f"{discovered} upstream items enumerated at their pinned revision; "
              f"{r['surfaces']} surfaces, none partially classified but the rule-opened "
              f"{', '.join(sorted(RULE_OPENED))}; no unjudged default")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
