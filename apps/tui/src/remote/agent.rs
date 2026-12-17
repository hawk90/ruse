//! The headless Workspace Agent serve loop (F-017 slice 1). Reads framed requests, dispatches to a service,
//! writes a framed response — over any `BufRead`/`Write` (a local pipe today; an SSH channel later). It offers
//! the filesystem service set (`fs.readFile`/`writeFile`/`stat`/`list`) — enough to prove "execution is remote,
//! UI is local" and to back remote-fs editing in a later slice. watch/search/git/pty/lsp/debug come later.

use std::io::{self, BufRead, Read, Write};

use serde_json::{json, Value};

use super::error::AgentError;
use super::protocol::{
    read_message, response, write_body, write_message, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};

/// The services this agent offers. The handshake announces these; the client negotiates them down to what it
/// needs (missing ones degrade, never fail). Grows as watch/search/git/lsp/debug/pty land in later slices.
pub const CAPABILITIES: &[&str] = &["fs.readFile", "fs.writeFile", "fs.stat", "fs.list"];

/// Serve the client↔agent protocol until EOF (or a `shutdown`). Each request gets exactly one response.
pub fn serve<R: BufRead, W: Write>(mut r: R, mut w: W) -> io::Result<()> {
    while let Some(msg) = read_message(&mut r)? {
        if msg.is_null() {
            continue; // a malformed frame — skip rather than desync
        }
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        if method == "shutdown" {
            write_message(&mut w, &response(id, Ok(Value::Null)))?;
            break;
        }
        let reply = dispatch(method, &params);
        let mut body = serde_json::to_vec(&response(id.clone(), reply))?;
        if body.len() > MAX_FRAME_BYTES {
            // Never put an over-limit frame on the wire (the client would reject it and the connection
            // would die): answer with a typed error the client can surface, and keep serving.
            let too_large = AgentError::ResponseTooLarge {
                bytes: body.len(),
                limit: MAX_FRAME_BYTES,
            };
            body = serde_json::to_vec(&response(id, Err(too_large)))?;
        }
        write_body(&mut w, &body)?;
    }
    Ok(())
}

/// Route one request to its service. `initialize` is the handshake (version + capabilities); other methods
/// are services. An unknown method is an error reply, not a crash.
fn dispatch(method: &str, params: &Value) -> Result<Value, AgentError> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": CAPABILITIES,
        })),
        "fs/readFile" => read_file(params),
        "fs/writeFile" => write_file(params),
        "fs/stat" => stat(params),
        "fs/list" => list(params),
        other => Err(AgentError::UnknownMethod(other.to_string())),
    }
}

/// The required `path` string param, or a typed `MissingParam` naming the method (shared by the fs services).
fn path_param<'a>(method: &'static str, params: &'a Value) -> Result<&'a str, AgentError> {
    params
        .get("path")
        .and_then(Value::as_str)
        .ok_or(AgentError::MissingParam {
            method,
            field: "path",
        })
}

