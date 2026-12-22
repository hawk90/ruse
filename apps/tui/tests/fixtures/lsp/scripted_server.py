"""A scripted language server for the PTY LSP tests (apps/tui/tests/pty_lsp_*.rs).

Speaks just enough LSP over stdio: answers `initialize`, offers the completion items `width` and `window`,
and answers a hover with the text `HOVERMARK`. Completion replies are timed by the client's own messages,
not by sleeps, so the tests are deterministic:

- the FIRST completion request is answered at once, unless `--defer-first` is given;
- every other completion request is held until the next `textDocument/hover` request, and its reply is
  written just before the hover reply (so once the hover text is on screen, the completion reply has
  already reached the editor).

With `--snippet`, the items are one snippet item instead, `wrap` with the body `SNIPPET_BODY` (#1017).

References and rename work on the word `foo` (#1019): the references to it are each `foo` in the text the
document was opened with, then the first `foo` in `b.rs` beside it (a file the editor has not opened);
a rename replaces each `foo` in the opened text with the new name.

For the framing tests (apps/tui/tests/pty_lsp_frames.rs, #911):

- `--ready-file NAME` creates the file NAME in the working directory on `textDocument/didOpen`, which the
  client sends only after it read the `initialize` reply;
- `--fault KIND` damages the reply to the FIRST hover request, once: `garbage` writes a frame whose body
  is not JSON, then the reply; `oversized` writes a frame over the client's 64 MiB limit, then the reply;
  `bad-length` writes a header block whose `Content-Length` is not a number and no reply, and the server
  keeps reading its stdin (its stdout stays open).

Faults for the hang and crash tests (#1316), each timed by the client's own messages:

- `--hang-after-hover`: after answering the first hover, stop reading and writing (the process stays alive
  with both pipes open, as a hung server does) until the editor is gone;
- `--hang-at-initialize`: never read and never answer, not even `initialize`, until the editor is gone;
- `--exit-on-hover`: exit with code 3 at the first hover request, without answering it;
- `--full-sync`: take full-text `didChange`s (`textDocumentSync: 1`), so every edit sends the whole document
  and a server that stops reading fills its stdin pipe with the first edit's text.

With `--auto` (#1018), the server declares the trigger character `.` and a resolve provider; `width`
carries the documentation `DOC_WIDTH` and resolve `data`, and its `completionItem/resolve` is answered
after `RESOLVE_DELAY` seconds (`--resolve-delay=S` sets another) with the auto-import `IMPORT` as an
additional text edit (the client is expected to wait for it at accept). Every completion request is then answered at once, and each one's
`context` is recorded: a hover answers with them all (`contexts: [...]`) instead of `HOVERMARK`.

For the shutdown tests (#2368, #1016):

- `--method-log NAME` appends the method of each message it receives, one per line, to the file NAME in
  the working directory, as it reads it (so the order is the order the client wrote them). With it the
  server ignores `SIGTERM`, so it ends only at the EOF of its stdin, on `exit`, or by `SIGKILL`: whatever
  the client wrote before closing the pipe is read and logged even when the editor's teardown signals the
  group first;
- `--ignore-shutdown`: never answer `shutdown` (it keeps reading, so a later `exit` still ends it);
- `--tty-mark TEXT` (#2421): on `shutdown`, as it reads it, write TEXT to the editor's terminal (`/dev/tty`:
  the server shares the editor's session, in a group of its own, and a background write is allowed while
  `TOSTOP` is off), so where TEXT lands in the terminal's output shows what the editor wrote before it
  sent `shutdown`;
- `--answer-shutdown-on NAME` (#2421): answer `shutdown` only once the file NAME exists in the working
  directory (polled), so a test holds the editor's stop until it has observed what it waits for; with the
  editor's debug `RUSE_DEBUG_SHUTDOWN_GRACE_MS` raised, the editor waits for this reply;
- `--exit-log NAME` (#2528): on `exit`, as it reads it and before it exits, append `exit <pid>` to the file
  NAME in the working directory (a shim appends `start <pid>` to the same file before it execs the
  server), so the file shows the order of the starts and the ends.

For the integration tests of #2412 (pty_lsp_cancel.rs, pty_lsp_restart.rs, pty_lsp_trust.rs,
pty_lsp_roots.rs, pty_lsp_diagnostics.rs, pty_lsp_command_edits.rs):

- `--message-log NAME` appends each message it receives, whole, as one JSON line to the file NAME in the
  working directory, as it reads it (the ids of requests and of `$/cancelRequest`s, `didOpen` texts,
  `initialize` params);
- `--hold-hover`: never answer a hover (it stays in flight until the client cancels or forgets it);
- `--folders`: declare `workspace.workspaceFolders` with `supported` and `changeNotifications`, so the
  client sends `workspace/didChangeWorkspaceFolders`;
- `--diagnose`: at each hover, before its reply, publish for every document opened to it one error,
  `DIAGMARK`, over the first two characters of its first line (so the publish for a document the editor
  does not show is timed by a hover in another one);
- `--command-edit`: offer one code action, `FIXMARK`, whose command (`fix.it`) is held until the next
  hover; at that hover, before its reply, send `workspace/applyEdit` (id `s1`) with one unversioned edit
  that inserts `// fixed` above the first line of the document the action was asked for, then answer the
  command (the client's answer to `s1` goes to `--message-log`).

For the repaint test (apps/tui/tests/pty_repaint.rs, INV-REPAINT, #2469):

- `--push-edit-on NAME`: once a document is open and the file NAME exists in the working directory (looked
  for every 20 ms on a thread of its own), send one unsolicited `workspace/applyEdit` (id `p1`, no command
  pending) that inserts `// pushed` above the first line of the first document opened, with no request of
  the client's in flight and no key typed. The client declines it and says so on its status line.

Standard library only. Exits when stdin closes or on `exit`, and whatever it waits on, once its parent (the
editor) or the test process (`RUSE_TEST_PID`, set by the PTY harness) is gone (`watch_test`, #2599): a
killed test run leaves no server behind, also one that ignores `SIGTERM`, hangs, or waits for a file.
With `--orphan-log NAME` it appends `orphaned <pid>` to the file NAME in the working directory as it ends
so, which a test that checks the editor ended its server asserts never happened (an event, not a time).
"""

