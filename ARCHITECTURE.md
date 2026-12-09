# beichenmc — architecture contract

A unified Rust implementation of the Minecraft dedicated server and public edge proxy stack (**46+ workspace crates** under `crates/` excluding `crates/plugin-fixtures`, plus `xtask` and the standalone 20-target `fuzz/` workspace):

- **Dedicated server (`beichenmc`):** **Minecraft Java 26.4, protocol 778** — supports standalone `online-mode=true` (Mojang `hasJoined` auth + X25519/HKDF-SHA256 + AES-128/CFB8 encryption), proxy-fronted `online-mode=false` Velocity modern forwarding, full native folder & `.zip` datapacks (worldgen, loot tables, predicates, item modifiers, functions/macros, recipes, tags, advancements, enchantments, `pack.mcmeta` overlays & filters), sandboxed WebAssembly plugins (`beichenmc:plugin@0.14.0` + extensions), and an opt-in native C-ABI plugin host (`--features native-plugins`, `[native_plugins]`) powering the optional headless-Paper JVM bridge (`beichen-paper-bridge`) for Paper/Spigot/Bukkit `.jar` plugin compatibility. *(An experimental/beta `[bedrock]` crossplay module also lives in-tree, disabled by default.)*
- **Edge proxy (`beichenmc-proxy`):** Bidirectional **Java Edition 1.20–26.4 (protocols 763–778)** translation (`beichen-via`), Mojang online-mode auth & AES/CFB8 encryption, Velocity-compatible modern forwarding, Auth/Limbo (`beichen-auth`), Moderation (`beichen-bans`), and Edge Anti-Bot *(plus an experimental/beta `beichen-geyser` Bedrock bridge module)*.
- **AOT plugin precompiler (`beichen-plugin-compile`):** Offline `.wasm` → `.cwasm` compilation with SHA-256 `manifest.txt` verification for Cranelift-free production servers.

## Vanilla data & EULA compliance

See [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md) for the full compliance contract.

- **Zero Mojang assets in git or default binaries:** All game data tables (`vanilla-data/`, `crates/{data,loot,advancements,worldgen,beichen-world,beichen-menu,beichen-player}/assets/`) are gitignored and loaded at runtime from `./vanilla-data/` (`--data-dir` / `BEICHEN_DATA_DIR`, with dev fallback to `crates/*/assets/`). Users extract them locally via `beichenmc --extract --accept-eula`, `beichenmc-proxy --extract --accept-eula`, or `cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data` from Mojang's official server JAR (`versions/<id>.toml`, SHA-1 verified) using Mojang's official data generator (`net.minecraft.data.Main --all`).
- **Zero-Java build, local EULA-gated runtime extraction:** Compiling BeichenMC (`cargo build`) requires only Rust and zero Mojang assets (`worldgen-vanilla-aot` is opt-in via `--features vanilla-aot`, off by default). Running the server, proxy, or full-corpus parity tests requires Java 25 only for the one-time local extraction (no decompilation required).
- **Differential testing:** Gameplay, protocol, and worldgen behavior is verified via unit/integration suites (`beichen-testkit`) and differential checks against reference servers.
- Numeric & determinism rules (bit-exactness):
  - Java `int`/`long` overflow wraps: use `wrapping_*` / `Wrapping` where signed 32/64-bit arithmetic wraps (hashes, RNG, seeds).
  - Transcendental functions: use `libm` or deterministic lookup tables (`Mth.sin` 65536-entry table).
  - Signed integer casts saturate and map NaN→0; Rust `as` matches — never replace with unchecked casts.
  - Deterministic iteration order: never iterate a randomized `HashMap` where wire/gameplay order is observable; use `IndexMap`/`BTreeMap`/`Vec`.
  - Exact RNGs (`LegacyRandomSource`, `XoroshiroRandomSource`) where worldgen or gameplay determinism depends on them.

## Crates (`crates/*`, package names in parentheses)

The repository houses **47 crates** under `crates/` (**46 workspace crates** excluding `crates/plugin-fixtures`, plus `xtask`).

### Shared protocol, server & plugin crates

