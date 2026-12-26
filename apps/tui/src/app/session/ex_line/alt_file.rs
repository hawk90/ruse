//! The alternate file name (`#`) a write or rename leaves behind (#610).

use ruse_core::{DocumentId, Workspace};

use crate::app::dispatch::Files;

/// The alternate file name (`#`) a `:w {file}`, `:sav` or `:file {name}` set (#610). nvim gives the name
/// an (unlisted) buffer; ruse keeps it here, and it holds while the focused and alternate buffers are the
/// ones it was set under, so switching buffers replaces it as it would replace nvim's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AltFile {
    pub(crate) focused: DocumentId,
    pub(crate) alternate: Option<DocumentId>,
    pub(crate) name: String,
}

impl AltFile {
    /// An alternate file name for the current focus of `ws`.
    pub(crate) fn new(ws: &Workspace, name: String) -> AltFile {
        AltFile {
            focused: ws.focused_buffer(),
            alternate: ws.alternate(),
            name,
        }
    }

    /// The name, while it still applies to `ws`.
    pub(crate) fn current<'a>(this: &'a Option<AltFile>, ws: &Workspace) -> Option<&'a str> {
        this.as_ref()
            .filter(|a| a.focused == ws.focused_buffer() && a.alternate == ws.alternate())
            .map(|a| a.name.as_str())
    }
}

/// The alternate file name `#` stands for: the one a write or rename set, else the alternate buffer's file.
pub(crate) fn alternate_name(
    alt: &Option<AltFile>,
    ws: &Workspace,
    files: &Files,
) -> Option<String> {
    AltFile::current(alt, ws).map(str::to_string).or_else(|| {
        ws.alternate()
            .and_then(|id| files.get(&id))
            .map(|bf| bf.path.display().to_string())
    })
}
