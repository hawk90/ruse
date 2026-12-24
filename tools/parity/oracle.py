#!/usr/bin/env python3
"""Neovim differential oracle — the executable half of the parity verification axis.

This is the FIRST slice of ruse's parity verification: a harness that runs the pinned Neovim as a
black box, feeds a fixture's keystrokes into a scratch buffer, and reads back the resulting editor
state. The captured state becomes the `expect` of a fixture; a fixture is a hand-verified claim about
what Vim's editing language *does*, pinned to an exact upstream revision (spec/parity/upstreams.yaml).

WHY THE SELFTEST GATES EVERYTHING (spec/parity/upstreams.yaml#oracle_selftest):
    Three prior oracle harnesses each corrupted their own first observation — `vim -es` reported the
    HARNESS's mode instead of the fixture's; `emacs --batch execute-kbd-macro` left the buffer empty
    while the kill-ring was correct; `emacs --batch read-from-minibuffer` hung forever. Oracle risk
    exceeds extractor risk, so no fixture is trusted until `--selftest` reproduces cases whose answers
    are known independently of the harness.

THE NON-CORRUPTION TECHNIQUE (this harness's answer to that hazard):
    1. Observation is READ-ONLY and happens AFTER mutation, never through a mutating call. Keys are
       fed with `nvim_feedkeys(nvim_replace_termcodes(keys, true, true, true), 'xt', false)` — mode
       'x' executes synchronously and RETURNS, so every read (`nvim_buf_get_lines`,
       `nvim_win_get_cursor`, `getreg`/`getregtype`) runs against already-settled state. No read
       command is itself an editing command (the `vim -es` / `execute-kbd-macro` trap). 't' feeds
       the keys AS TYPED (#901): untyped keys are flushed after a failed command, never reach a `q`
       recording, and an untyped `<Esc>` runs a command line instead of abandoning it.
       A fixture marked `"feed": "typed"` (#1622) instead has its keys typed one per event-loop turn with
       `nvim_input`, and is read once nvim waits for input again: in one batch, nvim sees the keys after
       the current one as typeahead, which gives answers no user who types sees (see THE FEED below).
    2. One fresh `nvim` PROCESS per fixture — `-u NONE -i NONE` (no user config, no shada). State
       cannot leak between fixtures because there is no shared process to leak through.
    3. The pin is VERIFIED, not assumed. `nvim --version` is parsed and asserted equal to the
       `version_label` recorded in spec/parity/upstreams.yaml, and that version string is recorded in
       every emitted document. A wrong binary refuses rather than silently recording a lie.

Stdlib only (D-034): no PyYAML, no pip deps. The fixture corpus is emitted as JSON, which is a strict
subset of YAML 1.2 — so `corpus.yaml` is valid YAML *and* parses with `serde_json` on the Rust side
with no YAML dependency on either end.

Fixture inputs live in tools/parity/fixtures/nvim/*.jsonl, not here (#1590). Add new fixtures to
`i<issue>.jsonl` for their issue — never append to the `NN-legacy.jsonl` files; see FIXTURE_DIR below.

Usage:
    python3 tools/parity/oracle.py --selftest          # prove non-corruption + determinism; gates the corpus
    python3 tools/parity/oracle.py --generate [PATH]    # capture the fixture corpus from the oracle
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import install_pin  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAMS = REPO_ROOT / "spec" / "parity" / "upstreams.yaml"
DEFAULT_CORPUS = REPO_ROOT / "tests" / "parity" / "vim" / "fixtures" / "corpus.yaml"

INVOKE = (
    "RUSE_ORACLE_PROBE=<script> nvim --headless -u NONE -i NONE -n -V1 "
    "-c \"lua dofile(os.getenv('RUSE_ORACLE_PROBE'))\" -c 'qa!'"
)

# The Lua probe. It sets the buffer, homes the cursor, applies the fixture's optional `setup` ex command,
# feeds the keys SYNCHRONOUSLY, then reads state. Every line after feedkeys is a pure read — this ordering
# is the non-corruption guarantee. `setup` runs BEFORE feedkeys so it configures the very edit under test
# (see the shift_right_line fixture: config-dependent ops need a config-matched oracle run).
_LUA = r"""
local input = vim.json.decode([==[ %s ]==])
-- The answer goes to a file of its own (#2332), never stdout, where a print command (`:p`, `:z`, #609) and
-- the `-V1` messages write.
local function answer(t)
  local f = assert(io.open(input.answer, 'w'))
  f:write(vim.json.encode(t))
  f:close()
end
-- A `bytes` fixture (#1232) passes its lines, and reads back its text and registers, as hex: JSON cannot
-- carry a byte that is not UTF-8.
local function unhex(s) return (s:gsub('..', function(h) return string.char(tonumber(h, 16)) end)) end
local function hex(s) return (s:gsub('.', function(c) return string.format('%%02x', c:byte()) end)) end
local function out(s) if input.hex then return hex(s) end return s end
if input.hex then
  for i, l in ipairs(input.lines) do input.lines[i] = unhex(l) end
end
if input.disk ~= nil and input.disk ~= '' then
  -- A `disk` fixture (#2187) edits a file that holds its lines, in a scratch directory nvim removes on exit,
  -- so a command that reads the file again (`:e!`, `:b N` after `:bd`) finds it.
  local dir = vim.fn.tempname()
  vim.fn.mkdir(dir, 'p')
  vim.cmd('silent cd ' .. vim.fn.fnameescape(dir))
  vim.fn.writefile(input.lines, input.disk)
  vim.cmd('silent edit ' .. vim.fn.fnameescape(input.disk))
else
  vim.api.nvim_buf_set_lines(0, 0, -1, false, input.lines)
end
vim.api.nvim_win_set_cursor(0, {1, 0})
-- A fixture about a file type (#1142) names the buffer's file: its type and indent script then apply, as
-- for an opened file. Nothing is read or written.
if input.file ~= nil and input.file ~= '' then
  vim.cmd('silent file ' .. vim.fn.fnameescape(input.file))
  vim.cmd('filetype indent on')
  vim.cmd('filetype detect')
end
if input.setup ~= nil and input.setup ~= '' then
  vim.cmd(input.setup)
end
vim.v.errmsg = ''
-- Where the undo walk (#900) stops: the state the keys started from.
local base_seq = vim.fn.undotree().seq_cur
-- `nvim_buf_set_lines` sets `'.`; with no change since, that mark is the oracle's, not the keys'.
local base_tick = vim.b.changedtick
local tc = vim.api.nvim_replace_termcodes(input.keys, true, true, true)
if input.probe_failed then
  -- Fed NOT as typed, the keys after a failed command are flushed (Vim's beep_flush and the flush on an
  -- error message), so a sentinel queued after the keys runs only if no command failed. Nothing else of
  -- this run is read.
  _G.ruse_reached = false
  local sentinel = vim.api.nvim_replace_termcodes('<Cmd>lua _G.ruse_reached = true<CR>', true, false, true)
  vim.api.nvim_feedkeys(tc .. sentinel, 'x', false)
  answer({ failed = not _G.ruse_reached })
  return
end
local function observe()
-- #900: a mark as {line, byte col}, or nil when unset.
local function pos(m)
  local p = vim.fn.getpos(m)
  if p[2] == 0 then return nil end
  return { p[2], p[3] - 1 }
end
local mode = vim.api.nvim_get_mode().mode
local marks = vim.empty_dict()
for m in ("abcdefghijklmnopqrstuvwxyz<>[].^"):gmatch(".") do
  marks[m] = pos("'" .. m)
end
if vim.b.changedtick == base_tick then marks['.'] = nil end
local regs = vim.empty_dict()
for r in ("123456789-"):gmatch(".") do
  regs[r] = { out(vim.fn.getreg(r)), vim.fn.getregtype(r) }
end
-- The Visual area being made: its mode and the end the cursor is not on (`getpos('v')`).
local visual = vim.NIL
if mode == 'v' or mode == 'V' or mode == '\22' then
  visual = { mode, pos('v') }
end
local state = {
  text        = vim.tbl_map(out, vim.api.nvim_buf_get_lines(0, 0, -1, false)),
  cursor      = vim.api.nvim_win_get_cursor(0),
  reg_unnamed = { out(vim.fn.getreg('"')), vim.fn.getregtype('"') },
  reg0        = { out(vim.fn.getreg('0')), vim.fn.getregtype('0') },
  mode        = vim.api.nvim_get_mode().mode,
  emsg        = vim.v.errmsg:match('^(E%%d+)') or '',
  -- Per line, nvim's fold state (#903): the closed fold holding it (`foldclosed`/`foldclosedend`, -1 for
  -- none) and its fold level. Read only; recorded for the fixtures marked `folds`.
  folds       = (function()
    local out = {}
    for l = 1, vim.api.nvim_buf_line_count(0) do
      out[l] = { vim.fn.foldclosed(l), vim.fn.foldclosedend(l), vim.fn.foldlevel(l) }
    end
    return out
  end)(),
  -- The first line in the window (`line('w0')`): recorded for the fixtures marked `topline` (#1141).
  topline     = vim.fn.line('w0'),
  -- #900: what the fixtures that observe them record (see `_observes`).
  marks       = marks,
  vmode       = vim.fn.visualmode(),
  regs        = regs,
  visual      = visual,
}
-- The undo walk changes the buffer, so it comes last: the text after each `:undo` back to where the keys
-- started (at most 20 steps), for the fixtures that observe undo.
if input.undo then
  local undo = {}
  for _ = 1, 20 do
    local before = vim.fn.undotree().seq_cur
    if before <= base_seq then break end
    vim.cmd('silent! undo')
    if vim.fn.undotree().seq_cur == before then break end
    table.insert(undo, vim.tbl_map(out, vim.api.nvim_buf_get_lines(0, 0, -1, false)))
  end
  state.undo = undo
end
answer(state)
end
if input.typed then
  -- No 'inccommand' preview: typed key by key, a `:s` being typed runs as a preview after each key, and
  -- what the preview leaves is no command's: its silent errors set v:errmsg, and it resets the flags a
  -- later `:s///&` reuses. ruse has no such preview; fed in one batch, nvim never shows one either.
  vim.o.inccommand = ''
  -- One key per event-loop turn (#1622), as a user types: each key is queued with `nvim_input` (typed
  -- input) from a callback, and the next callback runs only once nvim waits for input again, so no key
  -- is ever typeahead for the one before it. Fed in one batch, nvim sees the keys after the current one
  -- as typeahead, and an Insert takes `xyz` as one run, which no user who types sees. The probe returns
  -- now; the last callback observes and quits.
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
  -- nvim waits for a key in one of two ways, and the next key goes in only while it waits, so the key
  -- before has been taken. In its main loop (Normal, Insert, the command line, an armed operator) it runs
  -- scheduled callbacks only when no key is waiting, so a scheduled callback types the next key and
  -- schedules itself again. A command that reads its next key itself (a count, `f{char}`, a register name)
  -- runs no scheduled callback; there nvim is `blocking` (`nvim_get_mode`), and a timer's callback, which
  -- runs there, types the key. `nvim_input` and `nvim_get_mode` are fast API functions, safe in a timer.
  -- A command that runs the event loop itself (`:sleep`, `wait()`) also runs scheduled callbacks while it
  -- runs, so the callback types or observes only once every key typed so far is taken (`getchar(1)` peeks,
  -- taking nothing), and observes only once nvim is idle (`state()` empty, and no prompt); else it tries
  -- again later.
  -- CTRL-C is the one key whose meaning depends on where it is typed (#2557): `nvim_input` takes it as a key
  -- only while nvim waits in its input poll at the main loop (`input_waiting()`), else as an interrupt that
  -- drops the keys before it (`process_ctrl_c`). A terminal's key arrives in that poll; a scheduled callback
  -- runs outside it. So a CTRL-C is typed from the timer, which runs in the poll, as a terminal's key is:
  -- typed so, `vl<C-c>x`, `d<C-c>x` and `vl"<C-c>x` end as they do in nvim in a real terminal (tmux, probed).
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
  -- nvim waits for a key inside a running command, not in its main loop (#2564): at a prompt (hit-enter,
  -- `-- More --`, a `:s///c` or `confirm()` question: mode `r`...), or on a command line the command opened
  -- (`input()`, `inputsecret()`: `@`; `:append`: `-`; the `=` register: `=`), not one the keys opened with
  -- `:`, `/` or `?`. `state()` is empty there, yet the keys have not settled.
  local function in_prompt()
    local m = vim.api.nvim_get_mode().mode
    if m:sub(1, 1) == 'r' then return true end
    if m:sub(1, 1) ~= 'c' then return false end
    local t = vim.fn.getcmdtype()
    return t ~= ':' and t ~= '/' and t ~= '?'
  end
  -- How long nvim may wait on the last key before the keys count as unsettled: a key that starts a longer
  -- mapping is waited on for 'timeoutlen' and then runs, as for a user who stops typing; past that (with a
  -- margin for a loaded machine), a command waits for a key that never comes. Read once, before the keys.
  local patience = (vim.o.timeout and vim.o.timeoutlen or 0) + 1000
  local since, escapes = nil, 0
  local function give_up()
    -- The keys end unsettled. Say so; the main loop, once it comes (the timer types <Esc> into a command
    -- that blocks), quits nvim cleanly (its tempdir, and a `disk` fixture's directory in it, removed);
    -- nothing is observed.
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
      -- Back out of the waiting command, so the main loop comes and quits.
      if escapes < 100 then
        escapes = escapes + 1
        vim.api.nvim_input('<Esc>')
      end
      return
    end
    since = since or vim.uv.now()
    if vim.uv.now() - since >= patience then
      -- Every key is taken, yet a command still waits for its next one (`f` with no char, a register name).
      give_up()
    end
  end)
  local idle_since = nil
  -- An armed operator is the end of the keys (the batch contract covers it) or a motion still running that
  -- runs the event loop (`d:sleep 200m<Bar>normal! w<CR>`, an `onoremap` to `<Cmd>sleep ..`): `state()` is
  -- `oS` for both (#2564). It is taken only once it has held, with every key taken and the text and cursor
  -- unchanged, for `patience`, the bound past which a waiting command counts as unsettled.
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
      -- Every key is taken and nvim is idle in its main loop: the keys have settled.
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
    -- Still busy (`:sleep` runs on), at a prompt (`input()`), or waiting on a pending command that runs
    -- callbacks (`g`, CTRL-W): the same patience as for the timer.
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
-- 't': as typed, the way a user's keys arrive, so a failed command does not swallow the keys after it.
vim.api.nvim_feedkeys(tc, 'xt', false)
observe()
"""


class OracleError(RuntimeError):
    """The harness cannot make a trustworthy observation (bad binary, version mismatch, nvim error)."""


class Unsettled(OracleError):
    """A typed run (#1622) whose keys end inside a command that still waits for its next key."""


def read_pin() -> dict[str, str]:
    """Extract Neovim's pinned revision + version_label from spec/parity/upstreams.yaml.

    Parsed by hand (stdlib only): locate the `neovim:` block under `upstreams:` and pull its two
    scalar fields. We deliberately do NOT depend on PyYAML here — the oracle must run with nothing
    installed, and a two-field lookup does not justify a parser dependency.
    """
    text = UPSTREAMS.read_text(encoding="utf-8")
    lines = text.splitlines()
    try:
        start = next(i for i, ln in enumerate(lines) if ln.rstrip() == "upstreams:")
    except StopIteration as exc:  # pragma: no cover - the file always has this key
        raise OracleError(f"no `upstreams:` section in {UPSTREAMS}") from exc
    # The first 2-space-indented `neovim:` after `upstreams:`.
    nv = next((i for i in range(start + 1, len(lines)) if lines[i] == "  neovim:"), None)
    if nv is None:
        raise OracleError("no `neovim:` upstream block")
    rev = ver = None
    for ln in lines[nv + 1 :]:
        # Stop at the next upstream (2-space key) or a top-level key (dedent).
        if re.match(r"^  \S", ln) or re.match(r"^\S", ln):
            break
        m = re.match(r"\s*revision:\s*(\S+)", ln)
        if m and rev is None:
            rev = m.group(1)
        m = re.match(r"\s*version_label:\s*(\S+)", ln)
        if m and ver is None:
            ver = m.group(1)
    if not rev or not ver:
        raise OracleError("neovim block missing revision/version_label")
    return {"revision": rev, "version_label": ver}


def nvim_binary() -> str:
    """The nvim every oracle tool runs (#2208): `RUSE_NVIM` when set, else the pinned release that
    `install_pin.py neovim --install` put beside PATH's nvim, else `nvim` from PATH. The side-by-side
    install keeps the oracle working when the machine's nvim moves past the pin; `assert_pin` still
    refuses whichever binary this picks if it is not the pin."""
    env = os.environ.get("RUSE_NVIM")
    if env:
        return env
    try:
        label = read_pin()["version_label"]
    except (OracleError, OSError):
        return "nvim"
    have = install_pin.installed_nvim(label)
    return str(have) if have is not None else "nvim"


def nvim_version() -> str:
    """The first line of `nvim --version`, e.g. 'NVIM v0.12.4'. Recorded in every run."""
    try:
        out = subprocess.run(
            [nvim_binary(), "--version"], capture_output=True, text=True, check=True
        )
    except (OSError, subprocess.CalledProcessError) as exc:
        raise OracleError(f"cannot run `nvim --version`: {exc}") from exc
    return out.stdout.splitlines()[0].strip()


def assert_pin(version_line: str, pin: dict[str, str]) -> None:
    """Refuse to observe through a binary that is not the pinned revision (contract: warn/refuse).

    We match the `version_label` (e.g. 'v0.12.4') as a token in `nvim --version`. A release binary
    does not expose the peeled commit sha, so the label is the strongest check available here; the
    sha is still recorded in the emitted document so the claim is auditable.
    """
    label = pin["version_label"]
    if not re.search(rf"\b{re.escape(label)}\b", version_line):
        raise OracleError(
            f"nvim version mismatch: `{version_line}` is not the pinned {label} "
            f"(spec/parity/upstreams.yaml neovim revision {pin['revision']}). "
            "Refusing: a fixture captured through the wrong binary is not evidence."
        )


def _regtype(rt: str) -> str:
    """Normalize Vim's getregtype() code to a stable observable name."""
    if rt == "":
        return ""  # empty register (nothing yanked/deleted)
    if rt == "v":
        return "charwise"
    if rt == "V":
        return "linewise"
    if rt and rt[0] == "\x16":  # CTRL-V prefix
        return "blockwise"
    return rt


def _nvim(payload: dict) -> dict:
    """One fresh `nvim` process over `payload`; the probe's JSON answer.

    The probe runs from `-c`, not `-l` (#2332): `-l` sets `silent_mode`, under which nvim 0.13 fails a
    backwards range with E493 (`ex_docmd.c:2213`) where an interactive nvim asks "Backwards range given,
    OK to swap (y/n)?". `-n` and `-V1` keep the rest of what `-l` set (no swap file, 'verbose' 1). The
    answer goes to a file of its own, so what nvim writes to stdout (a print command such as `:p` or `:z`,
    #609, and the `-V1` messages) cannot mix into it."""
    with tempfile.TemporaryDirectory(prefix="ruse-oracle-") as tmp:
        script = Path(tmp) / "probe.lua"
        answer = Path(tmp) / "answer.json"
        script.write_text(_LUA % json.dumps({**payload, "answer": str(answer)}), encoding="utf-8")
        try:
            proc = subprocess.run(
                [nvim_binary(), "--headless", "-u", "NONE", "-i", "NONE", "-n", "-V1",
                 "-c", "lua dofile(os.getenv('RUSE_ORACLE_PROBE'))",
                 # A typed feed (#1622) runs in the event loop after the startup commands, and quits itself;
                 # if the probe failed before it started typing (a `setup` error), nvim quits here.
                 "-c", ("lua if not _G.ruse_typing then vim.cmd('qa!') end" if payload.get("typed")
                        else "qa!")],
                capture_output=True,
                text=True,
                timeout=int(os.environ.get("RUSE_ORACLE_TIMEOUT", "30")),
                stdin=subprocess.DEVNULL,
                env={**os.environ, "RUSE_ORACLE_PROBE": str(script)},
            )
        except subprocess.TimeoutExpired as exc:
            if answer.exists() and json.loads(answer.read_text(encoding="utf-8")).get("unsettled"):
                raise Unsettled(f"typed, the keys {payload['keys']!r} end inside a command that waits "
                                "for a key") from exc
            raise OracleError(f"nvim timed out on keys={payload['keys']!r}") from exc
        got = answer.read_text(encoding="utf-8") if answer.exists() else ""
    if got and json.loads(got).get("unsettled"):
        if proc.returncode != 0:
            # Quit cleanly, so nvim removes its tempdir (and a `disk` fixture's directory in it).
            raise OracleError(f"an unsettled typed run did not quit cleanly (rc={proc.returncode})")
        raise Unsettled(f"typed, the keys {payload['keys']!r} end inside a command that waits for a key")
    if proc.returncode != 0 or not got:
        raise OracleError(
            f"nvim failed (rc={proc.returncode}) on keys={payload['keys']!r}: "
            f"{(proc.stderr + proc.stdout).strip() or '<no output>'}"
        )
    return json.loads(got)


def _latin1_lines(lines: list[str]) -> list[str]:
    """A `bytes` fixture's lines as hex for the probe: each char of a line is one byte (Latin-1), so a line
    can hold a byte that is not UTF-8 (#1232). `_from_latin1_hex` reads the probe's answer back."""
    return [line.encode("latin-1").hex() for line in lines]


def _from_latin1_hex(s: str) -> str:
    """The probe's hex answer as a Latin-1 string: one char per byte, the spelling `bytes` fixtures use."""
    return bytes.fromhex(s).decode("latin-1")


# The marks and registers the probe reads (#900), in the order the corpus records them.
MARK_NAMES = "abcdefghijklmnopqrstuvwxyz<>[].^"
REG_NAMES = "123456789-"
# A mark's column nvim leaves at MAXCOL: the end of a linewise area (`'>` after `V`, `']` after `yj`).
MAXCOL = 2147483647


def _mark(p: list[int] | None) -> list[int] | None:
    """A probe mark `[line, col0]` with MAXCOL as -1: a linewise end, whose column Vim leaves unset."""
    if p is None:
        return None
    return [p[0], -1 if p[1] >= MAXCOL - 1 else p[1]]


def run_neovim(
    lines: list[str],
    keys: str,
    setup: str = "",
    file: str = "",
    raw: bool = False,
    undo: bool = False,
    disk: str = "",
    typed: bool = False,
) -> dict:
    """Run the pinned Neovim on `lines`, feed `keys` in Normal mode, and return the settled state.

    Returns {text, cursor:[row1,col0], reg_unnamed:{text,type}, reg0:{text,type}, mode, emsg, failed,
    nvim_version}. The read happens strictly after synchronous feedkeys — see the module docstring for
    why that is the whole point. `setup` is an optional ex command (e.g. `set shiftwidth=4 expandtab`)
    applied to the fresh process before the keys, so a CONFIG-DEPENDENT op can be observed under a
    config that matches ruse's defaults instead of nvim's factory defaults (see the shift_right_line
    fixture). `file` optionally names the buffer's file (`fixture.py`), so its file type and indent
    script apply (`filetype indent on`); the comparator opens ruse's buffer under the same name (#1142).
    `disk` names a file in a scratch directory that holds the lines and is edited instead (#2187), so a
    command that reads the file again (`:e!`, `:b N` after `:bd`) has one; the comparator does the same.

    The keys are fed AS TYPED, so the keys after a failed command still run, as they do for a user.
    Two error observables (#901) record WHETHER something failed, never the message text: `emsg` is the
    E-number of the last error message the keys raised (`v:errmsg`, cleared first), or ""; `failed` is
    whether any command failed, an error or a Normal-mode beep, observed in a second fresh process as
    Vim flushing the keys queued after the failure (see the probe).

    #900 adds `mode` (`nvim_get_mode()`), `marks` (a-z, `<`, `>`, `[`, `]`, `.`, `^` as `[line, col0]`,
    the set ones only, col -1 for MAXCOL), `vmode` (`visualmode()`), `regs` (`"1`-`"9` and `"-`), `visual`
    (in Visual mode, `[mode, [line, col0]]` of the end the cursor is not on) and, when `undo` is asked
    for, `undo`: the text after each `:undo` back to where the keys started.
    """
    payload = {"lines": lines, "keys": keys, "setup": setup, "file": file, "undo": undo, "disk": disk,
               "typed": typed}
    if raw:
        # `raw`: the lines are Latin-1 spellings of bytes (a `bytes` fixture, #1232); they travel as hex.
        payload = {**payload, "lines": _latin1_lines(lines), "hex": True}
    got = _nvim(payload)
    failed = _nvim({**payload, "typed": False, "probe_failed": True})["failed"]
    ru_text, ru_type = got["reg_unnamed"]
    r0_text, r0_type = got["reg0"]
    text = got["text"]
    unhex = _from_latin1_hex if raw else (lambda t: t)
    if raw:
        text = [_from_latin1_hex(t) for t in text]
        ru_text, r0_text = _from_latin1_hex(ru_text), _from_latin1_hex(r0_text)
    # In a fixed order: the probe's JSON objects come out in Lua's hash order, which differs between
    # machines, so the corpus would not regenerate byte-identically (#904).
    regs = {
        name: {"text": unhex(got["regs"][name][0]), "type": _regtype(got["regs"][name][1])}
        for name in REG_NAMES
    }
    marks = {name: _mark(got["marks"][name]) for name in MARK_NAMES if got["marks"].get(name)}
    visual = got["visual"]
    if visual is not None:
        visual = [_regtype(visual[0]), _mark(visual[1])]
    return {
        "text": text,
        "cursor": got["cursor"],
        "reg_unnamed": {"text": ru_text, "type": _regtype(ru_type)},
        "reg0": {"text": r0_text, "type": _regtype(r0_type)},
        "mode": got["mode"],
        "emsg": got["emsg"],
        "failed": failed,
        "folds": got["folds"],
        "topline": got["topline"],
        "marks": marks,
        "vmode": _regtype(got["vmode"]),
        "regs": regs,
        "visual": visual,
        "undo": [[unhex(t) for t in u] for u in got.get("undo", [])] if undo else None,
        "nvim_version": nvim_version(),
    }


# --- The fixture corpus: ALREADY-IMPLEMENTED ruse ops. `expect` is captured from the oracle, never
#     hand-written; the (lines, keys) of each fixture are the only human-authored part. `<Esc>` is passed
#     verbatim to nvim_replace_termcodes and is understood identically by the Rust key tokenizer;
#     `<lt>` is a literal `<` on both sides (do_lt, #764), so keys can type the text `<Esc>`.
#
# WHERE FIXTURES LIVE (#1590): not in this script but in FIXTURE_DIR, as JSON Lines. Each line is blank, a
# `#` comment, or one fixture as a JSON object on one line (`name`, `lines`, `keys`, and optionally `setup`,
# `file`, `disk`, `observe`, `folds`, `topline`, `bytes`, `feed`). JSON strings carry tabs, ESC, CTRL chars, trailing spaces
# and the Latin-1 chars of a `bytes` fixture exactly; write control and invisible chars as `\uXXXX` escapes.
#
# THE APPEND RULE: add new fixtures to `i<issue>.jsonl` (e.g. `i1590.jsonl`) for the issue they belong to,
# creating it if needed, so parallel PRs do not append to the same file. The `NN-legacy.jsonl` files hold the
# fixtures that predate the split, in their original order; edit them in place, but do not append to them.
# Load order: the `NN-*.jsonl` files by name, then the `i<issue>.jsonl` files by issue number; fixtures keep
# their order within a file. Any other file name in FIXTURE_DIR is an error.
#
# Recurring values the fixtures spell out literally:
#   setup "set laststatus=0 scrolloff=3" — gives nvim a 23-row window (an 80x24 terminal with no status line
#     under the text), which the ruse side replays at 'cmdheight' 0 (tests/parity_compare.rs, RFC-0027), and
#     ruse's scrolloff; used with a 100-line buffer "line 1" .. "line 100" for the page-scroll fixtures.
#   setup "call append('$', '') | $d _ | call cursor(1, 1)" — `nvim_buf_set_lines` saves the buffer's first
#     line for `U`; appending a line and deleting it again as a whole line drops that, as `dd` does, so a
#     `U` fixture starts with nothing to restore.
#   setup UNDO_SETUP — an undo break after the oracle's `nvim_buf_set_lines`, so `u` undoes only the
#     fixture's change (and the fixture records `undo`, see _observes).
#   setup "set shiftwidth=4 expandtab" — a shift under ruse's default indent (4 columns, spaces).
#     'nostartofline' stays nvim's default: ruse follows it (#1176).
UNDO_SETUP = "let &undolevels = &undolevels"
FIXTURE_DIR = Path(__file__).resolve().parent / "fixtures" / "nvim"
_LEGACY_FILE = re.compile(r"\d\d-[a-z0-9-]+\.jsonl")
_ISSUE_FILE = re.compile(r"i([1-9][0-9]*)\.jsonl")

# THE FEED (#1622). By default a fixture's keys go in as ONE batch (`nvim_feedkeys(.., 'xt')`): nvim sees every
# key after the current one as typeahead. Where that changes the answer, the batch result is an ORACLE ARTIFACT,
# not what nvim does for a user: an Insert takes typeahead as one run (`'.` on the run's first char, not the last
# typed one), and a `State` a command leaves stale is read before the main loop resets it (`mode i` after a block
# `>` that skips a short line, a closed fold a Visual area ends in that only the main loop takes whole, #2555). A
# fixture with `"feed": "typed"` has its keys typed one per event-loop turn instead (`nvim_input`, see the probe;
# CTRL-C from inside nvim's input poll, as a terminal's key arrives, #2557), which is what a user's keys are. An
# artifact is fixed here, in the feed, never listed in known-divergences.txt: that list holds ruse's divergences
# only. `feed_problems` enforces both ways round, in --generate and --selftest, and gen_sessions.py picks each
# generated session's feed with it (#2558). A typed run is read once every key is taken and nvim is idle (not at
# a prompt a command opened, #2564); a last key that starts a longer mapping runs it after 'timeoutlen', and an
# armed operator is read once it has held for 'timeoutlen' plus 1 s (its motion may still be running, #2564).
# Keys that leave nvim waiting longer than that (a command that wants one more key, `input()`) end UNSETTLED
# (`Unsettled`): nothing is read, and on a machine too loaded to keep that margin a run can be judged unsettled
# wrongly, which fails loudly (`--generate`) or skips the check (a listed fixture), never records a wrong answer.
# A raw control byte the batch feed misreads is refused in the fixture (`keys_problem`, #2556).
FEEDS = ("typed",)
KNOWN_DIVERGENCES = REPO_ROOT / "tests" / "parity" / "vim" / "known-divergences.txt"
# The modes the comparator compares as they are (tests/parity_compare.rs `ruse_mode`). In any other (Insert,
# Replace, an armed operator) the batch feed's end, which ends Insert and drops the operator like `:normal`,
# differs from a typed run's by that contract, not by an artifact.
SETTLED_MODES = ("n", "v", "V", "\x16", "s", "S", "\x13", "c")


def fixture_files(directory: Path = FIXTURE_DIR) -> list[Path]:
    """The fixture files in load order: `NN-*.jsonl` by name, then `i<issue>.jsonl` by issue number."""
    legacy: list[Path] = []
    issues: list[tuple[int, Path]] = []
    for path in directory.iterdir():
        if _LEGACY_FILE.fullmatch(path.name):
            legacy.append(path)
        elif m := _ISSUE_FILE.fullmatch(path.name):
            issues.append((int(m.group(1)), path))
        else:
            raise OracleError(f"{path}: not a fixture file name (NN-<name>.jsonl or i<issue>.jsonl)")
    return sorted(legacy) + [p for _, p in sorted(issues)]


def load_fixtures(directory: Path = FIXTURE_DIR) -> list[dict]:
    """Every fixture in FIXTURE_DIR, in load order. A malformed line names its file and line."""
    fixtures: list[dict] = []
    for path in fixture_files(directory):
        # Split on "\n" only: str.splitlines would also break at U+0085, U+2028 and other chars a line may hold.
        for n, line in enumerate(path.read_text(encoding="utf-8").split("\n"), 1):
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            try:
                spec = json.loads(line)
            except json.JSONDecodeError as exc:
                raise OracleError(f"{path}:{n}: {exc}") from exc
            if not isinstance(spec, dict) or not all(k in spec for k in ("name", "lines", "keys")):
                raise OracleError(f"{path}:{n}: a fixture is an object with name, lines and keys")
            if problem := disk_problem(spec) or keys_problem(spec["keys"]):
                raise OracleError(f"{path}:{n}: {problem}")
            if "feed" in spec and spec["feed"] not in FEEDS:
                raise OracleError(f"{path}:{n}: `feed` {spec['feed']!r} is not one of {', '.join(FEEDS)}")
            fixtures.append(spec)
    return fixtures


# The raw control bytes `nvim_replace_termcodes` (the batch feed's, and the typed feed's tokenizer) does not read
# as the key they are (#2556), probed over 0x00-0x7f against each byte's own `keytrans()` spelling on the pin:
# CTRL-V quotes the key after it and is dropped (`\x16jjcX` runs `jjcX`, no block), and NUL never returns.
# Every other control byte (ESC, tab, CTRL-A..) reads as its key.
MISREAD_BYTES = {"\x00": "<Nul>", "\x16": "<C-v>"}


def keys_problem(keys: str) -> str | None:
    """Why a fixture's `keys` would feed nvim something else than they say, or None (#2556): a raw byte of
    MISREAD_BYTES, which the fixture spells in key notation instead."""
    for raw, spelling in MISREAD_BYTES.items():
        if raw in keys:
            return (f"keys hold a raw {raw!r}, which nvim_replace_termcodes does not read as that key: spell it "
                    f"{spelling}")
    return None


def disk_problem(spec: dict) -> str | None:
    """Why `spec`'s `disk` cannot be used, or None (#2187): it is a plain file name, written in the run's
    scratch directory, and it goes with neither `bytes` (the file holds the lines as text) nor `file` (it
    names the buffer itself). The comparator (tests/parity_compare.rs) refuses the same."""
    disk = spec.get("disk")
    if disk is None:
        return None
    if not isinstance(disk, str) or disk in ("", ".", "..") or "/" in disk or "\\" in disk:
        return f"`disk` {disk!r} is not a plain file name"
    if spec.get("bytes") or spec.get("file"):
        return "a `disk` fixture takes neither `bytes` nor `file`"
    return None


FIXTURES: list[dict] = load_fixtures()


# #900: the observables beyond text, cursor, the two registers and the error that a fixture records. A
# fixture asks with `observe`; whole groups ask by name prefix, so the existing fixtures about marks,
# registers and Visual mode check them without each spelling it out. `undo` needs UNDO_SETUP's undo
# break, so the walk back stops where the fixture's keys started.
OBSERVE_GROUPS: dict[str, tuple[str, ...]] = {
    "marks": ("mk_", "sc_mark_", "v_", "visual_", "vb_"),
    "regs": ("rg_", "d_", "sc_reg"),
    "visual": ("v_", "visual_", "vb_", "blk_", "block_"),
}


def _observes(spec: dict) -> set[str]:
    """The #900 observables `spec` records: its own `observe` list, its groups', and `undo` under
    UNDO_SETUP."""
    got = set(spec.get("observe", ()))
    for what, prefixes in OBSERVE_GROUPS.items():
        if spec["name"].startswith(prefixes):
            got.add(what)
    if UNDO_SETUP in spec.get("setup", ""):
        got.add("undo")
    return got


def feeds_typed(spec: dict) -> bool:
    """Whether `spec`'s keys are typed one per event-loop turn (`"feed": "typed"`), not fed in one batch."""
    return spec.get("feed") == "typed"


def listed_divergences(path: Path = KNOWN_DIVERGENCES) -> set[str]:
    """The fixture names known-divergences.txt lists (its ratchet: apps/tui/tests/parity_ratchet/mod.rs)."""
    names = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        name = line.split("#", 1)[0].strip()
        if name:
            names.add(name)
    return names


def feed_problems(specs: list[dict], expects: dict[str, dict], listed: set[str], run=None) -> list[str]:
    """Where an oracle artifact and a ruse divergence are mixed up (#1622), one string each. `expects` is each
    fixture's recorded `expect` (under its own feed); `run(spec, typed)` captures it under the other feed.

    - A fixture known-divergences.txt lists, fed in one batch, whose typed run ends settled with another answer:
      the listed difference is the batch feed's, an artifact; type its keys (`"feed": "typed"`) instead. One
      whose typed run ends unsettled (Insert, an armed operator, or a command still waiting for a key,
      `Unsettled`) is skipped: its end differs by the batch feed's contract, and such a fixture could not be
      typed anyway (below).
    - A typed fixture whose batch run gives the same answer: there is no artifact to remove; drop `feed`.
    - A typed fixture whose keys end unsettled (Insert, an armed operator): the comparator reads that end as
      the batch feed leaves it, so the typed answer cannot be compared."""
    if run is None:
        run = lambda spec, typed: capture(spec, typed)["expect"]  # noqa: E731
    problems = []
    for spec in specs:
        name = spec["name"]
        mine = expects[name]
        if feeds_typed(spec):
            if mine["mode"] not in SETTLED_MODES:
                problems.append(f"`{name}` is typed but its keys end in mode {mine['mode']!r}: end it settled "
                                f"(Normal, Visual, Select or the command line)")
            elif run(spec, False) == mine:
                problems.append(f"`{name}` is typed, but fed in one batch it gives the same answer: no "
                                f"artifact to remove; drop its `feed`")
        elif name in listed:
            try:
                other = run(spec, True)
            except Unsettled:
                continue  # typed, a command still waits for a key: there is no typed answer to compare
            # Typed keys that end in Insert or with an operator armed differ from the batch run's end by
            # contract: the batch feed ends Insert, which can change the text too (a count repeats the
            # insert, an abbreviation expands, autoindent goes), and drops the operator. Not compared.
            if other["mode"] in SETTLED_MODES and other != mine:
                diff = sorted(k for k in set(mine) | set(other) if mine.get(k) != other.get(k))
                problems.append(f"`{name}` is a known divergence, but typed key by key nvim answers otherwise "
                                f"({', '.join(diff)}): the listed answer is an oracle artifact of the batch "
                                f"feed. Give the fixture `\"feed\": \"typed\"`, regenerate, and re-check "
                                f"its entry")
    return problems


def capture(spec: dict, typed: bool | None = None) -> dict:
    """One fixture's corpus entry, its `expect` captured from the oracle. `typed` overrides the
    fixture's own feed (see `feeds_typed`); None keeps it."""
    if typed is None:
        typed = feeds_typed(spec)
    setup = spec.get("setup", "")
    file = spec.get("file", "")
    raw = bool(spec.get("bytes"))
    observe = _observes(spec)
    disk = spec.get("disk", "")
    state = run_neovim(spec["lines"], spec["keys"], setup, file, raw, "undo" in observe, disk, typed)
    entry = {
        "name": spec["name"],
        "lines": spec["lines"],
        "keys": spec["keys"],
    }
    # `bytes`: the lines, text and register texts spell bytes in Latin-1, one char per byte (#1232).
    if raw:
        entry["bytes"] = True
    # Emit `setup` only for the fixtures that carry one, so the corpus records exactly which runs were
    # config-matched (and stays byte-identical for the config-independent majority).
    if setup:
        entry["setup"] = setup
    # Likewise `file`: the buffer's file name, which picks its type (and indent) on both sides.
    if file:
        entry["file"] = file
    # And `disk`: the file in a scratch directory that holds the lines and is edited (#2187).
    if disk:
        entry["disk"] = disk
    # And `feed`: the keys were typed one per event-loop turn, not fed in one batch (#1622).
    if typed:
        entry["feed"] = "typed"
    return (
        {
            **entry,
            "expect": {
                "text": state["text"],
                "cursor": state["cursor"],
                "reg_unnamed": state["reg_unnamed"],
                "reg0": state["reg0"],
                "emsg": state["emsg"],
                "failed": state["failed"],
                # The mode the keys end in, for every fixture (#900).
                "mode": state["mode"],
                # Only the fixtures about folds record them, so the rest stay byte-identical.
                **({"folds": state["folds"]} if spec.get("folds") else {}),
                # And only those about the view record its top line (#1141).
                **({"topline": state["topline"]} if spec.get("topline") else {}),
                # And the #900 observables only for the fixtures that observe them (`_observes`).
                **(
                    {"marks": state["marks"], "vmode": state["vmode"]}
                    if "marks" in observe
                    else {}
                ),
                **({"regs": state["regs"]} if "regs" in observe else {}),
                **({"visual": state["visual"]} if "visual" in observe else {}),
                **({"undo": state["undo"]} if "undo" in observe else {}),
            },
        }
    )


def generate(path: Path) -> int:
    """Capture every fixture's `expect` from the oracle and write the corpus as JSON-in-YAML."""
    pin = read_pin()
    version_line = nvim_version()
    assert_pin(version_line, pin)

    names = [spec["name"] for spec in FIXTURES]
    dupes = sorted({n for n in names if names.count(n) > 1})
    if dupes:
        # The ratchet (known-divergences.txt) names fixtures, so a name must pick out one fixture.
        raise OracleError(f"duplicate fixture names: {', '.join(dupes)}")

    fixtures = []
    for spec in FIXTURES:
        try:
            fixtures.append(capture(spec))
        except Unsettled as exc:
            raise OracleError(f"`{spec['name']}` is typed but its keys end unsettled: {exc}") from exc
    expects = {entry["name"]: entry["expect"] for entry in fixtures}
    if problems := feed_problems(FIXTURES, expects, listed_divergences()):
        raise OracleError("oracle artifacts and divergences are mixed up (#1622):\n  " + "\n  ".join(problems))

    corpus = {
        "version": 1,
        "generator": "tools/parity/oracle.py",
        "note": (
            "GENERATED — every `expect` was captured from the pinned Neovim oracle, never "
            "hand-written. Regenerate with `python3 tools/parity/oracle.py --generate`. "
            "JSON is a subset of YAML 1.2, so this .yaml parses on both ends without a YAML dep."
        ),
        "oracle": {
            "editor": "neovim",
            "invoke": INVOKE,
            "nvim_version": version_line,
            "pin_version_label": pin["version_label"],
            "pin_revision": pin["revision"],
            "captured_observables": [
                "text", "cursor", "reg_unnamed", "reg0", "emsg", "failed", "mode", "folds", "topline",
                "marks", "vmode", "regs", "visual", "undo",
            ],
            "ruse_compare_observables": [
                "text", "cursor", "reg_unnamed", "reg0", "emsg", "mode", "folds", "topline",
                "marks", "vmode", "regs", "visual", "undo",
            ],
            "mode_note": "mode is nvim_get_mode().mode after the keys, recorded for every fixture.",
            "observe_note": (
                "marks (with vmode), regs, visual and undo are recorded only for the fixtures that observe "
                "them (a fixture's `observe`, or its group: see _observes in oracle.py). marks: a-z, <, >, "
                "[, ], ., ^ as [line, col0], the set ones only; col -1 is MAXCOL, the end of a linewise area, "
                "whose column is not compared. vmode: visualmode(). regs: \"1-\"9 and \"-. visual: in Visual "
                "mode, [mode, [line, col0]] of the end the cursor is not on, else null. undo: the text after "
                "each :undo back to where the keys started (at most 20), for fixtures run under UNDO_SETUP."
            ),
            "topline_note": "topline is recorded only for fixtures about the view: line('w0').",
            "folds_note": (
                "folds is recorded only for fixtures about folds: per line, "
                "[foldclosed(l), foldclosedend(l), foldlevel(l)]."
            ),
            "bytes_note": (
                "a fixture with bytes: true spells its lines, text and register texts in Latin-1, one "
                "char per byte, so a line can hold bytes that are not UTF-8."
            ),
            "feed": (
                "nvim_feedkeys(keys, 'xt'): as typed, so keys after a failed command still run. A fixture "
                "with feed: typed has its keys typed one per event-loop turn (nvim_input, 'inccommand' off), "
                "where the one batch would leave an oracle artifact (#1622)."
            ),
            "error_note": (
                "emsg is the E-number of the last error message the keys raised (v:errmsg), or ''. "
                "failed is whether any command failed (an error, or a Normal-mode beep), observed as "
                "Vim flushing the keys queued after it when they are fed not as typed. Best effort: "
                "a failure inside a macro replay is not seen. failed is captured but not compared: "
                "ruse has no bell (#901)."
            ),
        },
        "fixtures": fixtures,
    }
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(corpus, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"wrote {len(fixtures)} oracle-captured fixtures to {path}")
    print(f"oracle: {version_line} (pin {pin['version_label']} / {pin['revision']})")
    return 0


# --- Selftest: the gate. Every case below has an answer known independently of this harness. ---


def _fail(msg: str) -> None:
    print(f"FAIL: {msg}")


def selftest() -> int:
    """Prove the harness does not corrupt its own observation. Exit non-zero on any disagreement."""
    pin = read_pin()
    version_line = nvim_version()
    print(f"oracle selftest — {version_line} (pin {pin['version_label']})")
    try:
        assert_pin(version_line, pin)
    except OracleError as exc:
        _fail(str(exc))
        return 1

    failures = 0

    # 1. IDENTITY — the empty keystroke must not perturb text or cursor. A harness that mutates on
    #    observation (the core hazard) fails here first.
    ident = run_neovim(["hello", "world"], "")
    if ident["text"] != ["hello", "world"]:
        _fail(f"identity: text changed on keys='' -> {ident['text']}")
        failures += 1
    if ident["cursor"] != [1, 0]:
        _fail(f"identity: cursor moved on keys='' -> {ident['cursor']}")
        failures += 1

    # 2. DETERMINISM — the same (lines, keys) twice must yield identical observations. Non-determinism
    #    means shared state leaked between runs (the shada/config hazard `-u NONE -i NONE` guards).
    a = run_neovim(["foo bar baz"], "dw")
    b = run_neovim(["foo bar baz"], "dw")
    for k in ("text", "cursor", "reg_unnamed", "reg0"):
        if a[k] != b[k]:
            _fail(f"determinism: {k} differs across identical runs: {a[k]} != {b[k]}")
            failures += 1
    # The corpus is compared as bytes, so the serialized state must not change either: key order included
    # (two dicts with the same items compare equal in any order, #904).
    if json.dumps(a) != json.dumps(b):
        _fail("determinism: the serialized state differs across identical runs")
        failures += 1

    # 3. KNOWN OPS — hand-verified expectations. If the oracle disagrees with these, it is LYING and
    #    no fixture recorded through it can be trusted.
    known = [
        ("x on 'hello' -> 'ello'", ["hello"], "x", lambda s: s["text"] == ["ello"]),
        ("dw on 'foo bar' -> 'bar'", ["foo bar"], "dw", lambda s: s["text"] == ["bar"]),
        (
            "dd on ['a','b'] -> ['b']",
            ["a", "b"],
            "dd",
            lambda s: s["text"] == ["b"],
        ),
        (
            "yy sets reg0 linewise",
            ["hello"],
            "yy",
            lambda s: s["reg0"]["type"] == "linewise" and s["reg0"]["text"] == "hello\n",
        ),
        # #901: the keys are typed, so a failed `fz` does not swallow the `x` after it; the failure is
        # still observed (`failed`), and an error carries its E-number (`emsg`).
        (
            "typed keys survive a failed motion",
            ["abc"],
            "lfzx",
            lambda s: s["text"] == ["ac"] and s["failed"] and s["emsg"] == "",
        ),
        (
            "a missing pattern is E486",
            ["abc"],
            "/zzz<CR>",
            lambda s: s["emsg"] == "E486" and s["failed"],
        ),
        (
            "a plain edit neither fails nor errs",
            ["abc"],
            "x",
            lambda s: not s["failed"] and not s["emsg"],
        ),
    ]
    for label, lines, keys, ok in known:
        state = run_neovim(lines, keys)
        if not ok(state):
            _fail(f"known-op disagreement: {label} — got {state['text']} / reg0={state['reg0']}")
            failures += 1

    # 4. The #900 observables, each against an answer known without this harness.
    observed = [
        ("dd fills \"1 linewise", ["a", "b"], "dd", False,
         lambda s: s["regs"]["1"] == {"text": "a\n", "type": "linewise"}),
        ("dw fills \"- charwise", ["foo bar"], "dw", False,
         lambda s: s["regs"]["-"] == {"text": "foo ", "type": "charwise"}),
        ("ma sets 'a where the cursor is", ["abc", "def"], "jlma", False,
         lambda s: s["marks"].get("a") == [2, 1]),
        ("no change leaves '. unset (not the oracle's set_lines)", ["abc"], "l", False,
         lambda s: "." not in s["marks"]),
        ("Vj is linewise Visual, anchored on line 1", ["a", "b"], "Vj", False,
         lambda s: s["mode"] == "V" and s["visual"] == ["linewise", [1, 0]]),
        ("V<Esc> leaves Normal mode and visualmode() V", ["a"], "V<Esc>", False,
         lambda s: s["mode"] == "n" and s["visual"] is None and s["vmode"] == "linewise"),
        ("two undo steps walk back through two texts", ["abc"], "xx", True,
         lambda s: s["undo"] == [["bc"], ["abc"]]),
    ]
    for label, lines, keys, undo, ok in observed:
        state = run_neovim(lines, keys, UNDO_SETUP if undo else "", undo=undo)
        if not ok(state):
            _fail(f"observable disagreement: {label} — got {state}")
            failures += 1

    # 5. The typed feed (#1622). Keys a command reads itself (a count, `f{char}`, a register name, `<lt>`) reach
    #    it typed one per turn as in one batch; and typed, an Insert run puts `'.` on the last char typed,
    #    where the one batch puts it on the run's first (the artifact the typed feed exists to remove).
    for label, lines, keys in [
        ("a count, f<, a register and an operator", ["a<b c", "d"], '2lF<lt>"ayw"ap'),
        ("a command line and a search", ["abc", "abc"], ":2<CR>/c<CR>x"),
        ("an Insert ended by <Esc>", ["abcd"], "lixyz<Esc>"),
    ]:
        batch = run_neovim(lines, keys)
        typed = run_neovim(lines, keys, typed=True)
        same = ("text", "cursor", "reg_unnamed", "regs", "mode", "emsg")
        if [batch[k] for k in same] != [typed[k] for k in same]:
            _fail(f"typed feed: {label} — batch {[batch[k] for k in same]} != typed {[typed[k] for k in same]}")
            failures += 1
    typed = run_neovim(["abcd"], "lixyz<Esc>", typed=True)
    if typed["marks"].get(".") != [1, 3]:
        _fail(f"typed feed: '. after a typed Insert run is on its last char [1, 3] — got {typed['marks']}")
        failures += 1

    # A command that runs the event loop itself (`:sleep`, `wait()`) does not let the probe type or observe
    # before the keys after it are taken; a last key that starts a longer mapping runs its mapping after
    # 'timeoutlen', as for a user who stops typing.
    for label, lines, keys, setup, want in [
        (":sleep, then x", ["abc"], ":sleep 100m<CR>x", "", ["bc"]),
        (":sleep, then xx", ["abc"], ":sleep 100m<CR>xx", "", ["c"]),
        ("wait(), then x", ["abc"], ":call wait(50, 0)<CR>x", "", ["bc"]),
        ("x after :sleep in the last command", ["abc"], ":sleep 100m | normal x<CR>", "", ["bc"]),
        # Typed during the :sleep, `xy` would be typeahead, taken as one Insert run: '. on its first char.
        ("an Insert run after :sleep", ["abc"], ":sleep 100m<CR>ixy<Esc>:call setline(2, string(getpos(\"'.\")))<CR>",
         "", ["xyabc", "[0, 1, 2, 0]"]),
        ("a last key that starts a longer mapping", ["a", "b"], "x", "nnoremap x dd | nnoremap xy yy", ["b"]),
        # An operator armed while its motion still runs (#2564) is not the end of the keys: the motion ends,
        # and the operator acts.
        ("an operator over a motion that sleeps", ["abc def"], "d:sleep 200m<Bar>normal! w<CR>", "", ["def"]),
        ("an operator over an onoremap that sleeps", ["abc def"], "dX",
         "onoremap X <Cmd>sleep 200m<Bar>normal! w<CR>", ["def"]),
    ]:
        try:
            got = run_neovim(lines, keys, setup, typed=True)["text"]
        except OracleError as exc:
            got = exc
        if got != want:
            _fail(f"typed feed: {label} — want {want}, got {got}")
            failures += 1
    # Typed keys that end inside a command still waiting for a key are reported as such, and a probe that
    # fails before it types (a `setup` error) quits: neither waits out the timeout.
    for label, keys, setup, want in [
        ("`f` with no char", "lf", "", Unsettled),
        ("a register name with no command", 'l"', "", Unsettled),
        ("a failing setup", "lx", "call NoSuch()", OracleError),
        # A prompt inside a command (#2564): `input()` reads its line in a command line of its own, where
        # `state()` is empty; `inputlist()` reads a key itself.
        ("`input()` with no answer", ":call input('?')<CR>", "", Unsettled),
        ("`inputlist()` with no answer", ":call inputlist(['a', 'b'])<CR>", "", Unsettled),
        ("the `=` register with no expression", '"=', "", Unsettled),
    ]:
        started = time.monotonic()
        try:
            run_neovim(["abcd"], keys, setup, typed=True)
            got = None
        except OracleError as exc:
            got = exc
        took = time.monotonic() - started
        # Unsettled once 'timeoutlen' plus 1 s has passed, not at the 30 s timeout (#2564).
        if type(got) is not want or "timed out" in str(got) or took > 10:
            _fail(f"typed feed: {label} — want {want.__name__} within 10 s, got {got!r} in {took:.1f} s")
            failures += 1
    # CTRL-C (#2557), against nvim 0.13.0 in a real terminal (tmux, its keys typed 0.4 s apart): typed as a
    # terminal's key is, it ends Visual at the main loop (`v_CTRL-C`), and interrupts a command that reads
    # its next key (a register name, an operator's motion) without dropping the key typed after it.
    for label, keys, want in [
        ("<C-c> ends Visual", "vl<C-c>", (["abc"], [1, 1], "n")),
        ("<C-c> ends Visual, then x", "vl<C-c>x", (["ac"], [1, 1], "n")),
        ("<C-c> cancels an operator, then x", "d<C-c>x", (["bc"], [1, 0], "n")),
        ("<C-c> at a register name in Visual, then x", 'vl"<C-c>x', (["c"], [1, 0], "n")),
    ]:
        typed = run_neovim(["abc"], keys, typed=True)
        got = (typed["text"], typed["cursor"], typed["mode"])
        if got != want:
            _fail(f"typed feed: {label} — want {want}, got {got}")
            failures += 1

    # 6. No oracle artifact is listed as a divergence, and no typed fixture is typed for nothing (#1622),
    #    checked against the committed corpus.
    try:
        corpus = json.loads(DEFAULT_CORPUS.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        _fail(f"feed check: cannot read {DEFAULT_CORPUS}: {exc}")
        failures += 1
    else:
        expects = {fx["name"]: fx["expect"] for fx in corpus["fixtures"]}
        specs = [spec for spec in FIXTURES if spec["name"] in expects]
        for problem in feed_problems(specs, expects, listed_divergences()):
            _fail(f"feed check: {problem}")
            failures += 1

    if failures:
        print(f"oracle selftest FAILED ({failures} check(s)) — the corpus is NOT trustworthy.")
        return 1
    print("oracle selftest PASSED — identity, determinism, and known ops all hold.")
    return 0


def main(argv: list[str]) -> int:
    args = argv[1:]
    try:
        if "--selftest" in args:
            return selftest()
        if "--generate" in args:
            i = args.index("--generate")
            path = (
                Path(args[i + 1]).resolve()
                if i + 1 < len(args) and not args[i + 1].startswith("-")
                else DEFAULT_CORPUS
            )
            return generate(path)
    except OracleError as exc:
        print(f"oracle error: {exc}")
        return 2
    print(__doc__)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
