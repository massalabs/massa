#!/usr/bin/env bash
# Runs locally what .github/workflows/ci.yml runs. Keep the two in step.
#   tools/check.sh quick   fmt + clippy (minutes)
#   tools/check.sh         everything below (long: full test suite)
# Not covered: typos, gas-costs-check, unit_tests (tools/setup_test.rs), macOS/Windows.
set -euo pipefail
cd "$(dirname "$0")/.."
FEATURES=execution-trace,dump-block
export RUSTFLAGS="--deny warnings" # as the CI does, for every command
run() { echo; echo "== $*"; "$@"; }

run cargo fmt --all --check
run cargo clippy --no-deps --all-targets
[ "${1:-}" = quick ] && { echo; echo "quick checks passed"; exit 0; }
run cargo check
run cargo xtask check_gas_cost_definitions
run cargo nextest run --retries 10 --profile ci --features=$FEATURES
run cargo test --doc --features=$FEATURES
run cargo doc --no-deps --document-private-items
echo; echo "all checks passed on $(git rev-parse --short HEAD)"
