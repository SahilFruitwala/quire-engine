#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

BINDGEN_VERSION="0.2.130"
if ! wasm-bindgen --version 2>/dev/null | grep -q "$BINDGEN_VERSION"; then
  echo "wasm-bindgen $BINDGEN_VERSION is required on PATH" >&2
  exit 1
fi

if ! command -v wasm-opt >/dev/null 2>&1; then
  echo "wasm-opt (binaryen) is required on PATH for a release build" >&2
  exit 1
fi

CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" \
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+simd128" \
  cargo build --profile wasm-release --target wasm32-unknown-unknown

rm -rf pkg
wasm-bindgen --target web --out-dir pkg --out-name quire_engine \
  target/wasm32-unknown-unknown/wasm-release/quire_engine.wasm

wasm-opt -O3 --enable-simd --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals \
  pkg/quire_engine_bg.wasm -o pkg/quire_engine_bg.wasm

cp js/*.js js/*.d.ts pkg/
ls -lh pkg/quire_engine_bg.wasm
