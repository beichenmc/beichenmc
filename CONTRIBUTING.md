# Contributing to BeichenMC

**Issues are the best way to help.** Bug reports, crash logs, differences from vanilla and ideas are all welcome in the [issue tracker](https://github.com/beichenmc/beichenmc/issues).

We don't take pull requests from outside right now. The project moves fast, and we have to be careful about where Minecraft-related code comes from. If you've fixed something, open an issue and describe the problem and how you solved it. We'll credit you if we use it.

Please describe Minecraft's behavior from playing or testing it. Don't paste decompiled Minecraft code or attach Mojang files.

It's [MIT](LICENSE), so forks are welcome. The rest of this guide is for collaborators and for anyone building their own fork. Everything in this repository is pure Blood (`0.0.28`).

---

## 1. Environment Setup

Install the pinned Blood `0.0.28` toolchain (pre-alpha):

Linux prerequisites: glibc 2.27+, Clang 16+, and a Haswell/Zen or newer CPU (set `BLOOD_CPU=generic` for older/mixed CPUs).

```bash
curl -fsSL https://github.com/anomalyco/blood/raw/v0.0.28/tools/install/install.sh -o /tmp/blood-install.sh
echo "29e42b571c5a519500dd65a94a285d20ade25f9a953f78c935f139309b526251  /tmp/blood-install.sh" | sha256sum -c -
sh /tmp/blood-install.sh --version 0.0.28
rm -f /tmp/blood-install.sh
blood --version
```

Use an isolated `BLOOD_DB` directory if running multiple worktrees or checks in parallel:

```bash
export BLOOD_DB=/tmp/blood-db-dev
```

---

## 2. Required Verification Checks

Collaborators run all of these checks locally before opening a pull request:

```bash
blood pkg fetch
blood check --all-errors
./tools/check-arch.sh
./tools/check-eula.sh
python3 tools/pre_public_audit.py --repo .
blood test --all-reaching --skip-tag vanilla
```

What each gate enforces:
- **`blood check --all-errors`** — type checking, effect checking, and capability checking across the 86-package workspace (`48` under `pkg/`, `30` under `plugins/`, `8` under `apps/`).
- **`./tools/check-arch.sh`** — Tier 0–5 acyclic DAG, `caps: []` on every `plugins/*/package.blood`, `<= 3,000` LOC cap (no growing ratcheted legacy files, no new monoliths), zero-warning `blood lint` on `pkg/xb_server`, `pkg/xb_net`, `pkg/xb_ossl`, `pkg/xb_proxy_addons`, `pkg/xb_via`, `pkg/xb_proxy_core`, and `apps/xbeichen_proxy`, and FFI, leaf, and Java-only proxy contract checks.
- **`./tools/check-eula.sh`** — MIT `LICENSE`, zero Mojang assets, noreply git authors, and zero forbidden internal strings.
- **`python3 tools/pre_public_audit.py --repo .`** — full open-source hygiene audit across tracked files, docs, and remotes.
- **`blood test --all-reaching`** — full workspace tests. The `vanilla` tag requires locally extracted `vanilla-data/` (see the README). Source-only CI excludes those tests. Some additional comparisons use local oracle JSON under `tests/fixtures/` when available.

If you change wire behavior, combat, worldgen, or performance-sensitive paths, also run the relevant `tools/*_e2e.py --self-test` or full parity/benchmark script (`tools/perf_v2_bench.py`) and report exact before/after numbers.

---

## 3. Architecture & Coding Rules

- **Respect the Tier DAG (`tools/check-arch.sh`):** Lower tiers must never depend on higher tiers; same-tier edges must remain acyclic.
- **Keep plugins capability-free:** Every package under `plugins/` must declare `caps: []` and depend only on `xb_api` (and pure `caps: []` math/helpers) with `caps: []`.
- **Keep modules focused (`<= 3,000` LOC):** Split new subsystems into domain modules rather than expanding large files.
- **Preserve line endings:** Use Unix LF (`\n`) line endings in all source, shell, workflow, and documentation files.
- **Performance hygiene:** Avoid uncached `O(players^2)` per-tick scans, diff before sending packets, and preserve `@budget(max_heap_allocs: 0)` annotations on hot paths.

---

## 4. Licensing, Clean-Room & EULA Rules

- **MIT only:** Contributions to `xbeichen` are licensed under the MIT License. Keep GPLv3 code strictly out of this repo — JVM/Paper bridge contributions belong in the separate [`beichen-paper-bridge`](https://github.com/beichenmc/beichen-paper-bridge) repository.
- **Zero Mojang assets:** Never commit `vanilla-data/`, `.jar`, `.class`, `.nbt`, `.mca`, `en_us.json`, or accepted `eula.txt`. See [docs/EULA_COMPLIANCE.md](docs/EULA_COMPLIANCE.md).
- **Clean-room implementations:** Implement features independently from public protocol/format specifications and black-box behavioral tests. Do not copy proprietary or GPLv3 code/assets or cite proprietary source files.
- **No personal PII in commits:** Configure a noreply Git email address (e.g., `git config user.email "<id>+<handle>@users.noreply.github.com"`) before committing.
- **No secrets or internal infrastructure references:** Never commit tokens, passwords, private keys, or internal hostnames.
