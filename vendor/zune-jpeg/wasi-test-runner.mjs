// Runs a wasm32-wasip1 test binary under Node's WASI.
//
//   RUSTFLAGS="-C target-feature=+simd128" \
//   CARGO_TARGET_WASM32_WASIP1_RUNNER="node $PWD/vendor/zune-jpeg/wasi-test-runner.mjs" \
//   cargo test --release --target wasm32-wasip1 -p zune-jpeg
//
// The wasm kernels in src/*/wasm_simd.rs only exist on wasm32 with simd128; this is how their
// tests (which compare them to the scalar code) are run.
import { readFile } from "node:fs/promises";
import { WASI } from "node:wasi";

const [wasmPath, ...args] = process.argv.slice(2);
const wasi = new WASI({ version: "preview1", args: [wasmPath, ...args], env: process.env, returnOnExit: true });
const { instance } = await WebAssembly.instantiate(await readFile(wasmPath), wasi.getImportObject());
process.exit(wasi.start(instance));
