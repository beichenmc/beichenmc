# XBeichen Pure-Blood Native Modding Guide

XBeichen's modding SDK compiles gameplay mods as **pure-Blood native shared libraries** (`.so` on Linux) against `pkg/xb_api` with `caps: []`. Every mod runs directly on the host's native heap with compile-time capability isolation, Marrow-inspired runtime fault safety, MC **26.4.1** data-driven synced registries, and Polymer-style vanilla client rendering.

> **Pure-Blood architecture:** XBeichen has **zero Fabric**, **zero NeoForge**, **zero SpongeMixin**, **zero ASM**, **zero JVM**, and **zero WebAssembly**. All mod logic, manifests, registries, ZIP assembly, resource-pack HTTP serving, and headless simulation tests are written in Pure Blood (with only `pkg/xb_plugins/dl_host.c` providing POSIX `dlopen`/`sigsetjmp` isolation and the loopback pack HTTP thread).

For simpler event-only plugins (Tier-A static and Tier-B dynamic without custom registries or resource packs), see [`docs/PLUGIN_GUIDE.md`](PLUGIN_GUIDE.md).

---

## 1. Architecture Overview

| Layer | Package / File | Capabilities | Role |
|---|---|---|---|
| **ABI & Modding SDK** | `pkg/xb_api/` (`hot_abi.blood`, `mod_sdk.blood`, `api.blood`) | `caps: []` | `HotPluginContext`, `ABI_SCHEMA_HASH` probes, `Custom*Def` structs, `ModPayloadMessage` framing, 12 additive `PluginAction` variants |
| **Pure Mod Core** | `pkg/xb_mod/` (`manifest.blood`, `registry.blood`, `pack_builder.blood`, `runtime.blood`) | Zero OS `needs` | `mod.toml` validation, Kahn topo sort, `ModRegistry` + Polymer allocator, deterministic ZIP + SHA-1 + Bedrock manifest builder |
| **Bundle & Pack I/O** | `pkg/xb_mod/bundle_loader.blood`, `pkg/xb_mod/pack_http.blood` | `std.sys.Fs` / `std.sys.Net`, `std.sys.Poll` | `.xbmod` dir/archive loader and standalone non-blocking loopback HTTP/1.1 pack server |
| **Synced Registries** | `pkg/xb_synced_reg/` (`synced.blood`, `wire.blood`) | Zero OS `needs` (load isolated) | MC 26.4.1 registry upsert + known-pack-safe NBT streaming |
| **Host Safety & Sim** | `pkg/xb_plugins/` (`dl_host.c`, `hot_host.blood`, `sim_host.blood`) | `HotDl` / `HotLoader` | `sigsetjmp` trap guard, 3-fault/60s quarantine, 8-revision rollback ring, loopback HTTP thread, headless `SimHost` |
| **Server Bridge** | `pkg/xb_server/` (`mod_bridge.blood`, `plugin_bridge.blood`) | Server transport | Boot loading, freeze + `RegistryData` cache rebuild, pack push, MC 26.4.1 item components, RCON commands |

**Three design pillars:**
1. **Marrow-inspired safety invariants:** 64-bit `ABI_SCHEMA_HASH` sentinel probing before dereferencing `HotPluginContext`, `sigsetjmp` crash containment, 3-fault/60s quarantine, and an 8-revision auto-rollback reload ring.
2. **MC 26.4.1 data-driven registries:** Custom biomes, enchantments, damage types, jukebox songs, and painting variants merge directly into Configuration-phase `RegistryData` packets so **unmodified vanilla 26.4.1 clients** receive full definitions.
3. **Polymer-style vanilla rendering + optional modded clients:** Vanilla clients see custom items via MC 26.4.1 data components + an automatically merged server resource pack, custom blocks via allocated vanilla backing states (plus optional display entities), and custom entities via vanilla visual carriers. Optional modded clients (such as MarrowMC or compatible custom clients) can additionally negotiate typed channels via `beichen:mod/handshake`.

### Capability Sandbox (`caps: []`)

Mods MUST declare `caps: []` both in `package.blood` and in `mod.toml`. The Blood compiler statically forbids `std.sys.Fs`, `std.sys.Net`, `std.sys.Process`, `std.sys.Env`, and `std.Unsafe` inside mod code; `validate_mod_manifest` also rejects any `.xbmod` bundle whose `mod.toml` contains a non-empty `caps` array (`ModError.UnsupportedCaps`).

---

## 2. `.xbmod` Bundle Layout & `mod.toml` Specification

At boot (before `READY` and before any player joins), `xb_mod.discover_mod_bundles` scans `<work_dir>/mods/`:

- **Directory bundle:** `<work_dir>/mods/<name>.xbmod/` — or any subdirectory of `<work_dir>/mods/` containing a `mod.toml`.
- **ZIP archive bundle:** `<work_dir>/mods/<name>.xbmod` (Stored or Deflate, CRC32-verified, path-traversal rejected, max 16,384 entries, 32 MiB/entry, 128 MiB total). Its shared library is extracted to `<work_dir>/.xbmod_cache/<id>/lib<id>.so`.