import json
import os
import signal
import sys
import threading
import time

# The client's frame limit (`MAX_FRAME_BYTES` in apps/tui/src/lsp/codec.rs) plus one.
OVERSIZED = 64 * 1024 * 1024 + 1
CHUNK = 1024 * 1024

ITEMS = {"isIncomplete": False, "items": [{"label": "width"}, {"label": "window"}]}
DOC_WIDTH = "DOCMARK: the width in cells"
IMPORT = "use crate::width;\n"
RESOLVE_DELAY = 2.0
AUTO_ITEMS = {
    "isIncomplete": False,
    "items": [
        {"label": "width", "documentation": DOC_WIDTH, "data": 1},
        {"label": "window"},
    ],
}
SNIPPET_BODY = "wrap(${1:alpha}, ${2:beta})$0"
SNIPPET_ITEMS = {
    "isIncomplete": False,
    "items": [{"label": "wrap", "insertTextFormat": 2, "insertText": SNIPPET_BODY}],
}

WORD = "foo"


def word_ranges(text):
    """The range of each `foo` in `text` (ASCII, so UTF-16 columns are byte columns)."""
    ranges = []
    for line_no, line in enumerate(text.split("\n")):
        col = line.find(WORD)
        while col >= 0:
            ranges.append(
                {
                    "start": {"line": line_no, "character": col},
                    "end": {"line": line_no, "character": col + len(WORD)},
                }
            )
            col = line.find(WORD, col + 1)
    return ranges


def sibling_reference(uri):
    """The first `foo` in `b.rs` beside the document at `uri`, as a location (none if not there)."""
    base = uri.rsplit("/", 1)[0]
    path = base[len("file://") :] + "/b.rs"
    try:
        with open(path, encoding="utf-8") as f:
            ranges = word_ranges(f.read())
    except OSError:
        return []
    return [{"uri": base + "/b.rs", "range": ranges[0]}] if ranges else []


def read_message(stream):
    length = None
    while True:
        line = stream.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        name, _, value = line.decode("ascii", "replace").partition(":")
        if name.lower() == "content-length":
            length = int(value.strip())
    if length is None:
        return None
    return json.loads(stream.read(length))


# One message at a time on stdout: `--push-edit-on` writes from a thread of its own.
WRITE_LOCK = threading.Lock()


def write_message(stream, message):
    body = json.dumps(message).encode("utf-8")
    with WRITE_LOCK:
        stream.write(b"Content-Length: %d\r\n\r\n" % len(body))
        stream.write(body)
        stream.flush()


def reply(stream, rid, result):
    write_message(stream, {"jsonrpc": "2.0", "id": rid, "result": result})


def option(name):
    args = sys.argv[1:]
    if name in args and args.index(name) + 1 < len(args):
        return args[args.index(name) + 1]
    return None


