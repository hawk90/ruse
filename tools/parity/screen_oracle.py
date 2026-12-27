#!/usr/bin/env python3
"""Screen differential oracle (#2103 item 1, D-095): what pinned Neovim shows in its windows.

For each screen fixture (lines, terminal size, options, keys, optional resizes) this runs the pinned nvim
headless, feeds the keys, and reads the default grid with `screenstring()` after `:redraw!`: the text of every
window row (the rows above the global status line), and the caret cell. The corpus it writes is compared with
ruse's frame (`Headless::screen()`) by apps/tui/tests/screen/parity.rs, under the known-divergence ratchet
(tests/parity/screen/known-divergences.txt).

WHY `screenstring()` AND NOT `--embed` (D-095): it needs no msgpack-RPC client (Python's stdlib has none; D-034),
reads the composited default grid (splits included, `ext_multigrid` off) synchronously after the keys, and gives
a wide glyph's right half as `""`, as ruse's golden leaves it out. The caret is `win_screenpos(0)` plus
`winline()`/`wincol()` (`screenpos()` gives a tab's first cell, not where the caret is). Attributes are not
read yet (text first); `--embed` is the upgrade path if they need more than `nvim__inspect_cell`.

THE NORMALISATION, the same for every fixture (stated once; the Rust test states the ruse half):
    nvim runs `-u NONE -i NONE -n` with `laststatus=3` (one global bar and `─` dividers, as ruse), `scrolloff=5`
    (ruse's default), `splitright splitbelow` (where ruse opens a split, #634), and a `'foldtext'` that paints
    ruse's summary `▸ N lines: text` (#637), so a closed fold is compared by its row, its width and its fill,
    not by its summary's words. Only the window rows are compared: the last two rows (ruse's bar, nvim's global
    status line, and the command line) are ruse-only or message text. The oracle cannot see a message: headless
    nvim writes them to stdout, not to its grid. A ruse message that grows over the windows shows as a divergence
    in the window rows (#2579). A fixture's `set` runs in both editors (nvim's `:set`, ruse's
    `Headless::set_options`).

THE FEED is oracle.py's contract (#1622), its Lua copied here as text (oracle.py is not edited by this tool's
PRs; tools/tests/test_screen_oracle.py fails when the two copies' code drifts apart): by default one batch,
`nvim_feedkeys(keys, 'xt')`; with `"feed": "typed"` one key per event-loop turn (`nvim_input`), read once nvim
is idle. Every fixture is also captured the other way: a batch fixture whose typed answer differs, or a typed
one whose batch answer is the same, is refused (`feed_problems`), so the corpus never holds a feed artifact.

Fixture inputs: tools/parity/fixtures/screen/i<issue>.jsonl, one JSON object per line:
    {"name": "scr_wrap", "lines": ["..."], "size": [cols, rows], "keys": "$",
     "set": "nu lbr"?, "feed": "typed"?, "resize": [[cols, rows], ...]?}
A fixture's keys must end in Normal mode without an error message (`v:errmsg`): a fixture that errs in nvim
is a typo, not evidence. `resize` steps run after the keys; each step's frame is recorded too.

Stdlib only (D-034). The corpus is JSON, a subset of YAML 1.2.

Usage:
    python3 tools/parity/screen_oracle.py --selftest        # non-corruption + determinism + feed check
    python3 tools/parity/screen_oracle.py --generate [PATH]  # capture tests/parity/screen/fixtures/corpus.yaml
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
# The pin check and the binary choice are oracle.py's, imported, never copied: one rule for which nvim is
# evidence (#2208).
from oracle import OracleError, Unsettled, assert_pin, keys_problem, nvim_binary, nvim_version, read_pin  # noqa: E402
sys.path.append(str(Path(__file__).resolve().parents[1]))
from rusekit import live_paths  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
FIXTURE_DIR = Path(__file__).resolve().parent / "fixtures" / "screen"
DEFAULT_CORPUS = REPO_ROOT / "tests" / "parity" / "screen" / "fixtures" / "corpus.yaml"
KNOWN_DIVERGENCES = REPO_ROOT / "tests" / "parity" / "screen" / "known-divergences.txt"
_ISSUE_FILE = re.compile(r"i([1-9][0-9]*)\.jsonl")
FEEDS = ("typed",)
FIXTURE_KEYS = {"name", "lines", "size", "keys", "set", "feed", "resize"}
# The options every run starts from (see THE NORMALISATION).
BASE_SET = "laststatus=3 scrolloff=5 splitright splitbelow"
# ruse's fold summary (`folds::summary`): `▸ N lines: text`, the first line trimmed, `▸ N lines` when it is
# blank. #637 tracks nvim's own default `+--  N lines: text`.
FOLDTEXT = (
    "printf('▸ %d lines', v:foldend - v:foldstart + 1)"
    " .. (trim(getline(v:foldstart)) ==# '' ? '' : ': ' .. trim(getline(v:foldstart)))"
)

INVOKE = (
    "RUSE_ORACLE_PROBE=<script> nvim --headless -u NONE -i NONE -n -V1 "
    "-c \"lua dofile(os.getenv('RUSE_ORACLE_PROBE'))\" -c 'qa!'"
)

_LUA = r"""
local input = vim.json.decode([==[ %s ]==])
local function answer(t)
  local f = assert(io.open(input.answer, 'w'))
  f:write(vim.json.encode(t))
  f:close()