| Crate | Responsibility |
|---|---|
| `nbt` (`mc-nbt`) | NBT binary (named root for files, nameless root for network), Java modified-UTF-8 strings, SNBT, JSON→NBT for text components |
| `vanilla-extract` (`beichen-vanilla-extract`) | EULA-gated local Mojang 26.4 server JAR (`--extract`) and experimental BDS (`extract-bedrock`) data extractors plus whole-repo `check-eula` compliance auditor |
| `beichen-bedrock` | Experimental/beta Bedrock Edition protocol & mapping core (disabled by default) |
| `data` (`mc-data`) | Checked-in wire protocol integer constants, runtime `OnceLock` store loaded from `./vanilla-data/` (`mc_data::init` / `init_from_env`), and unified `PackStack` datapack reader (`pack/{mod,zip,meta}.rs`: folders + `.zip`, `pack.mcmeta` `overlays` & `filter.block`) |
| `protocol` (`mc-protocol`) | VarInt/VarLong, `Encode`/`Decode`, frame codec (length prefix + zlib compression threshold), packet structs per state/direction |
| `world` (`mc-world`) | Chunk model (sections, paletted containers, heightmaps, light), Anvil region I/O, chunk-packet serialization with per-chunk encoded-packet cache |
| `random` (`mc-random`) | Vanilla RNG ports: `LegacyRandomSource` (48-bit LCG), `SingleThreadedRandomSource`, `Xoroshiro128PlusPlus`/`XoroshiroRandomSource`, `RandomSupport`, `PositionalRandomFactory`, `WorldgenRandom`; plus `GameRng` — the seeded gameplay stream (not a vanilla port) every non-port-exact random draw comes from. The server resolves one base seed (`Config.rng_seed`, entropy when unset) and derives every stream from it (per-level `random`s, mob AI, loot, damage, and plugin RNG draws) |
| `worldgen` (`mc-worldgen`) | Worldgen core: `synth/*` noise (`ImprovedNoise`/`PerlinNoise`/`NormalNoise`/`SimplexNoise`/`PerlinSimplexNoise`/`BlendedNoise`), `DensityFunctions` + `NoiseRouter` compiled to a flat `Vec<Node>` evaluator, `RandomState` wiring, `Mth` subset. Data-driven: loaded at runtime into `OnceLock<WorldgenAssets>` from `./vanilla-data/worldgen` via `mc_data::resolve_asset_path` (`worldgen-vanilla-aot` is opt-in via `--features vanilla-aot`, off by default) |
| `beichen-online-auth` | Shared Minecraft online-mode cryptography & session verification: RSA-1024 keypair, AES-128/CFB8 stream cipher, two's-complement SHA-1 server hash, bounded Mojang `hasJoined` client |
| `beichen-net` | Sockets + `server.toml`/`server.properties`: tokio accept loop, per-connection state machine (handshake→status/login→configuration→play), standalone Mojang `online-mode=true` & AES-128/CFB8 wire encryption, pre-play throttling & caps, Velocity forwarding, RCON, `NetEvent`/`NetShared` bridge to the tick thread, `Config`/`OpsFile` |
| `beichen-world` | The loaded overworld + world simulation: `World` (chunk map, level.dat, light glue), region-keyed Anvil I/O workers, scheduled/random ticks, fluids, fire, per-block behavior, border model, gamerules. Sim code is generic over `LevelAccess` — never depends on the server crate |
| `beichen-menu` | `AbstractContainerMenu` port: menu/slot model, click engine, recipes, enchant/anvil/smithing logic, the 46-slot `Inventory` backing container 0 |
| `beichen-player` | `Player` (`ServerPlayer` subset: position, gamemode, inventory field, outbound `ConnHandle` helpers, move validation, chunk streaming) + non-player `EntityStore`/`EntityTracker` |
| `server` (`beichen-server`, bin `beichenmc`) | The tick-thread owner: `Server`, tick loop, `impl LevelAccess`, gameplay (`impl Server` + packet handlers), play routing, commands, plugin dispatch, game-mode glue. Facade re-exports keep `crate::{net,world,menu,player,entity,config}` paths working |
| `plugin-host` (`beichen-plugin-host`) | WASM plugin runtime (`wasmtime`) exposing the `beichenmc:plugin` WIT API (`wit*/`), `O_NOFOLLOW` `.cwasm` manifest verification, alongside `plugin-compile` (offline AOT `.wasm` → `.cwasm` precompiler), `beichen-plugin-bridge` (host dispatch + SSRF-guarded HTTP/UDP workers), `plugin-bindings` (shared MIT WIT guest bindings), `plugin-fmt` (MIT formatting SDK), and `plugin-fixtures` (non-production WASM test fixtures). All deployable WASM plugins live in standalone external repositories. |
| `beichen-native-abi`, `beichen-native-host` | Opt-in stable C-ABI native plugin interface & host loader (`--features native-plugins`, `[native_plugins]`) powering the optional headless-Paper JVM bridge (`beichen-paper-bridge`) for Paper/Spigot/Bukkit `.jar` plugin compatibility alongside WASM plugins |
| `loot` (`mc-loot`) | Data-driven vanilla + zero-copy datapack overlay (`LootTables::load_from_stack`) for block/entity/chest/fishing loot tables, runtime `PredicateLookup` (`weather_check`, `time_check`, `entity_scores`), and pack context number providers |
| `beichen-telemetry` | Linux kernel `TCP_INFO` connection telemetry, HDR latency histograms, noisy-neighbor diagnostics, and Prometheus exporter shared across server and proxy |