> **Also supported:** Schema-verified mods loaded via `--plugin` or `--plugin-dir` before registry freeze receive `HOT_EVENT_MOD_REGISTER` automatically so single-`.so` workflows work during development.

### Directory Layout

```text
example.xbmod/
├── mod.toml
├── libexample.so                    # (or example.so fallback)
├── assets/
│   └── example/
│       ├── items/blood_blade.json   # MC 26.4.1 item model selector
│       ├── models/item/blood_blade.json
│       ├── models/block/blood_altar.json
│       ├── lang/mod_en_us.json      # clean-room keys only (see EULA note below)
│       └── textures/
│           ├── item/blood_blade.png
│           └── block/blood_altar.png
└── data/
    └── example/
        ├── damage_type/blood_ritual.json
        ├── enchantment/blood_drain.json
        └── worldgen/biome/crimson_vale.json
```

> **EULA & clean-room hygiene note:** Never include Mojang assets or textures, and do not track files literally named `en_us.json` in this repository (`./tools/check-eula.sh` rejects `en_us.json`, `vanilla-data`, `.jar`, `.class`, `.nbt`, `.mca`, and `eula.txt`). Follow `plugins/xb_mod_example/` by naming clean-room translation files e.g. `mod_en_us.json` and generating original textures.

### `mod.toml` Schema

Parsed by `xb_mod.parse_mod_toml` (supports optional `[mod]` section header, `#` comments outside quotes, single/double-quoted strings, and single- or multi-line string arrays) and checked by `xb_mod.validate_mod_manifest`:

```toml
id = "example"
version = "0.1.0"
sdk_semver = "0.1.0"
abi_hash = "ec1469a00fe4ab28"
mc_version = "26.4.1"
caps = []
dependencies = []
description = "Reference Pure-Blood native mod for XBeichen 26.4.1"
authors = ["BeichenMC Contributors"]
```

| Field | Required | Validation Rule (`xb_mod/manifest.blood`) |
|---|---|---|
| `id` | Yes | 1–64 bytes matching `[a-z0-9_-]` (`MAX_MOD_ID_LEN = 64`) |
| `version` | Yes | Non-empty string |
| `sdk_semver` | Yes | Non-empty string |
| `abi_hash` | Yes | 16 lowercase/uppercase hex chars (optional `0x` prefix) matching `xb_api.ABI_SCHEMA_HASH` (`ec1469a00fe4ab28`) |
| `mc_version` | Yes | Must equal `REQUIRED_MC_VERSION` (`"26.4.1"`) |
| `caps` | Yes | Must be `[]` (any entry fails with `ModError.UnsupportedCaps`) |
| `dependencies` | No | Array of mod `id` strings; ordered deterministically before dependents |
| `description` | No | Human-readable summary |
| `authors` | No | Array of author names/handles (no personal PII in public repos) |

### Deterministic Dependency Ordering

`xb_mod.resolve_load_order` runs **Kahn's topological sort** with lexicographical `id` tie-breaking so load order — and therefore assigned numeric IDs and Polymer backing states — is identical on every machine and restart. It rejects duplicate mod IDs (`DuplicateId`), unknown dependencies (`MissingDependency`), and cycles (`DependencyCycle`).

---

## 3. Marrow-Inspired Runtime Safety

### 3.1 64-bit `ABI_SCHEMA_HASH` Sentinel Verification

The server requires `HOT_ABI_VERSION_SCHEMA = 0x5842_0102u32` on every native plugin and mod, including hot reloads. A guest that exports only `HOT_ABI_VERSION` cannot prove its context layout. Rebuild it against the SDK shipped with the server and use the entry point below.

`pkg/xb_api/hot_abi.blood` defines `ABI_SCHEMA_HASH`, the 64-bit FNV-1a hash of `ABI_SCHEMA_CANONICAL`. It covers the context fields in order, event IDs, action variants, typed operations and declarative mod definitions. Use the SDK constant rather than hardcoding a hash from another build.

Before the host ever dereferences `HotPluginContext`, it probes the `.so` using sentinel `ctx_handle` values:

| Sentinel Constant | `ctx_handle` | Return Value |
|---|---|---|
| `HOT_PROBE_ABI_VERSION` | `0u64` | `HOT_ABI_VERSION_SCHEMA.cast_signed()` (`0x5842_0102`) |
| `HOT_PROBE_SCHEMA_LO` | `1u64` | Bits `0..31` of `ABI_SCHEMA_HASH` |
| `HOT_PROBE_SCHEMA_MID` | `2u64` | Bits `31..62` of `ABI_SCHEMA_HASH` |
| `HOT_PROBE_SCHEMA_HI` | `3u64` | Bits `62..64` of `ABI_SCHEMA_HASH` (`0..=3`) |

Every mod's entry point MUST call `xb_api.handle_abi_probes(ctx_handle)` **before** `std.hot.with_box_mut`:

