// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Dev-profile diagnosability probes: these tests prove the toolchain
//! profile ships with `debug-assertions` enabled (so `debug_assert!`
//! invariants in production code actually run under `cargo test`) and that
//! panics carry `file:line` frames.
//!
//! Guard: with `[profile.dev] debug-assertions = false`,
//! `debug_assert_fires_under_cargo_test` fails loudly — the suite would
//! otherwise silently compile out its own assertions.

use std::panic::catch_unwind;

/// A `debug_assert!` failure must actually panic under `cargo test`. With
/// `debug-assertions = false` in `[profile.dev]` the assertion is compiled
/// out and the closure returns `Ok` instead of `Err` — the probe then fails.
#[test]
fn debug_assert_fires_under_cargo_test() {
    let result = catch_unwind(|| {
        debug_assert!(false, "probe: debug assertions must be enabled");
    });
    assert!(
        result.is_err(),
        "debug_assert! did not fire — [profile.dev] debug-assertions is off (NASK-dd65)"
    );
}

/// Set `[profile.dev] debug = "line-tables-only"` so a panic backtrace has
/// usable `file:line` frames. This probe asserts backtrace capture is
/// available and that the current binary has line/debug info (address-only
/// backtraces would yield no source-path frames).
#[test]
fn panic_backtrace_has_source_frames() {
    // A captured backtrace that resolves to at least one source path proves
    // line-tables/debuginfo are present (not stripped, not `debug = false`).
    let backtrace = std::backtrace::Backtrace::force_capture();
    let rendered = format!("{backtrace}");
    assert!(
        rendered.contains("profile_diagnostics_test.rs") || rendered.contains("crates/"),
        "backtrace must carry source paths (NASK-dd65): got:\n{rendered}"
    );
}