### Companion edge proxy crates

| Crate | Responsibility |
|---|---|
| `beichen-proxy` (`beichenmc-proxy`, bin) | Velocity-compatible public edge proxy: Mojang online-mode auth & RSA/AES-CFB8 wire encryption, `velocity.toml` + modern forwarding (`velocity:player_info` v1–v4 HMAC-SHA256), HAProxy PROXY v1/v2 (fail-closed CIDR allowlist), Auth/Bot-Verify/Restart Limbo, SkinsRestorer, LuckPerms, Brigadier PlHide, Edge Anti-Bot, Prometheus `/metrics`, `SIGHUP` hot-reload, and embedded `[geyser]` bridge |
| `beichen-via` | Bidirectional **Java Edition 1.20–26.4 (protocols 763–778)** wire protocol translator (chunks, light, slots/item components, entity metadata, Brigadier commands, particles, text components, synced registries) with zero-copy passthrough when `client_proto == backend_proto` |
| `beichen-geyser` (`beichen-geyser`, bin) | Experimental/beta Bedrock Edition → Java 26.4 bridge (RakNet v11 + WebRTC/NetherNet `str0m`, disabled by default) |
| `beichen-auth` | 3-in-1 FastLogin + LimboAuth/VeloAuth + AuthMe authentication engine, production database schema compatibility (`authme_fastlogin`, `limboauth`, `authme`, `fastlogin`, `nlogin`), Argon2/BCrypt/PBKDF2/SHA-256 verification, RFC 6238 TOTP 2FA, and `--migrate-auth` |
| `beichen-bans` | Unified moderation engine with native AdvancedBan (`Punishments` & `PunishmentHistory`) and optional secondary LibertyBans database enforcement, CIDR IP-range bans, ban-evasion detection, `WarnActions`, multi-proxy Redis Pub/Sub sync, and fail-closed `lockdown-on-error` |

## Runtime model

