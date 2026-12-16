#!/usr/bin/env bash
# Build quire-engine and verify it. Usage:
#   scripts/check.sh         cargo tests, npm tests, external evals, output snapshot
#   scripts/check.sh perf    benchmark against MuPDF-WASM and the stored baseline
# The external evals are private: only their summary output is printed, by design.
set -uo pipefail
cd "$(dirname "$0")/.."

export QUIRE_ENGINE_DIR="$PWD"
evals="${QUIRE_EVALS_DIR:-../quire-engine-evals}"
mode="${1:-all}"
failed=()

step() {
  local name="$1"; shift
  printf '\n==> %s\n' "$name"
  "$@" || failed+=("$name")
}

case "$mode" in all|perf) ;; *) echo "usage: scripts/check.sh [perf]" >&2; exit 2 ;; esac

printf '==> build\n'
npm run --silent build:wasm || { echo "build failed; nothing else was run" >&2; exit 1; }

if [[ "$mode" == all ]]; then
  step "cargo test" cargo test --quiet
  step "npm test" npm test --silent
fi

if [[ ! -d "$evals" ]]; then
  printf '\nExternal evals are not available on this machine (set QUIRE_EVALS_DIR). SKIPPED.\n'
  [[ "$mode" == perf ]] && exit 1
elif [[ "$mode" == perf ]]; then
  step "benchmark" node "$evals/bench/bench.mjs" --summary --compare "${QUIRE_BENCH_BASELINE:-baseline-ef5f26d}"
else
  step "external evals" node "$evals/run.mjs" --full --summary
  step "output snapshot" node "$evals/snapshot.mjs" check --summary
fi

if ((${#failed[@]})); then
  printf '\nFAILED: %s\n' "$(IFS=,; echo "${failed[*]}")"
  exit 1
fi
printf '\nAll checks passed.\n'
