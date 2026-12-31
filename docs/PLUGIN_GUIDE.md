# BeichenMC Plugin Guide

BeichenMC (`xbeichen`, Blood **`0.0.28`**) compiles native plugins directly against `pkg/xb_api` with **zero WebAssembly marshalling**, **zero JVM overhead**, and **compile-time capability isolation** (`caps: []`).

> **Looking for custom items, blocks, entities, synced registries, or automatic SHA-1 resource packs?** See the dedicated [Pure-Blood Native Modding Guide (`docs/MODDING_GUIDE.md`)](MODDING_GUIDE.md) for `.xbmod` bundles.

| Tier | Build Artifact | Hot Reload? | `caps` | State Model |
|---|---|---|---|---|
| **Tier A (Static)** | Compiled into `xbeichen` | No (restart required) | `caps: []` | Scoped `xb_api` services |
| **Tier B (Hot-reload `.so`)** | Shared library (`--emit dylib --state-type xb_api.HotPluginContext`) | **Yes** (live `xreload`) | `caps: []` | Host-owned `HotPluginContext` box via `std.hot` |

---

## 1. Capability Isolation (`caps: []`)

Every package under `plugins/` must declare `caps: []` (enforced by both the Blood compiler and `./tools/check-arch.sh` Gate `[b]`):

```blood
Package {
    name: "my_plugin"
    version: "0.1.0"
    caps: []
    deps: [
        Dep { name: "xb_api", caps: [] }
    ]
}
```

With `caps: []`, the Blood compiler statically forbids access to `std.sys.Fs`, `std.sys.Net`, `std.sys.Process`, `std.sys.Env`, and `std.Unsafe`.

In `pkg/xb_plugins/dispatch.blood`, Tier-A hooks are invoked through narrow-effect dispatcher functions that request no OS capabilities. Both tiers emit buffered `xb_api.PluginAction` values applied in a single deferred write phase after releasing read snapshots.

---

## 2. ABI Version & 64-bit `ABI_SCHEMA_HASH` (`pkg/xb_api/hot_abi.blood`)

**Alpha.10 requires a complete native rebuild.** The SDK schema is still `0xEC1469A00FE4AB28`, but Blood `0.0.28` changes both the hot-state fingerprint and the unwind ABI. Rebuild the host and all plugins together, deploy matching state sidecars and start a new process. Do not hot-reload older libraries across this boundary.

- `ctx.emit_log(text)` writes a bounded, single-line message to the server log, not chat. The loader binds it to the calling plugin.
- In a player death callback, use `ctx.emit_transfer_marked_death_loot(target, x, y, z, marker)` for one-shot delayed activation. Pass the same marker and world to `WorldEditOp.PrimeMarkedChest`. Only a new chest owned by this plugin is eligible; do not rely on marks surviving reload.
- `WorldEditOp.HeadProfile` applies a player name to a loaded player head. Queue placement before the profile, and omit it when identity must be hidden.
- Owner-scoped virtual players expose `host.virtual.<key>.uuid`, `.name`, `.world`, `.pos` (`x,y,z`), `.entity_id` and `.hp`. Use `VirtualPlayerOp.Teleport` and `SetResistance` with that key, never a made-up connection ID.
- `CellGuard.Loaded` is for construction on a disposable map, before play. It can replace existing blocks, including containers. Only already resident cells inside the scope and budget are eligible. Use `Exact` or `Blocks` to protect player changes during play.
- `WorldEditOp.QueryStructurePieces` returns generated structure bounds clipped to a loaded chunk. `ReplaceGeneratedStructureBlock` only changes matching, untouched blocks in verified pieces in the primary Overworld. Neither operation loads chunks. Read the result from `host.structure.<request>` in the requesting plugin's context. Old saves without generation records are not eligible for replacement.
- `AppendEvent` accepts up to 256 KiB of JSON per payload and 384 KiB per encoded line. Escaping can increase the size. The shared queue is still limited to 8 MiB.
- Retrying a stage request with the same owner, ticket and coordinates does not double-pin. Another coordinate set needs a new ticket. Releasing a missing ticket succeeds with `released=0` and never releases another plugin's chunks.

Before the host ever dereferences `HotPluginContext` inside a Tier-B `.so`, it probes the plugin using sentinel `ctx_handle` values:

| Constant | Value | Purpose |
|---|---|---|
| `HOT_ABI_VERSION` | `0x5842_0002` | Context version only; not accepted as a guest entry point |
| `HOT_ABI_VERSION_V1` | `0x5842_0001` | Legacy v1 constant (superseded) |
| `HOT_ABI_VERSION_SCHEMA` | `0x5842_0102` | Required ABI constant for schema-verified plugins/mods |
| `ABI_SCHEMA_HASH` | From the matching `xb_api` SDK | Canonical 64-bit layout hash; rebuild plugins if it changes |

| Sentinel Probe | `ctx_handle` | Return Value |
|---|---|---|
| `HOT_PROBE_ABI_VERSION` | `0u64` | `HOT_ABI_VERSION_SCHEMA.cast_signed()` (`0x5842_0102`) |
| `HOT_PROBE_SCHEMA_LO` | `1u64` | Bits `0..31` of `ABI_SCHEMA_HASH` |
| `HOT_PROBE_SCHEMA_MID` | `2u64` | Bits `31..62` of `ABI_SCHEMA_HASH` |
| `HOT_PROBE_SCHEMA_HI` | `3u64` | Bits `62..64` of `ABI_SCHEMA_HASH` (`0..=3`) |

Always call `xb_api.handle_abi_probes(ctx_handle)` **before** `std.hot.with_box_mut`:

```blood
namespace my_hot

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

### Mandatory `.rodata` Ownership Rule
Whenever storing strings, byte slices, or string lists into `HotPluginContext` (`kv`, `scores`, `lists`, `blobs`, `reply_text`, `actions`, etc.), copy them through `xb_api.own_str(...)`, `xb_api.own_bytes(...)`, or `xb_api.own_str_vec(...)` (the `ctx.emit_*` helpers do this automatically). Otherwise `dlclose()` on an older `.so` could leave dangling pointers into unloaded `.rodata`.

---

## 3. Event & Return Codes

- **Return codes:** `HOT_RET_ALLOW` (`0`), `HOT_RET_CANCEL` (`1`), `HOT_RET_ERROR` (`-2`), `HOT_RET_TRAP_BASE` (`-100`; signal trap returns `-100 - sig`).
- **Lifecycle events:** `HOT_EVENT_LOAD` (`0`), `HOT_EVENT_RELOAD` (`1`), `HOT_EVENT_UNLOAD` (`2`), `HOT_EVENT_HEALTH_CHECK` (`40`).
- **Portals:** `HOT_EVENT_PLAYER_PORTAL` (`45`) carries the source world, entry block coordinates and portal block ID in `text_arg`. For End gateways, `channel` contains comma-separated IDs of living players carrying an elytra in that world. `HOT_EVENT_PORTAL_CREATE` (`46`) carries the validated ignition position and source world in `channel`. Cancel before transfer or frame fill.
- **Server/world events:** `HOT_EVENT_TICK` (`3`), `HOT_EVENT_TASK` (`9`), `HOT_EVENT_SERVER_START` (`23`).
- **Player/gameplay events (`4..=30`):** join, quit, chat, move, command, block break/place, player interact/damage/death/respawn, anvil rename, tab complete, plugin message, container open/click/close, perm check, chat format, entity kill/interact, mob damage, item craft/consume, villager trade.
- **Mod SDK events (`31..=39`):** mod register, mod frozen, item use/attack, block place/break/interact, entity interact, typed payload. See [MODDING_GUIDE.md](MODDING_GUIDE.md).

### Editable inventories and motion

Use `ctx.emit_open_editable_chest_menu(target, menu_id, title, rows, locked_slots, action_tag)` for a chest with ordinary inventory clicks. Choose a fresh `menu_id` on each open. Bit `n` of `locked_slots` reserves top slot `n` for a button set with `emit_set_menu_slot`. Use a plugin-specific `action_tag` key: even a copied button carrying this key in `minecraft:custom_data` is excluded from storage.

Load an unlocked cell with `ctx.emit_set_menu_stack(target, menu_id, slot, encoded)`; `""` clears it. The owning plugin receives `ctx.menu_contents` on a protected click or close. Read it during the event:

- `v1;0|minecraft:apple|4|;7|minecraft:stone|1|` lists occupied top slots in ascending order. Each entry is `slot|item|count|hex`, with an empty final field for a plain stack. Component data is the hex encoding of a network NBT compound.
- `v1;` means the inventory is empty. `""` means no usable snapshot; **do not overwrite saved data**.
- To return a captured item with its components, pass the part after the first `|` to `ctx.emit_give_stack(target, encoded)`. The host checks the item, component data and effective stack size.

`ctx.emit_set_velocity(target, vx, vy, vz)` sets a living player's velocity in blocks per tick. The host ignores non-finite values and sends changes to the player and current viewers only.

---

## 4. Building & Hot-Reload Lifecycle (Blood `0.0.28`)

Build the host with `--export-rt` so loaded `.so` plugins share the host Blood runtime heap:

```bash
blood build --release --export-rt xbeichen.main -o ./dist/xbeichen
```

Build a Tier-B plugin `.so`:

```bash
blood build --release --emit dylib \
  --state-type xb_api.HotPluginContext \
  xb_demo_hot.on_event \
  -o ./dist/plugins/xb_demo_hot_v1.so
