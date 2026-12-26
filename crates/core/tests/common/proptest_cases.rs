//! The one proptest config of the workspace's tests (#920, #2807): `n` cases, scaled by
//! `RUSE_PROPTEST_SCALE` for the scheduled deep tier (`fuzz.yml`), with the reject budget scaled alike so a
//! filtering test does not abort a long run. Shared by the core's unit tests (`crate::test_cases`), its
//! integration tests and the tui's (`#[path]`): std and proptest only, so the kernel may include it.

use proptest::prelude::ProptestConfig;

/// `n` proptest cases, times `RUSE_PROPTEST_SCALE`.
pub fn cases(n: u32) -> ProptestConfig {
    scaled(n, std::env::var("RUSE_PROPTEST_SCALE").ok().as_deref())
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