```blood
@export("xb_plugin_abi_version")
pub fn abi_version() -> u32 {
    xb_api.HOT_ABI_VERSION_SCHEMA
}

@export("xb_plugin_on_event")
pub fn on_event(ctx_handle: u64) -> i32 {
    if xb_api.handle_abi_probes(ctx_handle) is .Some(probe_ret) {
        return probe_ret
    }
    std.hot.with_box_mut<xb_api.HotPluginContext, i32>(ctx_handle) { mut ctx =>
        handle_event(mut ctx)
    }
}
```

The host reconstructs the 64-bit hash with `xb_api.reconstruct_schema_hash(lo, mid, hi)` and immediately `dlclose()`s any `.so` whose hash does not match.

### 3.2 Mandatory `.rodata` Ownership Rule

Whenever a mod stores a string or byte slice into `HotPluginContext` (`kv`, `counters`, `flags`, `scores`, `lists`, `blobs`, `reply_text`, `cancel_reason`, `suggestions`, or `actions`), copy it through `xb_api.own_str(...)`, `xb_api.own_bytes(...)`, or `xb_api.own_str_vec(...)`. The `Custom*Def.own(...)` and `ctx.register_*` / `ctx.emit_*` helpers do this automatically so `dlclose()` on an older `.so` never leaves dangling pointers into unloaded `.rodata`. `HotPluginManager` also re-owns drained `PluginAction` values at the host boundary.

### 3.3 Signal-Safe `sigsetjmp` Fault Boundary

In `pkg/xb_plugins/dl_host.c`, both `xb_hot_invoke_on_event` and `xb_hot_abi_version` (including the probe fallback path) run inside a thread-local `sigsetjmp` / `siglongjmp` guard that installs and restores handlers for:

- `SIGSEGV`, `SIGBUS`, `SIGFPE`, `SIGILL`, `SIGABRT`, `SIGTRAP`

If a native mod traps, `dl_host.c` records `"plugin trapped with signal <NAME> (sig=<N>)"` in thread-local error state and returns **`HOT_RET_TRAP_BASE - sig` (`-100 - sig`)** instead of crashing the server process.

Mods can also signal a non-fatal logic error explicitly by returning `xb_api.HOT_RET_ERROR` (`-2i32`). Return codes `< 0` skip draining `ctx.actions` for the aborted call and feed the quarantine / rollback logic below.

### 3.4 3-Fault / 60s Crash Quarantine

`pkg/xb_plugins/hot_host.blood` tracks per-slot fault ticks inside a rolling 60-second window:

| Constant | Value | Meaning |
|---|---|---|
| `QUARANTINE_FAULT_THRESHOLD` | `3u64` | Faults inside window that trip quarantine |
| `QUARANTINE_WINDOW_TICKS` | `1200u64` | Rolling window (60s at 20 TPS) |
| `MAX_SAFETY_NOTICES` | `128u64` | Bounded ring of `[QUARANTINE]`, `[ROLLBACK]`, `[BUDGET]` log lines |

Once quarantined, every `dispatch_*` method skips the isolated slot so the rest of the server continues running at 20 TPS. Operators inspect notices with `xmod_safety` and lift quarantine with `xunquarantine <name>` (after fixing or rolling back the mod).

### 3.5 8-Revision Auto-Rollback Reload Ring & `dlopen` Budget

Each slot retains up to `RELOAD_RING_CAP = 8u64` prior `PluginRevision` entries holding the previous `lib_handle`, `on_event_fn`, `path`, `revision`, `schema_verified`, and a deep `ContextStateSnapshot` (`counters`, `flags`, `kv`, `persisted_data`, `scores`, `lists`, `blobs`, `arena_round`, `arena_ticks_left`, `arena_tagger_id`, `arena_players`).

1. **Candidate validation:** `open_and_validate_opts` runs `dlopen` + ABI probe + `ABI_SCHEMA_HASH` check *before* touching the active slot. Failures close the candidate immediately and leave the live mod untouched.
2. **Immediate rollback:** After swapping, the host dispatches `HOT_EVENT_RELOAD` followed by `HOT_EVENT_HEALTH_CHECK`. If either returns `< 0`, the host immediately restores the previous revision and `ContextStateSnapshot` via `restore_context_state`.
3. **Verify window:** A reload stays under watch for `DEFAULT_VERIFY_WINDOW_TICKS = 100u64` ticks (5s at 20 TPS). Any fault (`ret < 0`) during that window automatically triggers rollback instead of counting toward quarantine.
4. **Manual rollback:** Operators can roll back on demand via `xrollback <name>`.
5. **`dlopen` churn warning:** When live handles reach `DEFAULT_DLOPEN_BUDGET_WARN_AT = 64u64` or total opens reach `2x` that threshold (`128`), the host emits a `[BUDGET]` safety notice recommending a zero-drop `hotrestart` to reset glibc loader state.

---

## 4. Boot-Time Phase 1 Content Registration & Registry Freeze

### 4.1 Lifecycle

