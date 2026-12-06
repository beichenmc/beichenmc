# Performance Benchmarks

Every published benchmark in this directory is reproducible directly from this MIT repository (plus official vanilla/Purpur jars when comparing against a JVM reference server), with zero proprietary plugins or private worlds.

## Reports

- **[`v0.2.0-benchmarks.md`](v0.2.0-benchmarks.md)** — Post-refactor `v0.2.0-mc26.3` benchmark suite (2026-12-06):
  1. Apples-to-apples tuned **Purpur 26.3 vs. BeichenMC `v0.2.0`** ABBA shootout (`idle`, `walk50`, `pvp30`, `night50`)
  2. **`night50` 1t vs. 4t vs. 8t** Stage 3 Tier-2 parallel entity/mob engine scaling (`95.60%` parallelized / `4.40%` `serial_residual_ratio()`)
  3. **80-bot `on-tick-batch` vs. legacy per-event** WASM boundary batching (microbench + live `/profiler` breakdown)
  4. **Wave 1–4 SIMD worldgen & pregen throughput** (`beichen-pregen`, in-server `/pregen`, `vanilla-aot`, climate RTree)
  5. **Stage 2.5 incremental rebuild speedup** (`v0.1.1` → `v0.1.2` → `v0.2.0`) & binary footprint
- Raw JSON datasets and `/profiler` excerpts live in [`data/v0.2.0/`](data/v0.2.0/).