- **One tick thread** (20 TPS, 50 ms budget) owns all world/entity state. No locks in gameplay code.
- **Chunk IO is async** (`ChunkIo` worker pool): chunk loads, saves and packet
  framing run off the tick thread and land via `IoResp` drains. Subsystems that
  vanilla runs against *synchronously loaded* chunks therefore pre-request what
  they need and DEFER a tick instead of reading cold chunks as AIR: the nether
  portal forcer trusts a live POI record when the candidate chunk is cold
  (`find_closest_portal_position`'s `is_loaded`), and the portal transition
  requests the destination chunks (found rect ±2 chunks, or the `createPortal`
  ±16 spiral; the end platform spawn chunks) and returns `None` until resident
  — `portal_tick` keeps the armed process with a zero cooldown so the retry
  fires the moment the load lands.
- **Levels** (`crates/server/src/level.rs`): `Server.levels: Vec<Level>` (index = `LevelId`,
  `0` = overworld) bundles the per-dimension state — `World`, `WorldTicks`,
  `WorldBorderState`, the non-player `EntityStore`, pending `block_updates`,
  block-originated `spawn_requests` and the queued `level_events`. Gamerules,
  weather and the entity `tracker` stay server-global (26.1
  `ServerLevel.getGameRules` reads the server's). World simulation runs against
  `LevelCtx` (the `LevelAccess` impl over one level + the server slices it
  needs); `Server::level_ctx(id)` builds it with split borrows. Cross-level
  moves queue in `Server.cross_level` and drain in the `CROSS_LEVEL` system
  (same-level player moves fall through to `teleport_player`; real dimension
  changes land in Phase 10). The `level_parallel` testkit test pins the seam's
  determinism: four levels ticked sequentially and one-thread-per-level hash
  identically.
- **Game-mode hooks** are masked: `GameMode::listens()` (required) returns an
  `EventMask`; `set_game` snapshots it into `Server.listen_mask` and every hook
  call site skips building `DamageInfo`/`DeathInfo`/strings when the bit is
  unset (`VanillaGame` = `EventMask::EMPTY`).
- **Clean stop follows Paper's `stopServer` order:**
  Disable WASM plugins and shut down game hooks with players still online, save
  player data, remove players synchronously, then save the worlds. Open menu
  cursors and crafting inputs drop during player removal and persist as item
  entities. No quit events reach retired plugins. Plugins with shared menus or
  offline inventory views flush/commit state during `on-disable` before the
  player save. Ship host and guest `.wasm`/`.cwasm` artifacts built against the
  same frozen WIT version together.
- **Dead-player reconnects:** The base server restores saved zero health at the
  saved position without replaying the combat-kill packet or firing another
  death event. The client opens its message-less death screen, or requests
  respawn automatically if `immediate_respawn` is set. A client request uses
  the normal respawn path and dispatches `player-respawn`.
- **Tokio** handles sockets. Each connection task: decode frames → push `(ConnId, ServerboundPacket)` into the tick thread's inbound queue; the tick thread pushes pre-encoded `Bytes` frames to each connection's outbound channel.
- Chunk (de)serialization, compression and Anvil I/O run on a worker pool; encoded chunk packets are cached per chunk and invalidated on block change. Broadcasting identical packets encodes once and shares `Bytes`.
- Perf rules (AGENTS.md rule 11): nothing O(players²) per tick; diff-before-send for scoreboards/teams/metadata; no per-tick allocation in hot paths.
- Mob families share one `MobData`/`MobVariant` model and the
  `gameplay::mobs` dispatch: hostile goals/actions and passive
  breeding/eating/interactions coexist in the same AI step. The body swap
  preserves goal-owned panic/use-item state; love and horizontal collision
  synchronize from live mob fields. Every modeled family uses the live NBT
  constructor/load path (unknown types remain opaque), while only the vanilla
  ageable hierarchy receives baby scaling and age ticks. The
  `mobs_passive::every_ported_mob_summon_save_load_stays_live` regression covers
  NBT summoning and persistence for all 45 modeled mob types.

## Security boundaries & edge fuzzing

See [`SECURITY.md`](SECURITY.md) for the full security policy and [`fuzz/README.md`](fuzz/README.md) for the fuzzing harness:

- **Trust boundary:** `beichenmc` supports both **standalone `online-mode=true`** public hosting (Mojang `hasJoined` auth, X25519 + HKDF-SHA256 / RSA key exchange, AES-128/CFB8 encryption, per-IP login cooldown, pre-play socket caps, and bounded off-tick-thread crypto/HTTP concurrency) and **proxy-fronted `online-mode=false`** deployments behind `beichenmc-proxy` or Velocity modern forwarding (bound to loopback/private network with `trusted_proxies`). Combining `online-mode=true` with proxy forwarding fails closed at startup. `beichenmc-proxy` adds multi-version Java 1.20–26.4 translation, Auth/Limbo, Moderation, and Edge Anti-Bot.
- **Plugin hardening:** `.cwasm` artifacts are opened via single-handle `O_NOFOLLOW` regular-file verification against SHA-256 `manifest.txt` digests, Cranelift compilation enforces a strict `target_cpu` allowlist, outbound plugin HTTP enforces SSRF/private-CIDR blocking by default, and opt-in native addons (`[native_plugins]`, e.g. the optional Paper JVM bridge) stay disabled until explicitly enabled by the operator.
- **20-target `fuzz/` suite:** Standalone nightly `cargo-fuzz` workspace covering **10 server targets** (`frame_decode`, `pre_play_decode`, `velocity_forwarding`, `rcon_frame`, `play_serverbound`, `item_component`, `snbt_parse`, `nbt_network`, `zip_bundle`, `datapack_zip`) and **10 proxy targets** (`haproxy_header`, `java_frame_preplay`, `via_clientbound`, `via_serverbound`, `via_chunks_items_meta`, `auth_parsers`, `geyser_raknet`, `geyser_nethernet`, `geyser_bedrock_batch`, `geyser_bedrock_packets`).

## Profiles and the `[features]` registry

`server.toml` (optional) names a startup profile (`profile` + `profiles_dir`,
both resolved against the process cwd). When `profiles/<name>.toml` is absent on
disk (standalone binary in an empty folder), built-in embedded defaults for
`vanilla`, `vanilla-generate`, and `survival` automatically enable live world
generation. Each profile declares the enabled `features = [...]` list and
`[world]` source/dimensions; unknown features, unimplemented features
(`Feature::implemented()`), and missing dependencies (`feature <a> requires <b>`)
abort startup (`crates/beichen-state/src/features.rs`).

`Server::new` turns the feature set into two boot-time tables:

- `Server::systems` — one `SystemEntry { phase, run: fn(&mut Server) }` per
  tick section, in tick order. `Server::tick` walks the vector; a
  feature-off section is simply absent, so there is no per-tick `if`.
- `BlockBehaviors` (`beichen-world::blocks`) — the per-`Block` `Kind`
  table with disabled kinds collapsed to `Plain` (`Liquid` without
  `fluids`, `Fire` without `fire`, `Falling` without `falling_blocks`).
  Runtime code reads `LevelAccess::behaviors().kind(block)`; `classify` is
  private to the table builder. `schedule_block_tick`/`schedule_fluid_tick`
  consult the same table instead of queueing ticks nothing will drain.

`cargo xtask serve <k> --profile survival|vanilla|paper|<name>` runs one local
slot with a shipped profile (`profiles/survival.toml`, `profiles/vanilla.toml`,
`profiles/vanilla-generate.toml`, `profiles/paper.toml`).

## Tick profiling (always on)

`beichen-server` brackets every `timed_section` of `Server::tick` in an
`Instant` pair (`crate::profile`), accumulated into a 96-slot × 1200-tick
ring on `Server` — no per-tick allocation, watchdog probes unchanged. The
per-phase `schedstat` pair runs only while a `/profiler` session is live.
Read it with `/tps phases` (avg/max ms + % of measured tick over the
trailing 100 and 1200 ticks, plus the `game-hook` section rows and the
slow-tick table) or the `tick phases (1m avg/max ms)` log line every 1200
ticks. Slow ticks log one WARN line per second (`beichen.profiler.slow-tick-ms`)
and land in the 256-entry ring `/profiler spikes` prints. Do not re-add ad-hoc
timers; extend the sections instead.

## Testing

Three tiers, fastest first:

- **`beichen-testkit`** (`crates/testkit`, dev-only): boots a real `Server`
  in-process on a temp copy of the oracle world, drives ticks manually
  (`tick_once`, no wall-clock pacing), and speaks protocol 778 through the
  real `beichen-net` accept loop over loopback TCP (`127.0.0.1:0`) via
  `FakeClient`. Use it for the common gameplay checks — join/visibility,
  block break/place + drops, fall damage, melee/armor/shield, inventory
  clicks, eating — the assertions mirror the vanilla baselines in
  `tools/bots/results/baseline-vanilla/`. Whole suite runs in seconds:
  `cargo test -p beichen-testkit`. This is the agent inner loop.
  Determinism: every in-process server boots with `config.rng_seed =
  TEST_RNG_SEED` (`crates/testkit/src/harness.rs`), so all gameplay RNG
  replays identically; waits are bounded by **game ticks** (`until(…,
  max_ticks, …)`, `tick_until(label, max_ticks, …)`) with a 120 s
  `HANG_GUARD` wall-clock fail-safe on the socket-ferrying waits only —
  never a wall-clock bound that a loaded machine can trip.
  Test binaries: `crates/testkit/tests/domains.tsv` groups the test files into
  14 domain binaries (`tests/<binary>/main.rs`, one `#[path]` module per file,
  so a test is `<module>::<test>`); eight files stay binaries of their own
  because they set process-global state (`chunkgen`, `egg_blocks`,
  `natural_spawning`, `plugin_http_deliver`, `profiler_cmd`, `tick_fault`) or
  fail beside other tests in one process (`bounce_attribute`,
  `plugin_api_v080_entities`). Cargo
  autodiscovery is off, so `cargo xtask testkit layout --check` (run by
  precheck) fails on any top-level file the table does not name. Filters are
  substring matches: `--test mobs mobs::` also selects a module whose name
  ends in `mobs`.
- **Unit tests** only for real invariants (codec round-trips against
  vanilla-produced bytes, palette packing, damage formulas vs vanilla
  values, and proxy/via/geyser/auth/bans protocol & parser unit tests).
- **Mineflayer bots** (`tools/bots/suite.sh`, `cargo xtask suite <k>`) and
  the vanilla oracle stay the parity gate: final verification plus anything
  the fake client doesn't cover (proxying, menus the harness doesn't open,
  mode flows). Capturing new baselines still needs the oracle.

## Building

Plain `cargo build` / `cargo test` compile on every machine with zero Java and zero Mojang assets (data-dependent parity tests and server/proxy runs read `./vanilla-data/` or `BEICHEN_DATA_DIR`). On Windows the repo
`.cargo/config.toml` links `x86_64-pc-windows-gnu` with the sysroot's
`rust-lld` (GNU flavor, Rust's self-contained MinGW CRT) — no zig, MinGW or
MSVC install, in-repo `target/` paths are fine, and `beichen-server`, wasmtime,
test binaries, and LTO all link cleanly because `beichen-server` compiles no C
code by default (`mimalloc` and `tls` stay opt-in on `beichen-server`). The
companion proxy binaries (`beichenmc-proxy` and `beichen-geyser`, which link
bundled SQLite / TLS crypto / optional `mimalloc`) build natively on Linux
(`cargo build --profile dist -p beichen-proxy --bin beichenmc-proxy`) or on any
toolchain providing a C compiler matching the target CRT.

Builds go to the checkout's own `target/` — never set `CARGO_TARGET_DIR`
(sccache hashes it into every cache key, so a per-agent env var defeats the
cache). For isolation use `cargo xtask worktree add <name>` instead. Each
checkout keys its own cache entries (no cross-checkout `basedirs`: sharing
them served corrupt rlib/rmeta outputs, 2026-10-09).

`beichen-server` defaults to the `wasm-plugins` feature (`wasmtime`);
`--no-default-features` skips the plugin host (every `Server::plugin_*` wrapper
early-outs) for faster gameplay-only checks (`cargo check -p beichen-server --no-default-features`).

Deployable WASM plugins live in separate standalone repositories outside
`beichenmc`, targeting `wasm32-wasip2` against `crates/plugin-bindings` and
`crates/plugin-fmt` (see [`docs/plugin-api.md`](docs/plugin-api.md)); drop
`<name>.wasm` (or AOT `<name>.cwasm` precompiled with `beichen-plugin-compile`)
plus optional `<name>.toml` manifests into the server's `plugins_dir`.