```text
HOT_EVENT_LOAD (0)
  └─> HOT_EVENT_MOD_REGISTER (31)      # Declarative content only (registry is open)
        └─> ModRegistry.freeze()       # Assigns FNV-1a fingerprint; immutable forever
              ├─> merge_into_synced()  # Upserts into SyncedRegistries & rebuilds caches
              ├─> pack_builder.build() # Deterministic ZIP + SHA-1 + Bedrock manifest
              └─> HOT_EVENT_MOD_FROZEN (32)  # ctx.int_arg = frozen_fingerprint
                    └─> Server READY & players may join
```

- **Frozen IDs survive `/xreload`:** On live reload, the registry stays frozen. Numeric IDs and Polymer backing states never shift, and the host re-fires `HOT_EVENT_MOD_FROZEN` with the preserved `frozen_fingerprint` in `ctx.int_arg`.
- **Post-freeze safety:** Any `ModRegister*` action emitted after freeze fails cleanly with `ModError.RegistryFrozen` and is rejected without mutating the registry or crashing the server.
- **Deterministic fingerprint:** `ModRegistry.freeze()` computes a 64-bit FNV-1a hash over all registered items, blocks (including their Polymer state specs), entities, recipes, synced entries, and channels.

### 4.2 Mod Event Constants (`pkg/xb_api/hot_abi.blood`)

| Constant | ID | Purpose |
|---|---|---|
| `HOT_EVENT_LOAD` | `0` | Initial mod load |
| `HOT_EVENT_RELOAD` | `1` | Live `/xreload` swap (persistent state intact) |
| `HOT_EVENT_UNLOAD` | `2` | Clean unload before `dlclose()` |
| `HOT_EVENT_TICK` | `3` | Server tick (keep zero-allocation on idle!) |
| `HOT_EVENT_COMMAND` | `8` | Player command dispatch |
| `HOT_EVENT_MOD_REGISTER` | `31` | Phase 1 boot-time content declaration (pre-freeze) |
| `HOT_EVENT_MOD_FROZEN` | `32` | Post-freeze (and post-reload) notification; `ctx.int_arg` = fingerprint |
| `HOT_EVENT_MOD_ITEM_USE` | `33` | Player used custom item (`ctx.channel` = item ID) |
| `HOT_EVENT_MOD_ITEM_ATTACK` | `34` | Player attacked with custom item (`ctx.channel` = item ID) |
| `HOT_EVENT_MOD_BLOCK_PLACE` | `35` | Custom block placed (`ctx.channel` = block ID, `ctx.block_x/y/z`) |
| `HOT_EVENT_MOD_BLOCK_BREAK` | `36` | Custom block broken (`ctx.channel` = block ID, `ctx.block_x/y/z`) |
| `HOT_EVENT_MOD_BLOCK_INTERACT` | `37` | Custom block interacted with (`ctx.channel` = block ID, `ctx.block_x/y/z`) |
| `HOT_EVENT_MOD_ENTITY_INTERACT` | `38` | Custom entity interacted with (`ctx.channel` = entity ID, `ctx.text_arg` = key) |
| `HOT_EVENT_MOD_PAYLOAD` | `39` | Incoming framed message on `beichen:mod/<mod_id>` |
| `HOT_EVENT_HEALTH_CHECK` | `40` | Post-reload health probe (`HOT_RET_ERROR` triggers rollback) |

### 4.3 `CustomItemDef` & `CustomRecipeDef`

`CustomItemDef` (`pkg/xb_api/mod_sdk.blood`) maps directly onto MC 26.4.1 item data components when granted via `ctx.emit_give_custom_item(target, custom_item_id, count)`:

| `CustomItemDef` Field | Type | Default (`CustomItemDef.new`) | Wire / Component Mapping |
|---|---|---|---|
| `id` | `str` | required | Stored as `beichen:item_id` (plus `beichen:numeric_id`) inside component `0: minecraft:custom_data` |
| `base_material` | `str` | required | Vanilla MC 26.4.1 base item (e.g. `"minecraft:netherite_sword"`) |
| `display_name` | `str` | required | Component `6: minecraft:custom_name` |
| `lore` | `Vec<str>` | `[]` | Component `11: minecraft:lore` |
| `item_model` | `str` | `""` | Component `10: minecraft:item_model` (also auto-generates `assets/<ns>/items/<name>.json`) |
| `custom_model_data` | `i32` | `0` | Component `17: minecraft:custom_model_data` (floats `[cmd as f32]`, strings `[id]`) |
| `max_stack_size` | `u8` | `64` | Component `1: minecraft:max_stack_size` (when non-default) |
| `max_damage` | `u16` | `0` | Component `2: minecraft:max_damage` (when `> 0`) |
| `attack_damage` | `f32` | `0.0` | Weapon attribute metadata |
| `attack_speed` | `f32` | `0.0` | Weapon attribute metadata |
| `mining_speed` | `f32` | `0.0` | Tool mining metadata |
| `tool_tier` | `str` | `""` | Tool tier name (e.g. `"netherite"`) |
| `consumable_nutrition` | `i32` | `0` | Consumable nutrition value |
| `consumable_saturation` | `f32` | `0.0` | Consumable saturation value |
| `equippable_slot` | `str` | `""` | Equipment slot name (e.g. `"head"`, `"chest"`) |
| `enchantment_glint` | `bool` | `false` | Component `21: minecraft:enchantment_glint_override` |
| `custom_data_snbt` | `str` | `""` | Extra custom data SNBT payload |

