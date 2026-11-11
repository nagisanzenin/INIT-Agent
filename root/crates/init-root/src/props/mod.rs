//! v0.6.0 lane E2 (PLAN-052 L2): property harnesses on the Root's trusted computing base (docs/foundations.md §5, §10).
//! Test builds with `test-fixtures` only (`ci/local.sh`'s "root test (test-fixtures)" step runs them once).
//!
//! - `ptr_sm`: proptest-state-machine models of INV-3, INV-4, INV-5, INV-10, INV-11 and INV-12 over the pointer core
//!   (`ptr.rs`) and the real Root operations (promote, rollback, panic, resume, upgrade, sealed audit, /undo groups);
//! - `fold`: INV-7, the differential test of the folds (pointers, level, quarantine, goal `met`) against Root evidence;
//! - `ladder`: INV-8's ladder properties (i) ℓ′ ≤ ℓ + 1, (ii) every demotion trigger demotes, (iii) ℓ ≤ the cap;
//! - `veto`: the control-link handler table and veto monotonicity (no sequence of messages un-vetoes);
//! - `decode`: bolero targets for the JSONL decoders (the lineage, kernel records, frames).
//!
//! Case counts are each harness's default times `INIT_PROPS_SCALE` (an integer, default 1): `INIT_PROPS_SCALE=50` is the
//! long run (build/status/lanes-060/E2.md gives the times). A failure is not persisted into the source tree; proptest
//! prints the minimal case and its seed.

#[cfg(test)]
mod decode;
#[cfg(test)]
mod fold;
#[cfg(test)]
mod ladder;
#[cfg(test)]
mod ptr_sm;
#[cfg(test)]
mod veto;

/// The scale for every harness: `INIT_PROPS_SCALE` (1 when unset or unreadable, at most 10,000).
pub fn scale() -> u32 {
    std::env::var("INIT_PROPS_SCALE").ok().and_then(|s| s.parse::<u32>().ok()).filter(|n| *n >= 1).unwrap_or(1).min(10_000)
}

/// A proptest configuration with `cases` × [`scale`] cases, no fork, and no failure file written next to the sources.
pub fn config(cases: u32) -> proptest::test_runner::Config {
    proptest::test_runner::Config { cases: cases.saturating_mul(scale()), failure_persistence: None, fork: false, timeout: 0,
        ..proptest::test_runner::Config::default() }
}

/// bolero iterations for a target: `n` × [`scale`].
pub fn iterations(n: usize) -> usize {
    n.saturating_mul(scale() as usize)
}
