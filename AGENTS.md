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