`CustomRecipeDef` registers shaped/shapeless/cooking recipes via `ctx.register_custom_recipe(def)`:
- `id: str`, `kind: str` (e.g. `"shaped"`), `pattern: Vec<str>`, `ingredients: Vec<str>` (e.g. `"R=minecraft:redstone_block"`), `result_item: str`, `result_count: u8`, `experience: f32`, `cooking_ticks: u32`.

### 4.4 `CustomBlockDef` (Polymer-Style Vanilla Backing States)

`ModRegistry.register_block` (`pkg/xb_mod/registry.blood`) allocates a unique vanilla block-state spec so unmodified clients render custom blocks cleanly with zero client mods:

| `backing_kind` | Slot Capacity | Allocated Vanilla State Spec |
|---|---|---|
| `"note_block"` *(default)* | **400** (16 instruments × 25 notes) | `minecraft:note_block[instrument=<inst>,note=<0..24>,powered=false]` |
| `"tripwire"` | **128** (7 boolean flags) | `minecraft:tripwire[attached=...,disarmed=...,east=...,north=...,powered=...,south=...,west=...]` |
| `"barrier_display"` | Unlimited (shared carrier) | `minecraft:barrier` paired with a display entity keyed `modblk:<world>:<x>:<y>:<z>` |
| Explicit `backing_vanilla_block` | 1 per unique state spec | Uses the exact caller-supplied state (duplicates rejected except `minecraft:barrier`) |

Fields: `id`, `display_name`, `hardness` (`1.5`), `blast_resistance` (`6.0`), `required_tool` (`"pickaxe"`), `light_level` (`0`), `sound_group` (`"stone"`), `loot_item` (defaults to `id`), `backing_kind` (`"note_block"`), `backing_vanilla_block` (`""`), `display_model` (`""`), `tick_interval` (`0`).

Runtime actions: `ctx.emit_place_custom_block(world, x, y, z, custom_block_id)` and `ctx.emit_remove_custom_block(world, x, y, z)`. Break, place, and interact events arrive via `HOT_EVENT_MOD_BLOCK_BREAK`, `HOT_EVENT_MOD_BLOCK_PLACE`, and `HOT_EVENT_MOD_BLOCK_INTERACT`.

### 4.5 `CustomEntityDef`

`CustomEntityDef` projects custom entities onto vanilla visual carriers with custom stats, AI profile, scale, glowing flag, and loot item:
- `id`, `display_name`, `base_vanilla_entity` (e.g. `"minecraft:iron_golem"`), `max_health` (`20.0`), `movement_speed` (`0.25`), `attack_damage` (`3.0`), `ai_profile` (`"hostile"`), `loot_item` (`""`), `scale` (`1.0`), `glowing` (`false`), `display_model` (`""`).
- Spawn with `ctx.emit_spawn_custom_entity(entity_key, custom_entity_id, world, x, y, z, yaw, pitch)`. Interactions arrive on `HOT_EVENT_MOD_ENTITY_INTERACT` with `ctx.channel` = custom entity ID and `ctx.text_arg` = `entity_key`.

### 4.6 Data-Driven MC 26.4.1 Synced Registries

During `HOT_EVENT_MOD_REGISTER`, mods declare data-driven registry entries using SNBT payloads:

| `HotPluginContext` Helper | Target Registry ID (`xb_synced_reg`) |
|---|---|
| `ctx.register_custom_biome(entry_id, snbt)` | `minecraft:worldgen/biome` (`REG_BIOME`) |
| `ctx.register_custom_enchantment(entry_id, snbt)` | `minecraft:enchantment` (`REG_ENCHANTMENT`) |
| `ctx.register_custom_damage_type(entry_id, snbt)` | `minecraft:damage_type` (`REG_DAMAGE_TYPE`) |
| `ctx.register_custom_jukebox_song(entry_id, snbt)` | `minecraft:jukebox_song` (`REG_JUKEBOX_SONG`) |
| `ctx.register_custom_painting(entry_id, snbt)` | `minecraft:painting_variant` (`REG_PAINTING_VARIANT`) |
| `ctx.register_synced_entry(registry_id, entry_id, snbt)` | Any valid namespaced registry (bare names auto-normalize to `minecraft:<id>`) |

At freeze time, `ModRegistry.merge_into_synced` calls `SyncedRegistries.upsert_entry_snbt`, which:
- parses and pre-encodes SNBT into rootless MC 26.4.1 network NBT bytes once (zero per-player re-encoding),
- creates the registry if absent (so minimal fallback worlds still accept `enchantment`, `jukebox_song`, `painting_variant`),
- updates in place if `entry_id` already exists (preserving its wire index), or appends at the end so vanilla wire indices never shift, and
- rebuilds both `reg_cache_with_nbt` and `reg_cache_no_nbt`.

