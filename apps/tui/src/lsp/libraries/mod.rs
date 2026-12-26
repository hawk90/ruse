//! Library locations per server kind (RFC-0045 R3, D-086 Q1): the dependency sources a goto opens (the
//! Cargo registry and git caches, rustup toolchains with the sysroot sources, GOMODCACHE, GOROOT). A file
//! under one of its own kind's locations goes to the kind's running server only: it is not walked, adds no
//! folder and never starts a server (the coordinator's sync).
//!
//! The locations come from ruse's own environment at startup, with each tool's defaults; no program is
//! run (no `cargo`, `rustup` or `go env`). Each is canonicalized once, and a file matches when its own
//! canonical path has one as a prefix, so neither `..` nor a symbolic link inside a location reaches a
//! file outside it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::trust::PlacedPath;

const RUST: &str = "rust-analyzer";
const GO: &str = "gopls";

/// The library locations, each with the server kind it belongs to.
#[derive(Debug, Clone, Default)]
pub(crate) struct Libraries {
    locations: Vec<(&'static str, PathBuf)>,
}

impl Libraries {
    /// The locations ruse's environment names, read now (once, at startup).
    pub(crate) fn from_env() -> Libraries {
        Libraries::from_vars(|k| std::env::var_os(k))
    }

    /// The locations the environment `var` names (R3's table):
    /// - rust-analyzer: `$CARGO_HOME/registry` and `$CARGO_HOME/git` (`CARGO_HOME` default `~/.cargo`),
    ///   `$RUSTUP_HOME/toolchains` (`RUSTUP_HOME` default `~/.rustup`);
    /// - gopls: `$GOMODCACHE` (default `$GOPATH/pkg/mod` with `GOPATH`'s first entry, `GOPATH` default
    ///   `~/go`), and `$GOROOT` when it is set.
    ///
    /// An empty variable counts as unset. A relative value, or a location that does not exist or cannot be
    /// resolved, is no location.
    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Libraries {
        let set = |k: &str| var(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = set("HOME");
        let under_home = |rel: &str| home.as_ref().map(|h| h.join(rel));
        let mut raw: Vec<(&'static str, PathBuf)> = Vec::new();
        if let Some(cargo) = set("CARGO_HOME").or_else(|| under_home(".cargo")) {
            raw.push((RUST, cargo.join("registry")));
            raw.push((RUST, cargo.join("git")));
        }
        if let Some(rustup) = set("RUSTUP_HOME").or_else(|| under_home(".rustup")) {
            raw.push((RUST, rustup.join("toolchains")));
        }
        let gopath = match var("GOPATH").filter(|v| !v.is_empty()) {
            Some(list) => std::env::split_paths(&list)
                .next()
                .filter(|p| !p.as_os_str().is_empty()),
            None => under_home("go"),
        };
        if let Some(cache) = set("GOMODCACHE").or_else(|| gopath.map(|g| g.join("pkg").join("mod")))
        {
            raw.push((GO, cache));
        }
        if let Some(root) = set("GOROOT") {
            raw.push((GO, root));
        }
        let locations = raw
            .into_iter()
            .filter(|(_, p)| p.is_absolute())
            .filter_map(|(k, p)| Some((k, std::fs::canonicalize(p).ok()?)))
            .collect();
        Libraries { locations }
    }

    /// Without the locations that hold `dir` or equal it (`dir` is canonicalized here; one that cannot be
    /// resolved drops nothing): the working directory and each trusted root are the user's projects, so
    /// they are never treated as a dependency (a Go contributor working in `$GOROOT/src`, a `GOROOT=/`, a
    /// trusted project inside a cache), and their files keep the trusted-root rule. This only narrows R3's
    /// set.
    pub(crate) fn without_holding(mut self, dir: &Path) -> Libraries {
        if let Ok(dir) = std::fs::canonicalize(dir) {
            self.locations.retain(|(_, loc)| !dir.starts_with(loc));
        }
        self
    }

    /// No locations: the routing is off (every test's coordinator unless it injects some).
    #[cfg(test)]
    pub(crate) fn none() -> Libraries {
        Libraries::default()
    }

    /// Whether the file at `path` lies under one of server kind `kind`'s locations, by its canonical path
    /// (a file that cannot be resolved, a dangling link included, matches nothing).
    pub(crate) fn holds(&self, kind: &str, path: &Path) -> bool {
        if !self.locations.iter().any(|(k, _)| *k == kind) {
            return false;
        }
        let Ok(file) = std::fs::canonicalize(path) else {
            return false;
        };
        self.locations
            .iter()
            .any(|(k, loc)| *k == kind && file.starts_with(loc))
    }

    /// The protected set for the user's `projects` (the working directory and the trusted roots): every
    /// location of any kind, minus the subtrees of the projects that lie inside one. Unlike the routing
    /// set ([`Libraries::without_holding`]), a location is never dropped whole, so a trusted `~` with the
    /// working directory in one registry crate leaves every other crate protected.
    pub(crate) fn protected<'a>(&self, projects: impl IntoIterator<Item = &'a Path>) -> Protected {
        let locations: Vec<PathBuf> = self.locations.iter().map(|(_, l)| l.clone()).collect();
        let carved = projects
            .into_iter()
            .filter(|p| p.is_absolute())
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .filter(|p| locations.iter().any(|l| p.starts_with(l)))
            .collect();
        Protected { locations, carved }
    }

    /// The locations, as `(kind, canonical path)`.
    #[cfg(test)]
    pub(crate) fn locations(&self) -> &[(&'static str, PathBuf)] {
        &self.locations
    }
}

/// The library locations no server starts in and no server edit touches (RFC-0045 R3): every location
/// of the environment, canonical, minus the user's projects that lie inside one (`carved`). It is on
/// under the kill-switch too: it only refuses.
#[derive(Debug, Clone, Default)]
pub(crate) struct Protected {
    locations: Vec<PathBuf>,
    carved: Vec<PathBuf>,
}

impl Protected {
    /// A protected set of the given canonical `locations`, none carved out (a planner test's faked tree).
    #[cfg(test)]
    pub(crate) fn of(locations: Vec<PathBuf>) -> Protected {
        Protected {
            locations,
            carved: Vec::new(),
        }
    }

    /// Whether the file at `path` on the local file system is protected ([`Protected::holds_placed`]),
    /// placed by [`PlacedPath::local`]: a file not created yet, even under directories not created yet, by
    /// its nearest existing ancestor (RFC-0048 R3.4). A path that cannot be placed (`..` under a missing
    /// directory) is protected while any location exists: the check fails closed.
    pub(crate) fn holds(&self, path: &Path) -> bool {
        self.holds_with(path, &|p| std::fs::canonicalize(p).ok())
    }

    /// [`Protected::holds`] with `path` placed through `canon` ([`PlacedPath::resolve`]), as a probe a
    /// remote agent can run (#2418).
    pub(crate) fn holds_with(&self, path: &Path, canon: &dyn Fn(&Path) -> Option<PathBuf>) -> bool {
        if self.locations.is_empty() {
            return false;
        }
        PlacedPath::resolve(path, canon).map_or(true, |p| self.holds_placed(&p))
    }

    /// Whether the location `file` lies under a location and under none of the carved-out projects.
    pub(crate) fn holds_placed(&self, file: &PlacedPath) -> bool {
        let f = file.as_path();
        self.locations.iter().any(|l| f.starts_with(l))
            && !self.carved.iter().any(|c| f.starts_with(c))
    }

    /// Whether a location lies at or under `dir`, so that moving or removing `dir` would move or remove it
    /// (RFC-0048 R3: a directory delete is declined when any entry under it is protected).
    pub(crate) fn under(&self, dir: &PlacedPath) -> bool {
        self.locations.iter().any(|l| l.starts_with(dir.as_path()))
    }
}

#[cfg(test)]
mod tests;
