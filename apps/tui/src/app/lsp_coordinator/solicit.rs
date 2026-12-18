//! The windows of the commands the user ran (`workspace/executeCommand`, #1937, #2249): a server
//! `workspace/applyEdit` is accepted only as the answer to one, judged against the document versions the
//! server had when the command was sent (#2256), and stashed until it is applied after render.

use std::path::PathBuf;
use std::time::Instant;

use super::LspCoordinator;
use crate::lsp::{self, LspClient};

/// A stashed server `workspace/applyEdit`.
pub(super) struct ServerEdit {
    /// The server it came from (its reply goes back there).
    pub(super) key: String,
    pub(super) reply_id: lsp::Opaque,
    pub(super) edit: lsp::protocol::WorkspaceEdit,
    /// The versions of its documents the server had when the command it answers was sent: `Some` when a
    /// command the user ran had its window open on that server when the edit arrived (#1937, #2249).
    /// An unsolicited edit (`None`) is declined; a solicited one's entries that name no version are
    /// judged by these, each by its own file (D-080 `Exact`, #2256).
    pub(super) sent: Option<SentVersions>,
}

/// The documents open to a server when a command was sent to it (#2256): per document, the path its URI
/// decodes to and the version last sent, the text the server computed the command's edit against.
pub(super) type SentVersions = Vec<(PathBuf, i64)>;

/// A command the user ran (`workspace/executeCommand`), as the window in which a server
/// `workspace/applyEdit` answers it (#1937). Opened when the command is sent, it outlives the pass and
/// the command's reply (#2249): a server may send the edit after its reply, and the ingest budget may
/// split the two across passes. It closes after the poll in which its reply came and an edit was taken
/// in, after an error reply (a failed command solicits nothing more), when its server is retired, at the
/// first pass start after its reply that finds its server's lane empty (`expire`), or, never replied, at
/// the command's deadline (#2010).
pub(super) struct Solicit {
    /// The versions the server had when the command was sent.
    pub(super) sent: SentVersions,
    /// The order it was sent in (`solicit_edit`).
    pub(super) seq: u64,
    /// How many messages its server had sent when the command was written to it (`Polled::written`,
    /// #2432, #2526), not when it was queued: held behind `initialize` or behind other messages, it may be
    /// written later. An edit that arrived before that was written before the server could read this
    /// command, so it answers an older one, never this. `None` until it is written: nothing answers it.
    pub(super) after: Option<u64>,
    pub(super) deadline: Option<Instant>,
    /// Its reply (a result) was taken in.
    pub(super) replied: bool,
    /// Its reply was an error: it closes after this poll.
    pub(super) failed: bool,
    /// An edit was taken in as its answer.
    pub(super) edited: bool,
}

impl LspCoordinator {
    /// Open the window of command `rid` sent to server `key` (#2249), recording the version of each
    /// document open to that client instance (#2256) and `after`, the server's message count when the
    /// command was written, if it was (#2432, #2526): a command is opened with `None` and stamped by
    /// [`LspCoordinator::note_written`].
    pub(super) fn open_solicit(
        &mut self,
        key: &str,
        rid: i64,
        seq: u64,
        deadline: Option<Instant>,
        after: Option<u64>,
    ) {
        let generation = self.lsp.get(key).map(LspClient::generation);
        // One entry per file: on a URI two buffers share (#2323), the version of the one whose text the
        // server holds (not displaced), else the highest.
        let mut sent: Vec<(PathBuf, i64, bool)> = Vec::new();
        for d in self
            .lsp_docs
            .values()
            .filter(|d| d.server == key && generation.is_none_or(|g| g == d.client_gen))
        {
            let Some(path) = lsp::uri_to_path(&d.uri) else {
                continue;
            };
            match sent.iter_mut().find(|(p, _, _)| *p == path) {
                Some(seen) if seen.2 && (!d.displaced || d.version > seen.1) => {
                    *seen = (path, d.version, d.displaced);
                }
                Some(_) => {}
                None => sent.push((path, d.version, d.displaced)),
            }
        }
        let sent = sent.into_iter().map(|(p, v, _)| (p, v)).collect();
        let solicit = Solicit {
            sent,
            seq,
            after,
            deadline,
            replied: false,
            failed: false,
            edited: false,
        };
        self.solicits.insert((key.to_string(), rid), solicit);
    }

    /// Server `key` wrote the stamped commands of `written`, each with its server's message count then
    /// (`Polled::written`, #2526): their windows count from there.
    pub(super) fn note_written(&mut self, key: &str, written: &[(i64, u64)]) {
        for &(rid, at) in written {
            if let Some(s) = self.solicits.get_mut(&(key.to_string(), rid)) {
                s.after = Some(at);
            }
        }
    }

    /// Command `rid` of server `key` was answered: a result marks its window replied, an error fails it
    /// (both close it at the end of the poll that took them in when they are due, `close_solicits`).
    pub(super) fn note_command_reply(&mut self, key: &str, rid: i64, failed: bool) {
        if let Some(s) = self.solicits.get_mut(&(key.to_string(), rid)) {
            s.replied = true;
            s.failed |= failed;
        }
    }

    /// The command a server `workspace/applyEdit` from `key` answers, marked as answered, and the versions
    /// it was sent against; `None` when no window is open (the edit is unsolicited). `arrival` is the
    /// edit's place among the server's messages (#2432): only a command written to the server before the
    /// edit arrived can be answered by it (#2526), so a late edit of command A, queued before the user ran command B, is judged by
    /// A's window, never by B's. Among those, the oldest command not yet replied to, as servers send a
    /// command's edit before its reply; else the oldest replied to without an edit yet (an edit sent after
    /// its reply, #2249).
    pub(super) fn solicit_edit(&mut self, key: &str, arrival: u64) -> Option<SentVersions> {
        let s = self
            .solicits
            .iter_mut()
            .filter(|((k, _), s)| k == key && s.after.is_some_and(|a| a <= arrival))
            .min_by_key(|(_, s)| (s.replied, s.seq))
            .map(|(_, s)| s)?;
        s.edited = true;
        Some(s.sent.clone())
    }

    /// Close server `key`'s windows that are done after a poll: a failed command, and a command whose
    /// reply came and whose edit was taken in (#2249). A command replied without an edit yet stays open
    /// for one that follows its reply, until the next pass start that finds the lane empty (`expire`).
    pub(super) fn close_solicits(&mut self, key: &str) {
        self.solicits
            .retain(|(k, _), s| k != key || !(s.failed || s.replied && s.edited));
    }
}