**Known-pack-safe streaming (`pkg/xb_synced_reg/wire.blood`):** In `encode_registry_data_body(..., include_nbt: bool, ...)`, when `include_nbt` is `false` (a vanilla client advertised `minecraft:core` as a known pack):
- Vanilla entries (`is_vanilla_entry_id(e.id)` — `minecraft:*` or un-namespaced) still emit `bool(false)`.
- **Mod-added non-vanilla entries (`!is_vanilla_entry_id(e.id)`) ALWAYS emit `bool(true) || nbt_bytes`**, so unmodified vanilla MC 26.4.1 clients natively receive every custom biome, enchantment, damage type, jukebox song, and painting.

---

## 5. Automatic Merged Server Resource Pack & Proxy Interop

When mods supply `assets/` files or register custom items/blocks, `xb_mod.ResourcePackBuilder.build` assembles a single merged resource pack at freeze time:

1. **Byte-deterministic ZIP archive (`build_deterministic_zip`):**
   - Entries sorted lexicographically by normalized forward-slash path (rejects `..`, leading `/`, drive letters, NUL bytes).
   - Fixed DOS timestamps (`FIXED_DOS_TIME = 0`, `FIXED_DOS_DATE = 0x0021`), IEEE CRC32, automatic Deflate-or-Stored selection.
2. **Auto-generated metadata & MC 26.4.1 item definitions:**
   - Generates `pack.mcmeta` (`pack_format: 55`, `min_format: 55`, `max_format: 75`) if not supplied by a mod.
   - For every `CustomItemDef` with a non-empty `item_model`, auto-generates `assets/<ns>/items/<name>.json` if not already present:
     ```json
     {"model":{"type":"minecraft:model","model":"example:item/blood_blade"}}
     ```
3. **SHA-1 digest & deterministic UUID:**
   - Computes exact 40-char lowercase `sha1_hex` and derives an RFC 4122 v5-style UUID via `uuid_from_sha1(sha1_bytes, 0x00)` (plus salted `0x5A` for the Bedrock module UUID).
4. **Loopback HTTP/1.1 serving & automatic push:**
   - Writes `<work_dir>/mod_pack/pack.zip` and `<work_dir>/mod_pack/bedrock-manifest.json`.
   - Starts the loopback server on `127.0.0.1:<port>` (`xb_hot_pack_http_start` in `dl_host.c`; standalone pure-Blood `PackHttpServer` also lives in `pkg/xb_mod/pack_http.blood`), serving:
     - `GET /pack.zip` (`application/zip`, `ETag: "<sha1>"`)
     - `GET /pack/<sha1>.zip` (`application/zip`, `ETag: "<sha1>"`)
     - `GET /bedrock-manifest.json` (`application/json`)
     - `GET /healthz` (`text/plain`, `ok`)
   - On player join, sends MC 26.4.1 **`PLAY_CB_RESOURCE_PACK_PUSH` (packet ID `83`)** via `encode_resource_pack_push_body` (`CONFIG_CB_RESOURCE_PACK_PUSH = 9` is also exported). Mods can trigger pushes manually via `ctx.emit_push_resource_pack(target, url, sha1_hex, forced, prompt)`.
5. **Bedrock manifest metadata:**
   - `bedrock-manifest.json` contains `format_version: 2`, `min_engine_version: [1, 26, 70]`, deterministic pack/module UUIDs, and `"xbeichen_java_sha1": "<sha1_hex>"`. The Java gateway does not convert resource packs. For Bedrock crossplay, see the [external Java GeyserMC setup](GEYSER.md).

---

## 6. Typed Custom Payload Channels (`beichen:mod/<mod_id>`)

Mods register their channel during `HOT_EVENT_MOD_REGISTER`:

```blood
ctx.register_mod_channel(xb_api.mod_channel_name("example")) // "beichen:mod/example"
```

### Wire Frame Format (`pkg/xb_api/mod_sdk.blood`)

```text
+------------------+------------+------------+-------------------+---------------+----------------+----------+
| magic (u16 BE)   | version    | format     | msg_type_len      | msg_type      | body_len       | body     |
| 0x584D ("XM")    | u8 = 1     | u8 (0 | 1) | u16 BE            | UTF-8 bytes   | u32 BE         | bytes    |
+------------------+------------+------------+-------------------+---------------+----------------+----------+
```

| Constant | Value | Description |
|---|---|---|
| `MOD_CHANNEL_PREFIX` | `"beichen:mod/"` | Channel prefix validated by `parse_mod_channel` (`[a-z0-9_.-/]+`) |
| `MOD_HANDSHAKE_CHANNEL` | `"beichen:mod/handshake"` | Advertises loaded mod IDs, frozen fingerprint, and registered channels on join |
| `MOD_PAYLOAD_MAGIC` | `0x584Du16` | Frame magic (`"XM"`) |
| `MOD_PAYLOAD_VERSION` | `1u8` | Protocol version |
| `MOD_PAYLOAD_FMT_BIN` | `0u8` | Raw binary payload body |
| `MOD_PAYLOAD_FMT_JSON` | `1u8` | UTF-8 JSON payload body |

### Encoding & Decoding

