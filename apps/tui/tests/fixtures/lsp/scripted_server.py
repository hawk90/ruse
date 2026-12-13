"""A scripted language server for the PTY LSP tests (apps/tui/tests/pty_lsp_completion.rs and
pty_lsp_rename_refs.rs).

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
    opened = {}
    while True:
        message = read_message(stdin)
        if message is None:
            return
        method = message.get("method")
        rid = message.get("id")
        if method == "initialize":
            capabilities = {
                "completionProvider": {},
                "hoverProvider": True,
                "referencesProvider": True,
                "renameProvider": True,
            }
            reply(stdout, rid, {"capabilities": capabilities})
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
        elif method == "textDocument/didOpen":
            doc = message["params"]["textDocument"]
            opened[doc["uri"]] = doc["text"]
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
        elif method == "shutdown":
            reply(stdout, rid, None)
        elif method == "exit":
            return
        elif rid is not None:
            reply(stdout, rid, None)


if __name__ == "__main__":
    main()