def write_fault(stream, fault):
    """Write the damage `fault` names; return whether the hover reply still follows it."""
    if fault == "garbage":
        body = b"{this is not json"
        stream.write(b"Content-Length: %d\r\n\r\n" % len(body))
        stream.write(body)
    elif fault == "oversized":
        stream.write(b"Content-Length: %d\r\n\r\n" % OVERSIZED)
        left = OVERSIZED
        while left:
            n = min(left, CHUNK)
            stream.write(b" " * n)
            left -= n
    elif fault == "bad-length":
        stream.write(b"Content-Length: abc\r\n\r\n")
        stream.flush()
        return False
    else:
        raise SystemExit("unknown --fault %r" % fault)
    stream.flush()
    return True


def log_method(path, method):
    """Append `method` to the file at `path`, one line, closed at once so a reader sees it."""
    with open(path, "a", encoding="utf-8") as f:
        f.write(method + "\n")


def publish_diagnostic(stream, uri):
    """Publish for `uri` one error, `DIAGMARK`, over the first two characters of its first line."""
    span = {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 2}}
    params = {"uri": uri, "diagnostics": [{"range": span, "severity": 1, "message": "DIAGMARK"}]}
    write_message(
        stream,
        {"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params},
    )


def send_command_edit(stream, uri):
    """Ask the client (`workspace/applyEdit`, id `s1`) to insert `// fixed` above the first line of `uri`,
    with no version."""
    start = {"line": 0, "character": 0}
    edit = {"changes": {uri: [{"range": {"start": start, "end": start}, "newText": "// fixed\n"}]}}
    write_message(
        stream,
        {"jsonrpc": "2.0", "id": "s1", "method": "workspace/applyEdit", "params": {"edit": edit}},
    )


def push_edit_on(stream, name, uri):
    """Once the file `name` exists, send an unsolicited `workspace/applyEdit` (id `p1`) inserting
    `// pushed` above the first line of `uri`."""
    while not os.path.exists(name):
        time.sleep(0.02)
    start = {"line": 0, "character": 0}
    edit = {"changes": {uri: [{"range": {"start": start, "end": start}, "newText": "// pushed\n"}]}}
    write_message(
        stream,
        {"jsonrpc": "2.0", "id": "p1", "method": "workspace/applyEdit", "params": {"edit": edit}},
    )


def log_message(path, message):
    """Append `message` to the file at `path` as one JSON line, written at once and closed."""
    with open(path, "a", encoding="utf-8") as f:
        f.write(json.dumps(message) + "\n")


def write_tty(text):
    """Write `text` to the controlling terminal, at once."""
    fd = os.open("/dev/tty", os.O_WRONLY | os.O_NOCTTY)
    try:
        os.write(fd, text.encode())
    finally:
        os.close(fd)


def hang():
    """Stop reading and writing, with both pipes left open, as a hung server does; `watch_test` ends it once
    the editor or the test is gone."""
    while True:
        time.sleep(3600)


def gone(pid):
    """Whether no process has `pid` (`EPERM` is another user's live process)."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    except PermissionError:
        return False
    return False


def watch_test():
    """End this process (at once, whatever thread waits) once its parent, the editor, is gone, or the test
    process named by `RUSE_TEST_PID` is: the server runs in a process group of its own, which a killed
    test's cleanup never signals, and a wait for a file the test never makes would otherwise last for days
    (#2599). Polled every 50 ms on a daemon thread."""
    parent = os.getppid()
    test = os.environ.get("RUSE_TEST_PID", "")
    test = int(test) if test.isdigit() else None
    while os.getppid() == parent and (test is None or not gone(test)):
        time.sleep(0.05)
    log = option("--orphan-log")
    if log:
        with open(log, "a") as f:
            f.write("orphaned %d\n" % os.getpid())
    os._exit(0)


def main():
    threading.Thread(target=watch_test, daemon=True).start()
    defer_first = "--defer-first" in sys.argv[1:]
    auto = "--auto" in sys.argv[1:]
    delay = RESOLVE_DELAY
    for arg in sys.argv[1:]:
        if arg.startswith("--resolve-delay="):
            delay = float(arg.split("=", 1)[1])
    items = SNIPPET_ITEMS if "--snippet" in sys.argv[1:] else ITEMS
    ready_file = option("--ready-file")
    fault = option("--fault")
    hang_after_hover = "--hang-after-hover" in sys.argv[1:]
    exit_on_hover = "--exit-on-hover" in sys.argv[1:]
    full_sync = "--full-sync" in sys.argv[1:]
    method_log = option("--method-log")
    if method_log:
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    ignore_shutdown = "--ignore-shutdown" in sys.argv[1:]
    tty_mark = option("--tty-mark")
    answer_shutdown_on = option("--answer-shutdown-on")
    message_log = option("--message-log")
    exit_log = option("--exit-log")
    hold_hover = "--hold-hover" in sys.argv[1:]
    folders = "--folders" in sys.argv[1:]
    diagnose = "--diagnose" in sys.argv[1:]
    command_edit = "--command-edit" in sys.argv[1:]
    push_edit = option("--push-edit-on")
    action_uri = None
    held_command = None
    if "--hang-at-initialize" in sys.argv[1:]:
        hang()
    provider = {}
    if auto:
        items = AUTO_ITEMS
        provider = {"triggerCharacters": ["."], "resolveProvider": True}
    stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
    completions = 0
    contexts = []
    held = []
    opened = {}
    while True:
        message = read_message(stdin)
        if message is None:
            return
        method = message.get("method")
        rid = message.get("id")
        if method_log and method:
            log_method(method_log, method)
        if message_log:
            log_message(message_log, message)
        if method is None:
            continue  # the client's answer to a request of ours (`s1`)
        if method == "initialize":
            capabilities = {
                "completionProvider": provider,
                "hoverProvider": True,
                "referencesProvider": True,
                "renameProvider": True,
            }
            if full_sync:
                capabilities["textDocumentSync"] = 1
            if command_edit:
                capabilities["codeActionProvider"] = True
                capabilities["executeCommandProvider"] = {"commands": ["fix.it"]}
            if folders:
                capabilities["workspace"] = {
                    "workspaceFolders": {"supported": True, "changeNotifications": True}
                }
            reply(stdout, rid, {"capabilities": capabilities})
        elif method == "textDocument/completion":
            completions += 1
            contexts.append(message.get("params", {}).get("context"))
            if auto or (completions == 1 and not defer_first):
                reply(stdout, rid, items)
            else:
                held.append(rid)
        elif method == "textDocument/didOpen":
            doc = message["params"]["textDocument"]
            opened[doc["uri"]] = doc["text"]
            if push_edit:
                args = (stdout, push_edit, doc["uri"])
                threading.Thread(target=push_edit_on, args=args, daemon=True).start()
                push_edit = None
            if ready_file:
                open(ready_file, "w").close()
        elif method == "completionItem/resolve":
            time.sleep(delay)
            edit = {
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 0, "character": 0},
                },
                "newText": IMPORT,
            }
            resolved = dict(message.get("params") or {})
            resolved["additionalTextEdits"] = [edit]
            reply(stdout, rid, resolved)
        elif method == "textDocument/hover":
            if hold_hover:
                continue
            if diagnose:
                for uri in opened:
                    publish_diagnostic(stdout, uri)
            if held_command is not None:
                send_command_edit(stdout, action_uri)
                reply(stdout, held_command, None)
                held_command = None
            if fault:
                answer = write_fault(stdout, fault)
                fault = None
                if not answer:
                    continue
            if exit_on_hover:
                sys.exit(3)
            for completion_id in held:
                reply(stdout, completion_id, items)
            held = []
            text = "contexts: " + json.dumps(contexts) if auto else "HOVERMARK"
            reply(stdout, rid, {"contents": text})
            if hang_after_hover:
                hang()
        elif method == "textDocument/references":
            uri = message["params"]["textDocument"]["uri"]
            here = [{"uri": uri, "range": r} for r in word_ranges(opened.get(uri, ""))]
            reply(stdout, rid, here + sibling_reference(uri))
        elif method == "textDocument/rename":
            params = message["params"]
            uri = params["textDocument"]["uri"]
            edits = [
                {"range": r, "newText": params["newName"]}
                for r in word_ranges(opened.get(uri, ""))
            ]
            reply(stdout, rid, {"changes": {uri: edits}})
        elif method == "textDocument/codeAction" and command_edit:
            action_uri = message["params"]["textDocument"]["uri"]
            command = {"title": "FIXMARK", "command": "fix.it", "arguments": []}
            reply(stdout, rid, [{"title": "FIXMARK", "command": command}])
        elif method == "workspace/executeCommand" and command_edit:
            held_command = rid
        elif method == "shutdown":
            if tty_mark:
                write_tty(tty_mark)
            if answer_shutdown_on:
                # A test that fails before it creates the file leaves no server behind: `watch_test`.
                while not os.path.exists(answer_shutdown_on):
                    time.sleep(0.01)
            if not ignore_shutdown:
                reply(stdout, rid, None)
        elif method == "exit":
            if exit_log:
                with open(exit_log, "a") as f:
                    f.write(f"exit {os.getpid()}\n")
            return
        elif rid is not None:
            reply(stdout, rid, None)


if __name__ == "__main__":
    main()
