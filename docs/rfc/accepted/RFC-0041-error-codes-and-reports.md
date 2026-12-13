---
doc: rfc
project: ruse
title: "RFC-0041: Stable error codes, error reports and context chains"
summary: >
  D-016, RFC-0010 and INV-ERR-CLASS promise typed errors with stable codes and context that grows while an
  error propagates; D-040 deferred the codes to the LSP or plugin slice. Today ruse emits 125 distinct Vim
  E-numbers and recovers them by parsing the message text in three places, about 16 error call sites give no
  code, nothing keeps a cause chain, and the language-server failures nvim reports are only logged. This RFC
  counts what exists, probes nvim v0.12.7 and Emacs 31.1, compares three code spaces (Vim numbers only, a ruse
  namespace that maps to Vim numbers, one code per condition with the Vim number where nvim has one) and two
  carriers, and recommends the third code space carried by a TUI-side ErrorReport whose links render as the rows of
  one message, as nvim shows them. It adds no crate. The first slice carries the code beside the text with no user-visible
  change; the LSP slice (v0.2.14) builds on it. Accepted 2026-12-09 (D-082); its ten open questions were decided
  by the lead under the maintainer's delegation, each as recommended.
audience: [maintainers, contributors, llm-agents]
status: accepted
related:
  - ../../design/stability-and-observability.md
  - ../../design/lsp.md
  - ../../design/config-model.md
  - ../accepted/RFC-0010-stability-observability.md
  - ../accepted/RFC-0027-cmdheight-shortmess-pager.md
  - ../../invariants/reference-invariants.md
  - ../../anti-patterns/anti-patterns.md
  - ../../../spec/DECISIONS.md
  - ../../../spec/PRD.yaml
  - ../../../spec/design-requirements.yaml
  - ../../../spec/dependencies.yaml
  - ../../../spec/POLICY.yaml
---

# RFC-0041: Stable error codes, error reports and context chains

<!-- code-blocks: illustrative — the Rust shown is NOT normative; the canonical home is code (internal types), per D-038. -->