```blood
// Send JSON or binary frame
ctx.emit_send_mod_json(ctx.actor_id, "example", "pong", "{\"ok\":true}")
ctx.emit_send_mod_payload(ctx.actor_id, "example", "sync", xb_api.MOD_PAYLOAD_FMT_BIN, bytes.view_of())

// Receive on HOT_EVENT_MOD_PAYLOAD
if ctx.event_kind == xb_api.HOT_EVENT_MOD_PAYLOAD && ctx.channel == "beichen:mod/example" {
    if xb_api.decode_mod_payload(ctx.payload.view_of()) is .Some(msg) {
        if msg.msg_type == "ping" {
            ctx.emit_send_mod_json(ctx.actor_id, "example", "pong", "{\"ok\":true}")
        }
    }
}
```

`decode_mod_payload` strictly rejects frames shorter than 10 bytes, wrong magic/version/format, invalid UTF-8 `msg_type`, or truncated/trailing body bytes.

**Graceful vanilla fallback:** Unmodified vanilla clients safely ignore unknown custom payload channels without disconnecting. Optional modded clients (such as MarrowMC or compatible custom clients) register their supported channels via `beichen:mod/handshake`, which the server tracks per player in `ModRuntime.mod_channels_by_player`.

---

## 7. Walkthrough: `plugins/xb_mod_example`

`plugins/xb_mod_example/` (in the source repository; not included in the release archive) is the complete reference Pure-Blood mod. In `HOT_EVENT_MOD_REGISTER`, it declares:
1. Custom item `example:blood_blade` (`minecraft:netherite_sword`, `custom_model_data: 26401`, glint, lore)
2. Custom shaped recipe `example:blood_blade_craft`
3. Custom Polymer block `example:blood_altar` (`note_block`, light level `9`, tick interval `20`)
4. Custom entity `example:blood_sentinel` (`minecraft:iron_golem`, 120 HP, glowing, scale `1.15`)
5. Custom enchantment `example:blood_drain`
6. Custom damage type `example:blood_ritual`
7. Custom biome `example:crimson_vale`
8. Typed payload channel `beichen:mod/example` (`ping` -> `pong`)

It also implements `/bloodmod status`, `/bloodmod blade`, `/bloodmod altar`, `/bloodmod sentinel`, and `/bloodmod fault` (returns `HOT_RET_ERROR` to test quarantine and rollback).

### 7.1 Build Commands (Blood `0.0.28`)

Set your toolchain environment on Linux/WSL2:

```bash
export PATH="$HOME/.blood/bin:$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin"
export BLOOD_CC=clang-19
blood --version   # 0.0.28
```

Build the XBeichen host with `--export-rt` and compile the mod as a native `.so`:

```bash
# 1. Host executable exporting the Blood runtime
blood build --release --export-rt xbeichen.main -o ./dist/xbeichen

# 2. Pure-Blood mod shared library
blood build --release --emit dylib \
  --state-type xb_api.HotPluginContext \
  xb_mod_example.on_event \
  -o ./dist/libexample_v1.so
```

*(For rapid dev iteration, substitute `--dev` for `--release`.)*

To install it as a `.xbmod` directory bundle, place `mod.toml`, `libexample.so`, `assets/`, and `data/` inside `<work_dir>/mods/example.xbmod/`.

### 7.2 Unit Testing, Zero-Alloc Tick Budget & `SimHost`

Run package checks, lint, and tests:

```bash
blood check pkg/xb_api pkg/xb_synced_reg pkg/xb_mod pkg/xb_plugins plugins/xb_mod_example
blood lint plugins/xb_mod_example
blood test plugins/xb_mod_example
```

Enforce zero heap allocations on idle ticks using `@budget(max_heap_allocs: 0)` (see `plugins/xb_mod_example/mod_example_tests.blood`):

```blood
@budget(max_heap_allocs: 0)
priv fn run_idle_tick(mut ctx: xb_api.HotPluginContext) -> i32 {
    handle_event(mut ctx)
}
```

For full end-to-end lifecycle tests without C FFI, sockets, or disk I/O, use the headless pure-Blood **`SimHost`** (`pkg/xb_plugins/sim_host.blood`), which executes in milliseconds under both native and VM engines:

```blood
let host = xb_plugins.SimHost.new()
let _ = host.register_mod("example", xb_mod_example.handle_event)
let _ = host.freeze_and_build("Test Mod Pack")
let _ = host.step_ticks(20u64)
let (dec, actions) = host.dispatch_mod_item_event(
    xb_api.HOT_EVENT_MOD_ITEM_USE,
    actor,
    "example:blood_blade",
    0u64,
    "",
)
```

`SimHost` also provides `dispatch_command`, `dispatch_mod_block_event`, `dispatch_mod_entity_event`, `dispatch_mod_payload`, `get_persisted_kv`, `is_quarantined`, and `clear_action_log`.

### 7.3 Live Reloading Workflow

> **Important (glibc caching):** Always write an updated build to a **new versioned filename** (e.g. `libexample_v2.so`) before running `xreload`. Overwriting a mapped `.so` in place can cause `dlopen()` to return the old cached image.

