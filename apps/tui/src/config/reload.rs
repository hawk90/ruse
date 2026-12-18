//! Live reload: which keys changed, which may change in a running session, and the on-disk stamp
//! that tells when a layer file changed.

use std::path::PathBuf;

use super::{key_def, Config, ConfigPaths, SCHEMA};
use crate::persist::disk::{Look, Probe, Seen, State};

/// The keys whose effective value differs between `old` and `new` (set in one and not the other, or set
/// to another value), in schema order: what a reload applies.
#[must_use]
pub fn changed_keys(old: &Config, new: &Config) -> Vec<&'static str> {
    SCHEMA
        .iter()
        .map(|d| d.key)
        .filter(|k| old.get(k).map(|e| &e.value) != new.get(k).map(|e| &e.value))
        .collect()
}

/// Whether a reload may change `key` in a running session. A `security_locked` key (executables, trust,
/// forwarding) and `input.profile` (the key engine is built once) take effect at the next start: a file
/// edited behind a running session must not loosen its trust (`config-model.md` Open questions, leaning
/// restart-only).
#[must_use]
pub fn reloads_live(key: &str) -> bool {
    key != "input.profile" && key_def(key).is_some_and(|d| !d.locked)
}

/// What the layer files held on disk, to tell when one changed: for each of the machine, user and workspace
/// files, the `.ruse/` directory and the workspace's trust record, its content as
/// [`crate::persist::disk::Probe::Entry`] reads it (a link not followed), or nothing when it is absent.
/// Taken BEFORE the layers are read: a write after it is a change the next look finds, whether or not the
/// load saw it. A look compares stats first and reads only a file whose stat moved or is too recent to
/// vouch for its bytes ([`crate::persist::disk::Look::vouches_for`], #2542), so it is a few `lstat`s once
/// the files have settled.
#[derive(Clone, Debug, Default)]
pub struct Stamp(Vec<(Option<PathBuf>, Option<Seen>)>);

impl Stamp {
    #[must_use]
    pub fn of(paths: &ConfigPaths) -> Stamp {
        Stamp(
            layer_files(paths)
                .into_iter()
                .map(|p| {
                    let seen = p.as_deref().and_then(|p| Seen::now(p, Probe::Entry));
                    (p, seen)
                })
                .collect(),
        )
    }

    /// Whether a layer file (or the directory, or the trust record) changed since this stamp: written,
    /// created or removed. A look that finds it unchanged updates what the stamp saw.
    pub fn changed(&mut self, paths: &ConfigPaths) -> bool {
        let now = layer_files(paths);
        if now.len() != self.0.len() || now.iter().zip(&self.0).any(|(n, (p, _))| n != p) {
            return true;
        }
        self.0.iter_mut().any(|(p, seen)| match (p, seen) {
            (None, _) => false,
            (Some(p), None) => Look::of_entry(p).exists(),
            (Some(p), Some(seen)) => seen.check(p) != State::Same,
        })
    }
}

/// Read the config layers with [`super::load_mode`], and the [`Stamp`] of their files as they were BEFORE
/// the read: every load the session makes (the start, a reload, `:trust`) goes through here (#2542).
#[must_use]
pub fn stamp_and_load(paths: &ConfigPaths, safe: Option<super::SafeMode>) -> (Stamp, Config) {
    stamp_then(paths, || super::load_mode(paths, safe))
}

/// The stamp, then `read`. A stamp taken after the read would hold the bytes of a write that landed after
/// the read, and the next look would find nothing to reload.
pub(super) fn stamp_then<T>(paths: &ConfigPaths, read: impl FnOnce() -> T) -> (Stamp, T) {
    let stamp = Stamp::of(paths);
    (stamp, read())
}

/// The paths [`Stamp`] watches, in a fixed order.
fn layer_files(paths: &ConfigPaths) -> Vec<Option<PathBuf>> {
    let record = paths.workspace_root.as_ref().and_then(|root| {
        Some(crate::trust::TrustStore::new(paths.trust_dir.clone()?).record_path(root))
    });
    vec![
        paths.machine.clone(),
        paths.user.clone(),
        paths.workspace_file(),
        paths.workspace_root.as_ref().map(|r| r.join(".ruse")),
        record,
    ]
}
