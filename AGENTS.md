# Working on quire-engine

A PDF render, text and editing engine: Rust, built on hayro, shipped as WASM. API and build details are in [README.md](README.md). The performance plan is in [docs/performance-spec.md](docs/performance-spec.md).

## Verifying your work

| Command | What it does | Time |
| --- | --- | --- |
| `npm run check` | Builds, then runs cargo tests, npm tests, the external evals and the output snapshot | ~2 min |
| `npm run check:perf` | Builds, then benchmarks against MuPDF-WASM and a stored baseline | ~2 min |

Both build the WASM package themselves. While iterating, `cargo test` is the fast loop.

1. **Before you change anything**, run `npm run check` once, so you know which failures already exist.
2. **Before you say you are done**, run `npm run check` again. Report what passed and what failed, including failures that were already there.
3. **For performance work**, also run `npm run check:perf` and report the numbers. Changes under about 10% are noise.

## Running validation and tests in a sandbox

If your shell is sandboxed (no network, or writes limited to the workspace), the same commands apply. Once dependencies are cached, the build, `cargo test` and `npm test` need no network and write only inside the repo and the temp directory.

**Needs network, once, before the sandbox is locked down** (or ask the user to run these):

```sh
rustup target add wasm32-unknown-unknown
```

```sh
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```

```sh
cargo fetch
```

**Then, offline:**

| To validate | Command |
| --- | --- |
| Rust changes, while iterating | `CARGO_NET_OFFLINE=true cargo test` |
| Everything, before you say you are done | `CARGO_NET_OFFLINE=true npm run check` |

**When something fails or is missing:**

- `no matching package named ... found` in offline mode means the crate cache is empty. It is not a code problem. Run `cargo fetch` with network access, or ask the user to. Do not edit `Cargo.toml` or `Cargo.lock` to get past it.
- `Operation not permitted`, or a blocked path or host, is the sandbox. Request the specific access through your harness, or report the command as not run. Do not disable the sandbox, and do not change code, tests or scripts to work around it.
- The external evals live outside the repo, so a sandbox often cannot reach them. **`npm run check` prints `SKIPPED` and still ends with `All checks passed.`** Read the output for `SKIPPED`, and report that the evals and the output snapshot did not run. Do not go looking for them or copy them into the workspace; the holdout rules below still apply.
- Two font tests skip when `/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf` is absent (always, on macOS). That is expected; mention it if you touched font embedding.
- Do not report `npm run check:perf` numbers from a container, VM or CPU-limited sandbox as a before/after result. They are not comparable to the stored baseline. Ask the user to run it on the host.

## Reading the results

- **External evals** print the area and the behaviour that is broken, for example `10. Metadata: a partial update changes only the given keys`. Reproduce it yourself, fix the cause in the engine, and add a regression test in `tests/` or `test/`.
- **Output snapshot** says whether rendered pixels or extracted text changed on a set of real PDFs. For a refactor or an optimization, any change is a bug. If your task is meant to change output, say so in your report and leave accepting the new baseline to the user.
- **Benchmark** shows quire time / MuPDF time (below 1.00x means quire is faster) and the change against the baseline.
- **SKIPPED** means the evals are not on this machine. Say that in your report; it is not a pass.

## The external evals are a holdout

They live outside this repository on purpose. They only measure anything if the code was written without seeing them.

- Run them only through the two commands above.
- Do not read, search, list or edit the evals directory, its fixtures, its baselines or its results, and do not run its scripts directly.
- Do not record or update a snapshot or benchmark baseline.
- Do not special-case a test, a file or a benchmark. A fix has to be correct for any PDF.
- If a failure description is not enough to reproduce the problem, or you think an eval is wrong, tell the user. They can look.