end
vim.o.columns = input.size[1]
vim.o.lines = input.size[2]
vim.cmd('set ' .. input.base)
vim.o.foldtext = input.foldtext
vim.api.nvim_buf_set_lines(0, 0, -1, false, input.lines)
vim.api.nvim_win_set_cursor(0, {1, 0})
if input.set ~= nil and input.set ~= '' then
  vim.cmd('set ' .. input.set)
end
vim.v.errmsg = ''
-- One frame: the window rows' text (every row above the global status line and the command line) and the
-- caret cell, 0-based. Read only, after `:redraw!`; a wide glyph's right half is "" (left out, as ruse's golden
-- leaves it), trailing blanks are trimmed.
local function frame()
  vim.cmd('redraw!')
  local rows = {}
  for r = 1, vim.o.lines - 2 do
    local cells = {}
    for c = 1, vim.o.columns do
      cells[#cells + 1] = vim.fn.screenstring(r, c)
    end
    local row = table.concat(cells):gsub(' +$', '')
    rows[#rows + 1] = row
  end
  local wp = vim.fn.win_screenpos(0)
  return { text = rows, caret = { wp[1] - 1 + vim.fn.winline() - 1, wp[2] - 1 + vim.fn.wincol() - 1 },
           skipcol = vim.fn.winsaveview().skipcol }
end
local function observe()
  local st = {
    mode = vim.api.nvim_get_mode().mode,
    emsg = vim.v.errmsg,
    frames = { frame() },
  }
  for _, sz in ipairs(input.resize or {}) do
    vim.o.columns = sz[1]
    vim.o.lines = sz[2]
    st.frames[#st.frames + 1] = frame()
  end
  answer(st)
end
local tc = vim.api.nvim_replace_termcodes(input.keys, true, true, true)
-- THE TYPED FEED: copied as text from tools/parity/oracle.py's probe (#1622), which documents each step.
if input.typed then
  vim.o.inccommand = ''
  local keys, i = {}, 1
  while i <= #input.keys do
    local tok
    local s, e = input.keys:find('^<[^<>]+>', i)
    if s ~= nil then
      local cand = input.keys:sub(s, e)
      if vim.api.nvim_replace_termcodes(cand, true, true, true) ~= cand then
        tok = cand
        i = e + 1
      end
    end
    if tok == nil then
      local c = input.keys:match('^[%%z\1-\127\194-\244][\128-\191]*', i)
      tok = c == '<' and '<lt>' or c
      i = i + #c
    end
    keys[#keys + 1] = tok
  end
  local n = 0
  local unsettled = false
  local function type_next()
    n = n + 1
    if n <= #keys then vim.api.nvim_input(keys[n]) end
  end
  local ctrl_c_due = false
  local function next_is_ctrl_c()
    local tc = vim.api.nvim_replace_termcodes(keys[n + 1], true, true, true)
    return tc == '\3' or tc == '\128\252\4C'
  end
  local function in_prompt()
    local m = vim.api.nvim_get_mode().mode
    if m:sub(1, 1) == 'r' then return true end
    if m:sub(1, 1) ~= 'c' then return false end
    local t = vim.fn.getcmdtype()
    return t ~= ':' and t ~= '/' and t ~= '?'
  end
  local patience = (vim.o.timeout and vim.o.timeoutlen or 0) + 1000
  local since, escapes = nil, 0
  local function give_up()
    if not unsettled then
      unsettled = true
      answer({ unsettled = true })
    end
  end
  local timer = assert(vim.uv.new_timer())
  timer:start(0, 1, function()
    if ctrl_c_due then
      ctrl_c_due = false
      type_next()
      return
    end
    if not vim.api.nvim_get_mode().blocking then
      since = nil
      return
    end
    if n < #keys then
      type_next()
      return
    end
    if unsettled then
      if escapes < 100 then
        escapes = escapes + 1
        vim.api.nvim_input('<Esc>')
      end
      return
    end
    since = since or vim.uv.now()
    if vim.uv.now() - since >= patience then
      give_up()
    end
  end)
  local idle_since = nil
  local armed, armed_since = nil, nil
  local function step()
    if unsettled then
      timer:stop()
      vim.cmd('qa!')
      return
    end
    if vim.fn.getchar(1) ~= 0 or ctrl_c_due then
      vim.defer_fn(step, 1)
      return
    end
    if n < #keys and next_is_ctrl_c() then
      ctrl_c_due = true
      vim.defer_fn(step, 1)
      return
    end
    if n < #keys then
      type_next()
      vim.schedule(step)
      return
    end
    local st = vim.fn.state()
    local prompt = in_prompt()
    if st == '' and not prompt then
      timer:stop()
      timer:close()
      observe()
      vim.cmd('qa!')
      return
    end
    if st:find('o') and not prompt then
      local now = table.concat({ vim.api.nvim_get_mode().mode, vim.b.changedtick,
        unpack(vim.api.nvim_win_get_cursor(0)) }, ' ')
      if now ~= armed then
        armed, armed_since = now, vim.uv.now()
      elseif vim.uv.now() - armed_since >= patience then
        timer:stop()
        timer:close()
        observe()
        vim.cmd('qa!')
        return
      end
      vim.defer_fn(step, 1)
      return
    end
    armed = nil
    idle_since = idle_since or vim.uv.now()
    if vim.uv.now() - idle_since >= patience then
      give_up()
    end
    vim.defer_fn(step, 1)
  end
  vim.schedule(step)
  _G.ruse_typing = true
  return
end
vim.api.nvim_feedkeys(tc, 'xt', false)
observe()
"""


def _nvim(payload: dict) -> dict:
    """One fresh `nvim` process over `payload`; the probe's JSON answer. As oracle.py's `_nvim`: the probe runs
    from `-c` (not `-l`, #2332) and answers in a file of its own."""
    with tempfile.TemporaryDirectory(prefix="ruse-screen-oracle-") as tmp:
        script = Path(tmp) / "probe.lua"
        answer = Path(tmp) / "answer.json"
        script.write_text(_LUA % json.dumps({**payload, "answer": str(answer)}), encoding="utf-8")
        try:
            proc = subprocess.run(
                [nvim_binary(), "--headless", "-u", "NONE", "-i", "NONE", "-n", "-V1",
                 "-c", "lua dofile(os.getenv('RUSE_ORACLE_PROBE'))",
                 "-c", ("lua if not _G.ruse_typing then vim.cmd('qa!') end" if payload.get("typed")
                        else "qa!")],
                capture_output=True,
                text=True,
                timeout=int(os.environ.get("RUSE_ORACLE_TIMEOUT", "30")),
                stdin=subprocess.DEVNULL,
                env={**os.environ, "RUSE_ORACLE_PROBE": str(script)},
            )
        except subprocess.TimeoutExpired as exc:
            raise OracleError(f"nvim timed out on keys={payload['keys']!r}") from exc
        got = answer.read_text(encoding="utf-8") if answer.exists() else ""
    if got and json.loads(got).get("unsettled"):
        raise Unsettled(f"typed, the keys {payload['keys']!r} end inside a command that waits for a key")
    if proc.returncode != 0 or not got:
        raise OracleError(
            f"nvim failed (rc={proc.returncode}) on keys={payload['keys']!r}: "
            f"{(proc.stderr + proc.stdout).strip() or '<no output>'}"
        )
    return json.loads(got)


def run_screen(spec: dict, typed: bool | None = None) -> dict:
    """The pinned nvim's frames for `spec`: `{"mode", "emsg", "frames": [{"text", "caret", "skipcol"}]}`,
    the first frame after the keys, then one per `resize` step. `typed` overrides the fixture's feed."""
    if typed is None:
        typed = feeds_typed(spec)
    cols, rows = spec["size"]
    return _nvim({
        "lines": spec["lines"],
        "size": [cols, rows],
        "keys": spec["keys"],
        "set": spec.get("set", ""),
        "resize": spec.get("resize", []),
        "base": BASE_SET,
        "foldtext": FOLDTEXT,
        "typed": typed,
    })


def feeds_typed(spec: dict) -> bool:
    """Whether `spec`'s keys are typed one per event-loop turn (`"feed": "typed"`)."""
    return spec.get("feed") == "typed"


def fixture_problem(spec: object) -> str | None:
    """Why `spec` is not a screen fixture, or None."""
    if not isinstance(spec, dict):
        return "a fixture is a JSON object"
    missing = [k for k in ("name", "lines", "size", "keys") if k not in spec]
    if missing:
        return f"a fixture needs {', '.join(missing)}"
    if unknown := sorted(set(spec) - FIXTURE_KEYS):
        return f"unknown keys {', '.join(unknown)}"
    if not isinstance(spec["lines"], list) or not all(isinstance(ln, str) for ln in spec["lines"]):
        return "`lines` is a list of strings"

    def size_ok(s: object) -> bool:
        return (isinstance(s, list) and len(s) == 2 and all(isinstance(v, int) for v in s)
                and 12 <= s[0] <= 500 and 3 <= s[1] <= 200)

    if not size_ok(spec["size"]):
        return "`size` is [cols, rows]: at least 12 columns (nvim's E594) and 3 rows (a window row, the bar, the command line)"
    if not isinstance(spec.get("resize", []), list) or not all(size_ok(s) for s in spec.get("resize", [])):
        return "`resize` is a list of [cols, rows]"
    if "feed" in spec and spec["feed"] not in FEEDS:
        return f"`feed` {spec['feed']!r} is not one of {', '.join(FEEDS)}"
    if problem := keys_problem(spec["keys"]):
        return problem
    if "|" in spec.get("set", ""):
        return "`set` is one :set line, without `|`"
    if held := sorted(set_option_names(spec.get("set", "")) & NORMALISED):
        return f"`set` changes {', '.join(held)}, which the normalisation holds (BASE_SET)"
    # ruse ships 'tabstop' 4 (editor.tab_width), nvim 8: a fixture with a tab, in its lines or typed by its keys,
    # names the width it compares.
    has_tab = (any("\t" in ln for ln in spec["lines"]) or "\t" in spec["keys"]
               or "<tab>" in spec["keys"].lower())
    if has_tab and not set_option_names(spec.get("set", "")) & {"ts", "tabstop"}:
        return "a fixture with a tab sets 'tabstop' (`set`: `ts=N`): ruse ships 4, nvim 8"
    return None


# The options BASE_SET holds, and the screen's size and bars, short and long names: a fixture's `set` may not
# change them (the size is `size` and `resize`; ruse has no tab line or window bar).
NORMALISED = {"ls", "laststatus", "ch", "cmdheight", "so", "scrolloff", "spr", "splitright", "sb", "splitbelow",
              "lines", "columns", "co", "window", "wi", "stal", "showtabline", "wbr", "winbar"}


def set_option_names(args: str) -> set[str]:
    """The option names a `:set` line names (`nonu` and `invnu` name `nu`; `ts=4`, `sw+=2`, `list!` and `so&`
    name `ts`, `sw`, `list`, `so`)."""
    names = set()
    for arg in args.split():
        name = re.match(r"[A-Za-z0-9_]*", arg).group(0)
        if name not in NORMALISED and name.startswith(("no", "inv")) and not re.search(r"[=:^+\-]", arg):
            name = name[3:] if name.startswith("inv") else name[2:]
        names.add(name)
    return names


def fixture_files(directory: Path = FIXTURE_DIR) -> list[Path]:
    """The `i<issue>.jsonl` files of `directory`, by issue number; dotfiles (`.DS_Store`) are
    skipped, and any other name is an error."""
    found: list[tuple[int, Path]] = []
    for path in directory.iterdir():
        if path.name.startswith("."):
            continue
        m = _ISSUE_FILE.fullmatch(path.name)
        if not m:
            raise OracleError(f"{path}: not a screen fixture file name (i<issue>.jsonl)")
        found.append((int(m.group(1)), path))
    return [p for _, p in sorted(found)]


def load_fixtures(directory: Path = FIXTURE_DIR) -> list[dict]:
    """Every screen fixture, in load order; a malformed line names its file and line, and a name is unique."""
    fixtures: list[dict] = []
    for path in fixture_files(directory):
        for n, line in enumerate(path.read_text(encoding="utf-8").split("\n"), 1):
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            try:
                spec = json.loads(line)
            except json.JSONDecodeError as exc:
                raise OracleError(f"{path}:{n}: {exc}") from exc
            if problem := fixture_problem(spec):
                raise OracleError(f"{path}:{n}: {problem}")
            fixtures.append(spec)
    names = [f["name"] for f in fixtures]
    if dupes := sorted({n for n in names if names.count(n) > 1}):
        raise OracleError(f"duplicate screen fixture names: {', '.join(dupes)}")
    return fixtures


def settled_problem(spec: dict, got: dict) -> str | None:
    """Why `got` (a `run_screen` answer) is no evidence for `spec`, or None: the keys must end in Normal mode
    with no error message, or the fixture's keys do not do what it means."""
    if got["mode"] != "n":
        return f"`{spec['name']}`: the keys end in mode {got['mode']!r}, not Normal"
    if got["emsg"]:
        return f"`{spec['name']}`: the keys raised {got['emsg']!r} in nvim"
    return None


def listed_divergences(path: Path = KNOWN_DIVERGENCES) -> set[str]:
    """The fixture names the screen known-divergences list holds (its ratchet: screen_parity.rs)."""
    if not path.exists():
        return set()
    return {ln.split("#", 1)[0].strip() for ln in path.read_text(encoding="utf-8").splitlines()} - {""}


def feed_problems(specs: list[dict], frames: dict[str, list], run=None) -> list[str]:
    """The #1622 rule for screen fixtures, one string per problem. `frames` is each fixture's recorded frames
    (under its own feed); `run(spec, typed)` captures them under the other feed.

    - A batch fixture whose typed frames differ: the batch answer is a feed artifact; type it.
    - A typed fixture whose batch frames are the same: nothing to remove; drop its `feed`."""
    if run is None:
        run = lambda spec, typed: run_screen(spec, typed)["frames"]  # noqa: E731
    problems = []
    for spec in specs:
        name = spec["name"]
        mine = frames[name]
        try:
            other = run(spec, not feeds_typed(spec))
        except Unsettled:
            problems.append(f"`{name}`: typed, its keys end unsettled")
            continue
        if feeds_typed(spec) and other == mine:
            problems.append(f"`{name}` is typed, but fed in one batch nvim shows the same: drop its `feed`")
        elif not feeds_typed(spec) and other != mine:
            problems.append(f"`{name}`: typed key by key nvim shows another frame than in one batch: the batch "
                            f"frame is a feed artifact; give the fixture `\"feed\": \"typed\"`")
    return problems


# Opt-in: only a fixture whose name carries this tag is checked, not every fixture that sets 'smoothscroll'.
# Such a fixture is evidence for a smooth scroll, so nvim must show its first line from a skipped column
# (`winsaveview().skipcol` > 0) after the keys, or its keys scrolled nothing. A change to the normalisation
# ('scrolloff' 3 -> 5, #2576) cancelled three such scrolls without a word.
SCROLL_TAG = "smoothscroll"


def scroll_problem(spec: dict, got: dict) -> str | None:
    """Why `got` is no evidence for a fixture tagged SCROLL_TAG, or None."""
    if SCROLL_TAG in spec["name"] and not got["frames"][0].get("skipcol"):
        return (f"`{spec['name']}`: named for a smooth scroll, but nvim's skipcol after the keys is 0: they "
                f"scrolled nothing; give it more rows or a longer line")
    return None


def capture(spec: dict) -> dict:
    """One fixture's corpus entry: its input, then `expect`, nvim's frames."""
    got = run_screen(spec)
    if problem := settled_problem(spec, got) or scroll_problem(spec, got):
        raise OracleError(problem)
    entry: dict = {"name": spec["name"], "lines": spec["lines"], "size": spec["size"], "keys": spec["keys"]}
    for key in ("set", "feed", "resize"):
        if spec.get(key):
            entry[key] = spec[key]
    first, *after = got["frames"]
    expect: dict = {"text": first["text"], "caret": first["caret"], "skipcol": first["skipcol"]}
    if after:
        expect["resized"] = [{"size": sz, "text": f["text"], "caret": f["caret"], "skipcol": f["skipcol"]}
                             for sz, f in zip(spec["resize"], after)]
    entry["expect"] = expect
    return entry


def entry_frames(entry: dict) -> list[dict]:
    """A corpus entry's frames in `run_screen`'s shape, for the feed check."""
    exp = entry["expect"]
    return [{"text": exp["text"], "caret": exp["caret"], "skipcol": exp.get("skipcol")}] + [
        {"text": r["text"], "caret": r["caret"], "skipcol": r.get("skipcol")} for r in exp.get("resized", [])]


def generate(path: Path) -> int:
    """Capture every screen fixture from the pinned nvim and write the corpus as JSON-in-YAML."""
    pin = read_pin()
    version_line = nvim_version()
    assert_pin(version_line, pin)
    specs = load_fixtures()
    entries = [capture(spec) for spec in specs]
    frames = {e["name"]: entry_frames(e) for e in entries}
    if problems := feed_problems(specs, frames):
        raise OracleError("feed artifacts (#1622):\n  " + "\n  ".join(problems))
    corpus = {
        "version": 1,
        "generator": "tools/parity/screen_oracle.py",
        "note": (
            "GENERATED — every `expect` was captured from the pinned Neovim oracle, never hand-written. "
            "Regenerate with `python3 tools/parity/screen_oracle.py --generate`. JSON is a subset of YAML 1.2."
        ),
        "oracle": {
            "editor": "neovim",
            "invoke": INVOKE,
            "nvim_version": version_line,
            "pin_version_label": pin["version_label"],
            "pin_revision": pin["revision"],
            "base_set": BASE_SET,
            "foldtext": FOLDTEXT,
            "observables": (
                "text: the window rows (every screen row but the last two), screenstring() per cell after "
                ":redraw!, a wide glyph's right half left out, trailing blanks trimmed. caret: [row, col], "
                "0-based, from win_screenpos(0) + winline()/wincol(). skipcol: winsaveview().skipcol, evidence that a "
                "smooth scroll happened (not compared with ruse). resized: the same after each resize step."
            ),
            "feed": (
                "nvim_feedkeys(keys, 'xt') in one batch; a fixture with feed: typed has its keys typed one per "
                "event-loop turn (nvim_input), as oracle.py (#1622)."
            ),
        },
        "fixtures": entries,
    }
    live_paths.output(path, DEFAULT_CORPUS, "screen_oracle").write_text(
        json.dumps(corpus, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {len(entries)} screen fixtures to {path}")
    print(f"oracle: {version_line} (pin {pin['version_label']} / {pin['revision']})")
    return 0


# --- Selftest: every case's answer is known without this harness. ---


def selftest() -> int:
    """Prove the harness reads what nvim shows, and the same twice. Exit non-zero on any disagreement."""
    pin = read_pin()
    version_line = nvim_version()
    print(f"screen oracle selftest — {version_line} (pin {pin['version_label']})")
    try:
        assert_pin(version_line, pin)
    except OracleError as exc:
        print(f"FAIL: {exc}")
        return 1
    failures = []

    def one(spec: dict, typed: bool | None = None) -> dict:
        return run_screen({"name": "selftest", "keys": "", **spec}, typed)

    def frame0(spec: dict, typed: bool | None = None) -> dict:
        return {k: v for k, v in one(spec, typed)["frames"][0].items() if k != "skipcol"}

    # 1. IDENTITY: the text as it is, `~` after it, the caret home; no key typed.
    got = frame0({"lines": ["hello", "world"], "size": [20, 6]})
    if got != {"text": ["hello", "world", "~", "~"], "caret": [0, 0]}:
        failures.append(f"identity: {got}")
    # 2. KNOWN FRAMES. A line of 25 chars wraps at 12 columns into 12+12+1; `$` puts the caret on its last cell.
    got = frame0({"lines": ["abcdefghijklmnopqrstuvwxy"], "size": [12, 6], "keys": "$"})
    if got != {"text": ["abcdefghijkl", "mnopqrstuvwx", "y", "~"], "caret": [2, 0]}:
        failures.append(f"wrap: {got}")
    # A wide glyph's right half is left out: two CJK chars take four cells, read as two chars.
    got = frame0({"lines": ["漢字x"], "size": [12, 4], "keys": "$"})
    if got != {"text": ["漢字x", "~"], "caret": [0, 4]}:
        failures.append(f"wide glyphs: {got}")
    # The caret on a tab is on its last cell (wincol), not its first (screenpos).
    got = frame0({"lines": ["\tx"], "size": [20, 4]})
    if got["caret"] != [0, 7]:
        failures.append(f"caret on a tab: {got}")
    # `:vsplit` with 'splitright' at 41 columns: two 20-column windows (each at least 'winwidth', #634), the
    # divider at column 20, the focused (new) window on the right.
    got = frame0({"lines": ["ab"], "size": [41, 4], "keys": ":vsplit<CR>"})
    if got != {"text": ["ab" + " " * 18 + "│ab", "~" + " " * 19 + "│~"], "caret": [0, 21]}:
        failures.append(f"vsplit: {got}")
    # A resize step reads the new size: 12 columns wrap the line at 12.
    got = one({"lines": ["abcdefghijklmnopqrstuvwxy"], "size": [30, 4], "resize": [[12, 5]]})["frames"]
    if [f["text"] for f in got] != [["abcdefghijklmnopqrstuvwxy", "~"], ["abcdefghijkl", "mnopqrstuvwx", "y"]]:
        failures.append(f"resize: {got}")
    # The fold summary is ruse's: `▸ N lines: text`, then the fill.
    got = frame0({"lines": ["  a", "b", "c"], "size": [16, 5], "keys": "zfj"})
    if got["text"][0] != "▸ 2 lines: a····":
        failures.append(f"foldtext: {got}")
    # skipcol reads the smooth scroll: `<C-e>` under 'smoothscroll' skips the first 12-column row of a long line.
    got = one({"lines": ["a" * 60], "size": [12, 6], "set": "sms", "keys": "<C-e>"})["frames"][0]
    if got["skipcol"] != 12:
        failures.append(f"skipcol: {got}")
    # 3. A fixture whose keys err is refused (a typo is not evidence).
    bad = one({"lines": ["a"], "size": [20, 4], "keys": ":nosuchcommand<CR>"})
    if settled_problem({"name": "x"}, bad) is None:
        failures.append(f"an erring fixture is not refused: {bad}")
    # 4. DETERMINISM: the same fixture twice, batch and typed, reads the same bytes.
    spec = {"lines": ["one two three four five six"], "size": [12, 6], "keys": ":set lbr<CR>w$"}
    runs = [json.dumps(one(spec, typed), sort_keys=True) for typed in (False, False, True, True)]
    if len(set(runs)) != 1:
        failures.append(f"determinism: {runs}")
    # 5. The committed corpus is what nvim shows now (a stale corpus, e.g. after a repin, is said to be one), and
    #    no fixture's frame is a feed artifact (#1622): each fixture is captured fresh under its own feed, compared
    #    with the corpus, then under the other feed.
    try:
        corpus = json.loads(DEFAULT_CORPUS.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        failures.append(f"corpus check: cannot read {DEFAULT_CORPUS}: {exc}")
    else:
        recorded = {e["name"]: entry_frames(e) for e in corpus["fixtures"]}
        specs = load_fixtures()
        if missing := sorted({s["name"] for s in specs} ^ set(recorded)):
            failures.append(f"corpus check: the corpus and the fixtures differ in {', '.join(missing)}; regenerate")
        specs = [s for s in specs if s["name"] in recorded]
        fresh = {s["name"]: run_screen(s)["frames"] for s in specs}
        failures += [f"corpus check: `{n}` differs from the committed corpus; regenerate it and review the diff"
                     for n in fresh if fresh[n] != recorded[n]]
        failures += [f"feed check: {p}" for p in feed_problems(specs, fresh)]
    for f in failures:
        print(f"FAIL: {f}")
    if failures:
        print(f"screen oracle selftest FAILED ({len(failures)} check(s)) — the corpus is NOT trustworthy.")
        return 1
    print("screen oracle selftest PASSED — identity, known frames, determinism, the committed corpus and the feed check hold.")
    return 0


def main(argv: list[str]) -> int:
    args = argv[1:]
    try:
        if "--selftest" in args:
            return selftest()
        if "--generate" in args:
            i = args.index("--generate")
            path = (Path(args[i + 1]).resolve() if i + 1 < len(args) and not args[i + 1].startswith("-")
                    else DEFAULT_CORPUS)
            return generate(path)
    except OracleError as exc:
        print(f"screen oracle error: {exc}")
        return 2
    print(__doc__)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
