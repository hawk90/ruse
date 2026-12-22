//! The one builder of `sh`-scripted fake language servers (#2547, #2529, #2552), shared by the lib's unit
//! tests (`crate::FakeServer`) and the integration tests (`support::fake_lsp`). A fake server is a script a
//! test runs under `sh -c` (or as a `#!/bin/sh` file): it reads the client's frames, answers on cue, and
//! ends. Each test used to write its own, and three rules broke in turn; [`FakeServer`] encodes them once:
//!
//! 1. **Read before reply** (#2529). A reply, or a message a request causes, is written only once the
//!    server has read that request ([`FakeServer::after`]): written earlier, it races the client's reader
//!    thread, and since #2432 counts arrivals, an edit written before its command could be ruled
//!    unsolicited. [`FakeServer::reply`] panics with no wait before it; a message no request caused goes
//!    by [`FakeServer::notify`], which refuses a response.
//! 2. **The same under any POSIX `sh`** (#2547): macOS's `sh` is bash (in POSIX mode), Linux's is dash.
//!    A non-interactive shell gives a background command `/dev/null` as its stdin (both do: `cat &` reads
//!    nothing), so the reader takes stdin by an explicit redirection (`exec 4<&0; cat <&4 &`). dash execs
//!    the last command of `sh -c`, so a script ending in `cat >log` closes the server's stdout at once; a
//!    script here ends in `wait`, `exit` or a wait loop, never in a redirected command.
//!    `tests/test_children_end.rs` runs servers built of every step (`after`, `after_file`, `reply`,
//!    `reply_after_exit`, `notify`, `when`, `stop_reading`, `idle`, `exit`) under `sh` and under `dash`
//!    where it is installed, so a macOS run catches a dash break.
//! 3. **No wait outlives the test** (#2552): every poll loop checks [`ALIVE`] each round, and a server that
//!    never ends by itself ([`FakeServer::hold`]) waits with [`UNTIL_ORPHANED`]. The reader ends at its
//!    stdin's EOF, which the death of the client's process gives.

use std::fmt::Display;

use super::hygiene::{ALIVE, TEST_PID_ENV, UNTIL_ORPHANED};

/// A fake language server's `sh` script, built step by step and finished by [`FakeServer::idle`],
/// [`FakeServer::exit`] or [`FakeServer::hold`].
#[must_use = "a fake server is finished by idle, exit or hold"]
pub struct FakeServer {
    script: String,
    /// The shell word of the log the reader writes, if it logs.
    log: Option<String>,
    /// A reader takes the server's stdin.
    reading: bool,
    /// A reader was started before (a later one appends to the log).
    read_before: bool,
    /// A request was waited for: a reply may follow.
    read: bool,
}

/// `text` for a shell single-quoted word: it may not hold a `'`.
fn single(text: &str) -> &str {
    assert!(
        !text.contains('\''),
        "a fake server's text has no `'`: {text}"
    );
    text
}

/// `path` as a double-quoted shell word: `$$` and `$1` expand (a log per start, a path the test passes);
/// `"`, `\` and `` ` `` may not occur.
fn double(path: impl Display) -> String {
    let p = path.to_string();
    assert!(
        !p.contains(['"', '\\', '`']),
        "a fake server's path has no quote, backslash or backquote: {p}"
    );
    format!("\"{p}\"")
}

impl FakeServer {
    /// A server that reads nothing yet: its stdin is taken once a step needs it (a wait or the end).
    pub fn new() -> FakeServer {
        FakeServer {
            script: String::new(),
            log: None,
            reading: false,
            read_before: false,
            read: false,
        }
    }

    /// A server that records all it reads, from its start, to the file `path` (put in double quotes: `$$`
    /// expands, for a log per start). [`FakeServer::after`] looks for requests there.
    pub fn logging(path: impl Display) -> FakeServer {
        FakeServer::new().log_to(path)
    }

    /// From here on, record all it reads to the file `path` (put in double quotes: `$$` and a variable an
    /// earlier [`FakeServer::run`] set expand): [`FakeServer::logging`] after steps that pick the log.
    pub fn log_to(mut self, path: impl Display) -> FakeServer {
        assert!(!self.read_before, "the log is chosen before the first read");
        self.log = Some(double(path));
        self.start_reader();
        self
    }