/// `fs.readFile` — read a file ON THE AGENT and return its text content. Slice 1 returns lossy UTF-8 (binary
/// transfer / encoding fidelity is a later concern). Proves the client reads a file it never touches directly.
///
/// Only a regular file is read (#1931): a directory, FIFO, socket or device is refused with `NotRegularFile`
/// before any read, so the single-threaded serve loop never waits on a FIFO or reads an endless device. The
/// read stops one byte past [`MAX_FRAME_BYTES`]; a larger file is `ResponseTooLarge` without reading the
/// rest. `O_NONBLOCK` keeps the open itself from waiting on a FIFO (it has no effect on a regular file), and
/// the type is checked on the opened descriptor, so a path replaced after a check cannot slip one in.
fn read_file(params: &Value) -> Result<Value, AgentError> {
    let path = path_param("fs/readFile", params)?;
    let io_err = |e: io::Error| AgentError::Service {
        method: "fs/readFile",
        detail: format!("{path}: {e}"),
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(io_err)?;
    let meta = file.metadata().map_err(io_err)?;
    if !meta.is_file() {
        return Err(AgentError::NotRegularFile {
            method: "fs/readFile",
            path: path.to_string(),
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_FRAME_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_err)?;
    if bytes.len() > MAX_FRAME_BYTES {
        let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
        return Err(AgentError::ResponseTooLarge {
            bytes: len.max(bytes.len()),
            limit: MAX_FRAME_BYTES,
        });
    }
    Ok(json!({ "content": String::from_utf8_lossy(&bytes) }))
}

/// `fs.writeFile` — write text content to a file ON THE AGENT (create/truncate), returning the byte count.
/// The `content` string is written as UTF-8 (matching `fs.readFile`'s lossy read; binary is a later concern).
fn write_file(params: &Value) -> Result<Value, AgentError> {
    let path = path_param("fs/writeFile", params)?;
    let content =
        params
            .get("content")
            .and_then(Value::as_str)
            .ok_or(AgentError::MissingParam {
                method: "fs/writeFile",
                field: "content",
            })?;
    match std::fs::write(path, content.as_bytes()) {
        Ok(()) => Ok(json!({ "bytesWritten": content.len() })),
        Err(e) => Err(AgentError::Service {
            method: "fs/writeFile",
            detail: format!("{path}: {e}"),
        }),
    }
}

/// `fs.stat` — metadata for a path ON THE AGENT. A missing path is NOT an error (`{ exists: false }`); other
/// IO failures (e.g. permission) are. Lets the client probe before read/write without catching an error.
fn stat(params: &Value) -> Result<Value, AgentError> {
    let path = path_param("fs/stat", params)?;
    match std::fs::metadata(path) {
        Ok(m) => Ok(json!({
            "exists": true,
            "isDir": m.is_dir(),
            "isFile": m.is_file(),
            "len": m.len(),
        })),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(json!({ "exists": false })),
        Err(e) => Err(AgentError::Service {
            method: "fs/stat",
            detail: format!("{path}: {e}"),
        }),
    }
}

/// `fs.list` — the immediate entries of a directory ON THE AGENT (non-recursive), each `{ name, isDir }`.
/// Entries whose type can't be read are skipped rather than failing the whole listing.
fn list(params: &Value) -> Result<Value, AgentError> {
    let path = path_param("fs/list", params)?;
    let read_dir = std::fs::read_dir(path).map_err(|e| AgentError::Service {
        method: "fs/list",
        detail: format!("{path}: {e}"),
    })?;
    let mut entries: Vec<Value> = Vec::new();
    for entry in read_dir.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        entries.push(json!({
            "name": entry.file_name().to_string_lossy(),
            "isDir": is_dir,
        }));
    }
    Ok(json!({ "entries": entries }))
}

#[cfg(test)]
mod tests {
    use super::super::protocol::{request, write_message};
    use super::*;
    use std::io::Cursor;

    /// Drive `serve` over in-memory buffers (no subprocess): an initialize handshake + an `fs/readFile` of a
    /// temp file both round-trip, and an unknown method is an error reply — the protocol contract, mock-tested.
    #[test]
    fn serve_handshakes_reads_a_file_and_errors_unknown() {
        let dir = std::env::temp_dir();
        let path = dir.join("ruse_agent_serve_test.txt");
        std::fs::write(&path, b"hello agent").unwrap();

        let mut input = Vec::new();
        write_message(&mut input, &request(1, "initialize", json!({}))).unwrap();
        write_message(
            &mut input,
            &request(2, "fs/readFile", json!({ "path": path.to_str().unwrap() })),
        )
        .unwrap();
        write_message(&mut input, &request(3, "nope", json!({}))).unwrap();

        let mut out = Vec::new();
        serve(Cursor::new(input), &mut out).unwrap();
        let _ = std::fs::remove_file(&path);

        let mut r = Cursor::new(out);
        let init = read_message(&mut r).unwrap().unwrap();
        assert_eq!(init["result"]["protocolVersion"], json!(PROTOCOL_VERSION));
        assert_eq!(init["result"]["capabilities"], json!(CAPABILITIES));
        let file = read_message(&mut r).unwrap().unwrap();
        assert_eq!(file["result"]["content"], json!("hello agent"));
        let err = read_message(&mut r).unwrap().unwrap();
        assert!(err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown method"));
    }

    /// Regression (frame limit): a `fs/readFile` whose response would exceed `MAX_FRAME_BYTES` gets a typed
    /// error REPLY instead of an over-limit frame, and the agent keeps serving the next request.
    #[test]
    fn oversized_response_becomes_an_error_reply_and_serving_continues() {
        let dir = crate::TestDir::new("agent-big");
        let path = dir.join("big.txt");
        std::fs::write(&path, vec![b'a'; MAX_FRAME_BYTES + 1]).unwrap();

        let mut input = Vec::new();
        write_message(
            &mut input,
            &request(1, "fs/readFile", json!({ "path": path.to_str().unwrap() })),
        )
        .unwrap();
        write_message(&mut input, &request(2, "initialize", json!({}))).unwrap();

        let mut out = Vec::new();
        serve(Cursor::new(input), &mut out).unwrap();

        let mut r = Cursor::new(out);
        let big = read_message(&mut r).unwrap().unwrap();
        assert_eq!(big["id"], json!(1));
        assert!(big["error"]["message"]
            .as_str()
            .unwrap()
            .contains("frame limit"));
        let next = read_message(&mut r).unwrap().unwrap();
        assert_eq!(next["result"]["protocolVersion"], json!(PROTOCOL_VERSION));
    }

    /// A file comfortably under the frame limit (response overhead included) still reads in full.
    #[test]
    fn a_file_under_the_frame_limit_reads_normally() {
        let dir = crate::TestDir::new("agent-under");
        let path = dir.join("under.txt");
        let len = MAX_FRAME_BYTES - 256;
        std::fs::write(&path, vec![b'a'; len]).unwrap();

        let mut input = Vec::new();
        write_message(
            &mut input,
            &request(1, "fs/readFile", json!({ "path": path.to_str().unwrap() })),
        )
        .unwrap();
        let mut out = Vec::new();
        serve(Cursor::new(input), &mut out).unwrap();
        let got = read_message(&mut Cursor::new(out)).unwrap().unwrap();
        assert_eq!(got["result"]["content"].as_str().map(str::len), Some(len));
    }

    /// `fs/readFile` refuses anything but a regular file with a typed error reply, promptly: a directory, a
    /// FIFO with no writer (which would otherwise wait forever) and an endless device. A following
    /// `initialize` is still answered.
    #[cfg(unix)]
    #[test]
    fn read_file_refuses_non_regular_files_and_serving_continues() {
        use std::os::unix::ffi::OsStrExt;
        use std::time::{Duration, Instant};
        let dir = crate::TestDir::new("agent-special");
        let fifo = dir.join("p");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let paths = [
            dir.to_str().unwrap().to_string(),
            fifo.to_str().unwrap().to_string(),
            "/dev/zero".to_string(),
        ];

        let mut input = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            let id = i as i64 + 1;
            write_message(
                &mut input,
                &request(id, "fs/readFile", json!({ "path": p })),
            )
            .unwrap();
        }
        write_message(&mut input, &request(9, "initialize", json!({}))).unwrap();

        let t = Instant::now();
        let mut out = Vec::new();
        serve(Cursor::new(input), &mut out).unwrap();
        // A hang guard: a read blocked on the FIFO or running on `/dev/zero` never ends; the error
        // replies below prove the refusals, so no latency is asserted (#2297).
        assert!(t.elapsed() < Duration::from_secs(60), "{:?}", t.elapsed());

        let mut r = Cursor::new(out);
        for p in &paths {
            let reply = read_message(&mut r).unwrap().unwrap();
            let msg = reply["error"]["message"].as_str().unwrap_or_default();
            assert!(msg.contains("not a regular file"), "{p}: {reply}");
        }
        let next = read_message(&mut r).unwrap().unwrap();
        assert_eq!(next["result"]["protocolVersion"], json!(PROTOCOL_VERSION));
    }

    /// The fs write/stat/list services round-trip over `serve`: write a file, stat it (exists + len), stat a
    /// missing sibling (`exists: false`, NOT an error), and list the dir (the written file appears).
    #[test]
    fn serve_writes_stats_and_lists() {
        let dir = crate::TestDir::new("agent-fs");
        let file = dir.join("w.txt");
        let fp = file.to_str().unwrap();

        let mut input = Vec::new();
        write_message(
            &mut input,
            &request(1, "fs/writeFile", json!({ "path": fp, "content": "abcde" })),
        )
        .unwrap();
        write_message(&mut input, &request(2, "fs/stat", json!({ "path": fp }))).unwrap();
        write_message(
            &mut input,
            &request(
                3,
                "fs/stat",
                json!({ "path": dir.join("nope").to_str().unwrap() }),
            ),
        )
        .unwrap();
        write_message(
            &mut input,
            &request(4, "fs/list", json!({ "path": dir.to_str().unwrap() })),
        )
        .unwrap();

        let mut out = Vec::new();
        serve(Cursor::new(input), &mut out).unwrap();

        let mut r = Cursor::new(out);
        assert_eq!(
            read_message(&mut r).unwrap().unwrap()["result"]["bytesWritten"],
            json!(5)
        );
        let st = read_message(&mut r).unwrap().unwrap();
        assert_eq!(st["result"]["exists"], json!(true));
        assert_eq!(st["result"]["isFile"], json!(true));
        assert_eq!(st["result"]["len"], json!(5));
        let missing = read_message(&mut r).unwrap().unwrap();
        assert_eq!(
            missing["result"]["exists"],
            json!(false),
            "a missing path is not an error"
        );
        let listed = read_message(&mut r).unwrap().unwrap();
        let names: Vec<&str> = listed["result"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["name"].as_str())
            .collect();
        assert!(
            names.contains(&"w.txt"),
            "the written file appears in the listing"
        );
    }
}
