# BeichenMC WebAssembly Plugin SDK (`beichenmc:plugin@0.14.0`)

BeichenMC hosts sandboxed **WebAssembly Component Model (`wasm32-wasip2`)** plugins via `wasmtime`. Plugins compile against the frozen WIT contract in `crates/plugin-host/wit/` using the MIT guest SDK crates (`crates/plugin-bindings` and `crates/plugin-fmt`) and deploy as `<name>.wasm` (or AOT-compiled `<name>.cwasm`) plus an optional `<name>.toml` manifest inside the server's `plugins_dir`.

> Looking to run existing **Paper / Spigot / Bukkit `.jar` plugins** instead of writing a WebAssembly plugin? See [Paper plugin compatibility (optional JVM bridge)](configuration.md#paper-plugin-compatibility-optional-jvm-bridge).

## Packages and ABI Freeze

### Core package (`beichenmc:plugin@0.14.0`)

`crates/plugin-host/wit/` defines the core frozen plugin world. Its text is pinned by `wit_0_14_0_is_frozen` in `crates/plugin-host/tests/wit_surface.rs` (SHA-256 over all `.wit` files in sorted order with `//` comments stripped and whitespace normalized).

- Do not edit a frozen `0.14.0` `.wit` file in place.
- Any API change — additive or breaking — requires bumping the `package` version in every `.wit` file, updating this specification and the SHA-256 pin, and rebuilding plugins against the new package version.
- The host links a single core package version (`0.14.0`). Host binaries and guest `.wasm`/`.cwasm` plugins targeting the same core version ship together.

### Optional extension packages

Each extension package is versioned and frozen independently so existing `beichenmc:plugin@0.14.0` plugins continue running unchanged without importing extensions they do not need:

| Package | Directory | Manifest Gate | Purpose |
|---|---|---|---|
| `beichenmc:gui-context@0.1.0` | `crates/plugin-host/wit-gui-context/` | none | Opaque per-instance GUI identity (`gui-context.current-instance`, `gui-context.event-instance`) for distinguishing overlapping custom menus across click/drag/close callbacks. |
| `beichenmc:arena@0.1.0` | `crates/plugin-host/wit-arena/` | none | Copy-on-write arena region snapshots, Sponge `.schem` template baking, 3D replay recording, and custom entity/loot helpers. |
| `beichenmc:team-nametag@0.1.0` | `crates/plugin-host/wit-team-nametag/` | none | Scoreboard team floating nametag visibility (`team-nametag.set-nametag-visibility`). |
| `beichenmc:skin-mask@0.1.0` | `crates/plugin-host/wit-skin-mask/` | none | Presentation-only player skin masking (`skin-mask.set-skin-hidden`): suppress or restore a player's `textures` property in outgoing player-info entries. |
| `beichenmc:skin-mask-bypass@0.1.0` | `crates/plugin-host/wit-skin-mask-bypass/` | none | Per-viewer bypass for presentation-only skin masking (`skin-mask-bypass.set-skin-mask-bypass`): keep real `textures` in outgoing player-info entries for authorized viewers. |
| `beichenmc:udp@0.1.0` | `crates/plugin-host/wit-udp/` | `[egress] allow-udp-bind = [...]` | Bounded off-tick UDP datagram sockets (refused by default). |
| `beichenmc:world-nbt@0.1.0` | `crates/plugin-host/wit-world-nbt/` | `[world-nbt] allow = true` | Raw NBT access for block entities, quart-granular biomes, entity spawning/merging, passengers, markers, and client block acks (refused by default). |
| `beichenmc:biome-blocks@0.1.0` | `crates/plugin-host/wit-biome-blocks/` | `[world-nbt] allow = true` | Per-block (1x1x1) biome painting (`biome-blocks.set-biome-blocks`) for MC 26.4+ block-resolution biome storage (refused by default). |
| `beichenmc:tick-batch@0.1.0` | `crates/plugin-host/wit-tick-batch/` | none | Optional batched per-tick player/world snapshot callback to collapse high-frequency per-player crossings into one WASM call per tick. |
| `beichenmc:block-physics@0.1.0` | `crates/plugin-host/wit-block-physics/` | none | Optional guest export for synchronous world-physics protection hooks (`block-physics.on-block-piston`, `block-physics.on-block-from-to`, `block-physics.on-block-spread`). |
| `beichenmc:damage@0.1.0` | `crates/plugin-host/wit-damage/` | none | Optional guest export for committed player damage. |
| `beichenmc:enchant@0.1.0` | `crates/plugin-host/wit-enchant/` | none | Optional guest export for synchronous enchanting-table preview-offer vetoes (`enchant.enchant-offers-allowed`). |
| `beichenmc:lunge@0.1.0` | `crates/plugin-host/wit-lunge/` | none | Optional guest export for synchronous spear Lunge cooldown policy (`lunge.lunge-cooldown-ticks`). |
| `beichenmc:item-meta@0.1.0` | `crates/plugin-host/wit-item-meta/` | none | Optional host import for reading item-stack display metadata (`item-meta.get-item-name`) without loading `mc-data` in guest WASM. |
| `beichenmc:db-write@0.1.0` | `crates/plugin-host/wit-db-write/` | `[db]` | Asynchronous, operator-owned prepared statements on a separate pool. |
| `beichenmc:runtime-tuning@0.1.0` | `crates/plugin-host/wit-runtime-tuning/` | none | Optional host import for live view-distance and mob-cap tuning, container memory limit inspection, and zero-generation pregen coverage queries. |
| `beichenmc:hot-restart@0.1.0` | `crates/plugin-host/wit-hot-restart/` | none | Optional guest export for stateful zero-drop hot restarts (`hot-restart.on-hot-save`, `hot-restart.on-hot-restore`). |
| `beichenmc:fluid-regions@0.1.0` | `crates/plugin-host/wit-fluid-regions/` | `[fluid-regions] allow = true` | Temporary, plugin-owned regional fluid physics overrides (`fluid-regions.put`, `fluid-regions.remove`). |

## Type Conventions

Common wire and host-boundary conventions in `types.wit`:

- **`player-id`** (`string`): hyphenated player UUID string.
- **`entity-id`** (`s32`): server network entity ID.
- **`world-id`** (`string`): dimension/level identifier (e.g. `"minecraft:overworld"`, `"minecraft:the_nether"`, `"minecraft:the_end"`, or a custom runtime level key).
- **`text`** (`string`): JSON text component. For MiniMessage formatting without host round-trips, use `beichen_plugin_fmt::minimessage_to_json` in the guest SDK (supports named colors, hex/gradients, rainbow, and standard decorations, and works during `on-enable`).
- **`block-state`** (`string`): canonical block-state string (`"minecraft:oak_stairs[facing=north,half=bottom]"`).
- **`item-stack`** (`list<u8>`): protocol-encoded `ItemStack` bytes. **An empty byte list (`[]`) represents the empty stack (air / count 0)** — protocol decoding rejects `count <= 0`, so both sides map `[]` to air without decoding. This is how `inventory.get-contents` represents empty slots and how `gui.set-item` clears a slot.
- **Structured storage (`storage.get` / `storage.set`)**: UTF-8 YAML bytes (scalars, mappings, and sequences round-trip losslessly).
- **Structured event logs (`log.log-event`)**: JSON-encoded payload string.
- **Deterministic RNG (`extras.rng-u64`)**: returns one 64-bit draw from the host's gameplay RNG stream. Guests wrapping it in a `rand::RngCore` adapter should follow the pinned draw convention (`next_u64` = one host draw, `next_u32` = low 32 bits of one draw, `fill_bytes` = successive little-endian draws).

## Plugin Manifest (`<plugin>.toml`)

Each `<name>.wasm` (or `<name>.cwasm`) may sit alongside a `<name>.toml` manifest declaring commands, permissions, sandbox limits, and privileged capabilities:

```toml
[[command]]
name = "arena"
sub = [
  { path = "lobby" },
  { path = "lobby spawn" },
  { path = "restore", args = [{ name = "id", type = "word" }] },
  { path = "header", exec = false, args = [{ name = "text", type = "greedy" }] },
]

[command-permissions]
"arena lobby" = "arena.host"
"arena restore" = ["arena.host", "arena.admin"]

[permissions]
"arena.join" = "true"
"arena.host" = "op"
"arena.disabled" = "false"

[limits]
memory_mib = 64
call_budget_ms = 25
# fuel_per_call = 50000000   # opt-in deterministic instruction cap
```

### Command trees and merging

- Simple roots may be declared as `commands = ["a", "b"]`, or with full Brigadier trees via `[[command]]` entries (`args` supports typed arguments such as `word`, `phrase`, `greedy`, numeric bounds, selectors, and registries).
- `sub` declares literal subtrees under a root. `path` is a non-empty chain of literal words; the final literal executes by default unless `exec = false`. The final typed argument always executes; intermediate arguments execute only with `exec = true`. Malformed entries log a warning and are skipped without affecting valid siblings.
- A command name may retain a leading `/` (for example `commands = ["/set"]` so players run `//set` while `/set` remains unbound).
- Setting `replaces-builtin = true` on a `[[command]]` entry **merges** the plugin root into a built-in command of the same name instead of skipping it. Built-in literal children keep their handlers and operator thresholds; the plugin adds a bare-root handler, typed `args` chains, and a greedy fallback for unparsed inputs.

### Permission resolution and command visibility

- Permission checks evaluate in order:
  1. Active permissions-provider snapshot (published via `perms.set-player-perms`),
  2. Per-plugin permission cache (`server.set-permission-cache`),
  3. Calling plugin's manifest `[permissions]` default (`"true"`, `"false"`, or `"op"`),
  4. Operator fallback (`op` status).
- `[command-permissions]` controls which declared command paths appear in a player's client command tree and tab-completion responses. Keys omit the leading command slash (use `"/wand"` for `//wand`). An array accepts any listed node; `{ node = "...", parent = "..." }` falls back to `parent` when `node` has no explicit verdict. Top-level `command-permission-op = 2` raises the default op level check from 1 to 2.
- Denied nodes and their subtrees are pruned before per-viewer `commands.hide-node` rules. Updating a player's permission snapshot refreshes only that player's command tree (unchanged snapshots send no packet). Visibility metadata does not replace authorization: plugins should still verify permissions inside `on-command`.

### Sandbox limits and capability gates

- **`memory_mib`**: linear memory cap per plugin instance.
- **`call_budget_ms`** (default `25`): per-call guest CPU budget. Host imports pause the CPU budget; a separate wall-time safety cap bounds stuck callbacks.
- **`defer_periodic_after_ms`** (off by default): for housekeeping plugins only. When previous guest windows in the same tick already meet this wall-time threshold, periodic tasks with a period of two ticks or more run one tick late, then resume their original cadence. Never delays one-shots, every-tick work or synchronous events.
- **`fuel_per_call`** (opt-in): deterministic WASM instruction cap per call. The host enables fuel instrumentation only when at least one loaded manifest sets `fuel_per_call` (fail-closed if requested on an unmetered engine).
- **`[db]`**: `allow = true`, `connection = "<name>"` binds the guest to a named `[db.<name>]` connection from `server.toml` (connection credentials never reach the guest).
- **`[egress]`**: controls outbound HTTP destinations and optional `allow-udp-bind = [...]` bindings for `beichenmc:udp`.
- **`[world-nbt]`**: `allow = true` opts a plugin into `beichenmc:world-nbt`.
- **`[fluid-regions]`**: `allow = true` opts a plugin into `beichenmc:fluid-regions`.

### Custom level bundles

World bundles may be staged under `<world_dir>/<calling-plugin>/`. Custom dimensions under `minecraft:<path>` map to world name `<path>`; other namespaces map to `<namespace>_<path>`.

## Host Function Reference

### `server`

| WIT function | Description |
|---|---|
| `server.send-chat(target: chat-target, message: text)` | Send a JSON text component to all players (`all`), one player (`player`), or the console/command reply buffer (`console`). |
| `server.play-sound(target: chat-target, sound: string, volume: f32, pitch: f32)` | Play a named sound to the specified chat scope. |
| `server.play-sound-at(pos: vec3, sound: string, volume: f32, pitch: f32)` | Play a named sound at a position in the overworld. |
| `server.play-sound-in(%world: world-id, sound: string, pos: vec3, volume: f32, pitch: f32)` | Play a named sound at a position in the given world. |
| `server.play-sound-in-categorized(%world: world-id, sound: string, category: sound-source, pos: vec3, volume: f32, pitch: f32)` | Play a named sound in a specific world and `sound-source` category. |
| `server.spawn-firework(%world: world-id, pos: vec3, spec: firework-spec)` | Launch a firework rocket at `pos` in `%world` (unknown worlds are a no-op). `flight-duration` and detonation `lifetime-ticks` are configured independently; collisions may detonate early. |
| `server.spawn-particle(%world: world-id, pos: vec3, particle: string, count: s32, offset: vec3, speed: f32, override-limiter: bool)` | Broadcast a particle burst in `%world` (32-block radius, or 512 when `override-limiter` is true). |
| `server.spawn-particle-to(player: player-id, %world: world-id, pos: vec3, particle: string, count: s32, offset: vec3, speed: f32, override-limiter: bool)` | Send a particle burst to a single player. |
| `server.spawn-particle-radius(%world: world-id, pos: vec3, particle: string, count: s32, offset: vec3, speed: f32, override-limiter: bool, radius: f64)` | Broadcast a particle burst to receivers within a custom radius. |
| `server.spawn-particle-typed(%world: world-id, pos: vec3, particle: string, data: particle-data, count: s32, offset: vec3, speed: f32, override-limiter: bool)` | Broadcast a particle with typed `particle-data` validated against the particle's codec. |
| `server.spawn-particle-typed-to(player: player-id, %world: world-id, pos: vec3, particle: string, data: particle-data, count: s32, offset: vec3, speed: f32, override-limiter: bool)` | Send a typed particle burst to one player. |
| `server.get-max-players() -> s32` | Configured server maximum player count. |
| `server.tps() -> f64` | Trailing 1-minute server ticks-per-second. |
| `server.online-players() -> list<player-info>` | Lightweight metadata (`player-info`) for all online players. |
| `server.get-player-info(player: string) -> option<player-info>` | Lookup one online player by username or UUID string. |
| `server.set-permission-cache(player: player-id, node: string, value: bool)` | Store a per-plugin permission cache hint for `player`. |
| `server.run-command-as-console(command: string)` | Execute a server command as console. |
| `server.chat-team-prefix() -> option<string>` | Read the active team-chat prefix published by a chat plugin (if any). |
| `server.set-chat-team-prefix(prefix: option<string>)` | Publish or clear the server's team-chat prefix mirror. |
| `server.chat-auto-team-chat(player: player-id) -> bool` | Query whether `player` currently has automatic team-chat routing enabled. |
| `server.env-var(name: string) -> option<string>` | Read one process environment variable. |
| `server.offline-uuid(name: string) -> string` | Compute the deterministic v3 offline-mode UUID (`OfflinePlayer:<name>`). |

### `player`

| WIT function | Description |
|---|---|
| `player.online-players() -> list<player-snapshot>` | Rich state snapshot for every online player. |
| `player.has-permission(player: player-id, node: string) -> bool` | Evaluate a permission node for `player`. |
| `player.explicit-permission(player: player-id, node: string) -> option<bool>` | Return only an explicit permission verdict (`none` if unset, without op fallback). |
| `player.primary-group(player: player-id) -> option<string>` | Player's primary permission group from the active permission snapshot. |
| `player.is-op(player: player-id) -> bool` | True if the player is an operator. |
| `player.op-level(player: player-id) -> u8` | Operator permission level (`0..=4`). |
| `player.teleport(player: player-id, to: location)` | Teleport `player` within their current world (`location.world` is ignored; view yaw/pitch follow `to`). |
| `player.teleport-in(player: player-id, to: location) -> bool` | Teleport `player` to `to`, including across dimensions/worlds. |
| `player.world-of(player: player-id) -> option<world-id>` | Current world ID of `player`. |
| `player.position(player: player-id) -> option<location>` | Current world, position, yaw, and pitch of `player`. |
| `player.velocity(player: player-id) -> option<vec3>` | Current velocity vector of `player`. |
| `player.set-velocity(player: player-id, velocity: vec3)` | Set `player`'s velocity and sync to client. |
| `player.set-game-mode(player: player-id, mode: game-mode)` | Change `player`'s game mode. |
| `player.clear-player(player: player-id)` | Clear inventory, active potion effects, and fire ticks. |
| `player.set-max-health(player: player-id, value: f64)` | Set the player's `max_health` attribute base value. |
| `player.set-health(player: player-id, value: f64)` | Set the player's current health. |
| `player.set-scale(player: player-id, scale: f64)` | Set the player's `scale` attribute base value. |
| `player.set-food(player: player-id, level: s32, saturation: f32)` | Set food level and saturation. |
| `player.add-potion-effect(player: player-id, effect: effect-spec)` | Apply a potion effect. |
| `player.remove-potion-effect(player: player-id, effect: string)` | Remove a named potion effect. |
| `player.has-effect(player: player-id, effect: string) -> option<tuple<s32, s32>>` | Return `(amplifier, duration-ticks)` if the effect is active. |
| `player.xp-level(player: player-id) -> s32` | Current experience level. |
| `player.give-exp-levels(player: player-id, levels: s32)` | Add or subtract experience levels. |
| `player.set-respawn-location(player: player-id, pos: block-pos)` | Set the player's respawn block position. |
| `player.set-fire-ticks(player: player-id, ticks: s32)` | Set remaining fire ticks. |
| `player.kick(player: player-id, reason: text)` | Disconnect the player with a JSON text reason. |
| `player.set-attribute(player: player-id, attribute: string, value: f64)` | Set a generic attribute base value. |
| `player.add-attribute-modifier(player: player-id, attribute: string, modifier: attribute-modifier) -> bool` | Add a permanent attribute modifier. |
| `player.remove-attribute-modifier(player: player-id, attribute: string, id: string) -> bool` | Remove an attribute modifier by ID. |
| `player.reset-attribute(player: player-id, attribute: string) -> bool` | Reset an attribute base value to its registry default. |
| `player.players-within(center: vec3, radius: f64, exclude: player-id) -> list<player-id>` | Online players within `radius` blocks of `center` (excluding `exclude`). |
| `player.get-target-block-exact(player: player-id, max-dist: f64) -> option<block-pos>` | Raycast from the player's eye along their look vector up to `max-dist`. |
| `player.damage(player: player-id, amount: f32)` | Apply generic damage to `player`. |
| `player.respawn(player: player-id) -> bool` | Trigger respawn for a dead online player; false if alive or offline. |
| `player.send-action-bar(player: player-id, message: text)` | Display a JSON text component on the action bar. |
| `player.send-title(player: player-id, title: title-spec)` | Display title, subtitle, and fade/stay timings. |
| `player.get-client-brand-name(player: player-id) -> option<string>` | Client brand string sent during configuration/play. |
| `player.offline-player(name: string) -> option<tuple<player-id, string>>` | Resolve `(uuid, canonical-name)` for a known player from the usercache/playerdata. |
| `player.has-played-before(player: player-id) -> bool` | True if playerdata exists on disk for `player`. |
| `player.set-chat-name(player: player-id, name: option<text>)` | Set or clear a custom display identity used by chat formatting. |
| `player.chat-name(player: player-id) -> option<text>` | Read the current custom chat identity for `player`. |
| `player.set-advancement-name(player: player-id, name: option<text>)` | Override or clear the player name component used in advancement broadcasts. |
| `player.set-chat-team-channel(player: player-id, on: bool)` | Toggle whether `player` is flagged as using automatic team-chat routing. |
| `player.perform-command(player: player-id, command: string) -> string` | Dispatch a command as `player` and return captured output. |
| `player.count-chat-spam(player: player-id)` | Charge one chat message against `player`'s spam throttler. |
| `player.get-fall-distance(player: player-id) -> option<f64>` | Read `player`'s current accumulated fall distance. |
| `player.set-fall-distance(player: player-id, distance: f64)` | Set `player`'s accumulated fall distance. |
| `player.get-absorption(player: player-id) -> option<f32>` | Read current absorption hearts. |
| `player.set-absorption(player: player-id, amount: f32)` | Set current absorption amount. |
| `player.get-flight(player: player-id) -> option<flight>` | Read flight capability (`allow`, `flying`, `fly-speed`). |
| `player.set-flight(player: player-id, flight: flight)` | Update flight capability and sync abilities packet. |
| `player.set-statistic(player: player-id, name: string, value: s32)` | Set a custom or typed player statistic. |
| `player.is-sneaking(player: player-id) -> bool` | True while `player` is sneaking. |
| `player.get-cursor-stack(player: player-id) -> option<item-stack>` | Read the stack currently held on the open container cursor. |
| `player.set-cursor-stack(player: player-id, stack: item-stack)` | Replace the player's cursor stack. |
| `player.set-open-menu-slot(player: player-id, slot: u32, stack: item-stack) -> bool` | Write a raw slot in the player's currently open container menu and flush slot diffs. |
| `player.count-item(player: player-id, item: string) -> s32` | Count total items matching registry name `item` in `player`'s inventory. |
| `player.give-item(player: player-id, item: string, count: u32) -> result<_, string>` | Give `count` of registry item `item` to `player`. |
| `player.get-item-cooldown(player: player-id, group: string) -> s32` | Remaining cooldown ticks for an item cooldown group. |
| `player.set-item-cooldown(player: player-id, group: string, ticks: s32)` | Apply a cooldown in ticks to an item group and notify the client. |
| `player.transfer(player: player-id, host: string, port: u32)` | Send a `ClientboundTransferPacket` redirecting the player to `host:port`. |
| `player.get-client-options(player: player-id) -> option<client-options>` | Client settings (locale, view distance, chat visibility, skin parts, main hand, particle status). |
| `player.get-plugin-channels(player: player-id) -> list<string>` | Plugin channels registered by the client via `minecraft:register`. |
| `player.get-protocol-version(player: player-id) -> option<s32>` | Negotiated Minecraft protocol version. |
| `player.get-connect-host(player: player-id) -> option<connect-host>` | Handshake hostname and port submitted by the client. |
| `player.hide-entity(viewer: player-id, entity: entity-id) -> bool` | Hide an entity (or player) from `viewer`; persists across re-tracking. |
| `player.show-entity(viewer: player-id, entity: entity-id) -> bool` | Reveal a previously hidden entity to `viewer`. |
| `player.hide-tab-entry(viewer: player-id, subject: entity-id) -> bool` | Remove `subject` from `viewer`'s tab list and suppress subsequent tab updates (self-hide refused). |
| `player.show-tab-entry(viewer: player-id, subject: entity-id) -> bool` | Restore `subject` to `viewer`'s tab list. |
| `player.set-hidden-by-default(uuid: string, hidden: bool) -> bool` | Mark a player UUID hidden from future newcomers' join replay, entity tracking, server-list counts/samples, and join/quit broadcasts. |
| `player.is-hidden-by-default(uuid: string) -> bool` | Read whether `uuid` is marked hidden by default. |
| `player.get-remote-address(player: player-id) -> option<tuple<string, u16>>` | Player's remote IP address and port (forwarded address when behind a proxy). |
| `player.get-profile-properties(player: player-id) -> list<profile-property>` | Player's signed profile properties (e.g., skin `textures`). |
| `player.push-resource-pack(player: player-id, id: string, url: string, hash: string, required: bool, prompt: option<text>) -> bool` | Push a server resource pack (`id` = UUID, `hash` = up to 40 hex chars, `prompt` = JSON text). Responses arrive as `resource-pack-status` events. |
| `player.pop-resource-pack(player: player-id, id: option<string>)` | Pop one pushed resource pack by UUID, or all packs when `id` is `none`. |
| `player.set-forced-pose(player: player-id, pose: option<string>) -> bool` | Lock player pose (`standing`, `crouching`, `swimming`, `sleeping`), updating bounding box, eye height, and viewers' metadata; `none` releases. Not persisted. |
| `player.send-block-change(player: player-id, pos: block-pos, state: block-state) -> bool` | Send a client-only fake block update to `player` without mutating the world. |

### `inventory`

| WIT function | Description |
|---|---|
| `inventory.add-item(player: player-id, stack: item-stack)` | Insert `stack` into `player`'s inventory. |
| `inventory.add-item-leftover(player: player-id, stack: item-stack, ender: bool) -> option<item-stack>` | Insert into inventory or ender chest (`ender = true`), returning any unplaced remainder instead of dropping it. |
| `inventory.equip-armor(player: player-id, slot: string, stack: item-stack)` | Equip an armor slot (`"helmet"`, `"chestplate"`, `"leggings"`, `"boots"`). |
| `inventory.get-contents(player: player-id) -> list<item-stack>` | Read all 46 inventory slots in wire order (empty slots are zero-length byte lists). |
| `inventory.set-contents(player: player-id, stacks: list<item-stack>)` | Replace all inventory slots from a 46-slot list. |
| `inventory.get-item(player: player-id, slot: u32) -> option<item-stack>` | Read one slot by wire index. |
| `inventory.set-item(player: player-id, slot: u32, stack: option<item-stack>)` | Set or clear (`none` / empty list) one slot by wire index. |
| `inventory.held-item(player: player-id) -> option<item-stack>` | Stack currently in the player's selected main-hand hotbar slot (`none` when empty). |
| `inventory.set-held-item-slot(player: player-id, slot: s32)` | Change the player's selected hotbar slot (`0..=8`). |
| `inventory.remove-item-count(player: player-id, item: string, count: s32) -> s32` | Remove up to `count` of registry item `item`, returning the count actually removed. |
| `inventory.remove-items(player: player-id, names: list<string>) -> u32` | Remove all stacks matching any registry name in `names`, returning removed stack count. |
| `inventory.remove-items-with-id(player: player-id, key: string, id: string) -> u32` | Remove all stacks whose custom-data string entry `key` equals `id`. |
| `inventory.strip-enchants(player: player-id, enchants: list<string>) -> u32` | Strip listed enchantments across the player's inventory, returning modified stack count. |
| `inventory.add-enchant-level(player: player-id, slot: u32, enchant: string) -> s32` | Increment an enchantment level on `slot` by 1 and return the new level (`0` if unchanged). |
| `inventory.make-item(item: string, count: s32) -> option<item-stack>` | Construct a fresh encoded `item-stack` from registry name and count. |
| `inventory.item-id(stack: item-stack) -> string` | Decode the registry item ID of an encoded `item-stack`. |
| `inventory.item-name(stack: item-stack) -> option<string>` | Decode the registry item name of an encoded `item-stack` (`none` for empty/invalid). |
| `inventory.item-count(stack: item-stack) -> s32` | Decode the count of an encoded `item-stack` (`0` for empty). |
| `inventory.set-item-name(stack: item-stack, name: text) -> item-stack` | Write the `custom_name` JSON text component on `stack`. |
| `inventory.set-item-lore(stack: item-stack, lines: list<text>) -> item-stack` | Write the `lore` component on `stack`. |
| `inventory.set-item-pdc(stack: item-stack, key: string, value: string) -> item-stack` | Write a string entry in the `custom_data` component. |
| `inventory.get-item-pdc(stack: item-stack, key: string) -> option<string>` | Read a string entry from `custom_data` (`none` if absent or non-string). |
| `inventory.set-item-skull-owner(stack: item-stack, skin-owner: string) -> item-stack` | Set the `profile` component skin owner on a player head stack. |
| `inventory.set-item-edible(stack: item-stack, nutrition: s32, saturation: f32, eat-seconds: f32) -> item-stack` | Attach `food` and `consumable` components to make any item edible. |
| `inventory.ender-chest(player: player-id) -> list<item-stack>` | Read all 27 slots of an online player's ender chest. |
| `inventory.set-ender-chest(player: player-id, stacks: list<item-stack>)` | Write an online player's 27-slot ender chest. |
| `inventory.offline-storage(uuid: string, ender: bool) -> list<item-stack>` | Read inventory or ender-chest slots from `<world>/players/data/<uuid>.dat` for an offline player. |
| `inventory.set-offline-storage(uuid: string, ender: bool, stacks: list<item-stack>) -> bool` | Persist modified inventory or ender-chest slots for an offline player. |
| `inventory.add-offline-storage(uuid: string, ender: bool, stack: item-stack) -> option<item-stack>` | Add a stack to an offline player's inventory or ender chest, returning any leftover. |

### `world`

| WIT function | Description |
|---|---|
| `world.list-worlds() -> list<world-info>` | List all currently loaded levels (`id`, folder-style `name`, `dimension-type`). |
| `world.get-block(%world: world-id, pos: block-pos) -> block-state` | Read block state at `pos`. |
| `world.set-block(%world: world-id, pos: block-pos, state: block-state) -> bool` | Write block state without physics; returns `false` if the per-tick write budget (4,096 writes/tick/plugin) is exceeded. |
| `world.get-blocks(%world: world-id, positions: list<block-pos>) -> list<block-state>` | Batch block-state read across multiple positions in one crossing. |
| `world.set-blocks(%world: world-id, changes: list<tuple<block-pos, block-state>>) -> u32` | Batch block-state write (shares the 4,096/tick/plugin budget); returns writes applied. |
| `world.fill(%world: world-id, ops: list<fill-op>)` | Apply a batch of block placements without physics. |
| `world.replace-blocks(%world: world-id, min: block-pos, max: block-pos, matching: list<block-state>, to: block-state) -> u32` | Replace every block in inclusive box `min..=max` matching `matching` with `to` in a single native pass. |
| `world.set-world-border(%world: world-id, border: border-spec)` | Configure world border center, size, damage, buffer, and warning settings. |
| `world.move-world-border(%world: world-id, target-size: f64, seconds: s64, damage-buffer: f64)` | Interpolate world border size smoothly over `seconds` with `damage-buffer`. |
| `world.world-border-size(%world: world-id) -> f64` | Current effective world border diameter. |
| `world.get-world-border(%world: world-id) -> border-spec` | Full world border geometry and damage parameters. |
| `world.set-game-rule(%world: world-id, name: string, value: string)` | Set a gamerule value by snake_case name. |
| `world.get-game-rule(%world: world-id, name: string) -> option<string>` | Read a gamerule's string value (`none` for unknown rule or world). |
| `world.set-time-and-weather(%world: world-id, time: option<s64>, storm: bool, thunder: bool)` | Update world time and storm/thunder flags. |
| `world.get-time(%world: world-id) -> option<s64>` | Current time of day in `%world` (`none` if unknown world). |
| `world.get-weather(%world: world-id) -> option<weather-state>` | Current storm/thunder flags and remaining durations. |
| `world.set-weather(%world: world-id, weather: weather-state)` | Set storm/thunder flags and durations. |
| `world.set-difficulty(%world: world-id, difficulty: difficulty)` | Set server difficulty. |
| `world.difficulty-is-peaceful(%world: world-id) -> bool` | True if difficulty is peaceful. |
| `world.ground-at(%world: world-id, x: s32, z: s32) -> option<vec3>` | Find a safe ground position at `(x, z)`. |
| `world.safe-spawn(%world: world-id, x: s32, z: s32) -> vec3` | Deterministic safe standing coordinate at `(x, z)`. |
| `world.highest-block-y(%world: world-id, x: s32, z: s32) -> s32` | Highest occupied block Y coordinate at `(x, z)`. |
| `world.highest-block-y-with(%world: world-id, x: s32, z: s32, heightmap: string) -> option<s32>` | Highest block Y using a named vanilla heightmap (`none` for unknown world/heightmap). |
| `world.height-range(%world: world-id) -> option<tuple<s32, s32>>` | `(min-y, max-y)` build height range (`max-y` exclusive). |
| `world.get-temperature(%world: world-id, pos: block-pos) -> f64` | Biome temperature at `pos`. |
| `world.biome-at(%world: world-id, pos: block-pos) -> string` | Registry biome name at `pos`. |
| `world.set-spawn-location(%world: world-id, pos: block-pos)` | Set world spawn block position. |
| `world.spawn-location(%world: world-id) -> option<block-pos>` | Read world spawn block position (`none` if unknown world). |
| `world.request-chunk-in(%world: world-id, cx: s32, cz: s32)` | Pin and load chunk `(cx, cz)` in `%world`. |
| `world.release-chunk-in(%world: world-id, cx: s32, cz: s32)` | Release a chunk pin acquired via `world.request-chunk-in`. |
| `world.level-event(%world: world-id, event: s32, pos: block-pos, data: s32)` | Broadcast a level event to players within 64 blocks. |
| `world.set-player-head(%world: world-id, pos: block-pos, name: string)` | Write a player-head block entity profile at `pos`. |
| `world.set-chest-contents(%world: world-id, pos: block-pos, stacks: list<item-stack>, facing: string, half: option<string>, lock: option<player-id>)` | Place and populate a chest (`facing` = cardinal direction, `half` = `"left"`/`"right"` or `none` for single, optional owner lock). |
| `world.set-chest-named(%world: world-id, pos: block-pos, name: text, stacks: list<item-stack>, facing: string) -> bool` | Place a populated chest with a JSON `CustomName` component. |
| `world.chiseled-shelves(%world: world-id, min: block-pos, max: block-pos) -> result<list<block-pos>, string>` | Scan inclusive box `min..=max` for chiseled bookshelf block positions. |
| `world.chiseled-shelf-slots(%world: world-id, pos: block-pos) -> option<list<item-stack>>` | Read the 6 book slots of a chiseled bookshelf. |
| `world.chiseled-shelf-set(%world: world-id, pos: block-pos, slot: u32, stack: item-stack) -> bool` | Set or clear (empty `stack`) one slot of a chiseled bookshelf and update block-state occupancy flags. |
| `world.create-level(key: string, void: bool) -> option<world-id>` | Create or load a runtime overworld-typed level under `key`. |
| `world.create-level-typed(key: string, dimension-type: string, void: bool) -> option<world-id>` | Create or load a runtime level using any vanilla dimension type (`minecraft:the_end`, `minecraft:the_nether`, etc.). |
| `world.create-void-level(key: string, dimension-type: string) -> option<world-id>` | Create a void runtime level of `dimension-type` with no terrain generator and dragon fight suppressed. |
| `world.create-level-from-bundle(key: string, bundle: string, dimension-type: string) -> option<world-id>` | Unpack a ZIP world bundle from the plugin data dir and create the level (dragon fight disabled). |
| `world.unload-level(%world: world-id) -> bool` | Unload a custom runtime level. |
| `world.snapshot-level-files(key: string, name: string) -> result<_, string>` | Flush and snapshot a custom level's dimension folder into `<plugin-data>/level-snapshots/<name>/`. |
| `world.list-level-snapshots() -> list<level-snapshot>` | List saved level snapshots and modification timestamps. |
| `world.remove-level-snapshot(name: string) -> result<_, string>` | Delete a saved level snapshot. |
| `world.restore-level-files(key: string, name: string) -> result<_, string>` | Restore an unloaded custom level from a snapshot (refuses vanilla dimensions and loaded levels). |
| `world.reset-level-files-from-bundle(key: string, bundle: string) -> result<_, string>` | Reset an unloaded custom level from a ZIP bundle (refuses vanilla dimensions and loaded levels). |

### `entity`

| WIT function | Description |
|---|---|
| `entity.spawn(kind: spawn-kind)` | Spawn an entity in the overworld according to `spawn-kind`. |
| `entity.spawn-in(%world: world-id, kind: spawn-kind) -> bool` | Spawn an entity in `%world`; `false` for an unknown world or unsupported variant. |
| `entity.spawn-tracked(%world: world-id, kind: spawn-kind) -> option<entity-id>` | Spawn an entity in `%world` and return its network entity ID. |
| `entity.summon(%world: world-id, kind: string, pos: vec3) -> option<entity-id>` | Summon an entity by registry type name at `pos` and return its entity ID. |
| `entity.remove(id: entity-id)` | Despawn/remove a non-player entity. |
| `entity.teleport(id: entity-id, to: location) -> bool` | Teleport a non-player entity within its current world. |
| `entity.mount(passenger: entity-id, vehicle: entity-id) -> bool` | Mount `passenger` onto `vehicle`. |
| `entity.dismount(id: entity-id)` | Dismount an entity from its current vehicle. |
| `entity.set-pose(id: entity-id, pose: string)` | Set an entity's pose string. |
| `entity.clear-dropped-items(region: bounding-box) -> u32` | Remove dropped item entities inside `region` and return count removed. |
| `entity.count-entities(kind: string, region: bounding-box) -> u32` | Count entities of registry `kind` inside `region`. |
| `entity.count-in-world(%world: world-id) -> u32` | Count all non-player entities currently held in `%world` (`0` for unknown world). |
| `entity.entities-of-kind(%world: world-id, kind: string) -> list<entity-id>` | List entity IDs of registry `kind` in `%world`. |
| `entity.remove-entities-of-kind(%world: world-id, kind: string, region: bounding-box) -> u32` | Remove entities of `kind` inside `region` in `%world` and return count removed. |
| `entity.get-entity-info(id: entity-id) -> option<entity-info>` | Query type, UUID, world, position, velocity, vehicle, and passengers of `id`. |
| `entity.set-entity-velocity(id: entity-id, velocity: vec3) -> bool` | Set velocity on a player or non-player entity. |
| `entity.get-attribute(id: entity-id, attribute: string) -> option<f64>` | Read an entity's attribute value. |
| `entity.set-attribute(id: entity-id, attribute: string, value: f64) -> bool` | Set an entity's attribute base value. |
| `entity.get-equipment(id: entity-id, slot: string) -> option<item-stack>` | Read equipment slot (`"mainhand"`, `"offhand"`, `"head"`, `"chest"`, `"legs"`, `"feet"`, `"body"`, `"saddle"`). |
| `entity.set-equipment(id: entity-id, slot: string, stack: item-stack, drop-chance: f32) -> bool` | Set equipment slot and drop chance (including mob `"body"` and `"saddle"`). |
| `entity.get-health(id: entity-id) -> option<f32>` | Read health for a player or living entity. |
| `entity.set-health(id: entity-id, health: f32) -> bool` | Set health for a non-player living entity. |
| `entity.set-custom-name(id: entity-id, name: option<text>, visible: bool) -> bool` | Set both custom name component and custom-name visibility. |
| `entity.set-custom-name-text(id: entity-id, name: option<text>) -> bool` | Update custom name component without changing visibility. |
| `entity.set-custom-name-visible(id: entity-id, visible: bool) -> bool` | Update custom-name visibility without changing name text. |
| `entity.set-mob-target(mob: entity-id, target: option<entity-id>) -> bool` | Assign or clear a mob's attack target. |
| `entity.tame(mob: entity-id, owner: player-id) -> bool` | Tame a tameable mob for `owner`. |
| `entity.add-mob-effect(mob: entity-id, effect: effect-spec) -> bool` | Apply a potion effect to a living entity. |
| `entity.set-invulnerable(id: entity-id, invulnerable: bool) -> bool` | Toggle entity invulnerability. |
| `entity.set-gravity(id: entity-id, gravity: bool) -> bool` | Toggle gravity on a non-player entity. |
| `entity.set-ai(id: entity-id, ai: bool) -> bool` | Enable or disable AI on a mob (preserves other mob flags). |
| `entity.set-collidable(id: entity-id, collidable: bool) -> bool` | Toggle entity-to-entity pushing for a mob while keeping block collision. |
| `entity.set-age-lock(id: entity-id, locked: bool) -> bool` | Lock or unlock growth aging on ageable mobs/tadpoles. |
| `entity.move-to(id: entity-id, target: entity-id, speed: f64) -> bool` | Instruct a mob's pathfinder to navigate toward a same-world living target. |
| `entity.item-entities(%world: world-id, region: bounding-box) -> list<item-entity-info>` | List dropped item entities inside `region`. |
| `entity.set-item-entity-stack(id: entity-id, stack: item-stack) -> bool` | Replace the item stack carried by a dropped item entity. |
| `entity.break-block-naturally(%world: world-id, pos: block-pos, tool: option<item-stack>) -> bool` | Break block at `pos` as if mined with `tool`, spawning its drops in the world. |
| `entity.break-natural-drops(%world: world-id, pos: block-pos, tool: option<item-stack>) -> option<list<item-stack>>` | Break block at `pos` and return its drops directly instead of spawning them (`none` for air/unbreakable). |
| `entity.set-sign-text(%world: world-id, pos: block-pos, lines: list<text>, front: bool) -> bool` | Set front or back text lines on a sign block entity. |
| `entity.swing-main-hand(player: player-id)` | Broadcast a main-hand swing animation for `player`. |
| `entity.villager-info(id: entity-id) -> option<tuple<string, s32>>` | Query `(profession, level)` of a villager (`none` for non-villagers). |
| `entity.villager-offers(id: entity-id) -> list<merchant-offer>` | Read a villager's merchant trade offers. |
| `entity.set-villager-offers(id: entity-id, offers: list<merchant-offer>) -> bool` | Replace a villager's merchant trade offers (including component predicates). |
| `entity.roll-loot-table(table: string, context: loot-context) -> list<item-stack>` | Evaluate a vanilla or datapack loot table with explicit `loot-context`. |
| `entity.roll-loot-table-for(table: string, origin: vec3, subject: player-id) -> option<list<item-stack>>` | Evaluate a vanilla or datapack loot table bound to `origin` and `subject` (`none` if unknown table or offline subject). |
| `entity.spawn-hat(player: player-id, kind: string, scale: f64, ageable: bool) -> option<entity-id>` | Spawn a configured cosmetic mob mounted on `player`. |
| `entity.spawn-text-display(%world: world-id, pos: vec3, text: text, style-flags: s8, billboard: u8) -> option<entity-id>` | Spawn a text display entity with quick style/billboard flags. |
| `entity.spawn-display(%world: world-id, pos: vec3, spec: display-spec) -> option<entity-id>` | Spawn a block, item, or text display entity with full `display-spec`. |
| `entity.set-display(id: entity-id, spec: display-spec) -> bool` | Update properties on an existing display entity (diffed metadata). |
| `entity.get-display(id: entity-id) -> option<display-spec>` | Read the current `display-spec` of a display entity. |
| `entity.spawn-fireball(shooter: entity-id, pos: vec3, dir: vec3, speed: f64, yield-power: f32, charged: bool) -> option<entity-id>` | Spawn a large fireball owned by `shooter` in the shooter's level. |
| `entity.fireball-info(id: entity-id) -> option<tuple<option<entity-id>, option<tuple<bool, f64>>>>` | Read `(owner, custom-blast-metadata)` for a fireball (`none` for non-fireballs). |
| `entity.redirect-fireball(id: entity-id, owner: entity-id, dir: vec3, speed: f64) -> bool` | Re-assign owner and velocity direction of an existing fireball. |

### `scoreboard` and `bossbar`

| WIT function | Description |
|---|---|
| `scoreboard.apply-team-ops(ops: list<team-op>)` | Apply a batch of scoreboard team upserts, member adds/removes, and clears. |
| `scoreboard.set-sidebar(spec: sidebar-spec)` | Set the global sidebar scoreboard lines (diffed before broadcast). |
| `scoreboard.set-sidebar-values(spec: sidebar-value-spec)` | Set a global sidebar with explicit right-hand fixed value components. |
| `scoreboard.set-player-sidebar-values(player: player-id, spec: sidebar-value-spec)` | Set a per-player sidebar with fixed value components (diffed per viewer). |
| `scoreboard.set-tablist-name(player: player-id, name: option<text>)` | Override or clear a player's tab-list display name. |
| `scoreboard.set-tab-list(spec: tab-list-spec)` | Set the global tab-list header and footer (diffed before broadcast). |
| `scoreboard.send-tab-list(player: player-id, spec: tab-list-spec)` | Send tab-list header and footer to a single player. |
| `scoreboard.set-health-display(spec: health-display-spec)` | Configure below-name and tab-list health display objectives. |
| `scoreboard.set-health-score(player: player-id, score: option<s32>)` | Update or clear a player's displayed health score (`ceil(health + absorption)`). |
| `scoreboard.rank-prefix(player: player-id) -> option<string>` | Read the player's rank prefix from the active permission snapshot. |
| `scoreboard.rank-suffix(player: player-id) -> option<string>` | Read the player's rank suffix from the active permission snapshot. |
| `scoreboard.player-team(player: player-id) -> option<team-info>` | Query the scoreboard team a player belongs to. |
| `scoreboard.set-objective(player: player-id, objective: string, title: text, display: display-slot)` | Create/display a per-player scoreboard objective. |
| `scoreboard.set-score(player: player-id, objective: string, entry: string, score: s32)` | Set a per-player objective entry score. |
| `scoreboard.clear(player: player-id, objective: string)` | Remove a per-player scoreboard objective. |
| `bossbar.show(player: player-id, id: string, title: text, color: color, style: style, progress: f32)` | Show a boss bar to `player`. |
| `bossbar.update(player: player-id, id: string, title: option<text>, progress: option<f32>)` | Update title and/or progress on an existing boss bar. |
| `bossbar.hide(player: player-id, id: string)` | Hide a boss bar from `player`. |

### `gui` and `dialogs`

| WIT function | Description |
|---|---|
| `gui.open(player: player-id, title: text, rows: s32, items: list<gui-item>)` | Open a display-only custom chest menu (`simple` kind); item movement is blocked even without a click handler. |
| `gui.open-free(player: player-id, title: text, rows: s32, items: list<gui-item>)` | Open a free-interaction custom chest menu (`free` kind) supporting item movement. |
| `gui.open-free-slots(player: player-id, title: text, rows: s32, items: list<gui-item>, slots: list<gui-slot>)` | Open a free custom menu with per-slot restrictions (`armor`, `offhand`, `locked`). |
| `gui.open-team-inventory(player: player-id, team: string, title: text, rows: s32, items: list<gui-item>)` | Open a shared team inventory menu (`team-inventory` kind) synced across all viewers on `team`. |
| `gui.team-inventory(team: string) -> list<gui-item>` | Read the live stored slots of `team`'s shared inventory (every accepted click and `gui.set-item` writes through immediately). |
| `gui.set-item(player: player-id, item: gui-item)` | Update or clear (empty `stack`) one slot in `player`'s currently open plugin GUI. |
| `gui.close(player: player-id)` | Close `player`'s open GUI/container. |
| `dialogs.show(player: player-id, dialog: dialog)` | Open a native Minecraft 26.x dialog (`notice`, `multi-action`, `confirmation`, `server-links`, or `dialog-list`); responses arrive via `dialog-response`. |
| `dialogs.clear(player: player-id)` | Close any open dialog (`ClientboundClearDialogPacket`). |

> **Ownership note:** `gui-click` and `menu-close` report `kind = other` and an empty item grid to plugins that did not open that GUI instance. Only the opening plugin receives `gui-click-applied`.

### `recipes`, `commands`, `events`, `scheduler`, `perms`

| WIT function | Description |
|---|---|
| `recipes.add-shaped(recipe: shaped-recipe) -> bool` | Register or replace a shaped crafting recipe scoped to this plugin. |
| `recipes.add-shapeless(recipe: shapeless-recipe) -> bool` | Register or replace a shapeless crafting recipe scoped to this plugin. |
| `recipes.remove(id: string) -> bool` | Remove a plugin-registered recipe by ID. |
| `recipes.clear() -> u32` | Remove all custom recipes registered by this plugin. |
| `recipes.disable-vanilla(id: string) -> bool` | Disable a vanilla crafting recipe by ID and remove it from the recipe book. |
| `recipes.enable-vanilla(id: string) -> bool` | Re-enable a previously disabled vanilla recipe. |
| `commands.hide-node(viewer: player-id, path: string)` | Hide a space-separated command path (and its subtree/aliases) from `viewer`'s command tree and completions. |
| `commands.show-node(viewer: player-id, path: string)` | Undo `commands.hide-node` for `viewer` (idempotent). |
| `commands.hide-nodes(viewer: player-id, paths: list<string>)` | Hide a batch of command paths in a single `Commands` packet. |
| `commands.show-nodes(viewer: player-id, paths: list<string>)` | Reveal a batch of command paths in a single `Commands` packet. |
| `commands.root-names() -> list<string>` | Return all registered top-level command root names (including aliases). |
| `events.register(kind: event-kind, priority: priority, ignore-cancelled: bool) -> u32` | Register an event listener during `on-enable` (calling after `on-enable` traps); returns handler ID. |
| `events.set-listening(kind: event-kind, listening: bool)` | Dynamically mute (`false`) or unmute (`true`) this plugin's handlers for `kind`. |
| `events.register-incoming-channel(channel: string) -> bool` | Subscribe to play-state clientbound custom payloads on `channel` (must be lowercase `ns:path`, <= 32,767 bytes, non-reserved). |
| `events.unregister-incoming-channel(channel: string)` | Unsubscribe from an incoming plugin message channel. |
| `scheduler.run-task-later(delay-ticks: u32) -> u32` | Schedule `on-task` to run once after `delay-ticks` server ticks. |
| `scheduler.run-task-timer(delay-ticks: u32, period-ticks: u32) -> u32` | Schedule `on-task` to repeat every `period-ticks` starting after `delay-ticks`. |
| `scheduler.cancel-task(task: u32)` | Cancel a pending scheduled task (no-op for unknown IDs). |
| `perms.set-player-perms(player: player-id, snapshot: option<perm-snapshot>) -> bool` | Publish or clear a player's permission snapshot (for permissions-provider plugins); refreshes `player`'s command tree only when changed. |

### `storage`, `db`, `egress`, `region-jobs`

| WIT function | Description |
|---|---|
| `storage.get(key: string) -> option<list<u8>>` | Read a plugin key-value entry as UTF-8 YAML bytes. |
| `storage.set(key: string, value: list<u8>)` | Write a plugin key-value entry as UTF-8 YAML bytes. |
| `storage.delete(key: string) -> bool` | Delete a plugin key-value entry. |
| `storage.keys(prefix: string) -> list<string>` | List sorted child keys one level under a dotted YAML prefix. |
| `storage.read-config(name: string) -> option<string>` | Read a UTF-8 config file (e.g. `"config.yml"`) from `<plugins_dir>/<plugin>/`. |
| `storage.append-file(name: string, data: list<u8>) -> result<_, string>` | Queue an asynchronous append to a confined file under `<plugins_dir>/<plugin>/` (creates parent dirs). |
| `storage.write-file(name: string, data: list<u8>) -> result<_, string>` | Queue an asynchronous write to a confined file under `<plugins_dir>/<plugin>/`. |
| `storage.read-file(name: string) -> option<list<u8>>` | Read raw bytes from a confined file under `<plugins_dir>/<plugin>/`. |
| `storage.rename-file(%from: string, to: string) -> result<_, string>` | Queue an asynchronous rename (replaces target) confined to `<plugins_dir>/<plugin>/`. |
| `storage.remove-file(name: string) -> bool` | Wait for queued writes on `name` to settle, then unlink it. |
| `storage.list-files(prefix: string) -> list<string>` | Sorted regular-file names one level under `prefix` (`""` = plugin data root); invalid/missing returns `[]`. |
| `db.query(sql: string, params: list<db-value>) -> result<u64, string>` | Queue a parameterized SQL statement on this plugin's configured `[db.<name>]` pool; returns request ID. |
| `db.take-results() -> list<db-result>` | Drain finished SQL results since the previous call (each delivered once). |
| `egress.http-post(url: string, body: string, content-type: string)` | Fire-and-forget asynchronous HTTP POST on the plugin's egress worker. |
| `egress.http-deliver(requests: list<http-request>, retry: http-retry) -> result<u64, string>` | Queue outbound HTTP requests with bounded retry policy; returns delivery tag. |
| `egress.take-http-outcomes() -> list<http-outcome>` | Drain finished HTTP delivery outcomes since the previous call (each delivered once). |
| `egress.send-plugin-message(player: player-id, channel: string, data: list<u8>)` | Send a clientbound custom-payload plugin message to `player`. |
| `region-jobs.submit(owner: player-id, %world: world-id, op: region-op) -> result<u64, string>` | Queue a paced bulk-edit job (`fill`, `replace`, `set-blocks`, `copy`, `paste`, `undo`, `redo`) paced by `[region_jobs] blocks_per_tick` (~10 ms tick target, separate from the 4,096/tick `world.set-block` budget). |
| `region-jobs.job-status(job: u64) -> option<job-progress>` | Query progress (`kind`, `done`, `total`) of a queued or running region job. |
| `region-jobs.cancel-job(job: u64) -> bool` | Cancel a queued or running region job. |
| `region-jobs.get-clipboard(owner: player-id) -> option<clipboard-volume>` | Read `owner`'s host-side clipboard volume. |
| `region-jobs.set-clipboard(owner: player-id, clip: clipboard-volume) -> result<_, string>` | Replace `owner`'s host-side clipboard volume. |
| `region-jobs.rotate-clipboard(owner: player-id, quarter-turns: u8) -> result<_, string>` | Rotate `owner`'s clipboard clockwise about `+Y` by `1..=3` quarter-turns. |

### `clock`, `log`, `spectator`, `extras`, and `meetups` (block journal & probes)

| WIT function | Description |
|---|---|
| `clock.now-millis() -> s64` | Current Unix epoch timestamp in milliseconds. |
| `log.log(level: level, message: string)` | Emit a log line tagged with the calling plugin's name. |
| `log.log-event(kind: string, payload: string)` | Record a structured telemetry/audit event (`payload` is JSON text). |
| `spectator.force-next-debug-tick(player: player-id, reduced: bool) -> bool` | Reconcile reduced-debug-info state on the next tick (ORs `reduced` with the server's `reduced_debug_info` gamerule). |
| `extras.chunk-ready(cx: s32, cz: s32) -> bool` | True if overworld chunk `(cx, cz)` is loaded/ready. |
| `extras.request-chunk(cx: s32, cz: s32)` | Pin and load overworld chunk `(cx, cz)`. |
| `extras.release-chunk(cx: s32, cz: s32)` | Release an overworld chunk pin. |
| `extras.rng-u64() -> u64` | Draw one 64-bit random value from the host gameplay RNG. |
| `extras.take-pending-deaths() -> list<player-death-event>` | Drain deferred death records triggered while a guest held the host call window. Note: `drops` is empty on deferred deaths (equipment already scattered); if `show-death-message` is `false`, the host suppressed the default broadcast so the plugin may emit `death-message-component` while `show_death_messages` is enabled. |
| `meetups.begin-block-journal(region: bounding-box)` | Arm a block-change rollback journal recording edits inside `region`. |
| `meetups.restore-block-journal(exclude: bounding-box) -> u32` | Disarm the rollback journal and queue restoration of recorded blocks outside `exclude`; returns queued block count. |
| `meetups.journal-restore-pending() -> u32` | Number of journal-restore block writes still queued for paced per-tick drain (`0` when complete). |
| `meetups.tick-section(label: string)` | Record a custom named watchdog/profiler sub-section label during guest execution. |
| `meetups.tick-block-pos(pos: block-pos)` | Attach a block position diagnostic hint to the watchdog probe. |

### Optional extension interfaces

#### `beichenmc:gui-context@0.1.0`

| WIT function | Description |
|---|---|
| `gui-context.current-instance(player: string) -> option<u64>` | Opaque instance ID of the GUI currently open for `player` (`none` if the caller does not own it). |
| `gui-context.event-instance() -> option<u64>` | Opaque instance ID of the GUI that raised the active `gui-click`, `gui-click-applied`, `menu-close`, or `inventory-drag` callback (even if the handler opens another GUI during close). Never treat IDs as wire container IDs. |

#### `beichenmc:arena@0.1.0`

| WIT function | Description |
|---|---|
| `arena.snapshot-region(%world: string, min-x: s32, min-y: s32, min-z: s32, max-x: s32, max-y: s32, max-z: s32, include-entities: bool) -> result<u64, string>` | Capture an immutable copy-on-write snapshot handle covering the given region. |
| `arena.bake-schematic(path: string, dimension-type: string, base-y: s32) -> result<u64, string>` | Synchronously bake a Sponge `.schem` file into a reusable CoW snapshot handle. |
| `arena.start-bake-schematic(path: string, dimension-type: string, base-y: s32) -> result<u64, string>` | Start asynchronous background baking of a `.schem` template; returns a job ID. |
| `arena.poll-bake-schematic(job-id: u64) -> result<option<u64>, string>` | Poll an async schematic bake job (`Ok(none)` while running, `Ok(some(snapshot))` when ready). |
| `arena.restore-snapshot(%world: string, snapshot: u64, target-chunk-x: s32, target-chunk-z: s32, clear-entities: bool, spawn-entities: bool, mark-dirty: bool) -> result<restore-stats, string>` | Restore a CoW snapshot into `%world` at `(target-chunk-x, target-chunk-z)` in sub-millisecond time. |
| `arena.drop-snapshot(snapshot: u64) -> bool` | Release a snapshot handle. |
| `arena.set-chest-loot-table(%world: string, x: s32, y: s32, z: s32, loot-table: string, seed: option<s64>) -> bool` | Bind a vanilla loot table and optional seed to a chest block entity. |
| `arena.set-villager-data(entity-id: s32, profession: string, level: s32, xp: s32) -> bool` | Set a villager's profession, level, and experience. |
| `arena.spawn-item-frame(%world: string, x: s32, y: s32, z: s32, facing: string, item-name: string, fixed: bool) -> option<s32>` | Spawn a fixed or movable item frame displaying `item-name`. |
| `arena.set-end-gateway-exit(%world: string, x: s32, y: s32, z: s32, exit-x: s32, exit-y: s32, exit-z: s32, exact: bool) -> bool` | Configure an End gateway block entity's destination coordinates and exact-teleport flag. |
| `arena.reset-warden-warning(player: string) -> bool` | Reset `player`'s warden shrieker warning level. |
| `arena.set-mob-persistent(entity-id: s32, persistent: bool) -> bool` | Mark a mob persistent so natural despawning ignores it. |
| `arena.set-glowing(entity-id: s32, glowing: bool) -> bool` | Toggle the glowing outline metadata flag on an entity. |
| `arena.is-creative-menu-item(item-name: string) -> bool` | True if `item-name` is a standard creative-inventory item. |
| `arena.start-run-replay(%world: string, snapshot: u64, target-chunk-x: s32, target-chunk-z: s32, player: string, run-id: string, meta-json: string) -> bool` | Begin recording a single-player arena run 3D replay. |
| `arena.record-run-replay-event(run-id: string, kind: string, label: string) -> bool` | Append a timestamped timeline event marker to an active 3D replay. |
| `arena.start-match-replay(%world: string, snapshot: u64, origin-chunk-x: s32, origin-chunk-z: s32, mode: string, run-id: string, roster-json: string, meta-json: string) -> bool` | Begin recording a multi-player arena match 3D replay. |
| `arena.start-world-replay(worlds: list<string>, half-size: u32, mode: string, run-id: string, roster-json: string, meta-json: string) -> bool` | Begin recording a multi-dimension live-world 3D replay. |
| `arena.add-replay-participant(run-id: string, uuid: string, name: string, color: u32) -> bool` | Register an additional participant on an in-progress 3D replay. |
| `arena.finish-run-replay(run-id: string, summary-json: string) -> bool` | Finalize and flush an active 3D replay file with summary metadata. |

#### `beichenmc:team-nametag@0.1.0`

| WIT function | Description |
|---|---|
| `team-nametag.set-nametag-visibility(team: string, visibility: nametag-visibility)` | Update a scoreboard team's floating nametag visibility (`always`, `never`, `for-other-teams`) and broadcast team parameters. |

#### `beichenmc:skin-mask@0.1.0`

| WIT function | Description |
|---|---|
| `skin-mask.set-skin-hidden(player: string, hidden: bool)` | Suppress (`hidden = true`) or restore (`hidden = false`) a player's skin textures in the player-info entries sent to viewers, and re-broadcast the entry to online viewers immediately. Presentation only: the authoritative login profile is never modified and no property is fabricated, so revealing restores the real `textures` property. Repeating the current state (or naming an offline player) is a no-op. |

#### `beichenmc:skin-mask-bypass@0.1.0`

| WIT function | Description |
|---|---|
| `skin-mask-bypass.set-skin-mask-bypass(viewer: string, bypass: bool)` | Grant (`bypass = true`) or revoke (`bypass = false`) a viewer's bypass of presentation-only skin masking. While enabled, outgoing player-info entries sent to `viewer` retain real `textures` even for subjects with `skin_hidden = true`. Changing the flag immediately refreshes currently skin-hidden subjects visible to that viewer only; repeating the current state (or naming an offline/invalid player) is a no-op. |

#### `beichenmc:udp@0.1.0`

| WIT function | Description |
|---|---|
| `udp.bind(bind-addr: string) -> result<tuple<u64, string>, string>` | Bind a host-managed non-blocking UDP socket matching `[egress] allow-udp-bind`; returns `(handle, local-addr)`. |
| `udp.close(handle: u64)` | Close a bound UDP socket handle. |
| `udp.recv-batch(handle: u64, max-count: u32) -> list<datagram>` | Non-blocking drain of up to `max-count` received UDP datagrams. |
| `udp.send-batch(handle: u64, datagrams: list<datagram>) -> u32` | Queue a batch of outbound UDP datagrams off the tick thread; returns count accepted. |

#### `beichenmc:world-nbt@0.1.0`

| WIT function | Description |
|---|---|
| `world-nbt.get-block-entities(%world: string, positions: list<block-pos>) -> list<option<list<u8>>>` | Read raw NBT bytes for block entities at `positions`. |
| `world-nbt.get-section-block-entities(%world: string, sx: s32, sy: s32, sz: s32) -> list<tuple<block-pos, list<u8>>>` | Read all block entities in chunk section `(sx, sy, sz)` as raw NBT. |
| `world-nbt.set-block-entities(%world: string, entries: list<tuple<block-pos, list<u8>>>) -> u32` | Write raw block-entity NBT entries into `%world`. |
| `world-nbt.set-biomes(%world: string, entries: list<tuple<block-pos, string>>) -> u32` | Set biome registry IDs at the given 4x4x4 quart coordinates `(qx, qy, qz)`. |
| `world-nbt.get-entity-nbt(%world: string, uuid: string) -> option<list<u8>>` | Serialize a live entity's NBT by UUID. |
| `world-nbt.spawn-entity-nbt(%world: string, uuid: string, x: f64, y: f64, z: f64, yaw: f32, pitch: f32, copy-from: option<string>, nbt: list<u8>) -> option<s32>` | Spawn an entity from raw NBT (optionally cloning state from `copy-from` UUID). |
| `world-nbt.merge-entity-nbt(%world: string, uuid: string, has-move: bool, rel-flags: u8, x: f64, y: f64, z: f64, yaw: f32, pitch: f32, nbt: list<u8>) -> bool` | Merge raw NBT fields (and optional absolute/relative move) into an existing entity. |
| `world-nbt.set-entity-passengers(%world: string, vehicle-uuid: string, op: u8, passenger-uuids: list<string>) -> bool` | Set, add, or remove entity passengers on a vehicle by UUID. |
| `world-nbt.delete-entity-by-uuid(%world: string, uuid: string) -> bool` | Remove an entity by UUID. |
| `world-nbt.list-markers(%world: string) -> list<entity-nbt-info>` | List all `minecraft:marker` entities and their NBT payloads in `%world`. |
| `world-nbt.tick-blocks(%world: string, positions: list<block-pos>) -> u32` | Trigger immediate block ticks at `positions`. |
| `world-nbt.ack-block-changes(player: string, sequence: s32)` | Send a block-change sequence acknowledgment to `player`. |
| `world-nbt.set-movement-bypass(player: string, bypass: bool)` | Temporarily enable or disable server movement validation for `player`. |

#### `beichenmc:biome-blocks@0.1.0`

| WIT function | Description |
|---|---|
| `biome-blocks.set-biome-blocks(%world: string, entries: list<tuple<block-pos, string>>) -> u32` | Paint biome registry IDs at exact 1x1x1 block coordinates `(x, y, z)` in `%world` (MC 26.4+), mark affected chunks dirty, and broadcast `ChunksBiomes` packets to tracking players. Requires `[world-nbt] allow = true`. |

#### `beichenmc:fluid-regions@0.1.0`

| WIT function | Description |
|---|---|
| `fluid-regions.put(dimension: string, key: string, min: point, max: point, physics: rules, ticks: u32) -> result<_, string>` | Create or renew a temporary, plugin-owned fluid physics override over the inclusive cuboid `[min, max]` in `dimension` for `ticks` ticks. Errors leave any prior lease intact. |
| `fluid-regions.remove(dimension: string, key: string) -> bool` | Remove a plugin-owned fluid physics override by `key` in `dimension`; returns `true` if removed. |

Types: `point { x: s32, y: s32, z: s32 }`, `rules { evaporate-water: bool, lava-delay: u16, lava-drop: u8, lava-slope: u8, contain-lava: bool }`.

#### `beichenmc:damage@0.1.0`

`damage.on-committed(hit: receipt)` observes a player hit after all vetoes, mitigation and health writes, before death or totem handling. `victim` and the optional responsible player `attacker` are UUIDs; `cause` and optional `direct-type` are registry names. `dealt` is actual health lost (excluding overkill); `absorbed` counts lost absorption hearts in health points. An absorption-only hit reports zero `dealt`. Cancelled hits and hits that change neither value produce no receipt. Like other nested notifications, hits raised by guest host calls are delivered in order when the guest returns, not reentrantly. This callback cannot cancel damage.

#### `beichenmc:enchant@0.1.0`

`enchant.enchant-offers-allowed(offers: list<preview-offer>) -> list<bool>` is a synchronous guest export consulted when an enchanting menu's three preview buttons have been priced, before the costs and clues reach the client. One call carries every priced button in button order: `shelves` is the raw (unclamped) count of bookshelves feeding the table, and `hint` is the button's clue enchantment registry name (empty when the button has no clue). The reply carries one verdict per offer: `true` keeps the preview, `false` clears that button's preview (cost `0`, clues `-1`), which also makes the click path refuse the button, so no experience levels or lapis can be charged for a vetoed offer. A short reply treats the missing tail as allowed; with several exporting guests the verdicts are AND-folded per slot, and a guest that traps contributes no vetoes. Guests that do not export this interface (and servers with no such guest loaded) keep vanilla previews unchanged.

#### `beichenmc:lunge@0.1.0`

`lunge.lunge-cooldown-ticks(player: string, level: s32) -> s32` is a synchronous guest export consulted when a piercing spear attack has non-empty post-piercing-attack effects (e.g., `minecraft:lunge`) and the player is not currently on the shared `minecraft:lunge` cooldown. Returning `0` (or negative) leaves vanilla behavior unchanged; returning a positive tick count applies that shared `minecraft:lunge` server cooldown after the lunge fires (blocking subsequent lunge impulses, exhaustion, durability loss, and sounds without blocking normal spear stab damage) and sends visual cooldown sweeps across all seven spear item IDs, clearing them on expiry. With several exporting guests the maximum non-negative tick count wins, and a guest that traps contributes `0`. Guests that do not export this interface keep vanilla behavior unchanged.

#### `beichenmc:db-write@0.1.0`

`db-write.execute(statement: string, params: list<string>) -> result<u64, string>` submits a single named operation. The result ID, limits and result queue are shared with `db.query`; collect the eventual outcome using `db.take-results`. Successful submission does **not** mean the operation succeeded.

The manifest must grant `[db] allow = true`, a read `connection` and a distinct `write-connection`. The operator configures a separate, least-privilege `[db.<writer>]` pool with `url_file`, `write_plugin` (the exact plugin ID) and `[db.<writer>.statements]` mapping each accepted name to a prepared statement. Guest parameters are bound to `?` placeholders as text, never substituted into SQL. A writer pool cannot be used through `db.query`. Omit the writer for read-only access.

#### `beichenmc:block-physics@0.1.0`

| Export | Description |
|---|---|
| `block-physics.on-block-piston(%world: string, piston: block-pos, direction: u8, extending: bool, moved-from: list<block-pos>, moved-to: list<block-pos>, destroyed: list<block-pos>) -> bool` | Synchronous piston extend/retract veto hook. Return `true` to cancel the piston move. |
| `block-physics.on-block-from-to(%world: string, from-pos: block-pos, to-pos: block-pos, fluid: string) -> bool` | Synchronous fluid flow (`minecraft:water`, `minecraft:lava`) veto hook. Return `true` to cancel the flow. |
| `block-physics.on-block-spread(%world: string, source: block-pos, target: block-pos, block: string) -> bool` | Synchronous fire spread / burnout / lava ignition veto hook. Return `true` to cancel the spread. |

#### `beichenmc:item-meta@0.1.0`

| Function | Description |
|---|---|
| `item-meta.get-item-name(stack: list<u8>) -> option<string>` | Read the `custom_name` JSON text component of a protocol-encoded `item-stack`, or `none` if unset. |

#### `beichenmc:hot-restart@0.1.0`

| Export | Description |
|---|---|
| `hot-restart.on-hot-save() -> result<list<u8>, string>` | Optional guest export invoked before quiesce on the outgoing worker to serialize live in-memory plugin state into the hot-restart `memfd` snapshot. Host-sanitized before transfer: at most 4 MiB per plugin, 256 entries and 64 MiB aggregate, unique non-empty plugin ids, save order preserved; oversized, duplicate or excess entries are dropped with a warning and the restart continues. Guests that do not export this interface (and native modes without the save hook) simply carry no state and start fresh from `on-enable`. |
| `hot-restart.on-hot-restore(state: list<u8>) -> result<_, string>` | Optional guest export invoked on the replacement worker immediately after `on-enable` and live player adoption to restore the state returned at save time. Dispatch follows plugin load order; the first valid entry per plugin id wins and unmatched plugins are not called. |

## WIT type index

Every record, enum, variant, flags, resource, and type alias across `beichenmc:plugin@0.14.0` and the optional extension packages. Event payload records (`<case>-event`) are documented in the [Events](#events) table below. `crates/plugin-host/tests/wit_surface.rs` verifies this index stays in exact sync with the `.wit` definitions.

| Interface | Type | Kind | Members |
|---|---|---|---|
| `commands` | `sender-kind` | enum | `player`, `console` |
| `commands` | `command-sender` | record | `kind`, `player`, `name` |
| `db` | `db-value` | variant | `null`, `int`, `real`, `text`, `bytes` |
| `db` | `db-outcome` | variant | `rows`, `error` |
| `db` | `db-result` | record | `request-id`, `outcome` |
| `dialogs` | `single-option-entry` | record | `id`, `display`, `initial` |
| `dialogs` | `toggle-input` | record | `key`, `label`, `initial`, `on-true`, `on-false` |
| `dialogs` | `text-input` | record | `key`, `label`, `label-visible`, `width`, `initial`, `max-length`, `multiline` |
| `dialogs` | `single-option-input` | record | `key`, `label`, `label-visible`, `width`, `options` |
| `dialogs` | `number-range-input` | record | `key`, `label`, `label-format`, `width`, `start`, `end`, `initial`, `step` |
| `dialogs` | `dialog-input` | variant | `toggle`, `text`, `single-option`, `number-range` |
| `dialogs` | `plain-message` | record | `contents`, `width` |
| `dialogs` | `item-body` | record | `item`, `description`, `show-decorations`, `show-tooltip`, `width`, `height` |
| `dialogs` | `dialog-body` | variant | `plain`, `item` |
| `dialogs` | `dialog-action` | variant | `custom`, `dynamic-custom`, `open-url`, `run-command`, `suggest-command`, `change-page`, `copy-to-clipboard`, `dynamic-run-command` |
| `dialogs` | `dialog-button` | record | `label`, `width`, `tooltip`, `action` |
| `dialogs` | `dialog-common` | record | `title`, `external-title`, `can-close-with-escape`, `pause`, `after-action`, `body`, `inputs` |
| `dialogs` | `after-action` | enum | `close`, `none`, `wait-for-response` |
| `dialogs` | `notice-dialog` | record | `common`, `action` |
| `dialogs` | `multi-action-dialog` | record | `common`, `buttons`, `exit-action`, `columns` |
| `dialogs` | `confirmation-dialog` | record | `common`, `yes`, `no` |
| `dialogs` | `server-links-dialog` | record | `common`, `exit-action`, `columns`, `button-width` |
| `dialogs` | `dialog-holder-set` | variant | `tag`, `ids` |
| `dialogs` | `dialog-list-dialog` | record | `common`, `dialogs`, `exit-action`, `columns`, `button-width` |
| `dialogs` | `dialog` | variant | `notice`, `multi-action`, `confirmation`, `server-links`, `dialog-list` |
| `egress` | `http-header` | record | `name`, `value` |
| `egress` | `http-request` | record | `method`, `url`, `headers`, `body`, `timeout-secs` |
| `egress` | `http-retry` | record | `max-attempts`, `on-rate-limit`, `on-server-error`, `backoff-ms`, `max-retry-wait-ms`, `max-total-wait-ms` |
| `egress` | `http-outcome` | record | `tag`, `completed`, `attempts`, `status`, `rate-limited`, `transport-error`, `headers`, `body` |
| `entity` | `entity-info` | record | `kind`, `uuid`, `world`, `pos`, `velocity`, `vehicle`, `passengers` |
| `entity` | `item-entity-info` | record | `id`, `pos`, `stack` |
| `entity` | `merchant-offer` | record | `base-cost-a`, `cost-b`, `result`, `uses`, `max-uses`, `xp`, `reward-exp`, `special-price-diff`, `demand`, `price-multiplier`, `base-cost-a-predicate`, `cost-b-predicate` |
| `entity` | `loot-context` | record | `origin`, `killer`, `tool`, `killed-by-lightning` |
| `entity` | `billboard` | enum | `fixed`, `vertical`, `horizontal`, `center` |
| `entity` | `item-display-context` | enum | `none`, `thirdperson-lefthand`, `thirdperson-righthand`, `firstperson-lefthand`, `firstperson-righthand`, `head`, `gui`, `ground`, `fixed` |
| `entity` | `text-alignment` | enum | `center`, `left`, `right` |
| `entity` | `display-transform` | record | `translation`, `scale`, `left-rotation`, `right-rotation` |
| `entity` | `display-light` | record | `block`, `sky` |
| `entity` | `display-item` | record | `stack`, `context` |
| `entity` | `display-text` | record | `text`, `line-width`, `background`, `text-opacity`, `shadow`, `see-through`, `default-background`, `alignment` |
| `entity` | `display-content` | variant | `block`, `item`, `text` |
| `entity` | `display-spec` | record | `content`, `transform`, `billboard`, `brightness`, `view-range`, `shadow-radius`, `shadow-strength`, `width`, `height`, `glow-color`, `teleport-duration`, `interpolation-delay`, `interpolation-duration` |
| `events` | `entity-ref` | variant | `player`, `entity` |
| `events` | `spawn-reason` | enum | `natural`, `spawner`, `spawner-egg`, `chunk-generation`, `breeding`, `structure`, `patrol`, `raid`, `reinforcement`, `command`, `scripted`, `other` |
| `events` | `resource-pack-status` | enum | `successfully-loaded`, `declined`, `failed-download`, `accepted`, `downloaded`, `invalid-url`, `failed-reload`, `discarded` |
| `events` | `interact-action` | enum | `left-click-block`, `right-click-block`, `left-click-air`, `right-click-air`, `physical` |
| `events` | `block-face` | enum | `down`, `up`, `north`, `south`, `west`, `east` |
| `events` | `hand` | enum | `main-hand`, `off-hand` |
| `events` | `click-type` | enum | `left`, `right`, `shift-left`, `shift-right`, `number-key`, `swap-offhand`, `drop`, `drop-all`, `other` |
| `events` | `gui-click-result` | enum | `cancel`, `allow`, `close` |
| `events` | `gui-kind` | enum | `other`, `simple`, `free`, `team-inventory` |
| `events` | `respawn-choice` | variant | `default`, `spectate` |
| `events` | `potion-effect-action` | enum | `added`, `changed`, `removed`, `cleared`, `expired` |
| `events` | `menu-kind` | enum | `player`, `crafting`, `chest`, `enchant`, `anvil`, `smithing`, `grindstone`, `brewing`, `furnace`, `blast-furnace`, `smoker`, `shulker`, `ender-chest`, `entity-chest`, `mount-inventory`, `stonecutter`, `loom`, `cartography`, `gui`, `team-inventory`, `merchant`, `beacon`, `lectern`, `hopper`, `dispenser`, `crafter`, `free-gui` |
| `events` | `merchant-offer` | type | — |
| `events` | `entity-remove-cause` | enum | `death`, `despawn`, `drop`, `enter-block`, `explode`, `hit`, `merge`, `out-of-world`, `pickup`, `player-quit`, `plugin`, `transformation`, `unload`, `discard`, `dimension-change` |
| `events` | `inventory-slot-change` | record | `slot`, `before`, `after` |
| `events` | `event` | variant | see the Events table (one case per event) |
| `events` | `event-kind` | enum | see the Events table (one case per event) |
| `events` | `portal-kind` | enum | `nether`, `end`, `end-gateway` |
| `gui` | `gui-slot` | record | `slot`, `kind` |
| `gui` | `gui-slot-kind` | variant | `armor`, `offhand`, `locked` |
| `log` | `level` | enum | `trace`, `debug`, `info`, `warn`, `error` |
| `perms` | `perm-node` | record | `permission`, `value` |
| `perms` | `perm-snapshot` | record | `nodes`, `primary-group`, `prefix`, `suffix`, `weight` |
| `player` | `profile-property` | record | `name`, `value`, `signature` |
| `recipes` | `ingredient` | variant | `item`, `tag` |
| `recipes` | `shaped-recipe` | record | `id`, `pattern`, `keys`, `output` |
| `recipes` | `shapeless-recipe` | record | `id`, `ingredients`, `output` |
| `region-jobs` | `job-kind` | enum | `fill`, `replace`, `set-blocks`, `copy`, `cut`, `paste`, `undo`, `redo` |
| `region-jobs` | `weighted-state` | record | `weight`, `state` |
| `region-jobs` | `fill-op` | record | `min`, `max`, `pattern` |
| `region-jobs` | `replace-op` | record | `min`, `max`, `mask`, `pattern` |
| `region-jobs` | `copy-op` | record | `min`, `max`, `origin`, `cut` |
| `region-jobs` | `paste-op` | record | `at`, `skip-air` |
| `region-jobs` | `region-op` | variant | `fill`, `replace`, `set-blocks`, `copy`, `paste`, `undo`, `redo` |
| `region-jobs` | `clipboard-volume` | record | `width`, `height`, `length`, `offset`, `palette`, `cells`, `block-entities` |
| `region-jobs` | `job-progress` | record | `kind`, `done`, `total` |
| `scoreboard` | `display-slot` | enum | `list`, `sidebar`, `below-name` |
| `scoreboard` | `team-info` | record | `name`, `prefix`, `suffix`, `color` |
| `scoreboard` | `sidebar-value-line` | record | `text`, `value` |
| `scoreboard` | `sidebar-value-spec` | record | `objective`, `title`, `rows` |
| `bossbar` | `color` | enum | `pink`, `blue`, `red`, `green`, `yellow`, `purple`, `white` |
| `bossbar` | `style` | enum | `solid`, `segmented-6`, `segmented-10`, `segmented-12`, `segmented-20` |
| `types` | `player-id` | type | — |
| `types` | `entity-id` | type | — |
| `types` | `world-id` | type | — |
| `types` | `text` | type | — |
| `types` | `block-state` | type | — |
| `types` | `item-stack` | type | — |
| `types` | `vec3` | record | `x`, `y`, `z` |
| `types` | `block-pos` | record | `x`, `y`, `z` |
| `types` | `location` | record | `world`, `pos`, `yaw`, `pitch` |
| `types` | `priority` | enum | `lowest`, `low`, `normal`, `high`, `highest`, `monitor` |
| `types` | `game-mode` | enum | `survival`, `creative`, `adventure`, `spectator` |
| `types` | `chat-target` | variant | `all`, `player`, `console` |
| `types` | `effect-spec` | record | `effect`, `duration-ticks`, `amplifier`, `ambient`, `show-particles`, `show-icon` |
| `types` | `title-spec` | record | `title`, `subtitle`, `fade-in-ticks`, `stay-ticks`, `fade-out-ticks` |
| `types` | `firework-shape` | enum | `small-ball`, `large-ball`, `star`, `creeper`, `burst` |
| `types` | `firework-spec` | record | `shape`, `colors`, `fade-colors`, `trail`, `flicker`, `flight-duration`, `lifetime-ticks` |
| `types` | `spawn-kind` | variant | `tnt-minecart`, `hologram`, `splash-potion`, `falling-block`, `projectile`, `explosion`, `dropped-item`, `structure`, `mob`, `xp-orb`, `falling-block-no-drop` |
| `types` | `border-spec` | record | `center-x`, `center-z`, `size`, `damage-amount`, `damage-buffer`, `warning-distance`, `warning-time-ticks` |
| `types` | `fill-op` | record | `pos`, `state` |
| `types` | `bounding-box` | record | `min`, `max` |
| `types` | `team-upsert` | record | `name`, `prefix`, `color`, `friendly-fire` |
| `types` | `team-member` | record | `team`, `entry` |
| `types` | `team-op` | variant | `upsert`, `add-member`, `remove-member`, `clear` |
| `types` | `sidebar-spec` | record | `objective`, `title`, `lines` |
| `types` | `tab-list-spec` | record | `header`, `footer` |
| `types` | `health-display-spec` | record | `below-name`, `tab`, `below-objective`, `tab-objective`, `below-numbers`, `numbers`, `red-tab-number` |
| `types` | `gui-item` | record | `slot`, `stack` |
| `types` | `player-snapshot` | record | `player`, `name`, `game-mode`, `pos`, `health`, `absorption`, `max-health`, `food-level`, `held-slot`, `main-hand`, `ping-ms`, `team`, `in-water`, `in-duel`, `has-host-permission`, `is-staff` |
| `types` | `player-info` | record | `uuid`, `name`, `eid`, `ping-ms`, `game-mode`, `world`, `x`, `y`, `z`, `op` |
| `types` | `difficulty` | enum | `peaceful`, `easy`, `normal`, `hard` |
| `types` | `weather-state` | record | `storm`, `thundering`, `clear-duration`, `rain-duration`, `thunder-duration` |
| `types` | `world-info` | record | `id`, `name`, `dimension-type` |
| `types` | `flight` | record | `allow`, `flying`, `fly-speed` |
| `types` | `attribute-operation` | enum | `add-value`, `add-multiplied-base`, `add-multiplied-total` |
| `types` | `attribute-modifier` | record | `id`, `amount`, `operation` |
| `types` | `particle-data` | variant | `none`, `dust`, `dust-transition`, `color`, `spell`, `power`, `block-state`, `item` |
| `types` | `sound-source` | enum | `master`, `music`, `records`, `weather`, `blocks`, `hostile`, `neutral`, `players`, `ambient`, `voice`, `ui` |
| `types` | `chat-visibility` | enum | `full`, `system`, `hidden` |
| `types` | `main-hand` | enum | `left`, `right` |
| `types` | `particle-status` | enum | `all`, `decreased`, `minimal` |
| `types` | `client-options` | record | `locale`, `view-distance`, `chat-visibility`, `chat-colors`, `skin-parts`, `main-hand`, `text-filtering`, `allow-listings`, `particle-status` |
| `types` | `connect-host` | record | `host`, `port` |
| `world` | `level-snapshot` | record | `name`, `modified-ms` |
| `arena` | `restore-stats` | record | `chunks-total`, `chunks-restored`, `chunks-skipped`, `sections-restored`, `block-entities-restored`, `entities-cleared`, `entities-spawned`, `elapsed-us` |
| `team-nametag` | `nametag-visibility` | enum | `always`, `never`, `for-other-teams` |
| `udp` | `datagram` | record | `peer`, `data` |
| `world-nbt` | `block-pos` | record | `x`, `y`, `z` |
| `world-nbt` | `entity-nbt-info` | record | `uuid`, `kind`, `x`, `y`, `z`, `nbt` |
| `fluid-regions` | `point` | record | `x`, `y`, `z` |
| `fluid-regions` | `rules` | record | `evaporate-water`, `lava-delay`, `lava-drop`, `lava-slope`, `contain-lava` |
| `biome-blocks` | `block-pos` | record | `x`, `y`, `z` |
| `block-physics` | `block-pos` | record | `x`, `y`, `z` |
| `damage` | `receipt` | record | `victim`, `attacker`, `cause`, `direct-type`, `dealt`, `absorbed` |
| `enchant` | `preview-offer` | record | `shelves`, `hint` |

## Events

Every case of `variant event` carries read-only context fields plus mutable output fields (including `cancelled: bool` when cancellable). Periodic timers use `scheduler.run-task-timer` rather than a per-second event.

| Event case | Record fields | Mutable / Behavior |
|---|---|---|
| `player-join` | `player` | Observe-only. |
| `player-quit` | `player` | Observe-only. |
| `async-chat` | `player`, `message`, `cancelled` | `message`, `cancelled`. |
| `player-command-preprocess` | `player`, `name`, `args`, `cancelled` | `name`, `args`, `cancelled` (runs before command dispatch). |
| `entity-damage` | `victim` (`entity-ref`), `entity-type`, `damager`, `direct`, `cause`, `amount`, `cancelled` | `amount`, `cancelled`. |
| `player-death` | `player`, `killer`, `cause`, `pos`, `drops`, `keep-drops`, `show-death-message`, `death-message` (plain), `death-message-component` (JSON `text`) | `keep-drops` (`false` suppresses drops), `show-death-message` (`false` suppresses broadcast). |
| `block-break` | `player`, `pos`, `state`, `cancelled` | `cancelled`. |
| `block-place` | `player`, `pos`, `state`, `cancelled` | `cancelled`. |
| `player-interact` | `player`, `action` (`interact-action`), `pos`, `face`, `hand`, `item`, `cancelled` | `cancelled` (covers left/right click on block or air, and physical pressure plates). |
| `player-animation` | `player`, `item` | Observe-only (arm swing). |
| `player-item-consume` | `player`, `item-name`, `item`, `cancelled` | `cancelled`. |
| `player-teleport` | `player`, `to`, `cancelled` | `cancelled`. |
| `player-move` | `player`, `to`, `cancelled` | `cancelled`. |
| `player-portal` | `player`, `portal` (`portal-kind`), `cancelled` | `cancelled`. |
| `entity-portal` | `entity`, `portal` (`portal-kind`), `cancelled` | `cancelled` (keeps non-player entity or ridden vehicle in its dimension; dispatched only while listened). |
| `projectile-hit` | `shooter`, `hit-entity`, `hit-block`, `item-name` | Observe-only (`shooter` may be `none` on block hits; see `projectile-impact` for full hit identity including ownerless entity hits). |
| `projectile-impact` | `projectile`, `shooter`, `hit-entity`, `hit-block` | Observe-only (all entity and block impacts, including ownerless projectiles). |
| `projectile-launch` | `projectile`, `shooter`, `kind` | Observe-only. |
| `inventory-click` | `player`, `slot`, `player-inventory`, `click-type`, `hotbar-key`, `shift`, `current`, `cursor`, `cancelled`, `menu`, `grid` | `current`, `cursor`, `cancelled`. |
| `inventory-drag` | `player`, `menu`, `old-cursor`, `new-items`, `cancelled` | `cancelled` (rejects all slot writes, preserves original cursor, and resyncs the active menu). |
| `gui-click` | `player`, `slot`, `input`, `button`, `kind` (`gui-kind`), `items`, `result` | `result` (`cancel`, `allow`, or `close`). `items` carries the top grid's non-empty slots for `free` GUIs only. |
| `gui-click-applied` | `player`, `items` | Observe-only; fires only for the opening plugin after `gui-click` returns `allow` on a `free` GUI. |
| `menu-close` | `player`, `kind` (`gui-kind`), `items` | Observe-only (`items` populated for `free` GUIs owned by the listener). |
| `player-respawn` | `player`, `respawn` (`respawn-choice`) | `respawn` (`default` or `spectate(vec3)`). |
| `teleport-denied` | `player` | Observe-only (fired when a teleport is rejected). |
| `duel-respawn` | `player` | Observe-only (extension hook). |
| `health-score` | `player`, `score` | Observe-only (notifies updated health score). |
| `entity-death` | `victim`, `entity-type`, `killer`, `cause`, `pos`, `dropped-experience`, `drops` | `drops` (replaces pre-scatter drop list), `dropped-experience` (`-1` = server roll, `0` = suppress XP). Note: ender dragon deaths do not spawn the drop list. |
| `creature-spawn` | `world`, `entity-type`, `reason` (`spawn-reason`), `pos`, `cancelled` | `cancelled`. |
| `loot-generate` | `loot-table`, `killer`, `tool`, `killed-by-lightning`, `victim-is-baby`, `drops` | `drops` (mutable; dispatched on mob-death loot rolls). |
| `dialog-response` | `player`, `action-id`, `slot`, `inputs` | Observe-only (custom dialog button click and flattened input key/value pairs). |
| `potion-effect` | `player`, `action` (`potion-effect-action`), `effect`, `cancelled` | `effect`, `cancelled`. |
| `craft-item` | `player`, `result`, `cancelled` | `result`, `cancelled`. |
| `prepare-item-craft` | `player`, `matrix`, `result` | `result`. |
| `item-held` | `player`, `slot`, `cancelled` | `cancelled`. |
| `pickup-item` | `player`, `item`, `stack`, `cancelled` | `stack`, `cancelled`. |
| `drop-item` | `player`, `cancelled` | `cancelled`. |
| `leaves-decay` | `pos`, `state` | Observe-only (queued and dispatched on the next tick). |
| `item-spawn` | `world`, `pos`, `stack` | `stack`. |
| `dimension-change` | `player`, `from`, `to` | Observe-only. |
| `attack` | `attacker`, `target`, `cancelled` | `cancelled`. |
| `enchant-item` | `player`, `table`, `cost`, `button`, `enchants`, `cancelled` | `enchants`, `cancelled`. |
| `prepare-anvil` | `player`, `result` | `result`. |
| `regain-health` | `player`, `amount`, `cancelled` | `cancelled`. |
| `food-level-change` | `player`, `level`, `cancelled` | `level`, `cancelled`. |
| `explode` | `center`, `source`, `blocks`, `cancelled` | `blocks`, `cancelled`. |
| `potion-splash` | `thrower`, `pos`, `cancelled` | `cancelled`. |
| `item-damage` | `player`, `item-name`, `amount`, `cancelled` | `cancelled`. |
| `block-drop-item` | `player`, `pos`, `state`, `drops`, `cancelled` | `drops`, `cancelled`. |
| `block-break-exp` | `player`, `pos`, `state`, `xp` | `xp`. |
| `advancement` | `player`, `advancement` | Observe-only (fires after reward grant and before chat announcement so `player.set-advancement-name` takes effect). |
| `villager-interact` | `player`, `villager`, `cancelled` | `cancelled`. |
| `villager-acquire-trade` | `villager`, `profession`, `villager-level`, `offer` | `offer`. |
| `trade` | `player` | Observe-only. |
| `sneak` | `player`, `sneaking` | Observe-only. |
| `game-mode-change` | `player`, `mode` | Observe-only. |
| `entity-interact` | `player`, `entity`, `hand`, `cancelled` | `cancelled`. |
| `fish` | `player`, `state`, `caught`, `cancelled` | `caught`, `cancelled`. |
| `weather-change` | `world`, `thunder`, `to`, `cancelled` | `cancelled`. |
| `world-load` | `world` | Observe-only. |
| `portal-create` | `pos`, `reason`, `cancelled` | Reserved (not currently dispatched to WASM guests). |
| `hopper-pickup` | `pos`, `stack`, `cancelled` | `cancelled`. |
| `spectate-start` | `player`, `target`, `cancelled` | `cancelled`. |
| `hotbar-packet` | `player` | Observe-only. |
| `client-tick-end` | `player` | Observe-only. |
| `attack-packet` | `player` | Observe-only. |
| `applied-slot-change` | `player`, `from`, `to` | Observe-only. |
| `pvp-hit` | `attacker`, `victim` | Observe-only. |
| `shield-disarm` | `attacker`, `victim` | Observe-only. |
| `melee-hit` | `attacker`, `target`, `critical`, `final-damage` (`f32`, post-mitigation health damage before clamping) | Observe-only. |
| `fireball-hit` | `fireball`, `cancelled` | Observe-only (`cancelled` always `false`). |
| `explosion-prime` | `fireball`, `radius`, `fire`, `cancelled` | `radius`, `fire`, `cancelled`. |
| `entity-remove` | `entity`, `cause` (`entity-remove-cause`) | Observe-only (deferred until outside host calls, before the next tick callback). |
| `player-leash-entity` | `player`, `entity`, `holder`, `hand`, `cancelled` | `cancelled`. |
| `entity-mount` | `entity`, `vehicle`, `cancelled` | `cancelled` (runs before detaching any previous vehicle). |
| `entity-pickup-item` | `entity`, `item`, `stack`, `cancelled` | `cancelled` (mob and allay item pickups). |
| `entity-drop-item` | `entity`, `stack`, `cancelled` | `cancelled` (attributed entity drops and mob throws). |
| `container-open` | `opener`, `dimension`, `pos`, `container`, `viewers` | `viewers` (narrows audience of lid animation, open/close sound, and block event; `silent` keeps lid shut and omits vibration; dispatched only while listened). |
| `inventory-changed` | `player`, `changes` (`list<inventory-slot-change>`) | Observe-only; batched once per player per tick over the 46-slot inventory order (excludes cursor; first listened tick sets baseline). |
| `ender-chest-changed` | `player`, `changes` (`list<inventory-slot-change>`) | Observe-only; batched once per player per tick over the 27-slot ender chest (first listened tick sets baseline). |
| `player-pickup-arrow` | `player`, `arrow`, `cancelled` | `cancelled` (arrow stays lodged for that player; dispatched only while listened). |
| `resource-pack-status` | `player`, `id`, `status` (`resource-pack-status`) | Observe-only (play-state client resource-pack responses; dispatched only while listened). |
| `plugin-message` | `player`, `channel`, `data` (`list<u8>`, <= 32,767 bytes) | Observe-only; play-state custom payloads on channels registered via `events.register-incoming-channel` (config-phase payloads are excluded). |
| `region-job-finished` | `job-id`, `owner`, `kind` (`job-kind`), `changed`, `cancelled` | Observe-only; dispatched once per tick after job drain for completed or cancelled region jobs. |

## Dispatch Semantics and Lifecycle

- **Handler ordering:** Each `events.register(kind, priority, ignore-cancelled)` call during `on-enable` appends `{plugin, kind, priority, ignore-cancelled, id}`. Handlers execute sorted by `(priority, plugin load order, registration order)`: `lowest` → `low` → `normal` → `high` → `highest` → `monitor`.
- **`monitor` handlers:** Return values from `monitor` handlers are discarded (observe-only).
- **`ignore-cancelled`:** Handlers registered with `ignore-cancelled = true` are skipped once `cancelled` is `true`.
- **Mutable field merging:** Each non-monitor `on-event` returns the event record. Only the mutable fields documented in the Events table are merged back into the in-flight event; read-only fields and the variant tag are ignored.
- **Immediate host-call visibility:** Host imports take effect immediately on server state (a `world.set-block` followed by `world.get-block` in the same callback sees the written state).
- **Nested guest-caused events:** Gameplay actions initiated by a player or server tick dispatch their cancellable events synchronously before committing. When a host import invoked *by a plugin* triggers another gameplay event, the host captures it and delivers it to other plugins' listeners after the call window returns (max nesting depth 4, max 256 pending events). Deferred nested events cannot be cancelled or mutated, and the originating plugin does not receive its own nested events. Plugins enforcing policy on API-initiated actions should check policy before issuing the host call.
- **Lifecycle:**
  - `on-enable`: registration window (`events.register`, initial config/storage reads, recipe registration).
  - `on-task(task)`: runs on the tick thread for due scheduler tasks in task-ID order.
  - `on-disable`: runs during graceful server shutdown while players are still online and the live host API is active (allowing menus to close and state to flush before players are saved and disconnected).
- **Commands:** Manifest commands dispatch to the owning plugin's `on-command` and `on-tab-complete`. Lines sent to `server.send-chat(target = console)` during `on-command` are captured as the command reply string (discarded if `on-command` returns `false`). Nested `server.run-command-as-console` calls use an isolated capture frame so output does not bleed into the outer reply.

## Versioning and Upgrading

The host binary and guest plugins targeting `beichenmc:plugin@0.14.0` ship as a matching pair. A component compiled against an older core version (e.g., `0.13.0`) will fail link-time instantiation and will not load. Rebuild plugins against the current WIT package and deploy the updated server binary and `.wasm`/`.cwasm` artifacts together.

### Summary of core WIT milestones

- **`0.14.0`**: added `player.set-forced-pose` and `player.send-block-change`.
- **`0.13.0`**: added JSON `death-message-component` to `player-death`, and expanded `server.spawn-firework` with `world-id`, `firework-shape`, color lists, trail/flicker, flight duration, and detonation lifetime.
- **`0.12.0`**: added `player.is-hidden-by-default`.
- **`0.11.0`**: added `final-damage` to `melee-hit` and `player.set-advancement-name`.
- **`0.10.0`**: added `portal` (`portal-kind`) to `player-portal` and added `entity-portal`.
- **`0.9.0`**: added `commands.hide-node`/`show-node`, per-viewer tab hiding (`hide-tab-entry`, `show-tab-entry`, `set-hidden-by-default`), resource pack push/pop, incoming plugin-message channels, `container-open`, `inventory-changed`, `ender-chest-changed`, `player-pickup-arrow`, `resource-pack-status`, `plugin-message`, `gui-click-applied`, and `region-job-finished`.
- **`0.8.0`**: added `inventory-drag` cancellation, `projectile-launch`, `entity-remove`, and entity action/display APIs.
- **`0.3.0`–`0.7.0`**: introduced strongly typed IDs (`player-id`, `entity-id`, `world-id`), binary `item-stack` encoding, explicit `events.register` priorities, `scheduler`, `dialogs`, `recipes`, `region-jobs`, `db`, `egress.http-deliver`, multi-world APIs, and custom level bundles/snapshots.

## Non-Finite Floats from Guests

WIT transmits raw IEEE-754 `f32`/`f64`, so a guest can pass `NaN` or `±Inf`. The host never stores non-finite values in saved state, network packets, or movement checks: refused calls are silent no-ops (not traps), and finite out-of-range values are clamped to vanilla bounds.

| WIT function | Non-finite input | Finite out-of-range input |
|---|---|---|
| `player.teleport`, `player.teleport-in`, `entity.teleport` | refused | position clamped to ±3e7 / ±2e7, pitch to ±90 |
| `player.set-velocity` | refused, no-op | stored |
| `player.set-fall-distance`, `player.damage` | refused | stored |
| `player.set-food` saturation, `player.set-flight` speed, bossbar progress | NaN to lower bound, ±Inf to bound | clamped |
| `world.move-world-border`, `world.set-world-border` | refused, border untouched | size `[1, 59999968]`, center `±29999984`, damage fields `>= 0` |
| `entity.spawn` explosion, `entity.spawn-fireball` yield, `explosion-prime` radius | refused (prime radius keeps default) | power capped at 127 |
| `inventory.set-item-edible` | NaN to 0, +Inf to max finite | nutrition and eat time `>= 0` |
| `server.play-sound*` | NaN volume to 0, NaN pitch to 0.5 (client clamps pitch to `[0.5, 2]`) | volume `>= 0` |
| `server.spawn-particle*` | refused, nothing sent | stored |

## Storage, Snapshots, Loot, and Egress Semantics

- **Plugin data files** (`storage.append-file`, `storage.write-file`, `storage.read-file`, `storage.rename-file`, `storage.remove-file`, `storage.list-files`): paths are strictly confined to `<plugins_dir>/<plugin>/` using `/` separators (empty names, absolute paths, backslashes, and `..` segments are refused). Writes, appends, and renames run asynchronously in FIFO order on a per-plugin file-writer thread so guest calls never block the tick thread; `storage.remove-file` drains queued jobs for that path before unlinking.
- **Level snapshots and bundles** (`world.create-level-from-bundle`, `world.snapshot-level-files`, `world.list-level-snapshots`, `world.remove-level-snapshot`, `world.restore-level-files`, `world.reset-level-files-from-bundle`): snapshots copy a custom level's `dimensions/<ns>/<path>` directory to/from `<plugin-data>/level-snapshots/<name>/` (`session.lock` is never copied; loaded levels flush before snapshotting and are refused by restore/reset; the three vanilla dimensions `minecraft:overworld`, `minecraft:the_nether`, and `minecraft:the_end` are refused).
- **Loot-table rolls** (`entity.roll-loot-table-for(table, origin, subject)`): evaluates a `minecraft:` loot table with `origin` as `ORIGIN`, luck `0`, and `subject` bound to `THIS_ENTITY`, `ATTACKING_ENTITY`, and `LAST_DAMAGE_PLAYER`. Returns `none` if the table does not exist or `subject` is offline, and `some([])` if the table rolled zero items.
- **Egress HTTP delivery** (`egress.http-deliver`, `egress.take-http-outcomes`): executes outbound HTTP requests on a per-plugin background worker thread (never blocking the tick thread) with bounded retry and returns a `u64` tag whose finished outcome drains once from `egress.take-http-outcomes`.

## Boundary Costs

Measured on AMD Ryzen 7 5825U with `wasmtime` (`beichen-plugin-host --release`) against the mock host (`crates/plugin-host/tests/common/mod.rs`), 100,000 samples per workload after 1,000 warm-up iterations:

| Workload | Median | p90 |
|---|---|---|
| `dispatch_event` with a `damage` event | 771.0 ns (0.771 µs) | 811.0 ns (0.811 µs) |
| One host import (`clock.now-millis`) | 132.6 ns | 135.0 ns |
| `dispatch_event` with a 256-byte `chat` event | 791.0 ns (0.791 µs) | 831.0 ns (0.831 µs) |

With epoch-based guest-time accounting enabled (`call_budget_ms`, fuel metering opt-in), typical boundary crossings measure ~1.36–1.67 µs per `dispatch_event` and ~174 ns per host import.

**Performance guidance for plugin authors:** the dominant cost is the number of host↔guest boundary crossings and string allocations (`cabi_realloc`), not individual import execution. Prefer batched APIs (`world.get-blocks`, `world.set-blocks`, `commands.hide-nodes`, `beichenmc:tick-batch@0.1.0`) and avoid polling `player.online-players()` every tick when event-driven state tracking suffices.