```text
# 1. Build v2 to a new filename
blood build --release --emit dylib --state-type xb_api.HotPluginContext \
  xb_mod_example.on_event -o ./mods/libexample_v2.so

# 2. Hot-reload without disconnecting players or changing frozen registry IDs
xreload example ./mods/libexample_v2.so
# -> Reloaded plugin example (reloads=1)

# 3. Verify state preservation & safety counters
xmod_safety
# If v2 misbehaves or fails health checks, roll back manually (auto-rollback also triggers):
xrollback example
# If a mod hit 3 faults in 60s and was quarantined:
xunquarantine example
```

### 7.4 Operator RCON Command Reference

| Command | Action |
|---|---|
| `xmods` | Show loaded mod count, freeze state, fingerprint, item/block/entity/recipe/synced/channel counts, pack SHA-1 & URL |
| `xmod_pack` | Inspect built merged resource pack (`sha1`, `uuid`, `files`, `bytes`, `url`, `port`, `bedrock` manifest length) |
| `xmod_give <player> <custom_item_id> [count]` | Give a registered custom item with full MC 26.4.1 data components |
| `xmod_place <world> <x> <y> <z> <custom_block_id>` | Place a registered custom Polymer block |
| `xmod_spawn <entity_key> <custom_entity_id> <world> <x> <y> <z>` | Spawn a registered custom entity |
| `xmod_use <player>` | Dispatch `HOT_EVENT_MOD_ITEM_USE` for the player's held custom item |
| `xmod_interact <player> <world> <x> <y> <z>` | Dispatch `HOT_EVENT_MOD_BLOCK_INTERACT` on a placed custom block |
| `xmod_payload <player> <mod_id> <msg_type> <json_body>` | Dispatch a typed `beichen:mod/<mod_id>` JSON payload event |
| `xmod_safety` | Report `dlopen_total`, `dlopen_live`, `warn_at`, `quarantined` count, and recent safety notices |
| `xreload <name> [path.so]` | Validate, swap, preserve `HotPluginContext` state, re-fire `HOT_EVENT_MOD_FROZEN`, run `HOT_EVENT_HEALTH_CHECK` |
| `xrollback <name>` | Roll back slot to the previous revision in its 8-deep ring and restore `ContextStateSnapshot` |
| `xunquarantine <name>` | Clear quarantine isolation and fault history for a slot |
| `xplugins` / `xload` / `xunload` / `hotrestart` | List slots, load/unload dynamic `.so` plugins, or trigger zero-drop host restart |

---

## 8. Match Recording Operations (`MatchRecordOp`)

Plugins with `caps: []` emit deferred `PluginAction.RecordMatch` actions via `ctx.emit_record_match(move op)`. Multiple recordings may run concurrently per owner, keyed by `id`, each with an ordered list of gameplay worlds. Conflicting `Begin` calls are rejected rather than silently discarding an active recording.

| Variant | Fields | Behavior |
|---|---|---|
| `Begin` | `id: str, worlds: Vec<str>, mode: str, origin_x: i32, origin_z: i32, half_size: u16, meta_json: str` | Start a new recording scoped to `(owner, id)` across `worlds`; omit waiting lobbies. Samples retain their dimension. Terrain truncation is marked with `archive.gap` |
| `Marker` | `id: str, kind: str, label: str` | Append a timeline marker to recording `id` |
| `Finish` | `id: str, meta_json: str` | Finalize and flush recording `id` to disk |
| `Discard` | `id: str` | Abort active recording `id` without saving |
| `Delete` | `id: str` | Delete a persisted recording file for `id` |

Every string field is deep-owned via `MatchRecordOp.owned(...)` before crossing the host boundary. Completion and error receipts are published to `ctx.kv["host.replay.<id>.result"]` and parsed via `ctx.match_record_receipt(id) -> Option<MatchRecordReceipt>`:

| Receipt Value | Parsed Variant | Path / Meaning |
|---|---|---|
| `ok:<path>` | `MatchRecordReceipt.Saved { path }` | Durable save at `replays/<owner>/<mode>/<id>.bcreplay` |
| `deleted:<path>` | `MatchRecordReceipt.Deleted { path }` | Successful `Delete` of `replays/<owner>/<mode>/<id>.bcreplay` |
| `error:<reason>` | `MatchRecordReceipt.Rejected { reason }` | Rejected operation with host reason |

---

## 9. Pre-Commit & Release Checklist

Before publishing or committing a mod or SDK change:

1. Run `./tools/check-eula.sh` (verifies MIT `LICENSE`, no Mojang assets or `en_us.json`, noreply author identity, zero forbidden internal strings).
2. Confirm `caps: []` in both `package.blood` and `mod.toml`.
3. Verify `abi_hash` in `mod.toml` matches `xb_api.format_schema_hash_hex(xb_api.ABI_SCHEMA_HASH)`.
4. Ensure all tests pass (`blood check`, `blood lint`, `blood test`), including `@budget(max_heap_allocs: 0)` on idle `HOT_EVENT_TICK`.
5. Use `hensito701 <252198132+hensito701@users.noreply.github.com>` for public commits.
