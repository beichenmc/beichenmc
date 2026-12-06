# BeichenMC 3-Tier ISA Release Matrix & Shared PGO Pipeline

BeichenMC ships a compact **3-tier binary matrix** with a single POSIX auto-selector launcher (`beichenmc-launch.sh`) and a repeatable **shared PGO pipeline** (`build-tiers.sh` + `pgo-train.py`).

## Fleet Tier Mapping

| Tier Binary | Target Triple & CPU | Covered Hardware | Worldgen SIMD Path |
|---|---|---|---|
| `beichenmc-x86_64-v4` | `x86_64-unknown-linux-gnu` (`-C target-cpu=x86-64-v4`) | AMD Zen 4/5 (Ryzen 9 7900 / 9900X / 9950X3D, EPYC Genoa/Turin on GCP C3D/C4D), Intel Ice Lake / Sapphire / Granite Rapids (GCP C3/C4) | Bit-exact non-FMA **AVX-512** (512-bit 2-Y Perlin, 12-anchor masked aquifer, 512-bit biome R-tree, AOT noise) |
| `beichenmc-x86_64-v3` | `x86_64-unknown-linux-gnu` (`-C target-cpu=x86-64-v3`) | AMD Zen 3 (Ryzen 9 5900XT, EPYC Milan on GCP N2D/C2D), Intel Haswell-Raptor Lake, and downclocking AVX-512 Xeons (Skylake-X, Cascade Lake) | Bit-exact non-FMA **AVX2** + BMI2 + MOVBE |
| `beichenmc-aarch64` | `aarch64-unknown-linux-gnu` (`-C target-cpu=neoverse-n1`) | Ampere Altra A1 (OCI/GCP Tau T2A), Neoverse V2 (GCP Axion C4A), AWS Graviton 2/3/4 | Bit-exact non-FMA **ARM64 NEON** (`vqtbl1_s8` + explicit `vmulq`/`vaddq`) + LSE hardware atomics |

### Why Skylake-X & Cascade Lake Stay on `x86_64-v3`

Both `beichenmc-launch.sh` and `mc_worldgen::has_fast_avx512()` require `avx512f + avx512vl + avx512bw + avx512dq + avx512_vnni + avx512_vbmi2`. Early Intel AVX-512 Xeons (Skylake-X, Cascade Lake) lack `avx512_vbmi2` and suffer aggressive core-wide frequency downclocking on 512-bit instructions; keeping them on `x86_64-v3` avoids regressions while routing Zen 4/5 and Ice Lake/Sapphire Rapids+ directly to `x86_64-v4`.

## Usage

### 1. Building Release Tiers Locally (with Shared PGO)

```bash
# On x86_64 (builds both x86_64-v3 and x86_64-v4 with a single shared PGO training pass):
OUT_DIR=/path/to/out bash deploy/release/build-tiers.sh

# Include offline beichen-pregen tier binaries:
BUILD_PREGEN=1 OUT_DIR=/path/to/out bash deploy/release/build-tiers.sh

# Include aarch64 cross-build (requires `gcc-aarch64-linux-gnu` + `rustup target add aarch64-unknown-linux-gnu`):
TIERS="x86_64-v3 x86_64-v4 aarch64" OUT_DIR=/path/to/out bash deploy/release/build-tiers.sh

# Build natively on an ARM64 host (e.g. Ampere Altra / Graviton):
TIERS="aarch64" OUT_DIR=/path/to/out bash deploy/release/build-tiers.sh
```

Notes:
- **Runtime-only WASM (Cranelift-free):** `build-tiers.sh` defaults to `--no-default-features --features wasm-plugins,tls,mimalloc`, matching `cargo xtask dist` so shipped tier binaries execute precompiled `.cwasm` plugins without embedding Cranelift.
- **Target-scoped flags:** `build-tiers.sh` always passes `--target <triple>` with `CARGO_TARGET_<TRIPLE>_RUSTFLAGS`, so host `build.rs` scripts and proc-macros stay compiled for the build host while target binaries target `x86-64-v4` or `neoverse-n1` (no `SIGILL` when compiling `v4` on a Zen 3 host).
- **Frame pointers & `.debug` sidecars:** Every tier keeps `-C force-frame-pointers=yes`, detaches DWARF into `<bin>.debug` (`objcopy --only-keep-debug` + `--add-gnu-debuglink` when `objcopy` is installed), and strips only debug sections (`strip --strip-debug`) so `/profiler` and `addr2line` keep full symbol resolution.
- **1:1 Vanilla Parity (Zero FMA Contraction):** Rust maps `*` and `+` to strict IEEE-754 operations without `-ffp-contract=fast`, and all AVX2 / AVX-512 / NEON worldgen kernels explicitly avoid FMA intrinsics. Worldgen output is bit-for-bit identical across `portable`, `x86_64-v3`, `x86_64-v4`, `aarch64`, and PGO builds.

### 2. Deploying with `beichenmc-launch.sh`

Ship `beichenmc-launch.sh` alongside the tier binaries in the server directory and point Pterodactyl / systemd / Docker at it:

```sh
./beichenmc-launch.sh server.toml
```

- Preserves **PID 1** via `exec` (clean SIGTERM/SIGINT graceful shutdown).
- Falls back gracefully (`x86_64-v4` -> `x86_64-v3` -> `beichenmc`).
- Override detection if needed with `BEICHEN_TIER=x86_64-v3` or inspect selection with `./beichenmc-launch.sh --detect-only`.

### 3. Testing the Launcher

```bash
bash deploy/release/test-launcher.sh
```
