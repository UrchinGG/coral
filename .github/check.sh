#!/usr/bin/env bash
# Runs the checks CI runs on a pull request, for what changed since <base> (default origin/master),
# uncommitted work included.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
base=$(git merge-base "${1:-origin/master}" HEAD)

while IFS='=' read -r key value; do
  declare "$key=$value"
done < <(python3 .github/affected.py "$base")

python3 .github/policy.py "$base"

if [ "$rust" = true ]; then
  cargo_packages=$(printf -- '-p %s ' $packages)
  cargo fmt --all -- --check
  cargo clippy --all-targets $cargo_packages
  if [[ " $packages " == *" coral-admin "* ]]; then
    (cd web && npm ci && npm run build:admin)
  fi
  cargo test $cargo_packages
fi

if [ "$replay" = true ]; then
  (
    cd replay
    cargo fmt --all -- --check
    cargo clippy --workspace --exclude xtask --exclude replay-recorder --target wasm32-unknown-unknown
    cargo clippy -p xtask -p replay-recorder --all-targets
    cargo test -p replay-recorder -p replay-sim
  )
fi

if [ "$web" = true ]; then
  (cd web && npm ci && npm run check)
fi

echo "All checks passed."
