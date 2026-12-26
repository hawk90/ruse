//! Where the config layers and the trust records live, and how a message shows a layer's path.

use std::path::{Path, PathBuf};

/// Where the layers and the trust records live.
#[derive(Clone, Debug, Default)]
pub struct ConfigPaths {
    pub machine: Option<PathBuf>,
    pub user: Option<PathBuf>,
    /// The workspace root (the working directory); its layer is `<root>/.ruse/config.toml`.
    pub workspace_root: Option<PathBuf>,
    /// The user-side trust record directory (`${XDG_STATE_HOME:-~/.local/state}/ruse/trust`).
    pub trust_dir: Option<PathBuf>,
}

impl ConfigPaths {
    /// The paths for a session started in `cwd`, from the environment: `XDG_CONFIG_HOME` / `HOME` for
    /// the user layer, `XDG_STATE_HOME` / `HOME` for the trust records. There is no environment override
    /// of the machine layer: it is the administrator's, and pins keys above the user.
    #[must_use]
    pub fn from_env(cwd: &Path) -> ConfigPaths {
        let var = |n: &str| {
            std::env::var_os(n)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME");
        let config_home =
            var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        ConfigPaths {
            machine: Some(PathBuf::from("/etc/ruse/config.toml")),
            user: config_home.map(|c| c.join("ruse").join("config.toml")),
            workspace_root: Some(cwd.to_path_buf()),
            trust_dir: crate::config::trust::trust_dir(),
        }
    }

    /// The workspace layer's file.
    #[must_use]
    pub fn workspace_file(&self) -> Option<PathBuf> {
        self.workspace_root
            .as_ref()
            .map(|r| r.join(".ruse").join("config.toml"))
    }
}

/// `path` as a message shows it: relative to the working directory when inside it (`.ruse/config.toml`),
/// else with the home directory as `~`, else absolute.
#[must_use]
pub fn short_path(path: &Path) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    shown(path, std::env::current_dir().ok().as_deref(), &home)
}

/// [`short_path`] in the working directory `cwd` with the home directory `home`. The `~` is the one `~`
/// abbreviation ([`crate::input::home_relative_to`], #2539): it needs a whole component, and a home of `/`
/// abbreviates no other name.
fn shown(path: &Path, cwd: Option<&Path>, home: &str) -> String {
    if let Some(rel) = cwd.and_then(|cwd| path.strip_prefix(cwd).ok()) {
        return rel.display().to_string();
    }
    let abs = path.display().to_string();
    crate::input::home_relative_to(&abs, home).unwrap_or(abs)
}

#[cfg(test)]
mod tests {
    use super::shown;
    use std::path::Path;

    /// #2539: a config file outside the working directory is shown with the home directory as `~`, by the
    /// rule `:~` and Emacs's `abbreviate-file-name` use (Emacs 31.1 with `HOME=/`: `/etc/x` stays).
    #[test]
    fn a_config_path_is_shown_by_the_one_tilde_rule() {
        let f = Path::new("/h/u/.config/ruse/config.toml");
        let cwd = Some(Path::new("/w"));
        assert_eq!(shown(f, cwd, "/h/u"), "~/.config/ruse/config.toml");
        assert_eq!(shown(f, cwd, "/h/u/"), "~/.config/ruse/config.toml");
        assert_eq!(
            shown(f, Some(Path::new("/h/u")), "/h/u"),
            ".config/ruse/config.toml"
        );
        assert_eq!(
            shown(Path::new("/etc/ruse/config.toml"), cwd, "/"),
            "/etc/ruse/config.toml"
        );
        assert_eq!(
            shown(Path::new("/h/uv/c.toml"), cwd, "/h/u"),
            "/h/uv/c.toml"
        );
        assert_eq!(shown(f, None, ""), "/h/u/.config/ruse/config.toml");
    }
}
