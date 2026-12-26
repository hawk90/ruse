//! The one proptest config of the workspace's tests (#920, #2807): `n` cases, scaled by
//! `RUSE_PROPTEST_SCALE` for the scheduled deep tier (`fuzz.yml`), with the reject budget scaled alike so a
//! filtering test does not abort a long run. Shared by the core's unit tests (`crate::test_cases`), its
//! integration tests and the tui's (`#[path]`): std and proptest only, so the kernel may include it.
//! Integration tests take [`beside`], unit tests [`cases`] (RFC-0054 R3.4, #2821).

use proptest::prelude::ProptestConfig;
use proptest::test_runner::FileFailurePersistence;

/// `n` proptest cases, times `RUSE_PROPTEST_SCALE`.
pub fn cases(n: u32) -> ProptestConfig {
    scaled(n, std::env::var("RUSE_PROPTEST_SCALE").ok().as_deref())
}

/// [`cases`], its failing seeds kept beside the test file (`<test>.proptest-regressions`), wherever the
/// file sits: proptest's default walks up to a `main.rs`, which an area binary's `tests/<area>/main.rs` is,
/// and would pool every file's seeds under `tests/proptest-regressions/` (RFC-0054 R3.4, #2821).
pub fn beside(n: u32) -> ProptestConfig {
    ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..cases(n)
    }
}

/// `n` cases and the default reject budget, times `scale` (unset, unparsable or 0: 1).
pub fn scaled(n: u32, scale: Option<&str>) -> ProptestConfig {
    let scale = scale
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let base = ProptestConfig::default();
    ProptestConfig {
        cases: n.saturating_mul(scale),
        max_global_rejects: base.max_global_rejects.saturating_mul(scale),
        ..base
    }
}
