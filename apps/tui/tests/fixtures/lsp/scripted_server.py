"""A scripted language server for the PTY completion tests (apps/tui/tests/pty_lsp_completion.rs).

Speaks just enough LSP over stdio: answers `initialize`, offers the completion items `width` and `window`,
and answers a hover with the text `HOVERMARK`. Completion replies are timed by the client's own messages,
not by sleeps, so the tests are deterministic:

- the FIRST completion request is answered at once, unless `--defer-first` is given;
- every other completion request is held until the next `textDocument/hover` request, and its reply is
  written just before the hover reply (so once the hover text is on screen, the completion reply has
  already reached the editor).

With `--snippet`, the items are one snippet item instead, `wrap` with the body `SNIPPET_BODY` (#1017).

Standard library only. Exits when stdin closes or on `exit`.
"""

import json
import sys

ITEMS = {"isIncomplete": False, "items": [{"label": "width"}, {"label": "window"}]}
SNIPPET_BODY = "wrap(${1:alpha}, ${2:beta})$0"
SNIPPET_ITEMS = {
    "isIncomplete": False,
    "items": [{"label": "wrap", "insertTextFormat": 2, "insertText": SNIPPET_BODY}],
}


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


def write_message(stream, message):
    body = json.dumps(message).encode("utf-8")
    stream.write(b"Content-Length: %d\r\n\r\n" % len(body))
    stream.write(body)
    stream.flush()


def reply(stream, rid, result):
    write_message(stream, {"jsonrpc": "2.0", "id": rid, "result": result})


def main():
    defer_first = "--defer-first" in sys.argv[1:]
    items = SNIPPET_ITEMS if "--snippet" in sys.argv[1:] else ITEMS
    stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
    completions = 0
    held = []
    while True:
        message = read_message(stdin)
        if message is None:
            return
        method = message.get("method")
        rid = message.get("id")
        if method == "initialize":
            reply(stdout, rid, {"capabilities": {"completionProvider": {}, "hoverProvider": True}})
        elif method == "textDocument/completion":
            completions += 1
            if completions == 1 and not defer_first:
                reply(stdout, rid, items)
            else:
                held.append(rid)
        elif method == "textDocument/hover":
            for completion_id in held:
                reply(stdout, completion_id, items)
            held = []
            reply(stdout, rid, {"contents": "HOVERMARK"})
        elif method == "shutdown":
            reply(stdout, rid, None)
        elif method == "exit":
            return
        elif rid is not None:
            reply(stdout, rid, None)


if __name__ == "__main__":
    main()
