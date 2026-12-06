# Third-Party Notices

This file documents third-party derived code attributions, key Rust crate
dependencies, and protocol/ecosystem interoperability notices for the unified
**BeichenMC** repository (`beichenmc`, `beichenmc-proxy`, `beichen-geyser`, and
`beichen-plugin-compile`), which is itself licensed under the
[MIT License](LICENSE).

---

## 1. Third-Party Derived Code

### Horizon `anvil_dump.py`

`tools/save_diff/anvil_dump.py` is a port of `tools/anvil_dump.py` from
[horizon-rust/horizon](https://github.com/horizon-rust/horizon) (formerly `ludovic111/horizon`; MIT,
Minecraft: Java Edition rewritten in Rust), used by `tools/save_diff.py` to turn a world's NBT files and Anvil
region chunks into comparable text.

**What changed in the port.** The original is a single script that reads NBT and
prints JSON:

- the `read_tag` / `read_named` / `read_dat` / `region_chunks` readers are kept
  as-is (same tag ids, same big-endian layout, same gzip/zlib codecs on the
  `region/`, `entities/` and `poi/` `.mca` files);
- `plain()` / `select()` / `main()` are kept for the CLI
  (`anvil_dump.py FILE.dat [PATH…]`, `anvil_dump.py r.0.0.mca [CX CZ] [PATH…]`),
  including `--full` and `--typed`;
- added: `dump_value()` / `load_region_all()` / `iter_dat_files()` /
  `flatten()` / `canonical()`, so this repository's `tools/save_diff.py` can
  walk a whole world into `{ path: value }` maps without shelling out once per
  file, and so two dumps can be compared after a stable normalisation;
- added: `--json`, so the CLI can emit one object per file for batch use;
- the docstring describes the port's own use (a vanilla → us → vanilla
  round-trip diff).

Everything else — the tag reader in particular, whose exact byte layout is what
makes the comparison meaningful — is the original work.

| this repository | Horizon | what changed |
|---|---|---|
| `tools/save_diff/anvil_dump.py` | `tools/anvil_dump.py` | readers and CLI unchanged; batch helpers (`dump_value`, `load_region_all`, `iter_dat_files`, `flatten`, `canonical`) and `--json` added |