```

Load at startup with `--plugin <name=path.so>` or `--plugin-dir <dir>`, or manage live via RCON:

| RCON Command | Action |
|---|---|
| `xplugins` | List active Tier-A and Tier-B plugins, reload counts, and `.so` paths |
| `xload <name> <path.so>` | Open, verify ABI + `ABI_SCHEMA_HASH`, allocate context, fire `HOT_EVENT_LOAD` |
| `xreload <name> [path.so]` | Validate candidate `.so` before swapping, bump `reload_count`, fire `HOT_EVENT_RELOAD` + `HOT_EVENT_HEALTH_CHECK` |
| `xunload <name>` | Fire `HOT_EVENT_UNLOAD`, `dlclose()`, release state box |
| `xmods` | List loaded `.xbmod` mods, registered items/blocks/entities, and freeze state |
| `xmod_safety` | Inspect `[QUARANTINE]`, `[ROLLBACK]`, and `[BUDGET]` safety notices |
| `xrollback <name>` | Manually roll back to the previous revision in the reload ring |
| `xunquarantine <name>` | Clear quarantine on a slot after fixing or rolling back the plugin |

> **Tip:** Always write updated builds to a **new versioned filename** (e.g., `my_plugin_v2.so`) before calling `xreload` so glibc does not return a cached handle for an overwritten inode.

### Release Bundling & Platforms

- **Linux (`linux-x86_64` and `linux-arm64`):** `tools/stage_release.sh` (`--arch linux-x86_64` or `--arch linux-arm64`; `linux-aarch64` is canonicalized to `linux-arm64`) defaults to `--plugin-set full` (all **27** MIT `.so` plugins, **0** deferred). Pass `--plugin-set priority` to ship only the **14** Tier-1 `.so` plugins (**13** deferred, not shipped).
- **Windows (`windows-x86_64`, unverified):** `tools/stage_release.ps1` defaults to `-PluginSet priority` (**14** Tier-1 `.dll` plugins, **13** deferred, not shipped) and accepts `-PluginSet full` (**27** `.dll` plugins). Both bundlers prepend an accurate plugin-set manifest header to the staged archive copy of `README.md` so the archive never misstates how many plugins are shipped.
- **Windows native (unverified):** Experimental on Windows 10/11 x86-64-v3 with PowerShell 7, Clang 16+, `lld-link`, MSVC C++ Build Tools, Windows SDK. Native Windows `.dll` building and hot-reload are **unverified**; no native Windows success is claimed:

```powershell
blood build --release --export-rt xbeichen.main -o .\dist\xbeichen.exe
blood build --release --emit dylib --state-type xb_api.HotPluginContext xb_demo_hot.on_event -o .\dist\plugins\xb_demo_hot_v1.dll
```

---

## 5. Runtime Safety: `sigsetjmp`, Quarantine & 8-Rev Auto-Rollback

In `pkg/xb_plugins/dl_host.c` and `pkg/xb_plugins/hot_host.blood`, every Tier-B `.so` plugin runs inside:

- **Signal-safe `sigsetjmp` guard (`xb_hot_call_guarded`):** Catches `SIGSEGV`, `SIGBUS`, `SIGFPE`, `SIGILL`, `SIGABRT`, and `SIGTRAP`, returning `-100 - sig` without crashing the server. *(Only trusted native bridges such as `beichen-paper-bridge` use `HotLoader.invoke_unguarded` — see [ARCHITECTURE.md](ARCHITECTURE.md#5-capability-isolated-plugins--guarded-vs-unguarded-native-dispatch).)*
- **3-fault / 60s quarantine:** `QUARANTINE_FAULT_THRESHOLD = 3`, `QUARANTINE_WINDOW_TICKS = 1200` (60s at 20 TPS). Quarantined slots are skipped on dispatch until cleared via `xunquarantine <name>`.
- **8-revision auto-rollback reload ring:** `RELOAD_RING_CAP = 8`. Retains previous handles and `ContextStateSnapshot` state. If `HOT_EVENT_RELOAD` or `HOT_EVENT_HEALTH_CHECK` fails, or if any fault happens inside the `DEFAULT_VERIFY_WINDOW_TICKS = 100` (5s) post-reload verify window, the host automatically rolls back to the previous healthy revision.
- **Reload budget:** The host warns at 64 live handles or 128 total opens. Closing a plugin invalidates its handles but leaves its code mapped for pending callbacks and thread-exit cleanup. After 1,024 successful OS opens (including probes), restart before loading more plugins. Use a new image path for a changed plugin.

---

**Native vtable addons (`--native-plugins`)** are distinct from shared-runtime Tier-B plugins. If a standalone Blood addon uses `--rt-prefix NAME`, put `NAME` in a UTF-8 file beside the library, for example `example.so.rt-prefix` for `example.so`. Use a C identifier of at most 128 bytes. The loader requires all five matching thread and trap exports before initializing the addon. Without a declaration it checks the default `blood` export family if present; plain C addons do not require a Blood runtime.

The host retires native library handles on close but keeps their code mapped until exit so thread-local cleanup can still run. Restart to replace a native addon at the same path or when the process reaches 1,024 successful native library opens. Failed initialization after the OS has loaded a library also consumes a slot.

## 6. Headless Testing with `SimHost`

`pkg/xb_plugins/sim_host.blood` provides a pure-Blood, zero-FFI `SimHost` test harness that runs deterministically under both native and VM test engines (`blood test <pkg>` and `--engine vm --fuzz 3s`), covering tick events, reload state persistence, quarantine transitions, and mod registration without opening TCP sockets or compiling `.so` files.

---

## 7. Built-In MIT Plugins (`27`) & Reference Packages (`3`)

All 30 packages under `plugins/` declare `caps: []` and are MIT-licensed.

### 27 Built-In MIT Server Plugins (Full 27 vs Priority 14 / 13 Deferred)

Source checkouts include all **27** built-in MIT plugins below. Linux `tools/stage_release.sh` defaults to `--plugin-set full` (**27** plugins), while Windows `tools/stage_release.ps1` defaults to `-PluginSet priority` (**14** Tier-1 plugins, **13** deferred and not shipped). Either bundler accepts `full` or `priority` and records the exact shipped/deferred counts at the top of the archive's `README.md`:

- **Priority release shipped (`14`, `--plugin-set priority`):** `xb_perms`, `xb_cmdhide`, `xb_vanish`, `xb_invwatch`, `xb_invrollback`, `xb_blocklog`, `xb_builder`, `xb_voice`, `xb_chat`, `xb_chatcolor`, `xb_anvilcolors`, `xb_startcommands`, `xb_feather`, `xb_sit`.
- **Deferred in priority release (`13`, not shipped with `--plugin-set priority`):** `xb_basics`, `xb_teams`, `xb_tab`, `xb_worlds`, `xb_npcs`, `xb_menus`, `xb_customcmd`, `xb_combattag`, `xb_regions`, `xb_claims`, `xb_holograms`, `xb_graves`, `xb_discordbridge`.

The links below point to the standalone projects. The server may include newer changes, so use the plugin binaries built for your server release. Do not load a second copy of a plugin already in your server directory. Native libraries execute in-process; only load trusted builds.

The SDK is `pkg/xb_api` and `pkg/xb_math` at the matching server tag. `tools/plugin-sources.json` records each standalone repository, commit and tree. For a plugin updated in the server, `bundled_from` identifies the server commit containing the reviewed package. `python3 tools/plugin_sources.py verify` checks the package and its standalone origin offline using a full Git checkout.

To import an upstream change, run `python3 tools/plugin_sources.py update xb_sit <full-commit-sha>`. If the package has server-side changes, review the differences first and use `--replace-integrated` only if the upstream version should replace them. Review the package and lock together and run the plugin tests.

| Plugin | Description |
|---|---|
| [`xb_anvilcolors`](https://github.com/beichenmc/beichen-anvilcolors) | Color/formatting codes in anvil item renames |
| [`xb_basics`](https://github.com/beichenmc/beichen-basics) | Core server utilities and essentials commands |
| [`xb_blocklog`](https://github.com/beichenmc/beichen-blocklog) | Block, container, and entity audit logger, lookup, and rollback |
| [`xb_builder`](https://github.com/beichenmc/beichen-builder) | Region editor, clipboard, brushes, patterns/masks, and undo/redo |
| [`xb_chat`](https://github.com/beichenmc/beichen-chat) | Chat formatting and team-chat routing |
| [`xb_chatcolor`](https://github.com/beichenmc/beichen-chatcolor) | Persistent per-player chat color and style selection |
| [`xb_claims`](https://github.com/beichenmc/beichen-claims) | Land claiming and chunk-based protection |
| [`xb_cmdhide`](https://github.com/beichenmc/beichen-cmdhide) | Command hiding, tab-completion filtering, and OP protection |
| [`xb_combattag`](https://github.com/beichenmc/beichen-combattag) | PvP combat tagging and logout protection |
| [`xb_customcmd`](https://github.com/beichenmc/beichen-customcmd) | Custom command aliases and chest icon menus |
| [`xb_discordbridge`](https://github.com/beichenmc/beichen-discordbridge) | Discord webhook bridge and account linking |
| [`xb_feather`](https://github.com/beichenmc/beichen-feather-bridge) | Feather Client server integration bridge |
| [`xb_graves`](https://github.com/beichenmc/beichen-graves) | Death graves item protection and retrieval |
| [`xb_holograms`](https://github.com/beichenmc/beichen-holograms) | Display-entity holograms |
| [`xb_invrollback`](https://github.com/beichenmc/beichen-inventoryrollback) | Automatic inventory backup and rollback |
| [`xb_invwatch`](https://github.com/beichenmc/beichen-inventorywatch) | Live inventory and enderchest viewer/editor |
| [`xb_menus`](https://github.com/beichenmc/beichen-menus) | Configurable chest-GUI menus |
| [`xb_npcs`](https://github.com/beichenmc/beichen-npcs) | Click-command NPCs |
| [`xb_perms`](https://github.com/beichenmc/beichen-perms) | Role-based access control (RBAC) permissions |
| [`xb_regions`](https://github.com/beichenmc/beichen-regions) | Cuboid region protection |
| [`xb_sit`](https://github.com/beichenmc/beichen-sit) | Sitting, laying, bellyflop, crawling, and click-to-sit |
| [`xb_startcommands`](https://github.com/beichenmc/beichen-startcommands) | Startup and player-join delayed command runner |
| [`xb_tab`](https://github.com/beichenmc/beichen-tab) | Tablist, nametag team sorting, sidebar scoreboard, and bossbar HUD |
| [`xb_teams`](https://github.com/beichenmc/beichen-teams) | Teams and clans management |
| [`xb_vanish`](https://github.com/beichenmc/beichen-vanish) | Staff vanish visibility control |
| [`xb_voice`](https://github.com/beichenmc/beichen-voice) | Simple Voice Chat (compat v20) session and routing plugin |
| [`xb_worlds`](https://github.com/beichenmc/beichen-worlds) | Multi-world and cuboid portal management |

### 3 Reference / Demo Packages

| Package | Role |
|---|---|
| `xb_demo_static` | Reference Tier-A static plugin (`caps: []`) |
| `xb_demo_hot` | Reference Tier-B hot-reloadable Arena/Tag plugin (`caps: []`, `@budget(max_heap_allocs: 0)`) |
| `xb_mod_example` | Reference `.xbmod` Pure-Blood native mod (see [MODDING_GUIDE.md](MODDING_GUIDE.md)) |
