# Pull-request checks

The `ci` workflow runs its `pr-checks` job on pull requests to `main`.

## Runner and timeout

The `pr-checks` job runs on `ubuntu-24.04-arm` with `timeout-minutes: 45`.

## Dependency review

The `Dependency review` step runs `actions/dependency-review-action@v5.0.1` on
every pull request with `comment-summary-in-pr: never`. The job holds
`contents: read` and `pull-requests: read` permissions.

## Rust path filter

The `dorny/paths-filter@v4.0.3` step, id `changes`, sets the `rust` output that
gates the Rust steps. It uses `predicate-quantifier: 'some-with-excludes'`
against `crates/**`, `xtask/**`, `scripts/**`, `wiki/**`, `Cargo.toml`,
`Cargo.lock`, `rust-toolchain.toml`, `.cargo/**`, `.clippy.toml`,
`rustfmt.toml`, `deny.toml`, `mise.toml`, and `mise.lock`, with
`!crates/**/CHANGELOG.md` excluded.

## Rust-gated steps

When `steps.changes.outputs.rust` is `true`, the job frees disk space, sets up
Rust with `actions-rust-lang/setup-rust-toolchain@v2.0.2`, and runs
`jdx/mise-action@v5.6.2` to install `node`, `cargo-deny`, and `cargo-audit`.
The gated checks then run, in order:

- `Format`: `cargo fmt --all -- --check`
- `Clippy`: `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `Rustdoc`: `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked`
- `Placement parity`: `node --version && cargo xtask placement`
- `Test`: `cargo test --workspace --locked --no-fail-fast -- --skip concurrent_same_doc_mixed_mutations_stay_structured --skip graph_clusters_scale_growth_is_subquadratic`
- `Audit`: `cargo audit`
- `Deny`: `cargo deny check`