```text
MIT License

Copyright (c) 2026 Ludovic Marie and the Horizon contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### Horizon parity harness kit & protocol 777 wire cross-check

`tools/parity/` is the differential-harness kit of
[horizon-rust/horizon](https://github.com/horizon-rust/horizon) (MIT, Minecraft:
Java Edition rewritten in Rust), taken at commit `ce5086e`, used here to diff
vanilla server behaviour against `beichen-world` case by case, alongside a
protocol 777 wire field-order cross-check in `crates/protocol/tests/wire_777.rs`.
Every copied file carries the header
`derived from horizon-rust/horizon <path> at <commit>, MIT`, and
`python3 tools/parity/notices_check.py` fails when a header and this list
disagree.

| this repository | Horizon | what changed |
|---|---|---|
| `crates/protocol/tests/wire_777.rs` | `crates/horizon-protocol/src/packets/play.rs` (`ce5086e`) | Protocol 777 play-packet wire field-order cross-check (`VecDelta`, `move_entity!`, `PositionPath`, `SwingAnimation`, `Punch`) |
| `tools/parity/pin.py` | `tools/lab.py` (release/jar/classpath half) | rewritten around `versions/<id>.toml` and `.vanilla-<id>/`; no manifest download, no prepare pipeline |
| `tools/parity/oracle_harness.py` | `tools/oracle_harness.py` | `pin` instead of `lab`/`test_rust_parity`; fixtures built here from the pinned jar |
| `tools/parity/block_update_harness.py` | `tools/block_update_harness.py` | same case generator (`Facts`, `environment`, `cells`, `describe_case`); rounds of cases, missing-state and oracle-error buckets, JSON report; `execute` takes a case grouping, a unit label and a mismatch sink for the timing driver (the block-update output is unchanged) |
| `tools/parity/test_block_update_parity.py` | `tools/test_block_update_parity.py` | unchanged generator; import path and defaults only |
| `tools/parity/test_redstone_parity.py` | `tools/test_redstone_parity.py` | same component list and floor generator; `--only` filters the component names (Horizon ignores it); the 4000-case cap is dropped; import path and defaults only |
| `tools/parity/parity_shim.py` | `tools/parity_shim.py` | cache directory under `.local/parity/`; same reuse algorithm and env contract |
| `tools/parity/parity_shard.py` | `tools/parity_shard.py` | docstring only |
| `tools/parity/class_index.py` | `tools/class_index.py` | docstring only |
| `tools/parity/java/dev/beichen/parity/ParityData.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/ParityData.java` | package renamed; the block/fluid tag binders (from `VanillaHeightmapOracle.bindTags` / `VanillaLevelShapeOracle.bindFluidTags`) and the facts export (from `VanillaHeightmapOracle.facts`) folded in |
| `tools/parity/java/dev/beichen/parity/ParityFacts.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/VanillaHeightmapOracle.java` (`facts`/`export` arm) | entry point split out |
| `tools/parity/java/dev/beichen/parity/VanillaBlockUpdateOracle.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/VanillaBlockUpdateOracle.java` | package renamed; tag binders and the `Loot.lookup` fallback come from the local `ParityData`; multi-tick `run` ops (`full`, `snap`, `command`) with a pending block-event queue and the moving-piston block entities ticked (the `RedstoneDiff` timeline, headless) |
| `tools/parity/test_redstone_timing_parity.py` | `tools/redstone_diff.py` | machine definitions (`DEFAULT`, `FIXED`, `component`, `soup`), their seeds and timings ported to tuples; the client-driven runner (`RedstoneDiff.java`, `tick step 1`) is replaced by `run`-mode cases of the headless oracle; no entities compared |
| `tools/parity/test_loot_parity.py` | `tools/test_entity_death_loot_parity.py` | same death-loot case generator idea extended to every loot group (block tools/enchantments, chest fill, fishing, named tables); JSONL cases, `oracle_harness`/`pin` plumbing |
| `tools/parity/java/dev/beichen/parity/VanillaLootOracle.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/VanillaLootFillOracle.java` + `VanillaEntityDeathLootOracle.java` | package renamed; one oracle covering every loot group over the local `VanillaBlockUpdateOracle` World/Server stand-ins instead of Horizon's Unsafe `DedicatedServer`; registry loading via the local `ParityData` |
| `tools/parity/java/dev/beichen/parity/VanillaCommandParseOracle.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/VanillaCommandParseOracle.java` (at `afa7e36`) | package renamed; the Brigadier tree export, the corpus parse and the suggestion dump are unchanged |
| `tools/parity/command_parse_corpus.py` | `tools/command_parse_corpus.py` (at `afa7e36`) | docstring only: the driver's path |
| `tools/parity/test_command_parse_parity.py` | `tools/test_command_parse_parity.py` (at `afa7e36`) | rewritten around `oracle_harness`/`pin` and the one probe binary; per-command table and mismatch classes; the same comparison of parse success, error text, cursor and end-of-input suggestions |
| `tools/parity/java/dev/beichen/parity/VanillaCommandExecOracle.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/VanillaCommandExecOracle.java` (at `afa7e36`) | package renamed; a stand-in 26.3 integrated server with one opped player, plain-text messages and the result callback only; the Horizon mod fixtures, merchant and physics probes and the styled spans are not carried over |
| `tools/parity/command_exec_corpus.py` | `tools/command_exec_corpus.py` (at `afa7e36`) | the `game state`, `player state` and `scores` command lists copied into named groups; the team, worldborder, spreadplayers and execute groups are new |
| `tools/parity/test_command_exec_parity.py` | `tools/test_command_exec_parity.py` (at `afa7e36`) | rewritten around `oracle_harness`/`pin` and one probe mode; per-group pass counts and mismatch classes; the row comparison is field by field |
| `crates/parity-probe/src/command_parse.rs` | `crates/horizon-client/examples/probe/command_parse_fixture.rs` (at `afa7e36`) | beichen's `Dispatcher::parse_as` / `parse_failure` and `command::suggest::suggest_as` on a booted test server instead of Horizon's client dispatcher; rows written in the Java oracle's JSON shape |
| `tools/parity/java/dev/beichen/parity/VanillaPortalOracle.java` | `mods/horizon/src/test/java/dev/horizonlab/parity/VanillaBlockUpdateOracle.java` | the headless overworld and nether levels and the bootstrap; the portal ops (destination, portal search and creation, free arrival position, wait time) and the POI store on a temporary folder are new |
| `tools/parity/test_portal_parity.py` | `tools/test_block_update_parity.py` | the driver skeleton; the portal case generator (terrain, pools, caves, existing portals, borders) and the four modes are new |

Everything else — the headless `ServerLevel`, the cell-map world, the case
modes, the output format and the diff discipline — is Horizon's original work.
The MIT licence text above (Copyright (c) 2026 Ludovic Marie and the Horizon
contributors) covers all of it.

---

## 2. Key Workspace Rust Crate Dependencies

The unified BeichenMC workspace (server, proxy, Bedrock bridge, and WASM plugin
runtime) links the following direct and notable transitive third-party Rust
crates (see `Cargo.toml`, `crates/*/Cargo.toml`, and `Cargo.lock` for exact
resolved versions and complete transitive dependency graphs). All direct and
transitive dependencies use permissive open-source licenses.

### Async Runtime, Concurrency, Networking & WebRTC

| Crate | License | Repository |
|---|---|---|
| `tokio` | `MIT` | https://github.com/tokio-rs/tokio |
| `bytes` | `MIT` | https://github.com/tokio-rs/bytes |
| `rayon` | `MIT OR Apache-2.0` | https://github.com/rayon-rs/rayon |
| `crossbeam-channel` | `MIT OR Apache-2.0` | https://github.com/crossbeam-rs/crossbeam |
| `reqwest` | `MIT OR Apache-2.0` | https://github.com/seanmonstar/reqwest |
| `rustls` | `Apache-2.0 OR ISC OR MIT` | https://github.com/rustls/rustls |
| `str0m` | `MIT OR Apache-2.0` | https://github.com/algesten/str0m |
| `libc` | `MIT OR Apache-2.0` | https://github.com/rust-lang/libc |

### WebAssembly Plugin Runtime

| Crate | License | Repository |
|---|---|---|
| `wasmtime` | `Apache-2.0 WITH LLVM-exception` | https://github.com/bytecodealliance/wasmtime |

### Cryptography, TLS, Hashing & Authentication

| Crate | License | Repository |
|---|---|---|
| `p384` | `Apache-2.0 OR MIT` | https://github.com/RustCrypto/elliptic-curves |
| `rsa` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/RSA |
| `aes` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/block-ciphers |
| `cfb8` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/block-modes |
| `hmac` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/MACs |
| `sha1` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/hashes |
| `sha2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/hashes |
| `md-5` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/hashes |
| `argon2` | `MIT OR Apache-2.0` | https://github.com/RustCrypto/password-hashes |
| `bcrypt` | `MIT` | https://github.com/Keats/rust-bcrypt |
| `aws-lc-rs` | `ISC AND (Apache-2.0 OR ISC)` | https://github.com/aws/aws-lc-rs |
| `ring` | `Apache-2.0 AND ISC` | https://github.com/briansmith/ring |
| `base64` | `MIT OR Apache-2.0` | https://github.com/marshallpierce/rust-base64 |
| `crc32fast` | `MIT OR Apache-2.0` | https://github.com/srijs/rust-crc32fast |
| `rand` | `MIT OR Apache-2.0` | https://github.com/rust-random/rand |

### Compression & Serialization

| Crate | License | Repository |
|---|---|---|
| `flate2` (with `zlib-rs`) | `MIT OR Apache-2.0` | https://github.com/rust-lang/flate2-rs |
| `lz4_flex` | `MIT` | https://github.com/PSeitz/lz4_flex |
| `snap` | `BSD-3-Clause` | https://github.com/BurntSushi/rust-snappy |
| `zstd` | `BSD-3-Clause` | https://github.com/gyscos/zstd-rs |
| `serde` | `MIT OR Apache-2.0` | https://github.com/serde-rs/serde |
| `serde_json` | `MIT OR Apache-2.0` | https://github.com/serde-rs/json |
| `toml` | `MIT OR Apache-2.0` | https://github.com/toml-rs/toml |

### Persistence, Allocator & Core Utilities

| Crate | License | Repository |
|---|---|---|
| `rusqlite` (bundled SQLite — public domain) | `MIT` | https://github.com/rusqlite/rusqlite |
| `mysql_async` | `MIT OR Apache-2.0` | https://github.com/blackbeam/mysql_async |
| `mimalloc` | `MIT` | https://github.com/purpleprotocol/mimalloc_rust |
| `anyhow` | `MIT OR Apache-2.0` | https://github.com/dtolnay/anyhow |
| `thiserror` | `MIT OR Apache-2.0` | https://github.com/dtolnay/thiserror |
| `tracing` | `MIT` | https://github.com/tokio-rs/tracing |
| `tracing-subscriber` | `MIT` | https://github.com/tokio-rs/tracing |
| `parking_lot` | `MIT OR Apache-2.0` | https://github.com/Amanieu/parking_lot |
| `indexmap` | `Apache-2.0 OR MIT` | https://github.com/indexmap-rs/indexmap |
| `rustc-hash` | `Apache-2.0 OR MIT` | https://github.com/rust-lang/rustc-hash |
| `uuid` | `Apache-2.0 OR MIT` | https://github.com/uuid-rs/uuid |
| `libm` | `MIT` | https://github.com/rust-lang/compiler-builtins |
| `bumpalo` | `MIT OR Apache-2.0` | https://github.com/fitzgen/bumpalo |
| `tempfile` (dev-dependency) | `MIT OR Apache-2.0` | https://github.com/Stebalien/tempfile |

The standalone `fuzz/` workspace additionally depends on `libfuzzer-sys`
(`MIT OR Apache-2.0 OR NCSA`, https://github.com/rust-fuzz/libfuzzer) when
running the 19 `cargo-fuzz` targets on nightly Rust.

---

## 3. Protocol & Ecosystem Interoperability Notices

BeichenMC (`beichenmc`, `beichenmc-proxy`, `beichen-via`, `beichen-geyser`,
`beichen-auth`, and `beichen-bans`) implements independent Rust wire codecs,
configuration parsers, and database schema adapters to interoperate with the
following protocols, standards, and ecosystem tools. **No source code from any
of the projects below is copied or bundled in this repository:**

- **Minecraft: Java Edition & Bedrock Edition** (Mojang AB / Microsoft):
  BeichenMC is an unofficial, independent implementation and is not approved by
  or associated with Mojang AB or Microsoft. Zero Mojang assets are distributed
  in this repository or in default/release binaries; required runtime data
  tables are extracted locally by the operator under the
  [Minecraft EULA](https://aka.ms/MinecraftEULA). See
  [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md).
- **Java Edition Cross-Version Translation (`beichen-via`)**: Independent Rust
  bidirectional protocol translation across Java Edition `1.20` (`763`) through
  `26.3` (`777`) using mapping tables generated from user-supplied official
  server reports.
- **Velocity & BungeeCord**: Drop-in `velocity.toml` parsing, Velocity Modern
  Forwarding (`velocity:player_info` v1–v4 HMAC-SHA256), Legacy forwarding, and
  BungeeCord plugin messaging channel interoperability.
- **Paper / Spigot / Bukkit / Purpur Configuration Interoperability**:
  Familiar `beichenmc.yml` gameplay knob naming and per-world override layouts
  implemented independently in Rust.
- **RakNet v11 & NetherNet / WebRTC (`beichen-geyser`)**: Independent Rust
  implementations of RakNet v11 framing/reliability, NetherNet
  signaling/segmentation, RFC 5389 STUN Binding, RFC 7983 UDP demultiplexing,
  and pure-Rust WebRTC data channels via `str0m`.
- **Floodgate XUID Convention (`beichen-geyser`)**: Interoperable XUID-derived
  UUID mapping (`00000000-0000-0000-0009-<xuid>`) and gamertag prefixing.
- **Database Schema Interoperability (`beichen-auth`, `beichen-bans`, `beichen-proxy`)**:
  Optional SQL/Redis schema compatibility with AuthMeReloaded, FastLogin,
  LimboAuth/VeloAuth, nLogin, AdvancedBan, LibertyBans, LuckPerms, and
  SkinsRestorer for zero-downtime migrations.
- **Open Standards**: WebAssembly Component Model (`wasm32-wasip2` / WIT),
  HAProxy PROXY Protocol v1/v2, Source RCON, RFC 6238 TOTP (2FA), Prometheus
  text exposition format (`/metrics`), and Linux `TCP_INFO`.