- **Status:** accepted: D-082 decided (design). Accepted 2026-12-09 (maintainer), open questions decided by
  the lead under delegation. Revision 2, after an independent review
  ([§ Changes since review](#changes-since-review)). Its open questions were decided by the lead under the
  maintainer's delegation on 2026-12-09, each as recommended ([§ Open questions](#open-questions)).
- **Author(s):** Claude Opus 5.5, for maintainer review
- **Created:** 2026-12-09
- **Decision link:** [D-082](../../../spec/DECISIONS.md) (decided). Re-scopes the part of D-040 that deferred the `ErrorCode` API; implements
  D-016's "Error = event (typed, coded)"; amends nothing in D-016, D-034 or D-039.
- **Issues:** #964 (stable error codes, ErrorReport and context chains, v0.2.13). Touches #773 and #963 (LSP
  error visibility and supervision, v0.2.14), #2010 (executeCommand deadline), #949 (correlation ids). Siblings,
  accepted with this one: RFC-0038 / D-079, RFC-0039 / D-080, RFC-0040 / D-081 (ids and lifetimes, #973),
  RFC-0042 / D-083.

<!-- Hard-to-reverse: this fixes the code every user-visible error carries, the name space those codes live in,
     and how a chain of causes reaches the user and the log. Tests, the parity oracle's emsg, log readers and a
     future plugin API all bind to the codes; renaming them later breaks every one of those. -->

Evidence tags: **[code]** read at `main` `8edccf1d`; **[measured]** counted on this checkout with the scripts in
[§ Appendix](#appendix-probes); **[probed]** run against nvim v0.12.7 or GNU Emacs 31.1 headless, scripts in the
appendix; **[cited]** read in a pinned upstream source (nvim v0.12.7 runtime); **[inferred]** reasoned from the
above, not observed.

## Summary

ruse's messages already speak nvim's error language: 125 distinct Vim E-numbers appear in non-test string
literals, and the parity oracle compares the last one a key sequence raises (`emsg`) in 391 of its 5,691 Vim
fixtures. But the number is only text. Three functions parse it back out of the message, about 16 error and warning
call sites pass a literal with no code (how many of 82 more that pass a built text end uncoded was not
counted), four sites invent an `E:` prefix with no number, three show a Rust `Debug` dump to the user, and no error type in the tree has a `source()`. The language-server
failures nvim reports (a server that cannot start, a server that exits) are written only to the optional log.

**Recommendation: option C with carrier E.** One code per failure condition. It is the Vim number (`E486`,
`W10`) where nvim v0.12.7 gives one for that condition, and a ruse dotted name (`lsp.spawn_failed`,
`config.unknown_key`) where nvim gives none. The type `ErrorCode` is pure data in `ruse-core`. A TUI-side
`ErrorReport` carries one or more links (code, kind, text) plus log-only context fields. The message line shows
the links as the rows of one message and `:messages` keeps one entry per link, as nvim shows `E54`, `E476` and
then its hit-enter prompt. The code travels beside the text instead of
inside it, and the text a user sees does not change until a slice fixes a known parity gap. No crate is added.
Slice 1 (v0.2.13) moves the code into `Status` and the `:messages` history and deletes two of the three text
parsers, with no user-visible change. Slice 2 (v0.2.14) gives the LSP failures codes and reports.

## Motivation / Problem

### 1. Premise check on `main` (`8edccf1d`)

#### 1.1 Error types [code, measured]

Definition used for the count: a type is an **error type** if it is named `*Error`, or if it is the `E` of a
`Result<_, E>` in non-test code and its variants describe why something failed. By that definition there are
**30**: 21 named `*Error` and 9 others.

| Crate | Error types |
| --- | --- |
| `ruse-core` (8) | `TxnError` (`document.rs:32`), `EditError` (`edit.rs:145`), `TraceError` (`trace.rs:47`), `ExprError` (`expr.rs:44`), `CommandParseError` (`command/line_form.rs:301`), `RegexError` (`pattern/mod.rs:95`), `KeymapError` (`keymap.rs:83`), `OptionValueError` (`editor/format.rs:84`) |
| `ruse` TUI (22) | `ShellError` (`shell.rs:47`), `MessagesError` (`app/messages.rs:440`), `ExRangeError` (`app/ex_range.rs:38`), `CdError` (`app/ex_more.rs:132`), `FileError` (`app/file_cmds/target.rs:22`), `DisplayOptError` (`input/display_opts.rs:14`), `KeyValueError` (`input/key_option.rs:70`), `ValueError` (`input/set_cmd/assign.rs:11`), `SubError` (`input/ex/substitute.rs:12`), `ExpandError` (`input/ex/expand.rs:6`), `BackupError` (`persist/backup.rs:235`), `SaveError` (`persist/atomic.rs:97`), `AgentError` (`remote/error.rs:9`); and `WriteFailure` (`app/file_cmds/write.rs:24`), `Unencodable` (`persist/codec.rs:257`), `UnknownEncoding` (`persist/codec.rs:246`), `Rejected` (`config/parse.rs:122`), `ImageFault` (`image_files.rs:58`), `Refusal` (`app/trace_check.rs:92`), `NoPreviousPattern` (`input/ex/last_search.rs:8`), `Stop` (`persist/rj01.rs:608`), `Attempt` (`persist/atomic.rs:405`; both variants say why the rename path stopped) |

`LayerState` (`config.rs:98`) is the `E` of `config/load.rs:95` but is a layer's state, not a failure, so it is
not counted. Beside these: `io::Error` is the error of **135** `io::Result` sites in non-test TUI code (148 with
`#[cfg(test)]` modules) and **0** in the core [measured]; `Ex::Fail(String)` (`input/ex.rs:309`) is a parsed
command that carries an error message, built at **34** non-test sites (38 with test modules) [measured]. 19 of the
30 have a hand-written `Display`; **3** implement `std::error::Error`
(`shell.rs:88`, `persist/atomic.rs:144`, `remote/error.rs:47`) and **none** implements `source()` [measured].

One per-type code accessor already exists: `ExprError::code() -> Option<&'static str>` (`crates/core/src/expr.rs:83`,
tested at `:1305-1333`) gives nvim's number (`E15`, `E121`, `E1169`, …) and `None` for `Empty` (no message) and for
three deliberate divergences, `Type`, `DivByZero` and `Overflow`, which nvim evaluates to a value and ruse reports as
an unnumbered error (`ExprError::message`, `:103`).

Stringly errors still exist despite the D-041 gate. Three functions return `Result<_, String>`:
`app/dispatch/save.rs:17` (`E513`), `app/set_exec.rs:504` (`E49`, `E589`), `app/file_cmds/opts.rs:58` (`E474`).
`ruse gov rust_discipline` passes on `main` because its pattern `Result\s*<[^>]*,\s*String\s*>`
(`tools/rusekit/gov/rust_discipline.py:112`) cannot match an `Ok` type that itself contains `>` (`Vec<u8>`,
`Option<String>`) [code, measured]. Four functions return `Result<_, &'static str>` (`child_env.rs:152`,
`app/write_opts.rs:565`, `config/schema.rs:84`, `config/migrate.rs:65`), and the `:set` parser returns
`Result<_, (&'static str, usize)>` (`input/set_cmd.rs:180`, `:242`); the gate covers neither. The pattern gap is
filed as #2162 (v0.2.14). So the v0
scope's "typed, structured errors, never `Err(String)`" (`docs/design/stability-and-observability.md:53`) is
not fully true today.

#### 1.2 How an error reaches the user [code]

Nearly every message goes through one setter. `Status::set(kind, text)` (`app/messages.rs:187`) shows the text, keeps
it in the `:messages` history when its `Kind` is kept (`Kind` at `:20`, `History.entries: VecDeque<String>` at
`:65-68`), and logs it once (`:211`, `crate::log::message`). The `Kind` is decided where the message is given:
`Error` fails the command, `Warning` and `Info` are kept, `Echo` is not (`:1-13`). So the "log once, at the
ownership boundary" rule (INV-ERR-CLASS) already holds for messages: the boundary is `Status::set`. Four paths
move a message without giving it again: `Status::showing` (`:177`), `amend` (`:332`), `take`/`restore` (`:342`,
`:357`), and the `:silent!` path, which keeps the hidden error as a bare `String` (`app/session.rs:311`,
`app/session/ex_line.rs:156`) for `Headless::note_emsg` (`headless.rs:471`).

What reaches `Status::set` is always a `String`:

- **TUI call sites:** about **147** matches of `.error(`, `.warn(` or `Msg::error(` in non-test TUI and core code
  [measured, regex count; a few receivers may not be `Status`]. Of these, 47 pass a literal starting `E<n>:`, 2 a
  literal starting `W<n>:`, about **16** a literal with no code, and 82 a variable or call whose text is built
  elsewhere.
- **The core:** returns typed errors whose payload is the finished Vim message. `RegexError::Syntax(String)`
  carries `"E55: Unmatched \\)"` and texts with 21 other codes (22 distinct in
  `pattern/parse.rs:80-759`);
  `OptionValueError`'s `Display` writes `E539`/`E524`/`E525`/`E537` (`editor/format.rs:95-106`); `ExprError` has a
  `Display` (`expr.rs:109`) and the `code()` accessor above, whose three divergences are unnumbered errors. `Effect::Status(String)` (`effect.rs:16`, 4 sites, all errors: `E19`, `E21`,
  `E662`-`E664`) becomes `status.error(s)` in the TUI (`app/dispatch.rs:530`).
- **The CLI:** `eprintln!` with a `ruse:` prefix and exit status 1 or 2 (`app/cli.rs:141-343`); two of them print
  the core error's `Debug` form: `ruse: bad trace: {e:?}` (`cli.rs:304`) and `ruse: replay failed: {e:?}`
  (`cli.rs:343`). `:trace save` does the same on the message line (`app/trace_check.rs:107`).
- **Config:** a parallel, already-coded channel. `config::Diagnostic { code: &'static str, message }`
  (`config.rs:88-93`) uses six dotted codes (`config.unknown_key`, `config.invalid_value`,
  `config.layer_quarantined`, `config.locked_key_ignored`, `config.workspace_inert`, `config.migrated`), logged by
  `log::config_diagnostic` (`log.rs:383`) and documented as "stable codes" (`docs/design/config-model.md:424`).

#### 1.3 The code space ruse emits [measured]

- **125** distinct `E<n>:` codes in non-test string literals of `crates/core/src` and `apps/tui/src` (a lexer that
  skips comments, char literals and `#[cfg(test)]` modules), at 195 literal sites. **40** of them come from the
  core (mostly the pattern reader and the expression evaluator). **26** are spelled in more than one file
  (`E488` in 8 files, `E474` in 7).
- **3** warning codes: `W10`, `W11`, `W12`.
- **All 125** are help tags in nvim v0.12.7, which documents **932** distinct E-numbers
  (`runtime/doc/tags`) [measured]. ruse invents no E-number.
- **4** sites print a fake `E:` prefix with no number: `app/ex_more.rs:146` (cwd unreadable),
  `app/dispatch/labels.rs:85` (unsupported pattern atom), `:90` (bad pattern), `app/session/ex_exec/shell.rs:153`
  (terminal start). nvim supports the pattern atoms behind the second, so it has no such error; what nvim says
  for the other three was not probed.

#### 1.4 Where the code is recovered from text [code]

Three parsers read the number back out of the message:

| Parser | Used for |
| --- | --- |
| `log::message_code` (`log.rs:124-135`) | the `code` field of the `message` log event (`E`/`W` codes, else `-`) |
| `headless::emsg_code` (`headless.rs:562-566`), via `note_emsg` (`:469-481`) | the parity oracle's `emsg`, compared at `apps/tui/tests/parity_compare.rs:270` |
| `has_error_number` (`app/dispatch/labels.rs:101-108`), and `m.starts_with("E554:")` (`:86`) | choosing how to render a `RegexError` |

They disagree at the edges: `message_code` accepts `W10`, `emsg_code` does not, which matches nvim, where a
warning-level `vim.notify` left `v:errmsg` empty (probe N8's WARN variant) [probed].

#### 1.5 Context chains today [code]

There is no chain type. Causes are flattened into one string at four places:

- `invalid_command_msg` (`labels.rs:96-98`) and `NoPreviousPattern` (`input/ex/last_search.rs:21`) build one
  message `E476: Invalid command: E54: Unmatched \(` from two errors.
- `labels.rs:86-88` turns `E554` into `E870: (NFA regexp) Error while reading repetition limits: E554: …`.
- `SaveError::Kept { err, note }` writes `"{err}; {note}"` (`persist/atomic.rs:111`, `:139`).
- `AgentError::Service { detail: String }` stringifies the cause at the failure site
  (`remote/error.rs:19-22`); on the wire it is `{ error: { message } }` with no code (`:1-3`).

`TraceError::BadCommand { line, err: CommandParseError }` (`trace.rs:47-54`) is the one typed nesting; it is shown
with `Debug` (§1.2).

#### 1.6 The language server, persistence and the journal [code]

- **LSP spawn failure** is logged (`lsp/client.rs:82`, `lsp.spawn_failed`) and nothing is shown; the client is
  `None`. **An unexpected exit** is logged once (`lsp/client.rs:173`, `lsp.exited`) and nothing is shown.
- **An error reply** is shown only for `workspace/executeCommand`, as `command failed: {message}`; the JSON-RPC
  `code` is dropped, and every other failed request ends silently (`app/lsp_coordinator/sync_poll.rs:195-203`).
- **A failed save** has typed causes (`SaveError`, `BackupError`) whose `Display` is the message. `Untouched`
  renders `write failed: {io::Error}` with no code (`persist/atomic.rs:127`), and the integration test asserts that
  text (`apps/tui/tests/fs_faults.rs:86`).
- **The journal** reports read stops as `Stop { Torn, Corrupt, NewerMajor }` (`persist/rj01.rs:608`) and logs
  `journal.failed` / `recover.*` events; the user sees `E303` / `E325`-style messages built as strings.

#### 1.7 How tests see errors [measured]

- Integration tests under `apps/tui/tests` contain 168 E-code string literals: 45 bare codes (`"E37"`) and 123
  code-plus-text strings. Most `keys_then_wait_for(…, "E37: No write since last change")` calls match the screen
  text.
- The Vim parity corpus (`tests/parity/vim/fixtures/corpus.yaml`) records `emsg` for all 5,691 fixtures; 391 are
  non-empty, with 50 distinct codes, all within the 125.
- 33 of the 125 codes appear neither in a test string literal nor in the corpus (`E17`, `E51`, `E53`, `E66`, …;
  full list in the appendix). Revision 1 said 38: its scan required `E<n>:` with a colon and so missed five codes
  asserted bare (`E45` `apps/tui/tests/pty_recovery.rs:198`, `E192` `session_intercepts.rs:831`, `E212`
  `file_commands.rs:48`, `E1240` `resource_bounds.rs:122`, `E1169` `crates/core/src/expr.rs:1333`). A test that
  builds its expected text another way is still not seen, so 33 is an upper bound.

#### 1.8 Stale or wrong premises found

- #964 cites `stability-and-observability.md:73` for the deferral of codes; on `main` the deferral is at `:54` and
  `:88` (the issue predates edits to the file).
- The design doc's code examples (`DOC-001`, `REM-003`, `PLG-007`, `TRM-012`, §2.1 at `:194-205`) are used nowhere
  in code (0 hits) [measured]; the only codes in use are Vim numbers and the six `config.*` names.
- `#773`'s claim that an error reply leaves `formatting…` on the line is not current: `on_error` retires the
  pending entry (`sync_poll.rs:195-198`). Its other claims (no status on server death) still hold (§1.6).

### 2. nvim v0.12.7 and Emacs 31.1 [probed]

Headless probes (`nvim -u NONE -i NONE --headless`, `emacs -Q --batch`), scripts in the appendix.

| # | Scenario | nvim v0.12.7 | ruse on `main` [code] |
| --- | --- | --- | --- |
| N1 | `/xyz` | `E486: Pattern not found: xyz`; `v:errmsg` the same; in `:try`, `v:exception` is `Vim:E486: …` | same text; `emsg` `E486` |
| N2 | `:s/\(/x/` | **two** messages in `:messages`: `E54: Unmatched \(` then `E476: Invalid command`; `v:errmsg` = `E476: Invalid command`; in `:try`, `v:exception` = `Vim(substitute):E54: Unmatched \(` (the first) | **one** message `E476: Invalid command: E54: Unmatched \(` (`labels.rs:97`); `emsg` `E476` |
| N3 | `:s//x/` with no previous pattern | `E35: No previous regular expression` then `E476: Invalid command` | one message `E476: Invalid command: E35: …` (`last_search.rs:21`) |
| N4 | `:s/a\{x/y/` | three messages: `E554: Syntax error in \{...}`, `E870: (NFA regexp) Error reading repetition limits`, `E476: Invalid command` | one message starting `E476: Invalid command: E870: (NFA regexp) Error while reading repetition limits: E554: …` (wording also differs: "while") |
| N5 | `:w` of a new file in a `0555` directory | `E212: Can't open file for writing: permission denied` (libuv's lower-case text) | `write failed: Permission denied (os error 13)`, no code (`atomic.rs:127`; asserted at `fs_faults.rs:86`) |
| N6 | `:w` of a `'readonly'` buffer | `E45: 'readonly' option is set (add ! to override)`; `v:exception` `Vim(write):E45: …` | `E45` (`app/dispatch/files.rs:29`) |
| N7 | `:echoerr "plain text"` | `v:errmsg` = `plain text`: an error need not have a number | n/a (no Vimscript; a non-goal) |
| N8 | `vim.notify(msg, ERROR)` | shown, kept in `:messages`, sets `v:errmsg` to the text, no number | n/a |
| N9 | `vim.lsp.start` with a missing binary | shown and kept in `:messages`: `…/lsp/_transport.lua:68: Spawning language server with cmd: … failed. The language server is either not installed, missing from PATH, or not executable.`; `v:errmsg` stays empty; no number | logged only (`lsp/client.rs:82`) |
| N10 | LSP client exit | only when the exit code is not 0 or the signal is neither 0 nor 15: `vim.notify(…, WARN)` with `Client %s quit with exit code %s and signal %s. Check log for errors: %s` (the LSP log file) (`runtime/lua/vim/lsp/client.lua:1452-1459`) [cited] | logged only (`lsp/client.rs:173`) |
| N11 | LSP error reply | `RPC[Error] code_name = MethodNotFound, message = "…"` (`format_rpc_error`, `runtime/lua/vim/lsp/rpc.lua:104-125`) [cited] | `command failed: {message}` for executeCommand only; code dropped |
| N12 | An error inside a sourced script | `:messages` gets `Error in command line..script …:` and `line N:` before the error | n/a (no Vimscript sourcing; config is TOML with `config.*` diagnostics) |

Findings: nvim's code space is the E-number, but it is **not total** — LSP and Lua failures carry none
(`runtime/lua/vim/lsp/` has no `E<n>:` string [measured]). nvim's "context chain" is (a) separate messages in a
fixed order with the last one as `v:errmsg`, and (b) for scripts, the `Vim(cmd):` prefix and `v:throwpoint`.
ruse has no Vimscript, so only (a) applies.

Emacs 31.1 signals carry a symbol with a parent list, which is a layered code: writing into a `0555` directory
signals `permission-denied` with conditions `(permission-denied file-error error)` and the message `Opening output
file: Permission denied, <path>`; a read-only buffer signals `buffer-read-only`; a failed search signals
`search-failed`; `user-error` has `(user-error error)`. ruse's Emacs-profile messages copy the text
(`app/session/emacs_files/revert.rs:72`, `visit.rs:175-205`, `app/session/route.rs:275`) and carry no code.

### 3. The problem

1. **The code is text.** Three parsers recover it; anything that is not `E<n>:` at the start of the string is
   invisible to the log and the oracle, and a wording change can change the code a test sees.
2. **Many user-visible failures have no code:** about 16 uncoded literals, 4 fake `E:` prefixes, every LSP failure,
   the three `ExprError` divergences,
   the `write failed` and `trace save refused` families, and the Emacs-profile messages (§1.2-§1.6); the share
   of the 82 built texts that end uncoded was not counted. Nothing can match on them but text.
3. **Causes are flattened.** Where nvim gives two messages, ruse gives one (N2-N4); where a cause is an
   `io::Error` or a server reply, its kind or JSON-RPC code is lost or turned into prose.
4. **The LSP slice needs this now.** #773 and #963 (v0.2.14) must show server failures and give the supervisor a
   `Failed { code }`, and nvim has no number for any of them (N9-N11).
5. **The docs promise a scheme no code follows** (`DOC-001`, §1.8), and D-040's trigger ("the LSP/async slice
   lands") fired when `apps/tui/src/lsp/` shipped (#963 says the same).

## Decision criteria (fixed before the options)

1. **Parity:** the `emsg` the parity corpus records, and the text of every message, are unchanged, except where a
   slice fixes a divergence found here (N2-N5) against a fresh oracle capture.
2. **Totality:** every Error- or Warning-kind message on the message line (`Status`) carries a code, including
   those nvim does not number. Scope: the CLI's `ruse:` lines on stderr and its exit statuses (`app/cli.rs`) are out
   of scope, apart from the two `Debug` dumps slice 3 replaces.
3. **One name per condition:** no alias table that must be kept in step with another (SSOT, D-021).
4. **Stability:** a code, once emitted, is never reused for another condition.
5. **Boundaries:** the core stays IO-free and thread-free (D-039); D-016's separation holds (an invariant
   violation is never coded; a status is not an error); no new crate unless D-034's review justifies it.
6. **Small first slice:** shippable alone, no user-visible change, in v0.2.13.
7. **Profile-neutral:** the Emacs profile can give its own text for a condition without a second code.

## Options

Two separate choices: the **code space** (what a code is) and the **carrier** (how it travels).

### Code space

#### A. Vim E-numbers are the code space

`ErrorCode` is a Vim number. Errors nvim does not number stay uncoded.

- Meets 1, 3, 4 (Vim numbers are not reused for another meaning [inferred, not verified against Vim's
  history]), 5, 6.
- **Fails 2:** the LSP, journal, trace, config, terminal and Emacs-profile failures have no Vim number (N7-N11).
  Inventing numbers in Vim's space would collide with numbers Vim allocates later (nvim v0.12.7 documents
  numbers up to `E6100` [measured], with gaps; any gap may be filled) [inferred].

#### B. A ruse namespace, each code mapping to a Vim number

Every condition gets a ruse name (`search.pattern_not_found`); a registry maps it to the Vim number its Vim-profile
message prints (`E486`), if any.

- Meets 1, 2, 4, 5, 6, 7. A parity fix that corrects the Vim number keeps the ruse name stable.
- **Fails 3:** 125 conditions get two names. Tests, the oracle and users see `E486`; a plugin or a log reader would
  see `search.pattern_not_found`; the table between them is a second source to keep in step.
- Where one Vim number covers several ruse conditions (`E474` at 7 files, `E488` at 8), B needs either one ruse
  name per site (finer than nvim) or one per number (then it is A with renamed keys) [inferred].

#### C. One code per condition: the Vim number where nvim gives one, a ruse name where it does not (recommended)

`ErrorCode` is a string with two spellings: `E<n>` / `W<n>` when nvim v0.12.7 gives that number for the condition,
else a ruse dotted name `<area>.<name>` (`lsp.spawn_failed`, `pattern.unsupported`, `journal.torn`). The six
`config.*` codes already in use are adopted as they are.

- Meets 1, 2, 3, 5, 6. 7: the code names the condition, not the text. Example: in the Emacs profile an edit of a
  buffer whose `'modifiable'` is off gives the core's `E21`, and `app/session/route.rs:262-275` replaces the text
  with Emacs's `Buffer is read-only: #<buffer …>`; under C the code stays `E21` and only the text is Emacs's. A
  condition only Emacs has (`Not visiting a file`, `emacs_files/visit.rs:185`) gets a ruse name
  (`file.not_visiting`).
- Codes are language-independent keys: nvim translates message text but never the number, and ruse has no
  translations. C keeps the number as the key, so a translated text would not change a code. Layering (STAB-002) is the dotted prefix for ruse names and a registry `area` for Vim
  numbers.
- **4 is weaker than B:** a parity fix that finds ruse gave the wrong number changes the code. Before a plugin API
  exists there is no consumer outside the repo, and a wrong number is a bug against the oracle, so the fix is a
  bug fix, not a break. Re-evaluated when a plugin API lands (§ Re-evaluation).

### Carrier

#### D. Keep text; give `Status` a parsed code

Leave every call site as it is, parse the code once in `Status::set`, and store it beside the text.

- Cheap; removes two of the three parsers.
- Does not reach criterion 2 (an uncoded text stays uncoded) or fix flattened causes.

#### E. A structured `ErrorReport` with links and context (recommended, in slices)

A report is one or more **links**, cause first, each a code, a kind (Error or Warning) and the user text, plus
**context fields** for the log only. `Status` shows the links as rows of one message and keeps one history entry per link (N2-N4), logs the report once,
and the last link's code is the `emsg`. D is its first slice.

- Meets 1-7. Costs a migration of the ~147 call sites, which the slices spread out; the compiler finds every site
  once `Status::error` takes a code.

### F. Retire the commitment

Amend D-016, RFC-0010 and INV-ERR-CLASS to drop stable codes, and keep text. Rejected: it does not address
criterion 2 for the LSP slice (#963 needs `Failed { code }`), and the parity oracle already depends on codes.

### Dependencies: hand-written or a crate (D-034)

| Crate | What it gives | Cost and fit [measured where stated] | Verdict |
| --- | --- | --- | --- |
| `thiserror` | `#[derive(Error)]`, `Display` from attributes, `#[source]`/`#[from]` | not in `Cargo.lock` (140 packages) [measured]; a proc macro on `syn` 2, which is already in the tree through crossterm's `derive_more-impl`, `tracing-attributes` and `zerocopy-derive` (`serde_derive` uses `syn` 3.0.10) [measured]; would be the first proc-macro dependency of `ruse-core` (`cargo tree -p ruse-core`: `regex`, `unicode-segmentation`, `unicode-width` only) [measured]. Gives no code and no link list | not needed: it saves writing the 19 `Display` impls, and the code and chain are the parts it does not provide |
| `anyhow` / `eyre` | type-erased error with `.context()` chain | erases the typed enum and the code; RFC-0010 Alternative 2 rejects "anyhow-style dynamic errors everywhere" | rejected |
| `snafu` | context selectors, typed | same gap as `thiserror`, more API | not needed |
| `miette` | `Diagnostic` with code, help, labels, a fancy renderer | renderer targets a terminal report, not a one-row message line; transitive count not measured | rejected for the message line |

**Hand-written.** The new code is one `Copy` type, two const tables and one struct; the `Display` impls exist.
Re-evaluate if a slice needs `source()` on more than a handful of types (§ Re-evaluation).

### Summary

| | Parity (1) | Total (2) | One name (3) | Stable (4) | Bounds (5) | Small slice 1 (6) | Profile-neutral (7) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A | yes | **no** | yes | yes | yes | yes | yes |
| B | yes | yes | **no** | yes | yes | yes | yes |
| **C** | yes | yes | yes | weaker, until a plugin API | yes | yes | yes |
| D | yes | **no** | yes | n/a | yes | yes | n/a |
| **E** | yes | yes | yes | n/a | yes | via D | yes |
| F | yes | **no** | n/a | n/a | yes | yes | n/a |

## Recommendation

Option **C** for the code space, carried by option **E**, landed in five slices whose first is option D. Hand-written
types, no new crate. `ErrorCode` lives in the core as pure data; `ErrorReport` lives in the TUI, where errors are
rendered and logged, until a second consumer (a plugin host, the remote agent) needs it shared (D-039).

## Guide-level explanation

A contributor who reports a failure gives a code and the text:

- If nvim gives an E-number for the same failure, the code is that number: `status.error(E486, format!("E486:
  Pattern not found: {pat}"))`. The text stays nvim's text.
- If nvim gives none (a language server, the journal, a trace, a ruse-only refusal), the code is a ruse name from
  the code table: `lsp.spawn_failed`. The text has no code prefix, as nvim's LSP messages have none.
- If one failure causes another that nvim reports as two messages (`E54`, then `E476`), the contributor builds a
  report with two links; the message line shows both, `:messages` keeps both, and the oracle's `emsg` is the last.
- Fields useful to a maintainer but not to the user (a JSON-RPC code, an `io::ErrorKind`, a method name, a record
  offset) go in the report's context and reach only the log, once.

A test asserts on the code (`assert_eq!(status.code(), Some(E486))`) and, where wording is the point, on the text.
An invariant violation is never given a code: it is a `debug_assert!` or an `expect`, as today.

Users see no change from slices 1 and 4. Slice 2 shows language-server failures that are silent today; slice 3
splits three combined messages into nvim's separate rows (with nvim's hit-enter prompt) and fixes two wordings.

## Reference-level explanation

### `ErrorCode` (core, pure data)

```rust
// ruse-core, a new module `code` (type, constants, table) — illustrative
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ErrorCode(&'static str);
impl ErrorCode {
    pub const fn new(s: &'static str) -> ErrorCode; // const-checked spelling
    pub fn as_str(self) -> &'static str;
    pub fn vim_number(self) -> Option<u16>;          // Some(486) for "E486"
}
// used as `ruse_core::code::E486`, so the existing message constants
// (`ruse_core::E21`, the TUI's `E35`, `E36`, `E45`, `E350`, `W10`) keep their names
pub const E486: ErrorCode = ErrorCode::new("E486");
```

- **Spelling:** `E<n>` or `W<n>` (a number nvim v0.12.7 documents as a help tag), or `<area>.<name>`: lowercase
  ASCII, one dot-separated area segment and a snake_case name (`config.unknown_key`). The constructor is a
  `const fn` that rejects any other spelling at compile time.
- **Registry:** each crate declares the codes it emits in one module: the core's `code` module (the type, the core's
  constants and table; today 40 Vim numbers), and a TUI module `codes` for the rest (its constants and table). A row is `(code, area)`, `area` from a closed
  list (`pattern`, `expr`, `cmdline`, `search`, `file`, `buffer`, `window`, `option`, `register`, `fold`, `mark`,
  `shell`, `terminal`, `config`, `lsp`, `journal`, `trace`, `remote`). A TUI unit test checks that the union is
  sorted and duplicate-free and that a dotted code's prefix equals its area. Codes stay out of the core when only
  the TUI emits them, so `lsp.*` names never enter `ruse-core`.
- **What gets a code:** every message of `Kind::Error` or `Kind::Warning`. `Info` and `Echo` have none (nvim
  numbers no report).
- **What never gets a code:** an invariant violation (STAB-2, D-016). Vim's internal-error numbers (`E315`
  `ml_get: invalid lnum`, which nvim's `message.txt:361-365` calls "an internal Vim error") are never used: the
  same condition in ruse is a panic [inferred: none is in use today, §1.3].
- **Stability:** a code is never reused for another condition. Before a plugin API exists, a code may be removed
  when ruse stops emitting it, and a Vim number may be corrected by a parity fix. Once a plugin API exists the table
  becomes additive-only (slice 5).
- **Namespaces:** ruse's own code names are built in and carry no prefix. A plugin's codes take its D-006
  namespace (reverse-DNS) when slice 5 exports the table (decided 2026-12-09, Q4).

### `ErrorReport` (TUI)

```rust
// the TUI, a new module `app::report` — illustrative
pub(crate) struct ErrorReport {
    links: Vec<Link>,                         // cause first; never empty
    context: Vec<(&'static str, Field)>,      // log-only fields
}
pub(crate) struct Link { code: ErrorCode, kind: Kind, text: String }
pub(crate) enum Field { Str(&'static str), Int(i64), Hash(u64) }
```

- **Giving a report:** `Status` keeps one shown text and each `set` replaces it, so giving the links one after
  another would leave only the last (`E476: Invalid command`) on screen and hide the cause that today's combined
  line shows. Instead `Status::report(r)` shows **all links as the rows of one message**, cause first, and keeps
  **one `:messages` entry per link**. A message with more rows than `'cmdheight'` already goes above the hit-enter
  prompt (RFC-0027, its probe E7; the #1222 note at `spec/PRD.yaml:618`), so at the default `'cmdheight'` 1 the
  screen shows `E54: Unmatched \(`, `E476: Invalid command` and `Press ENTER or type command to continue`, which is
  what nvim v0.12.7 shows in a PTY (the reviewer's probe). `g<` shows the rows again. The last link's code is the
  `emsg`. Slice 3 checks the screen with a PTY test against that capture.
- **Logging once:** `Status::report` emits one `message` event per report (not per link) with the codes of all links
  (`codes="E54,E476"`) and the context fields. When the owner of a failure already logs it with a richer event
  (the LSP client's `lsp.spawn_failed` and `lsp.exited`, `log.rs:334`, `:345`; `save.failed`; `journal.failed`), that
  event stays the one record and gains a `code` field, and the report is given with `Status::report_logged(r)`,
  which shows and keeps it but emits no `message` event. So each failure is logged once, at its owner (RFC-0010
  §3); a failure with no other owner is logged at `Status`. The privacy rule of `log.rs` holds: a `Field` is a
  static string, a number or a hash, never message text, a path or buffer text (D-017 stays open).
  *As shipped for the LSP (#773, D-082 amendment 2026-12-12):* the field is `error_code`, not `code`
  (`lsp.exited` already uses `code` for the exit code), and the single-link message is given by
  `Status::give_logged` (shown and kept, no `message` event) until `ErrorReport` and `report_logged` land
  (#2326).
- **Two namespaces:** log event names (`lsp.exited`) say what happened; error codes say which failure the user was
  told about. They are separate lists. A code may be spelled like an event (`lsp.spawn_failed`) only when it names
  exactly the failure that event records. The `lsp.exited` event covers clean exits too, so the code for an
  unexpected exit is `lsp.server_crashed`. The code-table test does not read event names.
- **Single-link shorthand:** `status.error(code, text)` and `status.warn(code, text)` build a one-link report. In the
  migration the existing `error(text)`/`warn(text)` keep working, deriving the code from a leading `E<n>:` / `W<n>:`
  once in `Status::set`, **only for `Kind::Error` and `Kind::Warning`**: `info` and `echo`
  (`app/messages.rs:315-319`) can show user-derived text that starts with `E<n>:` and get no code, as
  `log::message` already ignores them (`log.rs:147-166`). The derivation is removed in slice 4.
- **The bypass paths keep the code:** `Msg` gains the code. `Msg::error` (`app/messages.rs:40`) derives it from the
  text the same way `Status::set` does (Error kind only; `Msg::info`/`echo` get none), so a `Msg` built anywhere has
  its code; `showing`, `take`/`restore` and `amend` then carry the `Msg`'s code and never derive one. The `:silent!`
  slot (`app/session.rs:311`) becomes a `Msg`, so `Headless::emsg` reads a stored code there too.
- **Kind mapping (D-016):** a report is an event. It is kept in the history (a log of past events) and never used
  as component state. #963's per-component status refers to the code of the event that put it in `Failed`
  (`Failed { code }`, stability §11.1); the report and the status stay separate types.
- **Core errors:** each core error type gains `fn code(&self) -> Option<ErrorCode>` on the model of the existing
  `ExprError::code()` (slice 4), `None` only for a variant that gives no message (`ExprError::Empty`).
  `RegexError::Syntax(String)` becomes `Syntax { code, text }`, and `Effect::Status(String)` becomes
  `Effect::Error(ErrorCode, String)`. The core returns codes and texts; it never builds a report or logs (D-039).

### Rendering by profile

The text of a link is chosen where it is built, as today: Vim-profile sites write nvim's text, Emacs-profile sites
Emacs's (`revert.rs:72`). This RFC adds no profile-rendering layer. A later slice may record an Emacs condition
symbol (`permission-denied`) beside a code (Q6 decided: no).

### Where this departs from nvim

| # | Departure | Why |
| --- | --- | --- |
| P1 | ruse gives a code (`lsp.spawn_failed`) to failures nvim does not number (N8-N11) | criterion 2; the user text carries no code, so the screen matches nvim's shape |
| P2 | no `v:errmsg`, `v:exception`, `v:throwpoint`, `:try`, `Vim(cmd):` prefix (N1, N2, N6, N12) | running Vimscript is a non-goal (`spec/PRD.yaml:34`, `spec/PROJECT.md:57`); the chain is in `:messages` and the log |
| P3 | a report's context fields (JSON-RPC code, errno) go to the log, not the message (nvim's N11 puts `code_name` in the text) | Q5 decided: follow nvim's text for LSP in slice 2; the field is logged either way |
| P4 | today's combined messages (N2-N4) and the `write failed` text (N5) | divergences, fixed by slice 3 after an oracle capture |

## Slices

| # | Issue | Milestone | Content | User-visible |
| --- | --- | --- | --- | --- |
| 1 | #964 | v0.2.13 | `ErrorCode` in core and the two tables (125 E, 3 W, 6 `config.*`); `Msg`, `Status`, the `:silent!` slot and `History` entries carry `Option<ErrorCode>`; `Status::set` derives it once, for Error and Warning kinds only, by looking a leading `E<n>:`/`W<n>:` up in the tables (a number in no table fails a `debug_assert!`, which keeps the tables complete); `log::message` and `headless::emsg` read the stored code, deleting `message_code` (`log.rs:124`) and `emsg_code` (`headless.rs:570`) | none |
| 2 | with #773, #963 | v0.2.14 | `ErrorReport`; `lsp.spawn_failed`, `lsp.server_crashed` (only on nvim's N10 condition), `lsp.request_failed` (context `method`, `rpc_code`), `lsp.frame_error`, `lsp.request_timeout` (#2010) shown as nvim shows them (N9-N11); the `lsp.*` log events gain `code` and stay the single log record (`report_logged`); the supervisor's `Failed { code }`; PRD F-014 updated. *Shipped by #773:* `lsp.spawn_failed`, `lsp.server_crashed`, `lsp.request_failed` (context `kind`, not `method`, and `rpc_code`; benign cancels and `ContentModified` logged, not shown) with `error_code` on the owner's event and `Status::give_logged`; *shipped by #963 (RFC-0046):* retiring a server after an `initialize` error, the supervisor's `Failed { code }` and `lsp.server_disabled`; `ErrorReport` and `lsp.frame_error` remain, #2326 (v0.2.15) | yes: server failures shown |
| 3 | new, next milestone | after v0.2.14 | Vim chains as separate links: `:s`/`:g` pattern errors and no-previous-pattern (N2-N4), `E870` wording; `E212` with nvim's text for a failed open-for-write (N5), and the existing `E212` of `:w >>` (`app/file_cmds/write.rs:47`) switched from `io::Error`'s `Permission denied (os error 13)` to the lower-case text (#2163 lands on its own first, in v0.2.14, as plain text fixes for E870 and E212; slice 3 then only moves those texts into links with codes); rows and hit-enter as in § Reference; the 4 fake `E:` sites get ruse names (`pattern.unsupported`, `pattern.invalid`, `cmdline.cwd_unreadable`, `terminal.start_failed`); the 3 `Debug` messages get `Display` and `trace.*` codes. Oracle fixtures captured first | yes: parity fixes |
| 4 | new | after slice 3 | core error types gain `code()`, built on the existing `ExprError::code()`: its return type becomes `Option<ErrorCode>`, and its three divergences get ruse names (`expr.type_mismatch`, `expr.div_by_zero`, `expr.overflow`), leaving `None` only for `Empty`, which gives no message; `RegexError::Syntax`, `Effect::Error`; the 3 `Result<_, String>` and about 16 uncoded literals get codes; `Status::error`/`warn` require a code and the text parser goes; `has_error_number` (`labels.rs:101`) goes | none |
| 5 | deferred (D-040, plugin API) | — | export the table to `spec/contracts/` (`kind: error`), additive-only gate, Emacs condition symbols | — |

Slice 1 is useful alone: one place decides an error's code; the log, the oracle and tests read the same stored
value; and it is the base for slice 2. Separately, the `rust_discipline` pattern gap (§1.1) is #2162 (v0.2.14);
slice 4 removes the three functions it misses. The remote agent's wire error (`AgentError`, `{ error: { message } }`)
stays code-less here; it changes only with the remote protocol (§ Re-evaluation).

### Tests

- Slice 1: unit tests that `Status::set` stores the derived code for Error and Warning and none for an `info` or
  `echo` text starting `E486:`, that `:silent!` keeps the code for `emsg`, that `History` keeps it, that `:messages clear`
  drops it, and that `Headless::emsg` equals the stored code for an `E` message and stays as it was for `W` and uncoded ones. The full parity
  corpus (5,691 fixtures) is the regression test for `emsg`.
- Slice 2: an LSP integration test with a missing server binary, and a scripted server that exits (code 0: no
  message; code 1: `lsp.server_crashed`) and that replies with an error (#911's scripted peer when it exists), each
  asserting the code, that the message is shown once, and that one log event carries it.
- Slice 3: oracle fixtures for N2-N5 in `tools/parity/fixtures/nvim/i<issue>.jsonl`, then the fix; a unit test that
  a two-link report gives two history entries; a PTY test that `:s/\(/x/` shows both rows and the hit-enter prompt.
- Slice 4: the compiler; a TUI unit test that each table row is emitted by some site [inferred: a source scan, as
  the appendix's lexer; or drop the row].

## What v0.2.14 (LSP) needs

1. **Codes for failures nvim does not number.** `lsp.spawn_failed`, `lsp.server_crashed`, `lsp.request_failed`,
   `lsp.frame_error`, `lsp.request_timeout` (#2010). nvim has none to reuse (N9-N11, §2).
2. **A report shown to the user** for a spawn failure (nvim: N9) and an unexpected exit (nvim: N10), which ruse only
   logs (`lsp/client.rs:82`, `:173`) — the visible half of #773. As in nvim, an exit is reported only for a non-zero
   code or a signal other than 0 and 15. The existing `lsp.*` event stays the one log record (`report_logged`).
   An exit by signal 15 (SIGTERM) is not reported by nvim; `log::lsp_exited` (`log.rs:345-356`) marks it
   `crashed=true`, and in slice 2 that event stays as it is and carries no `code`: a `code` field appears on an
   owner's event only when a report is shown for it. *As shipped (#773, D-082 amendment 2026-12-12):* the
   field is `error_code`; N10 reads `language server <key> quit with exit code <n> and signal <s>` (the
   server key, no log-file hint) and N9 `language server <key> failed to start: <program> is not installed,
   not on PATH, or not executable`, both warnings; an error reply reads `<feature> failed: <message>`. What
   remains of this item (`lsp.frame_error`, `ErrorReport`) is #2326; retiring a server after an `initialize`
   error shipped with #963 (RFC-0046 R2, v0.2.14).
3. **The JSON-RPC error code kept** as a context field (`rpc_code`), instead of dropped (`sync_poll.rs:200`).
4. **A code for the supervisor's status** (#963: `Failed { code }`, restart and disable notices), referring to the
   event's code without merging status into the report (D-016).
5. **Not needed for v0.2.14:** core codes (slice 4), Vim chains (slice 3), a `catch_unwind` boundary (servers are
   out of process), correlation ids (#949, RFC-0040's scope).

## Side effects and mitigations

| Side effect | Mitigation |
| --- | --- |
| Slice 4 touches ~147 call sites | spread over slices; the compiler lists each site once the signature changes; mechanical |
| `History` entries grow by one `Option<ErrorCode>` (16 bytes) | at the default 500 entries, 8 KB [inferred] |
| Slice 3 changes `:messages` line counts and two wordings | parity fixes with oracle captures; PRD and parity notes updated in that PR |
| Slice 2 shows messages that were silent | they match nvim's (N9-N10) and fire only on nvim's conditions; a one-row message needs no hit-enter prompt at `'cmdheight'` 1 unless it is wider than the row (RFC-0027) [inferred] |
| Slice 3's two- and three-row errors (N2-N4) bring a hit-enter prompt where today's combined line had none | it is nvim's screen (the reviewer's PTY probe); the cause stays visible, which showing only the last link would lose |
| Two code spellings (numbers and dotted names) | the spelling says which: a number is nvim's, a name is ruse's |
| A parity fix can change a Vim code (criterion 4 weaker) | before a plugin API there is no outside consumer; slice 5 makes the table additive-only |
| The message line's type is called `Status`, D-016's other concept | not renamed here; a doc comment on `Status` says it is a view of events (Q9 decided) |

## Rollback

Each slice reverts alone. Slice 1 removes a field and restores two parsers. Slice 2 turns the LSP reports back into
log events. Slice 3 restores the combined strings. No persisted format holds a code: the journal (RJ01) and the trace
record edits and commands, not messages [code: `persist/rj01.rs`, `trace.rs`]; the `RUSE_LOG` file is not a contract.

## Reference Invariants

- **INV-ERR-CLASS:** implemented: expected failures carry a stable `ErrorCode`, impossible states stay assertions,
  a report gains links while propagating and is logged once at `Status`. Its "partly enforced" marker is updated
  slice by slice.
- **INV-STATUS:** untouched; #963's status refers to codes, never stores a report.
- **INV-FAIL-BOUNDED**, **INV-CAP-DEGRADE:** unchanged; degrade events keep their fixed `reason`.
- **INV-ADDITIVE:** applies to the code table from slice 5.
- **INV-CMD-SEMANTIC:** the code table follows command-ID discipline (D-006) once a plugin API exists.
- D-039 (core IO-free and thread-free), D-016 (Error/Status/Panic separate), D-034 (no new crate).

## Failure modes & Recovery

- **A site gives an error with no code (slices 1-3):** the code is `None`; the log writes `code="-"` as today. Slice
  4 makes this a compile error.
- **A text whose leading code disagrees with its code (slices 1-3):** a `debug_assert!` in `Status::set`, for Error
  and Warning kinds only; release
  builds keep the explicit code.
- **A report with no links:** unrepresentable (constructor takes the first link).

## Security impact

None new. Context fields are static strings, numbers or hashes; message text, paths and buffer text stay out of the
log (`log.rs` rule, #1928). A server's error `message` reaches the screen as today and never the log.

## Performance impact

A code is a `&'static str` copy; a report allocates one `Vec` per error, on a path that already formats a `String`.
No hot path gives errors per keystroke except a failing motion, which beeps without a message (`Effect::Beep`).

## Compatibility & Migration

No file format, config key or Ex command changes. Tests that assert on text keep passing through slices 1, 2 and 4;
slice 3 updates the tests of the messages it splits. Docs updated in the acceptance PR: stability §2, §2.1 (replace
`DOC-001` examples with the real scheme), v0 scope (`:54`, `:88`: codes no longer deferred; `:88` ties the deferral to "the plugin protocol", while D-040
ties it to "the LSP/async or plugin slice", and this RFC rests on D-040's trigger), INV-ERR-CLASS marker,
STAB-002 (status, evidence), D-040 (the `ErrorCode` part re-scoped by D-082).

## Observability

The `message` log event gains the stored code(s) and context fields; `config.diagnostic` keeps its codes. With slice
2, `:checkhealth`'s LSP section can name the code of a server's last failure.

## Alternatives

A (Vim numbers only), B (ruse names mapped to Vim numbers), D alone (parsed code, no reports), F (retire the
commitment), and a crate (`thiserror`, `snafu`, `miette`); see § Options.

## Rejected approaches

- **Inventing E-numbers for ruse-only errors:** collides with numbers Vim allocates later and lies about provenance.
- **`DOC-001`-style numbered namespaces** (the design doc's examples): opaque without a table, and the repo already
  uses dotted names (`config.*`, the log's event names).
- **Printing ruse codes in the message text** (`[lsp.spawn_failed] …`): nvim prints none for these (N9-N11); the
  code is for tests, the log and a future API.
- **`anyhow`/`eyre` chains:** erase the type and the code (RFC-0010 Alternative 2).
- **A profile-rendering layer now:** the sites already write profile-specific text; a layer has no second consumer.
- **Putting `ErrorReport` in the core:** the core neither shows nor logs errors (D-039); no second consumer.

## Trade-offs

- C makes the Vim number the identity of 125 conditions, so ruse inherits Vim's granularity (`E474` covers several
  conditions) and a parity fix can change a code. Accepted for v0; revisited with a plugin API.
- Two spellings in one space are less uniform than B, in exchange for no alias table.
- The migration is long (slices 1-4); until slice 4 a site can still give an uncoded error.

## Re-evaluation conditions

- **A plugin API or the remote protocol exposes codes:** reconsider B's aliases for Vim numbers, and make the table
  additive-only with a deprecation window (slice 5).
- **Vim reuses a number** for a different condition: B becomes necessary.
- **More than about 10 error types need `source()`**, or `thiserror` enters the tree transitively: re-run the D-034
  review for `thiserror` in the TUI.
- **The Emacs profile needs codes users see** (an Emacs condition-case analog): add the Emacs symbol attribute.

## Open questions

All ten were decided by the lead under the maintainer's delegation on 2026-12-09, each as recommended, after a
non-author audit re-read the code at `main` `3136846b` and probed nvim 0.12.7. Q4 gains one sentence on plugin
codes (below and in § `ErrorCode`). The maintainer accepted the RFC on 2026-12-09 (D-082 decided).

1. **Code space: C or B?** **Decided: C**, one code per condition; B's aliases are the re-evaluation path when a
   plugin API lands. *Evidence:* every `"E<n>:` literal on `main` is an nvim 0.12.7 help tag except the test-only
   `E1` (`app/messages.rs:556`), so ruse invents no number, and three text parsers recover them (`log.rs:124`,
   `headless.rs:570`, `labels.rs:101`). Decided by the lead under the maintainer's delegation, 2026-12-09.
2. **Slice 1 in v0.2.13 or v0.2.14?** **Decided: v0.2.13.** *Evidence:* slice 1 changes nothing a user sees and
   deletes two parsers; slice 2 (v0.2.14, LSP) builds on it. Decided by the lead under the maintainer's
   delegation, 2026-12-09.
3. **One code table or one per crate?** **Decided: one per crate, checked as one set by a TUI test.**
   *Evidence:* `lsp`, `journal` and `terminal` live only in `apps/tui`, and D-039 keeps the core free of them.
   Decided by the lead under the maintainer's delegation, 2026-12-09.
4. **Dotted names or numbered namespaces?** **Decided: dotted `area.name`, with the `config.*` codes adopted
   unchanged.** Built-in codes take no `core.` prefix; a plugin's codes take its D-006 namespace (reverse-DNS)
   when slice 5 exports the table. *Evidence:* the `config.*` codes ship (`config/parse.rs:110`,
   `log.rs:383-385`, called from `app/session/event_loop.rs:392`) and are documented as stable (`config-model.md:340,424`), and the code space also holds Vim
   numbers (`E486`), which cannot carry a prefix. Decided by the lead under the maintainer's delegation,
   2026-12-09.
5. **LSP message wording in slice 2.** **Decided: nvim's shapes** (N9-N11), the code as a field; the exact text is
   a slice-2 review detail. *Evidence:* nvim is the parity target; no D-level fact depends on the text. Decided by
   the lead under the maintainer's delegation, 2026-12-09.
6. **An Emacs condition symbol per code now?** **Decided: no**; slice 5, or when an Emacs `condition-case` analog
   exists. *Evidence:* no consumer exists. Decided by the lead under the maintainer's delegation, 2026-12-09.
7. **Do warnings share the space?** **Decided: yes.** *Evidence:* `W10`, `W11` and `W12` ship, and
   `log::message_code` already accepts `W`. Decided by the lead under the maintainer's delegation, 2026-12-09.
8. **Split the combined messages (N2-N4)?** **Decided: yes, in slice 3, oracle fixtures first.** *Evidence:*
   nvim 0.12.7 probe: `:s/\(/x/` throws `E54: Unmatched \(`, while `v:errmsg` after `silent!` is
   `E476: Invalid command`, so nvim emits two links and the last is what `emsg` compares. Decided by the lead
   under the maintainer's delegation, 2026-12-09.
9. **Rename `Status`?** **Decided: no; a doc comment now.** *Evidence:* a rename is behaviour-neutral churn over
   every call site, and slice 4 touches those sites anyway. Decided by the lead under the maintainer's
   delegation, 2026-12-09.
10. **May a code change before slice 5?** **Decided: a code is never reused; it is removable or correctable until a
    plugin API exists, then additive-only.** *Evidence:* no external consumer exists: no error table in
    `spec/contracts/`, no plugin API (D-039). Decided by the lead under the maintainer's delegation, 2026-12-09.

**Ordering with the sibling RFCs** (the lead's implementation order, 2026-12-09; the siblings are accepted with
this one, D-079 to D-083): slice 1 lands in v0.2.13's first wave; slice 2 (`lsp.request_timeout`) lands with or after
RFC-0038's slice 4 (deadlines, #2010), both in v0.2.14. Uncoded warnings the sibling RFCs add or keep (stale
LSP results, the PTY input-drop notice, LSP lane overflow) are allowed until slice 4 here, which gives them ruse
names.

## Changes since review

Revision 2 answers one independent review (verdict NOT READY, 7 must-fixes, design judged sound):

1. Error-type count corrected to 30 (22 TUI; 21 `*Error` + 9 others); the RFC's own list had 22 TUI entries.
2. Untested codes corrected to 33: five codes are asserted bare (`"E45"`, …), which a colon-only scan missed.
3. `ExprError::code()` (`expr.rs:83`) recorded as prior art; slice 4 builds on it (return type becomes
   `Option<ErrorCode>`, the three divergences get `expr.*` names); problem item 2 lists the divergences.
4. Split messages: a report shows all links as rows of one message, so the cause stays visible and RFC-0027's
   hit-enter prompt follows as in nvim; the side-effects table no longer claims no prompt.
5. Slice 1 derives and asserts codes only for Error and Warning kinds; `Msg` carries the code through `showing`,
   `take`/`restore`, `amend` and the `:silent!` slot.
6. Logging once: an owner's existing event (`lsp.spawn_failed`, `lsp.exited`, `save.failed`, `journal.failed`) stays
   the one record with a `code` field, and the report is given without a second `message` event
   (`report_logged`); error codes and log event names are separate lists (`lsp.server_crashed` for an unexpected
   exit).
7. `syn` 2 attributed to `derive_more-impl`, `tracing-attributes` and `zerocopy-derive` (`serde_derive` uses `syn` 3).

Also taken: N10's condition and full text; E212's lower-case text and the existing `:w >>` E212; a `code` module
so constants do not clash with message constants; D-082's scope (message line, not CLI stderr); the two deferral
triggers; an i18n note; an Emacs example for criterion 7; `AgentError`'s wire format stays code-less; the call-site
method in the appendix; the `(&'static str, usize)` errors; non-test counts 135 and 34; #2162 and #2163 cited.

## D-record draft

Recorded as D-082 in `spec/DECISIONS.md` (decided, design).

## Appendix: probes

**Counts** (Python 3, run from the repo root on `8edccf1d`). A lexer skips comments, char literals, raw strings and
`#[cfg(test)] mod … { }` blocks, collects string literals, and matches `(?<![A-Za-z0-9_])(E\d{1,4}):`. Files named
`tests.rs`, `*_tests.rs` or under a `tests/` directory count as test code. Result: 387 non-test files; 125 codes at
195 sites; 40 from `crates/core`; 26 spelled in more than one file; `W10 W11 W12`. Codes in no test literal and not in
the corpus (33; a test literal counts with or without the colon): `E17 E51 E53 E66 E67 E69 E70 E86 E89 E139 E387
E389 E482 E502 E509 E514 E554 E595 E678 E749 E864 E865 E866 E867 E869 E871 E873 E877 E888 E944 E1281 E1512 E1541`. nvim's tags:
`grep -hoE '^E[0-9]+' $VIMRUNTIME/doc/tags | sort -u | wc -l` → 932; every ruse code is among them. Corpus:
`grep -c '"name":'` → 5,691; `grep -c '"emsg": ""'` → 5,300; non-empty codes `sort -u` → 50.

**Call sites** (§1.2): after removing `#[cfg(test)]` modules and test files, every match of
`(?:\.error|Msg::error|\.warn)\(\s*(format!\(\s*)?(r?"(?:[^"\\]|\\.)*"|[^)\s,]+)` not preceded by `tracing` within 12
characters, classified by the first argument: a literal (or `format!` literal) starting `E<n>:` (47) or `W<n>:` (2:
`disk_watch.rs:109`, `:113`), another literal (16), anything else (82). An independent count with another method got
146 (45 / 0 / 15 / 86): the split depends on whether a `format!` literal and a constant count as literals, so treat it
as approximate.

**Non-test totals** (§1.1): the same `#[cfg(test)]` stripping, then `io::Result<` (135) and `Ex::Fail(` (34).

**nvim v0.12.7** (`nvim -u NONE -i NONE --headless a.txt -S probe.vim`, a `0555` directory `nodir`):

```vim
" N1-N7, N12: each command under :try, then v:exception / v:errmsg
function! Probe(cmd) abort
  let v:errmsg = ''
  try
    execute a:cmd
    call add(g:out, a:cmd . ' ok [' . v:errmsg . ']')
  catch
    call add(g:out, a:cmd . ' exc [' . v:exception . '] [' . v:throwpoint . '] [' . v:errmsg . ']')
  endtry
endfunction
" N2-N4: the same commands outside :try, then execute('messages')
s/\(/x/
s//x/
s/a\{x/y/
" N5: edit nodir/g.txt, setline, silent! write, v:errmsg
" N8: lua vim.notify('lsp-ish', vim.log.levels.ERROR), v:errmsg
" N9: lua vim.lsp.start({name='y', cmd={'nonexistent-ls-abc'}}), execute('messages'), v:errmsg
```

**GNU Emacs 31.1** (`emacs -Q --batch -l probe.el`):

```elisp
(defun probe (name thunk)
  (condition-case e (progn (funcall thunk) (princ (format "%s ok\n" name)))
    (error (princ (format "%s %S %S %S\n" name (car e)
                          (get (car e) 'error-conditions) (error-message-string e))))))
;; insert into a read-only buffer; write-region into nodir/; search-forward a missing string; user-error
```
