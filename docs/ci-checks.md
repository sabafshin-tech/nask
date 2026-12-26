# Pull-request checks

The `ci` workflow runs its `pr-checks` job on pull requests to `main`. The job runs on `ubuntu-24.04-arm` with `timeout-minutes: 45`.

## Dependency review

The `Dependency review` step runs `actions/dependency-review-action` on every pull request, with `comment-summary-in-pr: never`.

## Rust checks

The `rust` paths filter matches `crates/**`, `xtask/**`, `scripts/**`, `wiki/**`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/**`, `.clippy.toml`, `rustfmt.toml`, `deny.toml`, `mise.toml`, and `mise.lock`; it excludes `crates/**/CHANGELOG.md`.

When a pull request touches a matching path, the job runs these checks:

- **Format**: `cargo fmt --all -- --check`
- **Clippy**: `cargo clippy --workspace --all-targets --locked -- -D warnings`
- **Rustdoc**: `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked`
- **Placement parity**: `node --version && cargo xtask placement`
- **Test**: `cargo test --workspace --locked --no-fail-fast -- --skip concurrent_same_doc_mixed_mutations_stay_structured --skip graph_clusters_scale_growth_is_subquadratic`
- **Audit**: `cargo audit`
- **Deny**: `cargo deny check`
