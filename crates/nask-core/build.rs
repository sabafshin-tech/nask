// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Derive the pinned `rumdl` library version at build time.
//!
//! The served lint catalogue stamps its provenance from this value, so
//! the version can never be hand-typed into prose and drift from the
//! pin the binary actually links. The workspace `Cargo.lock` is the
//! resolution record; parse the `rumdl` package entry from it.

use std::path::PathBuf;

fn main() {
    let Some(manifest) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        panic!("CARGO_MANIFEST_DIR is set for build scripts");
    };
    let manifest = PathBuf::from(manifest);
    let lock_path = manifest.join("..").join("..").join("Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock_path.display());
    let lock = std::fs::read_to_string(&lock_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", lock_path.display()));
    let version = rumdl_version(&lock);
    println!("cargo:rustc-env=NASK_RUMDL_VERSION={version}");
}

/// The `rumdl` version from a `Cargo.lock` text.
fn rumdl_version(lock: &str) -> String {
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line.trim() != "name = \"rumdl\"" {
            continue;
        }
        for next in lines.by_ref().take(8) {
            let next = next.trim();
            if let Some(rest) = next.strip_prefix("version = ") {
                return rest.trim().trim_matches('"').to_string();
            }
            if next == "[[package]]" {
                break;
            }
        }
    }
    panic!("Cargo.lock carries no `rumdl` package entry — the pin and the lock must move together");
}
