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

    /// Without the locations that hold `dir` (canonical) or equal it: the working directory is the user's
    /// project, so it is never treated as a dependency (a Go contributor working in `$GOROOT/src`, a
    /// `GOROOT=/`), and its files keep the trusted-root rule. This only narrows R3's set.
    pub(crate) fn without_holding(mut self, dir: &Path) -> Libraries {
        self.locations.retain(|(_, loc)| !dir.starts_with(loc));
        self
    }

    /// No locations: the routing is off (a test's coordinator).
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

    /// The locations, as `(kind, canonical path)`.
    #[cfg(test)]
    pub(crate) fn locations(&self) -> &[(&'static str, PathBuf)] {
        &self.locations
    }
}

#[cfg(test)]
mod tests;
