//! The cause chain in the diagnostic log (RFC-0040 R6, D-081 and its #949 amendment): input → change →
//! frame. The session numbers each input it handles ([`Session::begin_input`]) and sets the cause on the
//! workspace, which stamps it on every buffer's changes; once per pass it drains the buffers'
//! change-metadata records into `change` events ([`Session::log_changes`]), and each painted frame logs
//! its number, the newest cause and the `(doc, revision)` pairs it shows ([`Session::log_frame`]).
//!
//! The records are on only while the log wants `debug` events ([`crate::log::chain_enabled`]), so a
//! session with no `RUSE_LOG` pays a counter increment per input and one branch per change. The causes are
//! session-local: logged, never persisted (the journal does not write them) and never sent.

use ruse_core::{CauseSeq, ChangeMeta};

use super::Session;

/// The chain's session state.
#[derive(Default)]
pub(super) struct Chain {
    /// The input counter: never reuses a cause.
    causes: CauseSeq,
    /// The frames painted so far.
    frames: u64,
    /// The drained change metadata, reused pass to pass.
    scratch: Vec<ChangeMeta>,
}

impl Session {
    /// Begin one input of `kind` (a fixed word, [`crate::log::input`]): number it, and stamp the changes
    /// the workspace makes from now on with it.
    pub(super) fn begin_input(&mut self, kind: &'static str) {
        let cause = self.chain.causes.next_cause();
        self.ed.ws.set_cause(cause);
        crate::log::input(cause, kind);
    }

    /// Log a `change` event for every change the buffers recorded since the last call, turning the
    /// records on or off as the log wants them. Called each pass before the frame is laid out and again
    /// before it is painted, so every change is logged before the frame that shows it.
    pub(super) fn log_changes(&mut self) {
        let on = crate::log::chain_enabled();
        if on != self.ed.ws.is_recording_change_meta() {
            self.ed.ws.record_change_meta(on);
        }
        if !on {
            return;
        }
        let files = &self.ed.files;
        self.ed
            .ws
            .drain_change_meta(&mut self.chain.scratch, |id, metas, dropped| {
                let path = files.get(&id).map(|bf| bf.path.as_path());
                for m in metas {
                    crate::log::change(m, path);
                }
                if dropped > 0 {
                    crate::log::change_dropped(path, dropped);
                }
            });
    }

    /// Count a painted frame and log it, with the newest cause and each shown buffer at its revision.
    pub(super) fn log_frame(&mut self) {
        self.chain.frames += 1;
        if !crate::log::chain_enabled() {
            return;
        }
        let ws = &self.ed.ws;
        let mut shown: Vec<(ruse_core::DocumentId, u64)> = Vec::new();
        for i in 0..ws.window_count() {
            let doc = ws.pane(i).doc;
            if !shown.iter().any(|(id, _)| *id == doc.id()) {
                shown.push((doc.id(), doc.revision().0));
            }
        }
        let named: Vec<_> = shown
            .iter()
            .map(|(id, rev)| (self.ed.files.get(id).map(|bf| bf.path.as_path()), *rev))
            .collect();
        crate::log::frame(self.chain.frames, ws.cause(), &named);
    }
}

#[cfg(test)]
mod tests {
    use crate::headless::Headless;
    use crate::log::tests::Capture;

    /// The value of `field=` in a logged line (quotes dropped).
    fn field<'a>(line: &'a str, name: &str) -> &'a str {
        let key = format!(" {name}=");
        let at = line
            .find(&key)
            .unwrap_or_else(|| panic!("no {name} in {line}"))
            + key.len();
        let rest = &line[at..];
        let end = rest.find(' ').unwrap_or(rest.len());
        rest[..end].trim_matches('"')
    }

    fn events<'a>(lines: &'a [String], event: &str) -> Vec<&'a str> {
        let want = format!("event=\"{event}\"");
        lines
            .iter()
            .filter(|l| l.contains(&want))
            .map(String::as_str)
            .collect()
    }

    /// RFC-0040's slice-7 test: one key (the `<CR>` that runs `:s|b1|s`) edits two buffers that have no
    /// journal (an unnamed one, and a file buffer under `'noswapfile'`), and the log links it end to end:
    /// its `input` event, the same cause on both `change` events, and a `frame` showing both changes'
    /// buffers at their result revisions. No field carries the text.
    #[test]
    fn one_key_that_edits_two_buffers_logs_one_cause_on_both_changes() {
        let mut h = Headless::vim_named("aaa\n", "/nonexistent/chain-949.txt");
        h.keys(":set noswapfile<CR>:enew<CR>ixyzzy<Esc>");
        let lines = Capture::run(|| {
            h.keys(":s/xyzzy/q/|b1|s/aaa/secret/<CR>");
            let _ = h.screen();
        });
        assert_eq!(h.text(), "secret\n");
        let changes = events(&lines, "change");
        assert_eq!(changes.len(), 2, "{lines:#?}");
        let cause = field(changes[0], "cause");
        assert_eq!(field(changes[1], "cause"), cause, "one cause on both");
        // Logged buffer by buffer, in id order: the file buffer (1) first, then the unnamed one.
        let file = crate::log::path_id(std::path::Path::new("/nonexistent/chain-949.txt"));
        assert_eq!(field(changes[0], "doc"), file);
        assert_eq!(field(changes[1], "doc"), "unnamed");
        for c in &changes {
            assert_eq!(field(c, "origin"), "user_input");
        }
        // The cause is the `<CR>` key's, logged before the changes.
        let input = events(&lines, "input")
            .into_iter()
            .find(|l| field(l, "cause") == cause)
            .expect("the cause's input event");
        assert_eq!(field(input, "kind"), "key");
        // The frame painted after shows the window's buffer (b1) at the revision its change produced.
        let frame = events(&lines, "frame");
        let frame = frame.last().expect("a painted frame");
        let shown = field(frame, "shown");
        let want = format!("{file}:{}", field(changes[0], "result"));
        assert!(shown.split(',').any(|p| p == want), "{shown} lacks {want}");
        assert!(
            field(frame, "cause").parse::<u64>().unwrap() >= cause.parse::<u64>().unwrap(),
            "the frame's newest cause is no older than the change it shows"
        );
        // Order: input, then the changes, then the frame.
        let pos = |l: &str| lines.iter().position(|x| x == l).unwrap();
        assert!(pos(input) < pos(changes[0]) && pos(changes[1]) < pos(frame));
        for l in &lines {
            assert!(!l.contains("secret") && !l.contains("xyzzy"), "text in {l}");
        }
    }

    /// With the log below `debug`, no buffer records its change metadata, and the inputs still count.
    #[test]
    fn without_the_log_nothing_is_recorded() {
        let mut h = Headless::vim("a\n");
        h.keys("x");
        assert!(!h.workspace().is_recording_change_meta());
        assert!(!h.workspace().focused().doc.is_recording_change_meta());
        assert!(
            h.workspace().cause().is_some(),
            "each input is numbered all the same"
        );
    }

    /// Each input gets a greater cause than the one before: keys, a paste and the passes between.
    #[test]
    fn causes_grow_with_every_input() {
        let mut h = Headless::vim("a\n");
        let mut last = h.workspace().cause().unwrap();
        for k in ["x", "u", "ib<Esc>"] {
            h.keys(k);
            let c = h.workspace().cause().unwrap();
            assert!(c > last, "{k}");
            last = c;
        }
        h.paste("pasted");
        assert!(h.workspace().cause().unwrap() > last);
    }
}
