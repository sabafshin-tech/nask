# Pull-request checks

The `ci` workflow runs its `pr-checks` job on pull requests to `main`.

## Runner and timeout

The `pr-checks` job runs on `ubuntu-24.04-arm` with `timeout-minutes: 45`.
