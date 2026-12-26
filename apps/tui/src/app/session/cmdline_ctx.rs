//! What the command line reads from the session (#1496): the `:` completion context (#613) and the
//! sync of the read-only special registers before a dispatch. Split from `session.rs`.

use std::collections::HashMap;

use ruse_core::{Command, DocumentId, Workspace};

use crate::app::dispatch::{write_register, Files};
use crate::input::complete::BufferUse;
use crate::input::wildmode::WildOptions;
use crate::input::InputEngine;

/// What `:` completion reads from the session (#613): buffer names and when each was last used, the
/// current and alternate file, and the values of the options ruse keeps. Files come from the real file
/// system (the default).
pub(super) struct ExCompletion<'a> {
    pub(super) ws: &'a Workspace,
    pub(super) files: &'a Files,
    pub(super) alt_file: &'a Option<crate::app::session::ex_line::alt_file::AltFile>,
    pub(super) buffer_used: &'a HashMap<DocumentId, u64>,
    pub(super) wild: &'a WildOptions,
    /// The language server kinds each `:lsp {sub} ` completes (RFC-0046 R8, #2395).
    pub(super) lsp_servers: Vec<(&'static str, Vec<String>)>,
}

impl super::Session {
    /// Note that the focused buffer is in use now (nvim sets `b_last_used` when a buffer is entered and
    /// at each Normal-mode redraw), while no command line is open.
    pub(super) fn stamp_buffer_use(&mut self) {
        if self.engine.cmdline().is_none() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            self.buffer_used.insert(self.ed.ws.focused_buffer(), now);
        }
    }
}

impl ExCompletion<'_> {
    fn file_name(&self, id: Option<DocumentId>) -> Option<String> {
        id.and_then(|id| self.files.get(&id))
            .map(|bf| bf.path.to_string_lossy().into_owned())
    }
}

impl crate::input::complete::CompletionContext for ExCompletion<'_> {
    fn lsp_servers(&self, sub: &str) -> Vec<String> {
        self.lsp_servers
            .iter()
            .find(|(s, _)| *s == sub)
            .map(|(_, names)| names.clone())
            .unwrap_or_default()
    }
    fn buffer_names(&self) -> Vec<String> {
        self.ws.buffers().into_iter().map(|b| b.name).collect()
    }
    fn buffer_recency(&self) -> Vec<BufferUse> {
        self.ws
            .buffers()
            .into_iter()
            .map(|b| BufferUse {
                last_used: self.buffer_used.get(&b.id).copied().unwrap_or(0),
                current: b.current,
                name: b.name,
            })
            .collect()
    }
    fn current_file(&self) -> Option<String> {
        self.file_name(Some(self.ws.focused_buffer()))
    }
    fn alternate_file(&self) -> Option<String> {
        crate::app::session::ex_line::alt_file::alternate_name(self.alt_file, self.ws, self.files)
    }
    fn buffer_files(&self) -> Vec<(u64, String)> {
        self.files
            .iter()
            .map(|(id, bf)| (id.number(), bf.path.to_string_lossy().into_owned()))
            .collect()
    }
    fn option_value(&self, long: &str) -> Option<String> {
        match long {
            "tabstop" => Some(self.ws.focused().view.tab_width().to_string()),
            "wildmode" => Some(self.wild.mode().to_string()),
            "wildchar" => Some(crate::input::options::key::show_key(self.wild.chr)),
            "wildcharm" => Some(crate::input::options::key::show_key(self.wild.chrm)),
            "foldlevel" => Some(
                self.ws
                    .focused()
                    .view
                    .window_options()
                    .foldlevel
                    .to_string(),
            ),
            "foldmethod" => Some(
                match crate::ui::window::folds::method(self.ws.focused().view.window_options()) {
                    crate::input::FoldMethod::Indent => "indent",
                    crate::input::FoldMethod::Manual => "manual",
                }
                .into(),
            ),
            _ => None,
        }
    }
}

/// Sync the read-only registers `"/ ": ". "% "#` from frontend state. Each one whose text changed is
/// written through the trace (RFC-0020 R6), since no recorded command produced it; an unchanged one is
/// not recorded again.
pub(super) fn sync_special_registers(
    ws: &mut Workspace,
    recorded: &mut Vec<Command>,
    engine: &InputEngine,
    last_ex_line: &Option<String>,
    files: &Files,
    alt_file: &Option<crate::app::session::ex_line::alt_file::AltFile>,
) {
    // `"%` shows the file name as it was opened (a relative path, matching Vim's default `%`); an unnamed
    // buffer has no `Files` entry, so the slot stays empty.
    let file = files
        .get(&ws.focused_buffer())
        .map(|bf| bf.path.display().to_string());
    // `"#` is the alternate file name (#1022): the one a `:w {file}`, `:sav` or `:file` left (#610), or the
    // alternate buffer's file, shown the same way.
    let alternate = crate::app::session::ex_line::alt_file::alternate_name(alt_file, ws, files);
    for (name, value) in [
        ('/', engine.last_search().map(str::to_string)),
        (':', last_ex_line.clone()),
        ('.', engine.last_inserted_text()),
        ('%', file),
        ('#', alternate),
    ] {
        // A pattern spells a byte that is not UTF-8 as the regex engine's escape char (`*` on such a
        // word, #1243); `"/` holds the byte itself, as nvim's does.
        let bytes = match (name, value) {
            ('/', Some(pat)) => ruse_core::pattern::unspell(&pat).into_owned(),
            (_, value) => value.unwrap_or_default().into_bytes(),
        };
        // Compared by text: an empty slot never written reads as an empty one (an empty special register
        // is "not set", E29/E30/E32/E35, whichever way it is empty).
        if ws.registers().get(Some(name)).text() != bytes.as_slice() {
            write_register(
                ws,
                recorded,
                Some(name),
                ruse_core::Register::charwise(bytes),
            );
        }
    }
}