    /// Start the reader: stdin goes to it by an explicit redirection (dash gives a background command
    /// `/dev/null` otherwise), and to the log or nowhere.
    fn start_reader(&mut self) {
        if self.reading {
            return;
        }
        let to = self.log.as_deref().unwrap_or("/dev/null");
        // The first reader starts the log afresh; one after `stop_reading` appends to it.
        let mode = if self.read_before { ">>" } else { ">" };
        self.script
            .push_str(&format!("exec 4<&0; cat <&4 {mode}{to} & reader=$!; "));
        self.reading = true;
        self.read_before = true;
    }

    /// Run the shell statement `sh` (a marker file, a pid record, a trap). It may write no frame: a frame
    /// goes by [`FakeServer::reply`], [`FakeServer::notify`] or [`FakeServer::bad_frame`].
    pub fn run(mut self, sh: &str) -> FakeServer {
        assert!(
            !sh.contains("Content-Length"),
            "a frame goes by reply, notify or bad_frame: {sh}"
        );
        self.script.push_str(sh);
        // A background command ends with its `&`: a `;` after it would be a syntax error.
        self.script.push_str(if sh.trim_end().ends_with('&') {
            " "
        } else {
            "; "
        });
        self
    }

    /// Run the steps `then` adds only when the shell condition `cond` holds (`[ -e "$d/crashed" ]`: a
    /// server that behaves otherwise on a later start). The branch should end the server (its last step
    /// a `run("wait; exit 0")` or an exit), since what follows assumes it was not taken.
    pub fn when(mut self, cond: &str, then: impl FnOnce(FakeServer) -> FakeServer) -> FakeServer {
        let (read, reading) = (self.read, self.reading);
        self.script.push_str(&format!("if {cond}; then "));
        let mut s = then(self);
        s.script.push_str("fi; ");
        (s.read, s.reading) = (read, reading);
        s
    }

    /// Wait (polling, while [`ALIVE`]) until `cond` holds.
    fn poll(&mut self, cond: &str) {
        self.script.push_str(&format!(
            "until {cond}; do {ALIVE} || exit 0; sleep 0.01; done; "
        ));
    }

    /// Wait until the server has read a request (or notification) of `method`: its quoted name is in the
    /// log. A [`FakeServer::reply`] may follow. Needs [`FakeServer::logging`].
    pub fn after(self, method: &str) -> FakeServer {
        self.after_text(&format!("\"{method}\""))
    }

    /// Wait until the server has read `text` (a fixed string in the log: a method, an id, the client's
    /// answer to a request of the server's). A [`FakeServer::reply`] may follow. Needs
    /// [`FakeServer::logging`].
    pub fn after_text(mut self, text: &str) -> FakeServer {
        let log = self
            .log
            .clone()
            .expect("a wait for what the server read needs a log: FakeServer::logging");
        self.poll(&format!("grep -qF '{}' {log} 2>/dev/null", single(text)));
        self.read = true;
        self
    }

    /// Wait until the file `path` exists: a cue the test gives. It is no request, so a reply after it
    /// still needs [`FakeServer::after`] first.
    pub fn after_file(mut self, path: impl Display) -> FakeServer {
        let p = double(path);
        self.poll(&format!("[ -e {p} ]"));
        self
    }

    /// The frame of `json` (no `'` in it), printed by `printf`.
    fn frame(&mut self, json: &str) {
        self.script.push_str(&format!(
            "printf 'Content-Length: {}\\r\\n\\r\\n%s' '{}'; ",
            json.len(),
            single(json)
        ));
    }

    /// Write `json`, a reply or a message a request caused (an edit its command asked for), as one frame:
    /// only after a wait for what the server read ([`FakeServer::after`]), so it can never precede the
    /// request (#2529).
    pub fn reply(mut self, json: &str) -> FakeServer {
        assert!(
            self.read,
            "a reply is written only after its request is read (FakeServer::after first): {json}"
        );
        self.frame(json);
        self
    }

