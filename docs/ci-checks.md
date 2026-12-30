# Pull-request checks

The `ci.yml` workflow runs the `pr-checks` job on every pull request targeting `main`. The job runs on `ubuntu-24.04-arm` with a 45-minute timeout (`timeout-minutes: 45`).

## Dependency review

`actions/dependency-review-action` runs on every pull request, before path filtering, with `comment-summary-in-pr: never`.

## Rust checks

A `dorny/paths-filter` step decides whether the change touches Rust paths. The `rust` filter matches `crates/**`, `xtask/**`, `scripts/**`, `wiki/**`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/**`, `.clippy.toml`, `rustfmt.toml`, `deny.toml`, `mise.toml`, and `mise.lock`, excluding `crates/**/CHANGELOG.md`. When the filter matches, the following steps run in order:

1. Free disk space on the runner.
2. Set up the Rust toolchain with `actions-rust-lang/setup-rust-toolchain`.
3. Install the project tools with `jdx/mise-action`: `node`, `cargo-deny`, and `cargo-audit`.
4. Format: `cargo fmt --all -- --check`.
5. Clippy: `cargo clippy --workspace --all-targets --locked -- -D warnings`.
6. Rustdoc: `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked`.
7. Placement parity: `node --version && cargo xtask placement`.
8. Tests: `cargo test --workspace --locked --no-fail-fast`, skipping `concurrent_same_doc_mixed_mutations_stay_structured` and `graph_clusters_scale_growth_is_subquadratic`.
9. Audit: `cargo audit`.
10. Deny: `cargo deny check`.

When the change touches no Rust path, the Rust steps are skipped.
