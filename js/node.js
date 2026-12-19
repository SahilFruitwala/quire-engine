import { readFileSync } from "node:fs";
import { initSync } from "./quire_engine.js";
import { EngineDocument, QuireEngineError, createBlank, fromImages, merge, open, _markInitialized } from "./index.js";

const wasmBytes = readFileSync(new URL("./quire_engine_bg.wasm", import.meta.url));
initSync({ module: wasmBytes });
_markInitialized();

/** No-op in Node (module initializes synchronously on import). */
export async function init() {}

export { EngineDocument, QuireEngineError, createBlank, fromImages, merge, open };