    /// Exit 0 at once, leaving a process (in the server's group) that writes `json`, a reply, once the file
    /// `cue` exists, and then ends: a reply the client reads after it saw the server exit, when the test
    /// gives the cue after it saw the exit (#2509: an event, not a delay the test thread could outlast).
    /// Only after a wait for what the server read, as [`FakeServer::reply`]. The process polls with
    /// [`ALIVE`], so it ends with the test.
    pub fn reply_after_exit(mut self, json: &str, cue: impl Display) -> String {
        assert!(
            self.read,
            "a reply is written only after its request is read (FakeServer::after first): {json}"
        );
        self = self.stop_reading();
        let mut writer = FakeServer::new();
        writer.poll(&format!("[ -e {} ]", double(cue)));
        writer.frame(json);
        self.script
            .push_str(&format!("({}) & exit 0", writer.script.trim_end()));
        self.script
    }

    /// Write `json`, a message no request caused (a notification, or a request of the server's such as
    /// an unsolicited `workspace/applyEdit`), as one frame, at any point. A response is refused: it is
    /// caused by its request, so it goes by [`FakeServer::reply`].
    pub fn notify(mut self, json: &str) -> FakeServer {
        let v: serde_json::Value = serde_json::from_str(json).expect("a notification is JSON");
        assert!(
            v.get("method").is_some(),
            "a message with no method is a response: FakeServer::reply after its request: {json}"
        );
        self.frame(json);
        self
    }

    /// Write a malformed header block `header` (`Content-Length: abc\r\n\r\n`, escapes as `printf` takes
    /// them): a framing fault, not a message.
    pub fn bad_frame(mut self, header: &str) -> FakeServer {
        self.script
            .push_str(&format!("printf '{}'; ", single(header)));
        self
    }

    /// Stop reading: the reader ends, the server keeps its stdin open and reads no more, so the client's
    /// writes fill the pipe (a hung server). Stop it while the client writes nothing (before the reply the
    /// client waits for): a reader killed between its read and its write would lose what it read. A later
    /// [`FakeServer::idle`] reads on, appending to the same log.
    pub fn stop_reading(mut self) -> FakeServer {
        if self.reading {
            self.script
                .push_str("kill $reader 2>/dev/null; wait $reader 2>/dev/null; ");
        }
        self.reading = false;
        self
    }

    /// End: keep the server's stdout open and read until the EOF of its stdin (the client's end, or its
    /// process's death), then exit 0. The script's last command is `wait`, never the reader (dash).
    pub fn idle(mut self) -> String {
        self.start_reader();
        self.script.push_str("wait");
        self.script
    }

    /// End now with `code` (a crash for a nonzero one). A reader started before ends first, so nothing of
    /// the server's is left in its group and its stdin's read end closes with it, as a real exit does.
    pub fn exit(self, code: i32) -> String {
        let mut s = self.stop_reading();
        s.script.push_str(&format!("exit {code}"));
        s.script
    }

    /// End only when the test is gone ([`UNTIL_ORPHANED`]): with [`FakeServer::stop_reading`] before, a
    /// server that neither reads nor ends; otherwise one that reads on and never ends at its EOF either.
    pub fn hold(mut self) -> String {
        self.script.push_str(UNTIL_ORPHANED);
        self.script
    }
}

impl FakeServer {
    /// End only when the test is gone, not with the process that started the server: for a test that
    /// checks that the editor ends its server (a server that ended with its parent would pass it unended).
    /// The test is [`TEST_PID_ENV`], which the PTY harness gives the editor; without it this is a script
    /// error, not a wait for ever.
    pub fn outlive_parent(mut self) -> String {
        self.script.push_str(&format!(
            "while kill -0 ${{{TEST_PID_ENV}:?}} 2>/dev/null; do sleep 0.05; done"
        ));
        self.script
    }
}

impl Default for FakeServer {
    fn default() -> FakeServer {
        FakeServer::new()
    }
}

/// `script` as an executable file's text (a `rust-analyzer` on a PTY test's `PATH`).
pub fn file(script: &str) -> String {
    format!("#!/bin/sh\n{script}\n")
}
