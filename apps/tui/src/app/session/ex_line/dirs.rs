//! `:find` in the default `'path'` and `:cd` (#610).

use std::path::{Path, PathBuf};

use ruse_core::{DocumentId, Workspace};

use crate::app::dispatch::Files;

/// Where `:find {name}` finds a file with the default `'path'` of `.,,` (#610): an absolute name, or one
/// starting with `./` or `../`, as it is; otherwise in the directory of the current file (`current`), then
/// in the working directory. `None` when it is not there.
pub(crate) fn find_in_path(name: &str, current: Option<&Path>) -> Option<String> {
    let is_file = |p: &Path| p.is_file();
    let path = Path::new(name);
    if path.is_absolute() || name.starts_with("./") || name.starts_with("../") {
        return is_file(path).then(|| name.to_string());
    }
    if let Some(dir) = current
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty())
    {
        let cand = dir.join(name);
        if is_file(&cand) {
            return Some(cand.display().to_string());
        }
    }
    is_file(path).then(|| name.to_string())
}

/// Why a `:cd` could not be made. `Display` is nvim's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CdError {
    /// `:cd -` before any `:cd` (`E186`).
    NoPrevious,
    /// The directory cannot be entered (`E344`); the name as typed.
    NotFound(String),
}

impl std::fmt::Display for CdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CdError::NoPrevious => f.write_str("E186: No previous directory"),
            CdError::NotFound(d) => write!(f, "E344: Can't find directory \"{d}\" in cdpath"),
        }
    }
}

/// The directory `:cd {arg}` goes to (#610): the home directory without an argument, `prev` for `-`, and
/// `~` at the start stands for the home directory ([`crate::input::home_expanded`], #2539).
///
/// # Errors
/// [`CdError::NoPrevious`] for `-` with no previous directory.
pub(crate) fn cd_target(arg: Option<&str>, prev: Option<&Path>) -> Result<PathBuf, CdError> {
    Ok(match arg {
        Some("-") => prev.map(Path::to_path_buf).ok_or(CdError::NoPrevious)?,
        // `d` is expanded already (`expand_file_arg`: `~`, `\~`), so it is taken as it is.
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(crate::input::home_expanded("~").unwrap_or_default()),
    })
}

/// Change the working directory to `target` (#610) and keep every buffer's file pointing at the same file:
/// a path is made absolute against the old directory, then written relative to the new one when it lies
/// under it (as nvim shows names). Returns the old directory, `None` when it could not be read.
///
/// The old directory is read, never required (#2551): an absolute `target` is entered without it, and a
/// relative one is resolved by the system against the process's directory, as nvim's `vim_chdir` does
/// (with the directory removed, `..` still enters its parent, `sub` fails with `E344`). Without it,
/// `:cd -` has no previous directory (nvim sets `prev_dir` to NULL, `E186`), and a buffer whose path is
/// relative keeps that path: what it was relative to is gone.
///
/// # Errors
/// [`CdError::NotFound`] when the directory cannot be entered.
pub(crate) fn change_dir(
    target: &Path,
    shown: &str,
    ws: &mut Workspace,
    files: &mut Files,
) -> Result<Option<PathBuf>, CdError> {
    let old = std::env::current_dir().ok();
    std::env::set_current_dir(target).map_err(|_| CdError::NotFound(shown.to_string()))?;
    let new = std::env::current_dir().unwrap_or_else(|_| target.to_path_buf());
    let focused = ws.focused_buffer();
    let mut renamed: Vec<(DocumentId, String)> = Vec::new();
    for (id, bf) in files.iter_mut() {
        let abs = match &old {
            _ if bf.path.is_absolute() => bf.path.clone(),
            Some(old) => old.join(&bf.path),
            None => continue,
        };
        let rel = abs
            .strip_prefix(&new)
            .map_or_else(|_| abs.clone(), Path::to_path_buf);
        let rel = if rel.as_os_str().is_empty() {
            abs.clone()
        } else {
            rel
        };
        if rel != bf.path {
            bf.path = rel;
            renamed.push((*id, bf.path.display().to_string()));
        }
    }
    // Buffer names follow their files; only the focused buffer can be renamed in place.
    for (id, name) in renamed {
        if id == focused {
            ws.set_focused_buffer_name(name);
        } else {
            ws.set_buffer_name(id, name);
        }
    }
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cd_targets() {
        let prev = PathBuf::from("/tmp");
        assert_eq!(cd_target(Some("-"), Some(&prev)), Ok(prev.clone()));
        assert_eq!(cd_target(Some("-"), None), Err(CdError::NoPrevious));
        assert_eq!(cd_target(Some("sub"), None), Ok(PathBuf::from("sub")));
    }
}
