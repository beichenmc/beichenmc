//! Shared fixtures for the `beichen-plugin-host` integration tests
//! (`host.rs`, `boundary_bench.rs`): fixture wasm discovery and the mock
//! host context (`FakeCtx`, implementing every generated `Host` trait
//! against shared [`FakeState`]).
#![allow(dead_code)] // each test binary uses a different subset

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::Duration;
use parking_lot::Mutex;
use std::sync::Arc;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use beichen_plugin_host::{
    CommandSender, Event, Limits, LogLevel, PluginHost, SenderKind,
};
use wit::types::*;

// ---------- fixture discovery ----------

/// The fixture wasm for `name`. Under the precheck/gate pin (`BEICHEN_PLUGIN_WASM_DIR`) it is the newer
/// of the `debug` and `release` builds: precheck builds debug and the gate release into the same private
/// dir, so a fixed order let a stale build of one profile shadow the fresh one (as `beichen-testkit`'s
/// `stage_plugin` does).
pub fn plugin_wasm(name: &str) -> PathBuf {
    if let Some(dir) = std::env::var_os("BEICHEN_PLUGIN_WASM_DIR") {
        let dir = PathBuf::from(dir).join("wasm32-wasip2");
        return ["debug", "release"].into_iter()
            .map(|p| dir.join(p).join(format!("{name}.wasm")))
            .filter(|p| p.is_file())
            .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
            .max_by_key(|(modified, _)| *modified)
            .map(|(_, p)| p)
            .unwrap_or_else(|| panic!("plugin fixture {name}.wasm missing from explicit {}", dir.display()));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("BEICHEN_PLUGIN_WASM_DIR") {
        candidates.push(PathBuf::from(dir).join(format!("{name}.wasm")));
    }
    if let Ok(dir) = std::env::var("CARGO_TARGET_DIR") {
        for profile in ["release", "debug"] {
            candidates.push(
                PathBuf::from(&dir)
                    .join("wasm32-wasip2")
                    .join(profile)
                    .join(format!("{name}.wasm")),
            );
        }
    }
    let plugins_target = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../plugin-fixtures/target/wasm32-wasip2");
    for profile in ["debug", "release"] {
        candidates.push(plugins_target.join(profile).join(format!("{name}.wasm")));
    }
    for c in &candidates {
        if c.is_file() {
            return c.clone();
        }
    }
    panic!(
        "plugin fixture {name}.wasm not found; build it first:\n  \
         cd crates/plugin-fixtures && cargo build -p {name}\n  searched: {candidates:?}"
    );
}

// ---------- fake host ----------

pub struct FakeState {
    pub players: Vec<PlayerInfo>,
    pub permissions: HashMap<(String, String), bool>,
    pub kv: BTreeMap<String, Vec<u8>>,
    /// The plugin data files (`storage.append-file`/`write-file`/`read-file`/
    /// `rename-file`/`remove-file`), keyed `<plugin>/<name>` like `kv`.
    pub files: BTreeMap<String, Vec<u8>>,
    pub messages: Vec<(String, String)>,
    pub broadcasts: Vec<String>,
    pub console_cmds: Vec<String>,
    pub console_lines: Vec<String>,
    /// `commands.hide-node` (`true`) and `show-node` (`false`) calls: `(viewer, path, hidden)`.
    pub command_nodes: Vec<(String, String, bool)>,
    /// `commands.root-names` answer.
    pub command_roots: Vec<String>,
    /// `player.primary-group` answers, keyed by player id.
    pub primary_groups: HashMap<String, String>,
    pub http_posts: Vec<(String, String)>,
    pub logs: Vec<(String, LogLevel, String)>,
    pub now_ms: u64,
    /// `world.get-block` answers, keyed by `(world, x, y, z)` — anything
    /// else reads as air ("" from the API).
    pub blocks: HashMap<(String, i32, i32, i32), String>,
    /// `world.set-block` calls in order.
    pub set_blocks: Vec<(String, i32, i32, i32, String)>,
    /// `entity.summon` calls in order; only `minecraft:armor_stand` is
    /// "ported" in this fake (mirrors `coverage/entities.toml` gating).
    pub spawned: Vec<(String, String, f64, f64, f64)>,
    /// First unallocated entity id for `summon` (starts at 1).
    pub next_eid: i32,
    pub removed: Vec<i32>,
    /// passenger → vehicle pairs from `mount`.
    pub mounted: Vec<(i32, i32)>,
    pub dismounted: Vec<i32>,
    pub poses: Vec<(i32, String)>,
    pub guis: Vec<(String, String, i32, usize)>,
    pub rng_draws: u64,
    /// Host-side stall injected into `clock.now-millis` (each call sleeps
    /// this long) — the "stalled host import" budget tests.
    pub sleep_ms: u64,
    /// The fake world border — `set_world_border` writes it and
    /// `get_world_border`/`world_border_size` read it back, so a guest can
    /// round-trip the geometry (the real host does the same against
    /// `WorldBorderState`).
    pub border: BorderSpec,
    /// The 0.6.0 world and player state (flight, cursor, cooldowns, weather, …).
    pub api: ApiState,
    /// `server.spawn-particle` calls in order:
    /// `(world, particle, count, override-limiter)`.
    pub particles: Vec<(String, String, i32, bool)>,
    /// Custom recipe ids the fake accepted (`recipes.add-*`), in order.
    pub recipes: Vec<String>,
    /// Vanilla recipe ids the fake is told to hide
    /// (R-NEW-WasmSuiteMisc `recipes.disable-vanilla` / `enable-vanilla`).
    pub disabled_vanilla: std::collections::HashSet<String>,
    /// What `inventory.get-item` answers with (an encoded `item-stack`), so a
    /// guest that needs an existing stack can take one. `None` = the slot is
    /// empty, which is the default.
    pub hotbar_item: Option<Vec<u8>>,
    /// `inventory.make-item` calls: `(item, count)`.
    pub made_items: Vec<(String, i32)>,
    /// Item-component patches applied by the guest, as `(component, value)`.
    pub item_patches: Vec<(String, String)>,
    /// The fake PDC: `key → value`.
    pub pdc: HashMap<String, String>,
    /// `entity.set-attribute` writes: `(eid, attribute) → value`.
    pub attributes: HashMap<(EntityId, String), f64>,
    /// `entity.set-equipment` writes: `(eid, slot) → stack`.
    pub equipment: HashMap<(EntityId, String), ItemStack>,
    /// `entity.set-equipment` drop chances: `(eid, slot) → chance`.
    pub drop_chances: HashMap<(EntityId, String), f32>,
    /// `entity.set-health` writes: `eid → health`.
    pub mob_health: HashMap<EntityId, f32>,
    /// `dialogs.show` calls: `(player, debug-of-the-dialog)`.
    pub dialogs: Vec<(PlayerId, String)>,
    /// `dialogs.clear` calls.
    pub dialogs_cleared: Vec<PlayerId>,
    /// `server.spawn-particle-to` calls: `(player, world, particle, count)`.
    pub particles_to: Vec<(String, String, String, i32)>,
    /// `server.play-sound-in` calls: `(world, sound, volume, pitch)`.
    pub sounds_in: Vec<(String, String, f32, f32)>,
    /// `scoreboard.set-sidebar-values` calls: `(objective, rows)`.
    pub sidebar_values: Vec<(String, usize)>,
    /// `gui.open-team-inventory` contents, keyed by the guest's team key.
    pub team_inventory: HashMap<String, Vec<GuiItem>>,
    /// Entity, villager and loot calls in order, one line each (`name arg`).
    pub calls: Vec<String>,
}

impl Default for FakeState {
    fn default() -> Self {
        Self {
            command_roots: Vec::new(),
            primary_groups: HashMap::new(),
            players: Vec::new(),
            permissions: HashMap::new(),
            kv: BTreeMap::new(),
            files: BTreeMap::new(),
            messages: Vec::new(),
            broadcasts: Vec::new(),
            console_cmds: Vec::new(),
            console_lines: Vec::new(),
            command_nodes: Vec::new(),
            http_posts: Vec::new(),
            logs: Vec::new(),
            now_ms: 0,
            blocks: HashMap::new(),
            set_blocks: Vec::new(),
            spawned: Vec::new(),
            next_eid: 0,
            removed: Vec::new(),
            mounted: Vec::new(),
            dismounted: Vec::new(),
            poses: Vec::new(),
            guis: Vec::new(),
            rng_draws: 0,
            sleep_ms: 0,
            border: BorderSpec {
                center_x: 0.0,
                center_z: 0.0,
                size: 0.0,
                damage_amount: 0.0,
                damage_buffer: 0.0,
                warning_distance: 0,
                warning_time_ticks: 0,
            },
            particles: Vec::new(),
            recipes: Vec::new(),
            disabled_vanilla: std::collections::HashSet::new(),
            hotbar_item: None,
            made_items: Vec::new(),
            item_patches: Vec::new(),
            pdc: HashMap::new(),
            attributes: HashMap::new(),
            equipment: HashMap::new(),
            drop_chances: HashMap::new(),
            mob_health: HashMap::new(),
            dialogs: Vec::new(),
            dialogs_cleared: Vec::new(),
            api: ApiState::default(),
            particles_to: Vec::new(),
            sounds_in: Vec::new(),
            sidebar_values: Vec::new(),
            team_inventory: HashMap::new(),
            calls: Vec::new(),
        }
    }
}

impl FakeState {
    pub fn with_players(names: &[(&str, bool)]) -> Self {
        let mut h = Self {
            now_ms: 1_700_000_000_000,
            next_eid: 1,
            ..Default::default()
        };
        for (i, (name, op)) in names.iter().enumerate() {
            h.players.push(PlayerInfo {
                uuid: format!("00000000-0000-0000-0000-{i:012}"),
                name: name.to_string(),
                eid: 100 + i as i32,
                ping_ms: 30,
                game_mode: "survival".into(),
                world: "uhcmundo".into(),
                x: 0.0,
                y: 64.0,
                z: 0.0,
                op: *op,
            });
        }
        h
    }

    pub fn texts_to(&self, player: &str) -> String {
        self.messages
            .iter()
            .filter(|(p, _)| p == player)
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The 0.6.0 world/player surface's recording state (`world.list-worlds` …
/// `player.set-item-cooldown`). A separate struct so each API generation adds
/// one `FakeState` field.
#[derive(Default)]
pub struct ApiState {
    /// `world.list-worlds` answers.
    pub worlds: Vec<WorldInfo>,
    /// `world.set-game-rule` values, by rule name (gamerules are server-global).
    pub game_rules: HashMap<String, String>,
    /// `world.spawn-location` answers, per world id.
    pub spawns: HashMap<WorldId, BlockPos>,
    /// `world.height-range` answers, per world id.
    pub heights: HashMap<WorldId, (i32, i32)>,
    /// `world.get-time` answers, per world id.
    pub times: HashMap<WorldId, i64>,
    /// The weather `world.set-weather` wrote, per world id.
    pub weathers: HashMap<WorldId, WeatherState>,
    /// `world.set-difficulty` calls in order: `(world, difficulty)`.
    pub difficulty_sets: Vec<(WorldId, Difficulty)>,
    /// `world.highest-block-y-with` answers: `(world, x, z, heightmap) → y`.
    pub heightmaps: HashMap<(WorldId, i32, i32, String), i32>,
    /// Chunks pinned by `request-chunk-in` and not yet released.
    pub pinned_chunks: std::collections::BTreeSet<(WorldId, i32, i32)>,
    /// `player.teleport-in` calls in order: `(player, destination)`.
    pub teleports_in: Vec<(PlayerId, Location)>,
    /// Where each player stands (`position`, `world-of`); a teleport moves it.
    pub locations: HashMap<PlayerId, Location>,
    /// `player.velocity` answers.
    pub velocities: HashMap<PlayerId, Vec3>,
    /// `player` fall distance, as `set-fall-distance` wrote it.
    pub fall_distances: HashMap<PlayerId, f64>,
    /// `player` absorption, as `set-absorption` wrote it.
    pub absorptions: HashMap<PlayerId, f32>,
    /// `player` flight state, as `set-flight` wrote it.
    pub flights: HashMap<PlayerId, Flight>,
    /// `player.set-statistic` calls in order: `(player, name, value)`.
    pub statistics: Vec<(PlayerId, String, i32)>,
    /// Players the fake reports as sneaking (`is-sneaking`).
    pub sneaking: std::collections::HashSet<PlayerId>,
    /// Players the fake reports as having played before (`has-played-before`).
    pub played_before: std::collections::HashSet<PlayerId>,
    /// The cursor stack per player (`get-cursor-stack` / `set-cursor-stack`).
    pub cursors: HashMap<PlayerId, ItemStack>,
    /// `player.count-item` answers, keyed by the item name the guest passes.
    pub item_counts: HashMap<String, i32>,
    /// Attribute modifiers per `(player, attribute)`, in insertion order.
    pub attribute_modifiers: HashMap<(PlayerId, String), Vec<AttributeModifier>>,
    /// Item cooldown ticks per `(player, group)`.
    pub cooldowns: HashMap<(PlayerId, String), i32>,
    /// The open menu's own slots per `(player, raw slot)` (R-NEW-WasmSuiteMisc
    /// `set-open-menu-slot`); an absent key is an empty slot.
    pub menu_slots: HashMap<(PlayerId, u32), ItemStack>,
    /// `entity.count-in-world` answers, per world id (R58).
    pub entity_counts: HashMap<WorldId, u32>,
    /// `entity.villager-info` answers, per entity id (R59).
    pub villagers: HashMap<EntityId, (String, i32)>,
    /// Fireballs as `(owner, biden blast)` per entity id: spawned, redirected and read
    /// back by the calls (R65).
    pub fireballs: HashMap<EntityId, (Option<EntityId>, Option<(bool, f64)>)>,
    /// What `entity.break-natural-drops` answers (`None` = refused) (R62).
    pub natural_drops: Option<Vec<ItemStack>>,
    /// Villager trades per entity id, as the host holds them (R72).
    pub offers: HashMap<EntityId, Vec<wit::entity::MerchantOffer>>,
    /// The spawn-kind variant of each `spawn-in` / `spawn-tracked` call: `(world, variant)` (R69).
    pub spawn_kinds: Vec<(WorldId, String)>,
    /// Enchantment level per `(player, slot, enchant)`, one more per `add-enchant-level` (R67).
    pub enchant_levels: HashMap<(PlayerId, u32, String), i32>,
    // R76-R89 (WIT-D1): the state the new host calls answer from.
    /// Players the fake reports as dead; a successful `player.respawn` removes
    /// the entry (R82).
    pub dead: std::collections::BTreeSet<PlayerId>,
    /// `server.chat-team-prefix` answer; `None` = `[chat]` disabled (R83).
    pub chat_team_prefix: Option<String>,
    /// Players in AutoTeamChat's `/chat team` channel (R83).
    pub team_chat: std::collections::BTreeSet<PlayerId>,
    // R95: the level folder snapshot calls.
    /// The snapshots the fake reports, in the order `snapshot-level-files`
    /// took them (`list-level-snapshots` sorts newest first).
    pub snapshots: Vec<wit::world::LevelSnapshot>,
    /// How many snapshots were taken, the mtime counter `snapshot-level-files`
    /// stamps each with.
    pub snapshot_attempts: i64,
    /// Dimension keys the fake treats as loaded (`restore-level-files` and
    /// `reset-level-files-from-bundle` refuse those).
    pub loaded_levels: std::collections::BTreeSet<WorldId>,
    /// Bundle paths that hold region data, keyed like the file store.
    pub bundles: std::collections::BTreeSet<String>,
    // `egress.http-deliver`: the fake's own queue of accepted batches.
    /// The batches `http-deliver` accepted, in call order (each request the
    /// guest sent, verbatim, so a test asserts the outgoing contract).
    pub http_deliveries: Vec<Vec<wit::egress::HttpRequest>>,
    /// The retry policy of the last accepted `http-deliver`.
    pub http_retry: Option<wit::egress::HttpRetry>,
    /// Outcomes the fake has queued but not yet reported (each `tag` is the
    /// next counter value, so a test can predict it).
    pub http_outcomes: Vec<wit::egress::HttpOutcome>,
    /// How many deliveries the fake accepted, the tag counter.
    pub http_publishes: u64,
    /// The values `server.env-var` answers by name (the fake owns no
    /// allow-list; absent = `none`, like an unlisted or unset name).
    pub env_vars: std::collections::BTreeMap<String, String>,
}

/// Per-plugin context sharing one [`FakeState`] (mirrors the server's
/// `ServerCtx`: one context per plugin, one shared `Server`).
#[derive(Clone)]
pub struct FakeCtx {
    pub state: Arc<Mutex<FakeState>>,
    pub plugin: String,
}

impl beichen_plugin_host::GuiInstanceLookup for FakeCtx {
    fn current_gui_instance(&self, _player: &str) -> Option<u64> {
        None
    }
}

impl beichen_plugin_host::bot_ext::beichenmc::bot::bot::Host for FakeCtx {
    fn spawn(
        &mut self,
        _profile: beichen_plugin_host::bot_ext::beichenmc::bot::bot::BotProfile,
        _world: String,
        _pos: beichen_plugin_host::bot_ext::beichenmc::bot::bot::Vec3,
        _yaw: f32,
        _pitch: f32,
    ) -> R<Option<String>> {
        Ok(None)
    }
    fn despawn(&mut self, _bot: String) -> R<bool> { Ok(false) }
    fn is_bot(&mut self, _player: String) -> R<bool> { Ok(false) }
    fn set_input(
        &mut self,
        _bot: String,
        _input: beichen_plugin_host::bot_ext::beichenmc::bot::bot::BotInput,
    ) -> R<bool> {
        Ok(false)
    }
    fn attack(&mut self, _bot: String, _target_eid: i32) -> R<bool> { Ok(false) }
    fn use_item(&mut self, _bot: String, _hand: u8) -> R<bool> { Ok(false) }
    fn release_use_item(&mut self, _bot: String) -> R<bool> { Ok(false) }
    fn use_item_on(
        &mut self,
        _bot: String,
        _pos: beichen_plugin_host::bot_ext::beichenmc::bot::bot::BlockPos,
        _face: u8,
        _hit: beichen_plugin_host::bot_ext::beichenmc::bot::bot::Vec3,
        _hand: u8,
    ) -> R<bool> {
        Ok(false)
    }
    fn select_slot(&mut self, _bot: String, _slot: u8) -> R<bool> { Ok(false) }
    fn swap_offhand(&mut self, _bot: String) -> R<bool> { Ok(false) }
    fn swap_slots(&mut self, _bot: String, _slot_a: u8, _slot_b: u8) -> R<bool> { Ok(false) }
    fn get_combat_state(
        &mut self,
        _player: String,
    ) -> R<Option<beichen_plugin_host::bot_ext::beichenmc::bot::bot::CombatState>> {
        Ok(None)
    }
    fn nearby_entities(
        &mut self,
        _world: String,
        _center: beichen_plugin_host::bot_ext::beichenmc::bot::bot::Vec3,
        _radius: f64,
    ) -> R<Vec<beichen_plugin_host::bot_ext::beichenmc::bot::bot::NearbyEntity>> {
        Ok(Vec::new())
    }
    fn raycast(
        &mut self,
        _world: String,
        _origin: beichen_plugin_host::bot_ext::beichenmc::bot::bot::Vec3,
        _dir: beichen_plugin_host::bot_ext::beichenmc::bot::bot::Vec3,
        _max_dist: f64,
    ) -> R<Option<beichen_plugin_host::bot_ext::beichenmc::bot::bot::RaycastHit>> {
        Ok(None)
    }
    fn pathfind(
        &mut self,
        _world: String,
        _from: beichen_plugin_host::bot_ext::beichenmc::bot::bot::BlockPos,
        _to: beichen_plugin_host::bot_ext::beichenmc::bot::bot::BlockPos,
        _max_nodes: u32,
    ) -> R<Vec<beichen_plugin_host::bot_ext::beichenmc::bot::bot::BlockPos>> {
        Ok(Vec::new())
    }
    fn estimate_explosion_damage(
        &mut self,
        _world: String,
        _center: beichen_plugin_host::bot_ext::beichenmc::bot::bot::Vec3,
        _power: f32,
        _target: String,
    ) -> R<f32> {
        Ok(0.0)
    }
    fn set_slot_potion(&mut self, _player: String, _slot: u8, _potion: String) -> R<bool> {
        Ok(false)
    }
    fn has_effect(&mut self, _player: String, _effect: String) -> R<bool> {
        Ok(false)
    }
}

type R<T> = wasmtime::Result<T>;

impl wit::server::Host for FakeCtx {
    fn offline_uuid(&mut self, name: String) -> R<String> {
        Ok(format!("offline:{name}"))
    }
    fn send_chat(&mut self, target: ChatTarget, message: Text) -> R<()> {
        let mut st = self.state.lock();
        match target {
            ChatTarget::All => st.broadcasts.push(message),
            ChatTarget::Player(p) => st.messages.push((p, message)),
            ChatTarget::Console => st.console_lines.push(message),
        }
        Ok(())
    }
    fn play_sound(&mut self, _target: ChatTarget, _sound: String, _volume: f32, _pitch: f32) -> R<()> {
        Ok(())
    }
    fn play_sound_at(&mut self, _pos: Vec3, _sound: String, _volume: f32, _pitch: f32) -> R<()> {
        Ok(())
    }
    fn play_sound_in(&mut self, world: WorldId, sound: String, _pos: Vec3, volume: f32, pitch: f32) -> R<()> {
        self.state.lock().sounds_in.push((world, sound, volume, pitch));
        Ok(())
    }
    fn play_sound_in_categorized(
        &mut self,
        world: WorldId,
        sound: String,
        _category: SoundSource,
        _pos: Vec3,
        volume: f32,
        pitch: f32,
    ) -> R<()> {
        self.state.lock().sounds_in.push((world, sound, volume, pitch));
        Ok(())
    }
    fn spawn_firework(&mut self, _world: WorldId, _pos: Vec3, _spec: FireworkSpec) -> R<()> {
        Ok(())
    }
    fn spawn_particle(
        &mut self,
        world: WorldId,
        _pos: Vec3,
        particle: String,
        count: i32,
        _offset: Vec3,
        _speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        self.state.lock().particles.push((world, particle, count, override_limiter));
        Ok(())
    }
    fn spawn_particle_radius(
        &mut self,
        world: WorldId,
        _pos: Vec3,
        particle: String,
        count: i32,
        _offset: Vec3,
        _speed: f32,
        override_limiter: bool,
        radius: f64,
    ) -> R<()> {
        self.state.lock().particles.push((world, format!("{particle}@{radius}"), count, override_limiter));
        Ok(())
    }
    fn spawn_particle_to(
        &mut self,
        player: PlayerId,
        world: WorldId,
        _pos: Vec3,
        particle: String,
        count: i32,
        _offset: Vec3,
        _speed: f32,
        _override_limiter: bool,
    ) -> R<()> {
        self.state.lock().particles_to.push((player, world, particle, count));
        Ok(())
    }
    fn spawn_particle_typed(
        &mut self,
        world: WorldId,
        _pos: Vec3,
        particle: String,
        data: wit::types::ParticleData,
        count: i32,
        _offset: Vec3,
        _speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("particle-typed {world} {particle} {data:?} {count} {override_limiter}"));
        Ok(())
    }
    fn spawn_particle_typed_to(
        &mut self,
        player: PlayerId,
        world: WorldId,
        _pos: Vec3,
        particle: String,
        data: wit::types::ParticleData,
        count: i32,
        _offset: Vec3,
        _speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("particle-typed-to {player} {world} {particle} {data:?} {count} {override_limiter}"));
        Ok(())
    }
    fn get_max_players(&mut self) -> R<i32> {
        Ok(100)
    }
    fn tps(&mut self) -> R<f64> {
        Ok(20.0)
    }
    fn online_players(&mut self) -> R<Vec<PlayerInfo>> {
        Ok(self.state.lock().players.clone())
    }
    fn get_player_info(&mut self, player: String) -> R<Option<PlayerInfo>> {
        Ok(self
            .state
            .lock()
            .players
            .iter()
            .find(|i| i.name == player || i.uuid == player)
            .cloned())
    }
    fn set_permission_cache(&mut self, player: PlayerId, node: String, value: bool) -> R<()> {
        self.state
            .lock()
            .permissions
            .insert((player, node), value);
        Ok(())
    }
    fn run_command_as_console(&mut self, command: String) -> R<()> {
        self.state.lock().console_cmds.push(command);
        Ok(())
    }

    /// R83 — the `[chat]` team prefix; `None` while the plugin is disabled,
    /// exactly like the host (`config.chat.enabled`).
    fn chat_team_prefix(&mut self) -> R<Option<String>> {
        Ok(self.state.lock().api.chat_team_prefix.clone())
    }
    /// R83 — AutoTeamChat's `/chat team` membership.
    fn chat_auto_team_chat(&mut self, player: PlayerId) -> R<bool> {
        Ok(self.state.lock().api.team_chat.contains(&player))
    }
    /// The chat plugin publishes its team prefix (`server.set-chat-team-prefix`).
    fn set_chat_team_prefix(&mut self, prefix: Option<String>) -> R<()> {
        self.state.lock().api.chat_team_prefix = prefix;
        Ok(())
    }

    /// `server.env-var` — the fake looks the name up in `api.env_vars`;
    /// absent answers `none`, the same answer a name outside the real
    /// host's allow-list gets.
    fn env_var(&mut self, name: String) -> R<Option<String>> {
        Ok(self.state.lock().api.env_vars.get(&name).cloned())
    }
}

impl wit::player::Host for FakeCtx {
    fn explicit_permission(&mut self, _player: PlayerId, _node: String) -> R<Option<bool>> {
        Ok(None)
    }
    fn is_op(&mut self, _player: PlayerId) -> R<bool> {
        Ok(false)
    }
    fn op_level(&mut self, _player: PlayerId) -> R<u8> {
        Ok(0)
    }
    fn give_item(&mut self, _player: PlayerId, _item: String, _count: u32) -> R<Result<(), String>> {
        Ok(Err("not in the test host".into()))
    }
    fn online_players(&mut self) -> R<Vec<PlayerSnapshot>> {
        Ok(Vec::new())
    }
    fn has_permission(&mut self, player: PlayerId, node: String) -> R<bool> {
        Ok(self
            .state
            .lock()
            .permissions
            .get(&(player, node))
            .copied()
            .unwrap_or(false))
    }
    fn primary_group(&mut self, player: PlayerId) -> R<Option<String>> {
        Ok(self.state.lock().primary_groups.get(&player).cloned())
    }
    fn teleport(&mut self, _player: PlayerId, _to: Location) -> R<()> {
        Ok(())
    }
    fn set_game_mode(&mut self, _player: PlayerId, _mode: GameMode) -> R<()> {
        Ok(())
    }
    fn clear_player(&mut self, _player: PlayerId) -> R<()> {
        Ok(())
    }
    fn set_max_health(&mut self, _player: PlayerId, _value: f64) -> R<()> {
        Ok(())
    }
    fn set_scale(&mut self, _player: PlayerId, _scale: f64) -> R<()> {
        Ok(())
    }
    fn set_health(&mut self, _player: PlayerId, _value: f64) -> R<()> {
        Ok(())
    }
    fn set_food(&mut self, _player: PlayerId, _level: i32, _saturation: f32) -> R<()> {
        Ok(())
    }
    fn add_potion_effect(&mut self, _player: PlayerId, _effect: EffectSpec) -> R<()> {
        Ok(())
    }
    fn remove_potion_effect(&mut self, _player: PlayerId, _effect: String) -> R<()> {
        Ok(())
    }
    fn has_effect(&mut self, _player: PlayerId, _effect: String) -> R<Option<(i32, i32)>> {
        Ok(None)
    }
    fn xp_level(&mut self, _player: PlayerId) -> R<i32> {
        Ok(0)
    }
    fn give_exp_levels(&mut self, _player: PlayerId, _levels: i32) -> R<()> {
        Ok(())
    }
    fn set_respawn_location(&mut self, _player: PlayerId, _pos: BlockPos) -> R<()> {
        Ok(())
    }
    fn set_velocity(&mut self, _player: PlayerId, _velocity: Vec3) -> R<()> {
        Ok(())
    }
    fn set_fire_ticks(&mut self, _player: PlayerId, _ticks: i32) -> R<()> {
        Ok(())
    }
    fn kick(&mut self, _player: PlayerId, _reason: Text) -> R<()> {
        Ok(())
    }
    fn transfer(&mut self, _player: PlayerId, _host: String, _port: u32) -> R<()> {
        Ok(())
    }
    fn set_attribute(&mut self, _player: PlayerId, _attribute: String, _value: f64) -> R<()> {
        Ok(())
    }
    fn reset_attribute(&mut self, player: PlayerId, attribute: String) -> R<bool> {
        self.state.lock().calls.push(format!("reset-attribute {player} {attribute}"));
        Ok(true)
    }
    fn players_within(&mut self, _center: Vec3, _radius: f64, _exclude: PlayerId) -> R<Vec<PlayerId>> {
        Ok(Vec::new())
    }
    fn get_target_block_exact(&mut self, _player: PlayerId, _max_dist: f64) -> R<Option<BlockPos>> {
        Ok(None)
    }
    fn damage(&mut self, _player: PlayerId, _amount: f32) -> R<()> {
        Ok(())
    }
    /// Record the guest's chat identity so a host test can assert
    /// what the guest published (`calls`: `set-chat-name <player> <json>`).
    fn set_chat_name(&mut self, player: PlayerId, name: Option<Text>) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("set-chat-name {player} {}", name.unwrap_or_default()));
        Ok(())
    }
    /// The fake holds no chat identity: a published name is not read back.
    fn chat_name(&mut self, _player: PlayerId) -> R<Option<String>> {
        Ok(None)
    }
    fn set_advancement_name(&mut self, player: PlayerId, name: Option<Text>) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("set-advancement-name {player} {}", name.unwrap_or_default()));
        Ok(())
    }
    /// The chat plugin mirrors its `/chat team` channel (`set-chat-team-channel`).
    fn set_chat_team_channel(&mut self, player: PlayerId, on: bool) -> R<()> {
        let mut st = self.state.lock();
        if on {
            st.api.team_chat.insert(player);
        } else {
            st.api.team_chat.remove(&player);
        }
        Ok(())
    }
    /// The fake records the performed command and prints nothing.
    fn perform_command(&mut self, player: PlayerId, command: String) -> R<String> {
        self.state.lock().calls.push(format!("perform-command {player} {command}"));
        Ok(String::new())
    }
    fn count_chat_spam(&mut self, player: PlayerId) -> R<()> {
        self.state.lock().calls.push(format!("count-chat-spam {player}"));
        Ok(())
    }
    fn send_action_bar(&mut self, _player: PlayerId, _message: Text) -> R<()> {
        Ok(())
    }
    fn send_title(&mut self, _player: PlayerId, _title: TitleSpec) -> R<()> {
        Ok(())
    }
    fn get_client_brand_name(&mut self, _player: PlayerId) -> R<Option<String>> {
        Ok(None)
    }
    fn get_client_options(&mut self, _player: PlayerId) -> R<Option<ClientOptions>> {
        Ok(None)
    }
    fn get_plugin_channels(&mut self, _player: PlayerId) -> R<Vec<String>> {
        Ok(Vec::new())
    }
    fn get_protocol_version(&mut self, _player: PlayerId) -> R<Option<i32>> {
        Ok(None)
    }
    fn get_connect_host(&mut self, _player: PlayerId) -> R<Option<ConnectHost>> {
        Ok(None)
    }
    fn hide_entity(&mut self, _viewer: PlayerId, _entity: EntityId) -> R<bool> {
        Ok(false)
    }
    fn show_entity(&mut self, _viewer: PlayerId, _entity: EntityId) -> R<bool> {
        Ok(false)
    }
    fn hide_tab_entry(&mut self, _viewer: PlayerId, _subject: EntityId) -> R<bool> {
        Ok(false)
    }
    fn show_tab_entry(&mut self, _viewer: PlayerId, _subject: EntityId) -> R<bool> {
        Ok(false)
    }
    fn set_hidden_by_default(&mut self, _uuid: String, _hidden: bool) -> R<bool> {
        Ok(false)
    }
    fn is_hidden_by_default(&mut self, _uuid: String) -> R<bool> {
        Ok(false)
    }
    fn get_remote_address(&mut self, _player: PlayerId) -> R<Option<(String, u16)>> {
        Ok(None)
    }
    fn get_profile_properties(&mut self, _player: PlayerId) -> R<Vec<wit::player::ProfileProperty>> {
        Ok(Vec::new())
    }
    fn push_resource_pack(
        &mut self,
        player: PlayerId,
        id: String,
        url: String,
        hash: String,
        required: bool,
        prompt: Option<Text>,
    ) -> R<bool> {
        self.state.lock().calls.push(format!(
            "push-resource-pack {player} {id} {url} {hash} {required} {}",
            prompt.unwrap_or_default()
        ));
        Ok(true)
    }
    fn pop_resource_pack(&mut self, player: PlayerId, id: Option<String>) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("pop-resource-pack {player} {}", id.unwrap_or_default()));
        Ok(())
    }
    fn set_forced_pose(&mut self, player: PlayerId, pose: Option<String>) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("set-forced-pose {player} {}", pose.unwrap_or_default()));
        Ok(true)
    }
    fn send_block_change(&mut self, player: PlayerId, pos: BlockPos, state: String) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("send-block-change {player} {} {} {} {state}", pos.x, pos.y, pos.z));
        Ok(true)
    }
    fn offline_player(&mut self, _name: String) -> R<Option<(PlayerId, String)>> {
        Ok(None)
    }
    fn teleport_in(&mut self, player: PlayerId, to: Location) -> R<bool> {
        let mut st = self.state.lock();
        st.api.teleports_in.push((player.clone(), to.clone()));
        st.api.locations.insert(player, to);
        Ok(true)
    }
    fn world_of(&mut self, player: PlayerId) -> R<Option<WorldId>> {
        Ok(self.state.lock().api.locations.get(&player).map(|l| l.world.clone()))
    }
    fn position(&mut self, player: PlayerId) -> R<Option<Location>> {
        Ok(self.state.lock().api.locations.get(&player).cloned())
    }
    fn velocity(&mut self, player: PlayerId) -> R<Option<Vec3>> {
        Ok(self.state.lock().api.velocities.get(&player).cloned())
    }
    fn get_fall_distance(&mut self, player: PlayerId) -> R<Option<f64>> {
        Ok(self.state.lock().api.fall_distances.get(&player).copied())
    }
    fn set_fall_distance(&mut self, player: PlayerId, distance: f64) -> R<()> {
        self.state.lock().api.fall_distances.insert(player, distance);
        Ok(())
    }
    fn get_absorption(&mut self, player: PlayerId) -> R<Option<f32>> {
        Ok(self.state.lock().api.absorptions.get(&player).copied())
    }
    fn set_absorption(&mut self, player: PlayerId, amount: f32) -> R<()> {
        self.state.lock().api.absorptions.insert(player, amount);
        Ok(())
    }
    fn get_flight(&mut self, player: PlayerId) -> R<Option<Flight>> {
        Ok(self.state.lock().api.flights.get(&player).cloned())
    }
    fn set_flight(&mut self, player: PlayerId, flight: Flight) -> R<()> {
        self.state.lock().api.flights.insert(player, flight);
        Ok(())
    }
    fn set_statistic(&mut self, player: PlayerId, name: String, value: i32) -> R<()> {
        self.state.lock().api.statistics.push((player, name, value));
        Ok(())
    }
    fn is_sneaking(&mut self, player: PlayerId) -> R<bool> {
        Ok(self.state.lock().api.sneaking.contains(&player))
    }
    fn has_played_before(&mut self, player: PlayerId) -> R<bool> {
        Ok(self.state.lock().api.played_before.contains(&player))
    }
    fn get_cursor_stack(&mut self, player: PlayerId) -> R<Option<ItemStack>> {
        Ok(self.state.lock().api.cursors.get(&player).cloned())
    }
    fn set_cursor_stack(&mut self, player: PlayerId, stack: ItemStack) -> R<()> {
        let mut st = self.state.lock();
        if stack.is_empty() {
            st.api.cursors.remove(&player);
        } else {
            st.api.cursors.insert(player, stack);
        }
        Ok(())
    }
    fn count_item(&mut self, _player: PlayerId, item: String) -> R<i32> {
        Ok(self.state.lock().api.item_counts.get(&item).copied().unwrap_or(0))
    }
    /// R-NEW-WasmSuiteMisc: the fake keeps the open menu's slots as a flat map
    /// so a guest's `clear_grinder`/handout round-trips.
    fn set_open_menu_slot(&mut self, player: PlayerId, slot: u32, stack: ItemStack) -> R<bool> {
        let mut st = self.state.lock();
        if stack.is_empty() {
            st.api.menu_slots.remove(&(player, slot));
        } else {
            st.api.menu_slots.insert((player, slot), stack);
        }
        Ok(true)
    }
    fn add_attribute_modifier(
        &mut self,
        player: PlayerId,
        attribute: String,
        modifier: AttributeModifier,
    ) -> R<bool> {
        let mut st = self.state.lock();
        let list = st.api.attribute_modifiers.entry((player, attribute)).or_default();
        if list.iter().any(|m| m.id == modifier.id) {
            return Ok(false);
        }
        list.push(modifier);
        Ok(true)
    }
    fn remove_attribute_modifier(&mut self, player: PlayerId, attribute: String, id: String) -> R<bool> {
        let mut st = self.state.lock();
        let Some(list) = st.api.attribute_modifiers.get_mut(&(player, attribute)) else {
            return Ok(false);
        };
        let before = list.len();
        list.retain(|m| m.id != id);
        Ok(list.len() != before)
    }
    fn get_item_cooldown(&mut self, player: PlayerId, group: String) -> R<i32> {
        Ok(self.state.lock().api.cooldowns.get(&(player, group)).copied().unwrap_or(0))
    }
    fn set_item_cooldown(&mut self, player: PlayerId, group: String, ticks: i32) -> R<()> {
        let mut st = self.state.lock();
        if ticks <= 0 {
            st.api.cooldowns.remove(&(player, group));
        } else {
            st.api.cooldowns.insert((player, group), ticks);
        }
        Ok(())
    }

    /// R82 — respawn: the fake records the call and reports whether the player
    /// was dead (`api.dead`, which `spawn_dead_player` sets).
    fn respawn(&mut self, player: PlayerId) -> R<bool> {
        let mut st = self.state.lock();
        let was_dead = st.api.dead.remove(&player);
        st.calls.push(format!("respawn {player}"));
        Ok(was_dead)
    }
}

impl wit::inventory::Host for FakeCtx {
    fn ender_chest(&mut self, _player: PlayerId) -> R<Vec<ItemStack>> {
        Ok(Vec::new())
    }
    fn set_ender_chest(&mut self, _player: PlayerId, _stacks: Vec<ItemStack>) -> R<()> {
        Ok(())
    }
    fn add_item_leftover(&mut self, _player: PlayerId, stack: ItemStack, _ender: bool) -> R<Option<ItemStack>> {
        Ok(Some(stack))
    }
    fn offline_storage(&mut self, _uuid: String, _ender: bool) -> R<Vec<ItemStack>> {
        Ok(Vec::new())
    }
    fn set_offline_storage(&mut self, _uuid: String, _ender: bool, _stacks: Vec<ItemStack>) -> R<bool> {
        Ok(false)
    }
    fn add_offline_storage(&mut self, _uuid: String, _ender: bool, stack: ItemStack) -> R<Option<ItemStack>> {
        Ok(Some(stack))
    }
    fn item_id(&mut self, _stack: ItemStack) -> R<String> {
        Ok(String::new())
    }
    fn item_count(&mut self, _stack: ItemStack) -> R<i32> {
        Ok(0)
    }
    fn add_item(&mut self, _player: PlayerId, _stack: ItemStack) -> R<()> {
        Ok(())
    }
    fn equip_armor(&mut self, _player: PlayerId, _slot: String, _stack: ItemStack) -> R<()> {
        Ok(())
    }
    fn get_contents(&mut self, _player: PlayerId) -> R<Vec<ItemStack>> {
        Ok(Vec::new())
    }
    fn set_contents(&mut self, _player: PlayerId, _stacks: Vec<ItemStack>) -> R<()> {
        let _ = _stacks;
        Ok(())
    }
    fn get_item(&mut self, _player: PlayerId, _slot: u32) -> R<Option<ItemStack>> {
        Ok(self.state.lock().hotbar_item.clone())
    }
    fn set_item(&mut self, _player: PlayerId, _slot: u32, _stack: Option<ItemStack>) -> R<()> {
        let _ = (_slot, _stack);
        Ok(())
    }
    fn remove_item_count(&mut self, _player: PlayerId, _item: String, _count: i32) -> R<i32> {
        Ok(0)
    }
    fn set_held_item_slot(&mut self, _player: PlayerId, _slot: i32) -> R<()> {
        Ok(())
    }
    fn item_name(&mut self, _stack: Vec<u8>) -> R<Option<String>> {
        Ok(None)
    }
    fn remove_items(&mut self, _player: PlayerId, _names: Vec<String>) -> R<u32> {
        Ok(0)
    }
    fn remove_items_with_id(&mut self, _player: PlayerId, _key: String, _id: String) -> R<u32> {
        Ok(0)
    }
    // --- item construction helpers ---------------------------------------
    fn make_item(&mut self, item: String, count: i32) -> R<Option<ItemStack>> {
        self.state.lock().made_items.push((item.clone(), count));
        // A stand-in stack: the fake does not model the item registry, so it
        // returns the item name's bytes as an opaque non-empty payload. The
        // guest only round-trips it.
        Ok(Some(item.into_bytes()))
    }
    fn set_item_name(&mut self, stack: ItemStack, name: Text) -> R<ItemStack> {
        self.state.lock().item_patches.push(("name".into(), name));
        Ok(stack)
    }
    fn set_item_lore(&mut self, stack: ItemStack, lines: Vec<Text>) -> R<ItemStack> {
        self.state.lock().item_patches.push(("lore".into(), lines.join("|")));
        Ok(stack)
    }
    fn set_item_pdc(&mut self, stack: ItemStack, key: String, value: String) -> R<ItemStack> {
        self.state.lock().pdc.insert(key, value);
        Ok(stack)
    }
    fn get_item_pdc(&mut self, _stack: ItemStack, key: String) -> R<Option<String>> {
        Ok(self.state.lock().pdc.get(&key).cloned())
    }
    fn set_item_skull_owner(&mut self, stack: ItemStack, skin_owner: String) -> R<ItemStack> {
        self.state.lock().item_patches.push(("skull".into(), skin_owner));
        Ok(stack)
    }
    fn set_item_edible(
        &mut self,
        stack: ItemStack,
        nutrition: i32,
        saturation: f32,
        eat_seconds: f32,
    ) -> R<ItemStack> {
        self.state
            .lock()
            .item_patches
            .push(("edible".into(), format!("{nutrition}/{saturation}/{eat_seconds}")));
        Ok(stack)
    }
    fn strip_enchants(&mut self, _player: PlayerId, _enchants: Vec<String>) -> R<u32> {
        Ok(0)
    }
    fn add_enchant_level(&mut self, player: PlayerId, slot: u32, enchant: String) -> R<i32> {
        let mut st = self.state.lock();
        let level = st.api.enchant_levels.entry((player, slot, enchant)).or_insert(0);
        *level += 1;
        Ok(*level)
    }

    /// R77 — the fake's held stack (`hotbar_item`, the same slot `get-item`
    /// answers for).
    fn held_item(&mut self, player: PlayerId) -> R<Option<ItemStack>> {
        let mut st = self.state.lock();
        st.calls.push(format!("held-item {player}"));
        Ok(st.hotbar_item.clone())
    }
}

impl wit::region_jobs::Host for FakeCtx {
    fn submit(&mut self, _owner: PlayerId, _world: String, _op: wit::region_jobs::RegionOp) -> R<Result<u64, String>> {
        Ok(Err("not in the test host".into()))
    }
    fn job_status(&mut self, _job: u64) -> R<Option<wit::region_jobs::JobProgress>> {
        Ok(None)
    }
    fn cancel_job(&mut self, _job: u64) -> R<bool> {
        Ok(false)
    }
    fn get_clipboard(&mut self, _owner: PlayerId) -> R<Option<wit::region_jobs::ClipboardVolume>> {
        Ok(None)
    }
    fn set_clipboard(&mut self, _owner: PlayerId, _clip: wit::region_jobs::ClipboardVolume) -> R<Result<(), String>> {
        Ok(Err("not in the test host".into()))
    }
    fn rotate_clipboard(&mut self, _owner: PlayerId, _quarter_turns: u8) -> R<Result<(), String>> {
        Ok(Err("not in the test host".into()))
    }
}

impl wit::world::Host for FakeCtx {
    fn get_block(&mut self, world: WorldId, pos: BlockPos) -> R<BlockState> {
        Ok(self
            .state
            .lock()
            .blocks
            .get(&(world, pos.x, pos.y, pos.z))
            .cloned()
            .unwrap_or_default())
    }
    fn set_block(&mut self, world: WorldId, pos: BlockPos, state: BlockState) -> R<bool> {
        let mut st = self.state.lock();
        st.set_blocks
            .push((world.clone(), pos.x, pos.y, pos.z, state.clone()));
        // Immediate effect: a later `get-block` sees the write.
        st.blocks.insert((world, pos.x, pos.y, pos.z), state);
        Ok(true)
    }
    fn fill(&mut self, _world: WorldId, _ops: Vec<FillOp>) -> R<()> {
        Ok(())
    }
    fn get_blocks(&mut self, world: WorldId, positions: Vec<BlockPos>) -> R<Vec<BlockState>> {
        let st = self.state.lock();
        Ok(positions
            .iter()
            .map(|pos| {
                st.blocks
                    .get(&(world.clone(), pos.x, pos.y, pos.z))
                    .cloned()
                    .unwrap_or_default()
            })
            .collect())
    }
    /// `world.replace-blocks`: scan the box, replace every block
    /// whose state is in `from` with `to`, return the count.
    fn replace_blocks(
        &mut self,
        world: WorldId,
        min: BlockPos,
        max: BlockPos,
        from: Vec<BlockState>,
        to: BlockState,
    ) -> R<u32> {
        let mut st = self.state.lock();
        let mut n = 0u32;
        for x in min.x..=max.x {
            for y in min.y..=max.y {
                for z in min.z..=max.z {
                    let key = (world.clone(), x, y, z);
                    let here = st.blocks.get(&key).cloned().unwrap_or_default();
                    if from.iter().any(|f| f == &here) {
                        st.set_blocks
                            .push((world.clone(), x, y, z, to.clone()));
                        st.blocks.insert(key, to.clone());
                        n += 1;
                    }
                }
            }
        }
        Ok(n)
    }
    fn set_blocks(&mut self, world: WorldId, changes: Vec<(BlockPos, BlockState)>) -> R<u32> {
        let mut st = self.state.lock();
        for (pos, state) in changes {
            st.set_blocks
                .push((world.clone(), pos.x, pos.y, pos.z, state.clone()));
            st.blocks.insert((world.clone(), pos.x, pos.y, pos.z), state);
        }
        Ok(st.set_blocks.len() as u32)
    }
    fn set_world_border(&mut self, _world: WorldId, border: BorderSpec) -> R<()> {
        self.state.lock().border = border;
        Ok(())
    }
    fn world_border_size(&mut self, _world: WorldId) -> R<f64> {
        Ok(self.state.lock().border.size)
    }
    fn get_world_border(&mut self, _world: WorldId) -> R<BorderSpec> {
        Ok(self.state.lock().border.clone())
    }
    fn set_game_rule(&mut self, _world: WorldId, name: String, value: String) -> R<()> {
        self.state.lock().api.game_rules.insert(name, value);
        Ok(())
    }
    fn get_game_rule(&mut self, _world: WorldId, name: String) -> R<Option<String>> {
        Ok(self.state.lock().api.game_rules.get(&name).cloned())
    }
    fn move_world_border(&mut self, world: WorldId, target_size: f64, seconds: i64, damage_buffer: f64) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("move-border {world} {target_size} {seconds} {damage_buffer}"));
        Ok(())
    }
    fn level_event(&mut self, world: WorldId, event: i32, pos: BlockPos, data: i32) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("level-event {world} {event} {} {} {} {data}", pos.x, pos.y, pos.z));
        Ok(())
    }
    fn create_level(&mut self, key: String, _void: bool) -> R<Option<String>> {
        Ok(Some(key))
    }
    fn create_level_typed(&mut self, key: String, dimension_type: String, _void: bool) -> R<Option<String>> {
        // The four vanilla dimension types, as the server's registry lists them.
        let known = ["minecraft:overworld", "minecraft:overworld_caves", "minecraft:the_end", "minecraft:the_nether"];
        Ok(known.contains(&dimension_type.as_str()).then_some(key))
    }
    fn unload_level(&mut self, _world: WorldId) -> R<bool> {
        Ok(true)
    }
    fn set_time_and_weather(
        &mut self,
        _world: WorldId,
        _time: Option<i64>,
        _storm: bool,
        _thunder: bool,
    ) -> R<()> {
        Ok(())
    }
    fn ground_at(&mut self, _world: WorldId, _x: i32, _z: i32) -> R<Option<Vec3>> {
        Ok(None)
    }
    fn safe_spawn(&mut self, _world: WorldId, _x: i32, _z: i32) -> R<Vec3> {
        Ok(Vec3 { x: 0.0, y: 0.0, z: 0.0 })
    }
    fn highest_block_y(&mut self, _world: WorldId, _x: i32, _z: i32) -> R<i32> {
        Ok(64)
    }
    fn get_temperature(&mut self, _world: WorldId, _pos: BlockPos) -> R<f64> {
        Ok(0.0)
    }
    fn biome_at(&mut self, _world: WorldId, _pos: BlockPos) -> R<String> {
        Ok("minecraft:plains".to_string())
    }
    fn set_spawn_location(&mut self, _world: WorldId, _pos: BlockPos) -> R<()> {
        Ok(())
    }
    fn difficulty_is_peaceful(&mut self, _world: WorldId) -> R<bool> {
        Ok(false)
    }
    fn set_player_head(&mut self, _world: WorldId, _pos: BlockPos, _name: String) -> R<()> {
        Ok(())
    }
    fn set_chest_contents(
        &mut self,
        _world: WorldId,
        _pos: BlockPos,
        _stacks: Vec<ItemStack>,
        _facing: String,
        _half: Option<String>,
        _lock: Option<PlayerId>,
    ) -> R<()> {
        Ok(())
    }
    fn set_chest_named(
        &mut self,
        world: WorldId,
        pos: BlockPos,
        name: Text,
        stacks: Vec<ItemStack>,
        facing: String,
    ) -> R<bool> {
        self.state.lock().calls.push(format!(
            "set-chest-named {world} {},{},{} {name} stacks={} facing={facing}",
            pos.x,
            pos.y,
            pos.z,
            stacks.len()
        ));
        Ok(true)
    }
    fn list_worlds(&mut self) -> R<Vec<WorldInfo>> {
        Ok(self.state.lock().api.worlds.clone())
    }
    fn spawn_location(&mut self, world: WorldId) -> R<Option<BlockPos>> {
        Ok(self.state.lock().api.spawns.get(&world).cloned())
    }
    fn height_range(&mut self, world: WorldId) -> R<Option<(i32, i32)>> {
        Ok(self.state.lock().api.heights.get(&world).copied())
    }
    fn get_time(&mut self, world: WorldId) -> R<Option<i64>> {
        Ok(self.state.lock().api.times.get(&world).copied())
    }
    fn get_weather(&mut self, world: WorldId) -> R<Option<WeatherState>> {
        Ok(self.state.lock().api.weathers.get(&world).cloned())
    }
    fn set_weather(&mut self, world: WorldId, weather: WeatherState) -> R<()> {
        self.state.lock().api.weathers.insert(world, weather);
        Ok(())
    }
    fn set_difficulty(&mut self, world: WorldId, difficulty: Difficulty) -> R<()> {
        self.state.lock().api.difficulty_sets.push((world, difficulty));
        Ok(())
    }
    fn highest_block_y_with(
        &mut self,
        world: WorldId,
        x: i32,
        z: i32,
        heightmap: String,
    ) -> R<Option<i32>> {
        Ok(self.state.lock().api.heightmaps.get(&(world, x, z, heightmap)).copied())
    }
    fn request_chunk_in(&mut self, world: WorldId, cx: i32, cz: i32) -> R<()> {
        self.state.lock().api.pinned_chunks.insert((world, cx, cz));
        Ok(())
    }
    fn release_chunk_in(&mut self, world: WorldId, cx: i32, cz: i32) -> R<()> {
        self.state.lock().api.pinned_chunks.remove(&(world, cx, cz));
        Ok(())
    }

    /// R76 — the bundled level: the fake answers the level id it would create
    /// (`key`), `None` for a dimension type it does not know or a bundle name
    /// that escapes its data directory.
    fn create_level_from_bundle(
        &mut self,
        key: String,
        bundle: String,
        dimension_type: String,
    ) -> R<Option<WorldId>> {
        let mut st = self.state.lock();
        st.calls.push(format!("bundle-level {key} {bundle} {dimension_type}"));
        let known = ["minecraft:overworld", "minecraft:overworld_caves", "minecraft:the_end", "minecraft:the_nether"];
        let confined = !bundle.is_empty()
            && !bundle.starts_with('/')
            && !bundle.split('/').any(|p| p == "..");
        Ok((known.contains(&dimension_type.as_str()) && confined).then_some(key))
    }

    /// R95 — the snapshot calls, recorded in call order. The fake keeps no
    /// folder: it answers from [`ApiState::snapshots`], so a test asserts the
    /// arguments and the record shape that crossed the boundary.
    fn snapshot_level_files(&mut self, key: String, name: String) -> R<Result<(), String>> {
        let mut st = self.state.lock();
        st.calls.push(format!("snapshot-level-files {key} {name}"));
        if !valid_level_key(&key) {
            return Ok(Err(format!("refused level key {key:?}")));
        }
        if !valid_snapshot_name(&name) {
            return Ok(Err(format!("refused snapshot name {name:?}")));
        }
        if st.api.snapshots.iter().any(|s| s.name == name) {
            return Ok(Err(format!("snapshot already exists: {name:?}")));
        }
        st.api.snapshot_attempts += 1;
        let modified_ms = st.api.snapshot_attempts;
        st.api.snapshots.push(wit::world::LevelSnapshot { name, modified_ms });
        Ok(Ok(()))
    }

    fn list_level_snapshots(&mut self) -> R<Vec<wit::world::LevelSnapshot>> {
        let mut st = self.state.lock();
        st.calls.push("list-level-snapshots".to_string());
        let mut out = st.api.snapshots.clone();
        out.sort_by(|a, b| a.modified_ms.cmp(&b.modified_ms).then_with(|| a.name.cmp(&b.name)));
        out.reverse();
        Ok(out)
    }

    fn remove_level_snapshot(&mut self, name: String) -> R<Result<(), String>> {
        let mut st = self.state.lock();
        st.calls.push(format!("remove-level-snapshot {name}"));
        if !valid_snapshot_name(&name) {
            return Ok(Err(format!("refused snapshot name {name:?}")));
        }
        let before = st.api.snapshots.len();
        st.api.snapshots.retain(|s| s.name != name);
        if st.api.snapshots.len() == before {
            return Ok(Err(format!("no snapshot named {name:?}")));
        }
        Ok(Ok(()))
    }

    fn restore_level_files(&mut self, key: String, name: String) -> R<Result<(), String>> {
        let mut st = self.state.lock();
        st.calls.push(format!("restore-level-files {key} {name}"));
        if !valid_level_key(&key) {
            return Ok(Err(format!("refused level key {key:?}")));
        }
        if !valid_snapshot_name(&name) {
            return Ok(Err(format!("refused snapshot name {name:?}")));
        }
        if st.api.loaded_levels.contains(&key) {
            return Ok(Err(format!("the level {key:?} is loaded; unload it first")));
        }
        if !st.api.snapshots.iter().any(|s| s.name == name) {
            return Ok(Err(format!("no snapshot named {name:?}")));
        }
        Ok(Ok(()))
    }

    fn reset_level_files_from_bundle(
        &mut self,
        key: String,
        bundle: String,
    ) -> R<Result<(), String>> {
        let mut st = self.state.lock();
        st.calls.push(format!("reset-level-files-from-bundle {key} {bundle}"));
        if !valid_level_key(&key) {
            return Ok(Err(format!("refused level key {key:?}")));
        }
        if !valid_store_path(&bundle) {
            return Ok(Err(format!("refused bundle path {bundle:?}")));
        }
        if st.api.loaded_levels.contains(&key) {
            return Ok(Err(format!("the level {key:?} is loaded; unload it first")));
        }
        if !st.api.bundles.contains(&bundle) {
            return Ok(Err(format!("bundle {bundle:?} is missing or holds no region data")));
        }
        Ok(Ok(()))
    }

    fn create_void_level(&mut self, key: String, dimension_type: String) -> R<Option<WorldId>> {
        let mut st = self.state.lock();
        st.calls.push(format!("create-void-level {key} {dimension_type}"));
        if !valid_level_key(&key) || st.api.loaded_levels.contains(&key) {
            return Ok(None);
        }
        st.api.loaded_levels.insert(key.clone());
        Ok(Some(key))
    }

    fn chiseled_shelves(
        &mut self,
        _world: WorldId,
        _min: BlockPos,
        _max: BlockPos,
    ) -> R<Result<Vec<BlockPos>, String>> {
        Ok(Ok(Vec::new()))
    }

    fn chiseled_shelf_slots(&mut self, _world: WorldId, _pos: BlockPos) -> R<Option<Vec<ItemStack>>> {
        Ok(None)
    }

    fn chiseled_shelf_set(
        &mut self,
        _world: WorldId,
        _pos: BlockPos,
        _slot: u32,
        _stack: ItemStack,
    ) -> R<bool> {
        Ok(false)
    }
}

impl wit::entity::Host for FakeCtx {
    fn spawn(&mut self, _kind: SpawnKind) -> R<()> {
        Ok(())
    }
    fn summon(&mut self, world: WorldId, kind: String, pos: Vec3) -> R<Option<EntityId>> {
        let mut st = self.state.lock();
        st.spawned.push((kind.clone(), world, pos.x, pos.y, pos.z));
        if kind != "minecraft:armor_stand" {
            return Ok(None);
        }
        let eid = st.next_eid;
        st.next_eid += 1;
        Ok(Some(eid))
    }
    fn remove(&mut self, id: EntityId) -> R<()> {
        self.state.lock().removed.push(id);
        Ok(())
    }
    fn mount(&mut self, passenger: EntityId, vehicle: EntityId) -> R<bool> {
        let mut st = self.state.lock();
        if passenger == vehicle || st.mounted.iter().any(|(p, _)| *p == passenger) {
            return Ok(false);
        }
        st.mounted.push((passenger, vehicle));
        Ok(true)
    }
    fn dismount(&mut self, id: EntityId) -> R<()> {
        let mut st = self.state.lock();
        st.dismounted.push(id);
        st.mounted.retain(|(p, _)| *p != id);
        Ok(())
    }
    fn set_pose(&mut self, id: EntityId, pose: String) -> R<()> {
        self.state.lock().poses.push((id, pose));
        Ok(())
    }
    fn clear_dropped_items(&mut self, _region: BoundingBox) -> R<u32> {
        Ok(0)
    }
    // --- mob attributes and equipment -------------------------------------
    fn get_attribute(&mut self, id: EntityId, attribute: String) -> R<Option<f64>> {
        Ok(self
            .state
            .lock()
            .attributes
            .get(&(id, attribute))
            .copied())
    }
    fn set_attribute(&mut self, id: EntityId, attribute: String, value: f64) -> R<bool> {
        self.state.lock().attributes.insert((id, attribute), value);
        Ok(true)
    }
    fn get_equipment(&mut self, id: EntityId, slot: String) -> R<Option<ItemStack>> {
        Ok(self
            .state
            .lock()
            .equipment
            .get(&(id, slot))
            .cloned())
    }
    fn set_equipment(
        &mut self,
        id: EntityId,
        slot: String,
        stack: ItemStack,
        drop_chance: f32,
    ) -> R<bool> {
        let mut st = self.state.lock();
        st.equipment.insert((id, slot.clone()), stack);
        st.drop_chances.insert((id, slot), drop_chance);
        Ok(true)
    }
    fn set_health(&mut self, id: EntityId, health: f32) -> R<bool> {
        self.state.lock().mob_health.insert(id, health);
        Ok(true)
    }
    fn get_health(&mut self, id: EntityId) -> R<Option<f32>> {
        Ok(self.state.lock().mob_health.get(&id).copied())
    }
    fn count_entities(&mut self, _kind: String, _region: BoundingBox) -> R<u32> {
        Ok(0)
    }
    fn spawn_in(&mut self, world: WorldId, kind: SpawnKind) -> R<bool> {
        let mut st = self.state.lock();
        st.calls.push(format!("spawn-in {world}"));
        st.api.spawn_kinds.push((world, spawn_kind_name(&kind).to_string()));
        Ok(false)
    }
    fn teleport(&mut self, id: EntityId, to: Location) -> R<bool> {
        self.state.lock().calls.push(format!("entity-teleport {id} {}", to.world));
        Ok(false)
    }
    fn spawn_display(
        &mut self,
        world: WorldId,
        _pos: Vec3,
        _spec: wit::entity::DisplaySpec,
    ) -> R<Option<EntityId>> {
        self.state.lock().calls.push(format!("spawn-display {world}"));
        Ok(None)
    }
    fn set_display(&mut self, _id: EntityId, _spec: wit::entity::DisplaySpec) -> R<bool> {
        Ok(false)
    }
    fn get_display(&mut self, _id: EntityId) -> R<Option<wit::entity::DisplaySpec>> {
        Ok(None)
    }
    fn spawn_tracked(&mut self, world: WorldId, kind: SpawnKind) -> R<Option<EntityId>> {
        let mut st = self.state.lock();
        st.calls.push(format!("spawn-tracked {world}"));
        st.api.spawn_kinds.push((world, spawn_kind_name(&kind).to_string()));
        Ok(None)
    }
    fn entities_of_kind(&mut self, world: WorldId, kind: String) -> R<Vec<EntityId>> {
        self.state.lock().calls.push(format!("entities-of-kind {world} {kind}"));
        Ok(Vec::new())
    }
    fn get_entity_info(&mut self, id: EntityId) -> R<Option<wit::entity::EntityInfo>> {
        self.state.lock().calls.push(format!("get-entity-info {id}"));
        Ok(None)
    }
    fn set_entity_velocity(&mut self, id: EntityId, _velocity: Vec3) -> R<bool> {
        self.state.lock().calls.push(format!("set-entity-velocity {id}"));
        Ok(false)
    }
    fn set_custom_name(&mut self, id: EntityId, _name: Option<Text>, _visible: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-custom-name {id}"));
        Ok(false)
    }
    fn set_mob_target(&mut self, mob: EntityId, _target: Option<EntityId>) -> R<bool> {
        self.state.lock().calls.push(format!("set-mob-target {mob}"));
        Ok(false)
    }
    fn tame(&mut self, mob: EntityId, _owner: PlayerId) -> R<bool> {
        self.state.lock().calls.push(format!("tame {mob}"));
        Ok(false)
    }
    fn add_mob_effect(&mut self, mob: EntityId, _effect: EffectSpec) -> R<bool> {
        self.state.lock().calls.push(format!("add-mob-effect {mob}"));
        Ok(false)
    }
    fn set_invulnerable(&mut self, id: EntityId, _invulnerable: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-invulnerable {id}"));
        Ok(false)
    }
    fn item_entities(&mut self, world: WorldId, _region: BoundingBox) -> R<Vec<wit::entity::ItemEntityInfo>> {
        self.state.lock().calls.push(format!("item-entities {world}"));
        Ok(Vec::new())
    }
    fn set_item_entity_stack(&mut self, id: EntityId, _stack: ItemStack) -> R<bool> {
        self.state.lock().calls.push(format!("set-item-entity-stack {id}"));
        Ok(false)
    }
    fn remove_entities_of_kind(&mut self, world: WorldId, kind: String, _region: BoundingBox) -> R<u32> {
        self.state.lock().calls.push(format!("remove-entities-of-kind {world} {kind}"));
        Ok(0)
    }
    fn break_block_naturally(&mut self, world: WorldId, _pos: BlockPos, _tool: Option<ItemStack>) -> R<bool> {
        self.state.lock().calls.push(format!("break-block-naturally {world}"));
        Ok(false)
    }
    fn set_sign_text(&mut self, world: WorldId, _pos: BlockPos, _lines: Vec<Text>, _front: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-sign-text {world}"));
        Ok(false)
    }
    fn swing_main_hand(&mut self, player: PlayerId) -> R<()> {
        self.state.lock().calls.push(format!("swing-main-hand {player}"));
        Ok(())
    }
    fn villager_offers(&mut self, id: EntityId) -> R<Vec<wit::entity::MerchantOffer>> {
        let mut st = self.state.lock();
        st.calls.push(format!("villager-offers {id}"));
        Ok(st.api.offers.get(&id).cloned().unwrap_or_default())
    }
    fn set_villager_offers(&mut self, id: EntityId, offers: Vec<wit::entity::MerchantOffer>) -> R<bool> {
        let mut st = self.state.lock();
        st.calls.push(format!("set-villager-offers {id}"));
        st.api.offers.insert(id, offers);
        Ok(true)
    }
    fn roll_loot_table(&mut self, table: String, _context: wit::entity::LootContext) -> R<Vec<ItemStack>> {
        self.state.lock().calls.push(format!("roll-loot-table {table}"));
        Ok(Vec::new())
    }
    fn roll_loot_table_for(
        &mut self,
        table: String,
        origin: Vec3,
        subject: PlayerId,
    ) -> R<Option<Vec<ItemStack>>> {
        self.state
            .lock()
            .calls
            .push(format!("roll-loot-table-for {table} ({}, {}, {}) {subject}", origin.x, origin.y, origin.z));
        Ok(None)
    }
    fn count_in_world(&mut self, world: WorldId) -> R<u32> {
        let mut st = self.state.lock();
        st.calls.push(format!("count-in-world {world}"));
        Ok(st.api.entity_counts.get(&world).copied().unwrap_or(0))
    }
    fn villager_info(&mut self, id: EntityId) -> R<Option<(String, i32)>> {
        let mut st = self.state.lock();
        st.calls.push(format!("villager-info {id}"));
        Ok(st.api.villagers.get(&id).cloned())
    }
    fn set_custom_name_text(&mut self, id: EntityId, name: Option<Text>) -> R<bool> {
        let mut st = self.state.lock();
        st.calls.push(format!("set-custom-name-text {id} {}", name.as_deref().unwrap_or("none")));
        Ok(true)
    }
    fn set_custom_name_visible(&mut self, id: EntityId, visible: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-custom-name-visible {id} {visible}"));
        Ok(true)
    }
    fn break_natural_drops(
        &mut self,
        world: WorldId,
        pos: BlockPos,
        tool: Option<ItemStack>,
    ) -> R<Option<Vec<ItemStack>>> {
        let mut st = self.state.lock();
        st.calls.push(format!(
            "break-natural-drops {world} {},{},{} tool={}",
            pos.x,
            pos.y,
            pos.z,
            tool.is_some()
        ));
        Ok(st.api.natural_drops.clone())
    }
    fn spawn_hat(&mut self, player: PlayerId, kind: String, scale: f64, ageable: bool) -> R<Option<EntityId>> {
        let mut st = self.state.lock();
        st.calls.push(format!("spawn-hat {player} {kind} {scale} {ageable}"));
        let eid = st.next_eid;
        st.next_eid += 1;
        Ok(Some(eid))
    }
    fn set_gravity(&mut self, id: EntityId, value: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-gravity {id} {value}"));
        Ok(true)
    }
    fn set_ai(&mut self, id: EntityId, value: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-ai {id} {value}"));
        Ok(true)
    }
    fn set_collidable(&mut self, id: EntityId, value: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-collidable {id} {value}"));
        Ok(true)
    }
    fn set_age_lock(&mut self, id: EntityId, value: bool) -> R<bool> {
        self.state.lock().calls.push(format!("set-age-lock {id} {value}"));
        Ok(true)
    }
    fn move_to(&mut self, id: EntityId, target: EntityId, speed: f64) -> R<bool> {
        self.state.lock().calls.push(format!("move-to {id} {target} {speed}"));
        Ok(true)
    }
    fn spawn_text_display(
        &mut self,
        world: WorldId,
        pos: Vec3,
        text: Text,
        style_flags: i8,
        billboard: u8,
    ) -> R<Option<EntityId>> {
        let mut st = self.state.lock();
        st.calls.push(format!(
            "spawn-text-display {world} {},{},{} {text} flags={style_flags} billboard={billboard}",
            pos.x, pos.y, pos.z
        ));
        if !st.api.worlds.iter().any(|w| w.id == world) {
            return Ok(None);
        }
        let eid = st.next_eid;
        st.next_eid += 1;
        Ok(Some(eid))
    }
    fn spawn_fireball(
        &mut self,
        shooter: EntityId,
        _pos: Vec3,
        _dir: Vec3,
        speed: f64,
        yield_power: f32,
        charged: bool,
    ) -> R<Option<EntityId>> {
        let mut st = self.state.lock();
        st.calls.push(format!("spawn-fireball {shooter} yield={yield_power} charged={charged}"));
        let eid = st.next_eid;
        st.next_eid += 1;
        st.api.fireballs.insert(eid, (Some(shooter), Some((charged, speed))));
        Ok(Some(eid))
    }
    fn fireball_info(&mut self, id: EntityId) -> R<Option<(Option<EntityId>, Option<(bool, f64)>)>> {
        let mut st = self.state.lock();
        st.calls.push(format!("fireball-info {id}"));
        Ok(st.api.fireballs.get(&id).copied())
    }
    fn redirect_fireball(&mut self, id: EntityId, owner: EntityId, _dir: Vec3, speed: f64) -> R<bool> {
        let mut st = self.state.lock();
        st.calls.push(format!("redirect-fireball {id} {owner} {speed}"));
        let Some(entry) = st.api.fireballs.get_mut(&id) else {
            return Ok(false);
        };
        entry.0 = Some(owner);
        if let Some(blast) = entry.1.as_mut() {
            blast.1 = speed;
        }
        Ok(true)
    }
}

/// The `spawn-kind` case a spawn call carried, for the mock's variant log (R69).
fn spawn_kind_name(kind: &SpawnKind) -> &'static str {
    match kind {
        SpawnKind::TntMinecart(_) => "tnt-minecart",
        SpawnKind::Hologram(_) => "hologram",
        SpawnKind::SplashPotion(_) => "splash-potion",
        SpawnKind::FallingBlock(_) => "falling-block",
        SpawnKind::FallingBlockNoDrop(_) => "falling-block-no-drop",
        SpawnKind::Projectile(_) => "projectile",
        SpawnKind::Explosion(_) => "explosion",
        SpawnKind::DroppedItem(_) => "dropped-item",
        SpawnKind::Structure(_) => "structure",
        SpawnKind::Mob(_) => "mob",
        SpawnKind::XpOrb(_) => "xp-orb",
    }
}

impl wit::scoreboard::Host for FakeCtx {
    fn apply_team_ops(&mut self, _ops: Vec<TeamOp>) -> R<()> {
        Ok(())
    }
    fn set_sidebar(&mut self, _spec: SidebarSpec) -> R<()> {
        Ok(())
    }
    fn set_sidebar_values(&mut self, spec: wit::scoreboard::SidebarValueSpec) -> R<()> {
        self.state.lock().sidebar_values.push((spec.objective, spec.rows.len()));
        Ok(())
    }
    fn set_player_sidebar_values(&mut self, player: PlayerId, spec: wit::scoreboard::SidebarValueSpec) -> R<()> {
        let rows: Vec<String> = spec
            .rows
            .iter()
            .map(|row| match row {
                Some(line) => format!("{}={}", line.text, line.value.as_deref().unwrap_or("")),
                None => "-".to_string(),
            })
            .collect();
        self.state
            .lock()
            .calls
            .push(format!("player-sidebar {player} {} [{}]", spec.objective, rows.join("|")));
        Ok(())
    }
    fn set_tablist_name(&mut self, _player: PlayerId, _name: Option<Text>) -> R<()> {
        Ok(())
    }
    fn set_tab_list(&mut self, _spec: TabListSpec) -> R<()> {
        Ok(())
    }
    fn send_tab_list(&mut self, _player: PlayerId, _spec: TabListSpec) -> R<()> {
        Ok(())
    }
    fn set_health_display(&mut self, _spec: HealthDisplaySpec) -> R<()> {
        Ok(())
    }
    fn set_health_score(&mut self, _player: PlayerId, _score: Option<i32>) -> R<()> {
        Ok(())
    }
    fn rank_prefix(&mut self, _player: PlayerId) -> R<Option<String>> {
        Ok(None)
    }
    fn rank_suffix(&mut self, _player: PlayerId) -> R<Option<String>> {
        Ok(None)
    }

    fn player_team(&mut self, _player: PlayerId) -> R<Option<wit::scoreboard::TeamInfo>> {
        Ok(None)
    }

    fn set_objective(
        &mut self,
        _player: PlayerId,
        _objective: String,
        _title: Text,
        _display: wit::scoreboard::DisplaySlot,
    ) -> R<()> {
        Ok(())
    }
    fn set_score(
        &mut self,
        _player: PlayerId,
        _objective: String,
        _entry: String,
        _score: i32,
    ) -> R<()> {
        Ok(())
    }
    fn clear(&mut self, _player: PlayerId, _objective: String) -> R<()> {
        Ok(())
    }
}

impl wit::bossbar::Host for FakeCtx {
    fn show(
        &mut self,
        _player: PlayerId,
        _id: String,
        _title: Text,
        _color: wit::bossbar::Color,
        _style: wit::bossbar::Style,
        _progress: f32,
    ) -> R<()> {
        Ok(())
    }
    fn update(
        &mut self,
        _player: PlayerId,
        _id: String,
        _title: Option<Text>,
        _progress: Option<f32>,
    ) -> R<()> {
        Ok(())
    }
    fn hide(&mut self, _player: PlayerId, _id: String) -> R<()> {
        Ok(())
    }
}

impl wit::gui::Host for FakeCtx {
    fn open_free_slots(
        &mut self,
        _player: PlayerId,
        _title: Text,
        _rows: i32,
        _items: Vec<GuiItem>,
        _slots: Vec<wit::gui::GuiSlot>,
    ) -> R<()> {
        Ok(())
    }
    fn open(&mut self, player: PlayerId, _title: Text, rows: i32, items: Vec<GuiItem>) -> R<()> {
        self.state
            .lock()
            .guis
            .push((self.plugin.clone(), player, rows, items.len()));
        Ok(())
    }
    fn set_item(&mut self, _player: PlayerId, _item: GuiItem) -> R<()> {
        Ok(())
    }
    fn close(&mut self, _player: PlayerId) -> R<()> {
        Ok(())
    }
    fn open_free(&mut self, player: PlayerId, _title: Text, rows: i32, items: Vec<GuiItem>) -> R<()> {
        self.state.lock().guis.push((self.plugin.clone(), player, rows, items.len()));
        Ok(())
    }
    fn open_team_inventory(
        &mut self,
        player: PlayerId,
        team: String,
        _title: Text,
        rows: i32,
        items: Vec<GuiItem>,
    ) -> R<()> {
        let mut st = self.state.lock();
        st.guis.push((self.plugin.clone(), player, rows, items.len()));
        st.team_inventory.insert(team, items);
        Ok(())
    }
    fn team_inventory(&mut self, team: String) -> R<Vec<GuiItem>> {
        Ok(self.state.lock().team_inventory.get(&team).cloned().unwrap_or_default())
    }
}

/// The fake's recipe registry: `add-shaped`/`add-shapeless` record the id,
/// `remove`/`clear` take it back — enough for a guest to prove the calls
/// reach the host and the return values round-trip.
impl wit::recipes::Host for FakeCtx {
    fn add_shaped(&mut self, recipe: wit::recipes::ShapedRecipe) -> R<bool> {
        self.state.lock().recipes.push(recipe.id);
        Ok(true)
    }
    fn add_shapeless(&mut self, recipe: wit::recipes::ShapelessRecipe) -> R<bool> {
        self.state.lock().recipes.push(recipe.id);
        Ok(true)
    }
    fn remove(&mut self, id: String) -> R<bool> {
        let mut st = self.state.lock();
        let before = st.recipes.len();
        st.recipes.retain(|r| *r != id);
        Ok(st.recipes.len() != before)
    }
    fn clear(&mut self) -> R<u32> {
        let mut st = self.state.lock();
        let n = st.recipes.len() as u32;
        st.recipes.clear();
        Ok(n)
    }
    /// R-NEW-WasmSuiteMisc: the vanilla-table toggle, recorded so a guest's
    /// `disable_vanilla`/`enable_vanilla` calls are observable.
    fn disable_vanilla(&mut self, id: String) -> R<bool> {
        self.state.lock().disabled_vanilla.insert(id);
        Ok(true)
    }
    fn enable_vanilla(&mut self, id: String) -> R<bool> {
        Ok(self.state.lock().disabled_vanilla.remove(&id))
    }
}

/// Dialogs: the fake records the built dialog as its NBT tag so a test can
/// assert the shape (type, title, inputs, buttons).
impl wit::dialogs::Host for FakeCtx {
    fn show(&mut self, player: PlayerId, dialog: wit::dialogs::Dialog) -> R<()> {
        self.state.lock().dialogs.push((player, format!("{dialog:?}")));
        Ok(())
    }
    fn clear(&mut self, player: PlayerId) -> R<()> {
        self.state.lock().dialogs_cleared.push(player);
        Ok(())
    }
}

/// The path rule shared with the real host (`plugins/api/storage.rs`
/// `valid_store_path`): a name relative to the plugin's data directory — not
/// empty, not absolute, no backslash, no `..` component.
fn valid_store_path(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && std::path::Path::new(name)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir))
}

/// The level-key rule shared with the real host (`plugins/api/world.rs`
/// `plugin_level_dir`): an `Identifier` this server accepts, minus the three
/// root dimensions a plugin may not touch (`minecraft:overworld`,
/// `minecraft:the_nether`, `minecraft:the_end`).
fn valid_level_key(key: &str) -> bool {
    let (ns, path) = match key.split_once(':') {
        Some((ns, p)) => (ns, p),
        None => ("minecraft", key),
    };
    let valid = |t: &str, slash: bool| {
        !t.is_empty()
            && t.chars().all(|c| {
                c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || matches!(c, '.' | '_' | '-')
                    || (slash && c == '/')
            })
    };
    valid(ns, false)
        && valid(path, true)
        && !matches!(
            key,
            "minecraft:overworld" | "minecraft:the_nether" | "minecraft:the_end"
        )
}

/// The snapshot-name rule shared with the real host (`plugins/api/world.rs`
/// `valid_snapshot_name`): exactly one plain path component.
fn valid_snapshot_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut parts = std::path::Path::new(name).components();
    matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

impl wit::storage::Host for FakeCtx {
    fn get(&mut self, key: String) -> R<Option<Vec<u8>>> {
        Ok(self
            .state
            .lock()
            .kv
            .get(&format!("{}/{}", self.plugin, key))
            .cloned())
    }
    fn set(&mut self, key: String, value: Vec<u8>) -> R<()> {
        self.state
            .lock()
            .kv
            .insert(format!("{}/{}", self.plugin, key), value);
        Ok(())
    }
    fn delete(&mut self, key: String) -> R<bool> {
        Ok(self
            .state
            .lock()
            .kv
            .remove(&format!("{}/{}", self.plugin, key))
            .is_some())
    }
    fn read_config(&mut self, _name: String) -> R<Option<String>> {
        Ok(None)
    }

    fn append_file(&mut self, name: String, data: Vec<u8>) -> R<Result<(), String>> {
        if !valid_store_path(&name) {
            return Ok(Err(format!("invalid plugin data file name: {name:?}")));
        }
        self.state
            .lock()
            .files
            .entry(format!("{}/{}", self.plugin, name))
            .or_default()
            .extend_from_slice(&data);
        Ok(Ok(()))
    }

    fn write_file(&mut self, name: String, data: Vec<u8>) -> R<Result<(), String>> {
        if !valid_store_path(&name) {
            return Ok(Err(format!("invalid plugin data file name: {name:?}")));
        }
        self.state
            .lock()
            .files
            .insert(format!("{}/{}", self.plugin, name), data);
        Ok(Ok(()))
    }

    fn read_file(&mut self, name: String) -> R<Option<Vec<u8>>> {
        if !valid_store_path(&name) {
            return Ok(None);
        }
        Ok(self
            .state
            .lock()
            .files
            .get(&format!("{}/{}", self.plugin, name))
            .cloned())
    }

    fn rename_file(&mut self, from: String, to: String) -> R<Result<(), String>> {
        if !valid_store_path(&from) {
            return Ok(Err(format!("invalid plugin data file name: {from:?}")));
        }
        if !valid_store_path(&to) {
            return Ok(Err(format!("invalid plugin data file name: {to:?}")));
        }
        let mut st = self.state.lock();
        let key_from = format!("{}/{}", self.plugin, from);
        let key_to = format!("{}/{}", self.plugin, to);
        let Some(data) = st.files.remove(&key_from) else {
            return Ok(Err(format!("no such plugin data file: {from:?}")));
        };
        st.files.insert(key_to, data);
        Ok(Ok(()))
    }

    fn remove_file(&mut self, name: String) -> R<bool> {
        if !valid_store_path(&name) {
            return Ok(false);
        }
        Ok(self
            .state
            .lock()
            .files
            .remove(&format!("{}/{}", self.plugin, name))
            .is_some())
    }

    /// R-NEW-GuestIntegrations — the regular-file names one level under the data
    /// directory folder `prefix` (`""` = the root) of the fake's file map
    /// (stored as `<plugin>/<name>`); sorted, and a missing folder answers `[]`.
    fn list_files(&mut self, prefix: String) -> R<Vec<String>> {
        if !prefix.is_empty() && !valid_store_path(&prefix) {
            return Ok(Vec::new());
        }
        let st = self.state.lock();
        let want = if prefix.is_empty() {
            format!("{}/", self.plugin)
        } else {
            format!("{}/{}/", self.plugin, prefix)
        };
        let mut out: Vec<String> = st
            .files
            .keys()
            .filter_map(|k| k.strip_prefix(&want))
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(str::to_string)
            .collect();
        out.sort();
        Ok(out)
    }

    /// R89 — the child keys one level under a dotted prefix of the fake's KV (stored as
    /// `<plugin>/<dotted key>`, as `set` writes them).
    fn keys(&mut self, prefix: String) -> R<Vec<String>> {
        let st = self.state.lock();
        let want = if prefix.is_empty() {
            format!("{}/", self.plugin)
        } else {
            format!("{}/{}.", self.plugin, prefix)
        };
        let mut out: Vec<String> = st
            .kv
            .keys()
            .filter_map(|k| k.strip_prefix(&want))
            .map(|rest| rest.split('.').next().unwrap_or(rest).to_string())
            .collect();
        out.sort();
        out.dedup();
        Ok(out)
    }
}

impl wit::log::Host for FakeCtx {
    fn log(&mut self, level: LogLevel, message: String) -> R<()> {
        self.state
            .lock()
            .logs
            .push((self.plugin.clone(), level, message));
        Ok(())
    }
    fn log_event(&mut self, kind: String, payload: String) -> R<()> {
        self.state
            .lock()
            .logs
            .push((self.plugin.clone(), LogLevel::Info, format!("event:{kind}:{payload}")));
        Ok(())
    }
}

impl wit::commands::Host for FakeCtx {
    fn hide_node(&mut self, viewer: String, path: String) -> R<()> {
        self.state.lock().command_nodes.push((viewer, path, true));
        Ok(())
    }

    fn show_node(&mut self, viewer: String, path: String) -> R<()> {
        self.state.lock().command_nodes.push((viewer, path, false));
        Ok(())
    }

    fn hide_nodes(&mut self, viewer: String, paths: Vec<String>) -> R<()> {
        let mut st = self.state.lock();
        st.command_nodes.extend(paths.into_iter().map(|p| (viewer.clone(), p, true)));
        Ok(())
    }

    fn show_nodes(&mut self, viewer: String, paths: Vec<String>) -> R<()> {
        let mut st = self.state.lock();
        st.command_nodes.extend(paths.into_iter().map(|p| (viewer.clone(), p, false)));
        Ok(())
    }

    fn root_names(&mut self) -> R<Vec<String>> {
        Ok(self.state.lock().command_roots.clone())
    }
}

impl wit::clock::Host for FakeCtx {
    fn now_millis(&mut self) -> R<i64> {
        beichen_plugin_host::stats::name_host_call("clock.now-millis");
        let (now, sleep_ms) = {
            let st = self.state.lock();
            (st.now_ms, st.sleep_ms)
        };
        if sleep_ms > 0 {
            std::thread::sleep(Duration::from_millis(sleep_ms));
        }
        Ok(now as i64)
    }
}

impl wit::db::Host for FakeCtx {
    fn query(&mut self, _sql: String, _params: Vec<wit::db::DbValue>) -> R<Result<u64, String>> {
        Ok(Err("no database in the fake".to_string()))
    }
    fn take_results(&mut self) -> R<Vec<wit::db::DbResult>> {
        Ok(Vec::new())
    }
}

impl wit::perms::Host for FakeCtx {
    fn set_player_perms(&mut self, _player: String, _snapshot: Option<wit::perms::PermSnapshot>) -> R<bool> {
        Ok(false)
    }
}

impl wit::egress::Host for FakeCtx {
    fn http_post(&mut self, url: String, body: String, _content_type: String) -> R<()> {
        self.state.lock().http_posts.push((url, body));
        Ok(())
    }
    fn send_plugin_message(&mut self, _player: PlayerId, _channel: String, _data: Vec<u8>) -> R<()> {
        Ok(())
    }

    /// `egress.http-deliver` — the fake applies the contract's refusals
    /// ("no requests", "url must be http or https"), records the batch and
    /// answers the next tag, and queues one all-complete outcome so the
    /// matching `take-http-outcomes` reports it exactly once.
    fn http_deliver(
        &mut self,
        requests: Vec<wit::egress::HttpRequest>,
        retry: wit::egress::HttpRetry,
    ) -> R<Result<u64, String>> {
        let mut st = self.state.lock();
        st.calls.push(format!("http-deliver n={}", requests.len()));
        if requests.is_empty() {
            return Ok(Err("no requests".to_string()));
        }
        if requests
            .iter()
            .any(|r| !(r.url.starts_with("http://") || r.url.starts_with("https://")))
        {
            return Ok(Err("url must be http or https".to_string()));
        }
        st.api.http_publishes += 1;
        let tag = st.api.http_publishes;
        let completed = requests.len() as u32;
        st.api.http_deliveries.push(requests);
        st.api.http_retry = Some(retry);
        st.api.http_outcomes.push(wit::egress::HttpOutcome {
            tag,
            completed,
            attempts: 1,
            status: 204,
            rate_limited: false,
            transport_error: String::new(),
            headers: Vec::new(),
            body: String::new(),
        });
        Ok(Ok(tag))
    }

    fn take_http_outcomes(&mut self) -> R<Vec<wit::egress::HttpOutcome>> {
        let mut st = self.state.lock();
        st.calls.push("take-http-outcomes".to_string());
        Ok(std::mem::take(&mut st.api.http_outcomes))
    }
}

impl wit::extras::Host for FakeCtx {
    fn chunk_ready(&mut self, _cx: i32, _cz: i32) -> R<bool> {
        Ok(true)
    }
    fn request_chunk(&mut self, _cx: i32, _cz: i32) -> R<()> {
        Ok(())
    }
    fn release_chunk(&mut self, _cx: i32, _cz: i32) -> R<()> {
        Ok(())
    }
    fn rng_u64(&mut self) -> R<u64> {
        let mut st = self.state.lock();
        st.rng_draws += 1;
        Ok(st.rng_draws)
    }
    fn take_pending_deaths(&mut self) -> R<Vec<wit::events::PlayerDeathEvent>> {
        Ok(Vec::new())
    }
}

impl wit::meetups::Host for FakeCtx {
    fn begin_block_journal(&mut self, _region: BoundingBox) -> R<()> {
        Ok(())
    }
    fn restore_block_journal(&mut self, _exclude: BoundingBox) -> R<u32> {
        Ok(0)
    }
    fn journal_restore_pending(&mut self) -> R<u32> {
        Ok(0)
    }
    fn tick_section(&mut self, _label: String) -> R<()> {
        Ok(())
    }
    fn tick_block_pos(&mut self, _pos: BlockPos) -> R<()> {
        Ok(())
    }
}

// ---------- helpers ----------

/// The per-call budget the shared test host runs under. The production budget (`Limits::default`,
/// 25 ms) is wall time on the epoch ticker: a guest descheduled for that long under CPU contention
/// (a gate running several build and test jobs at once) traps a healthy call. These tests assert
/// dispatch behaviour, not the budget; the budget tests pass their own `Limits` (`host_with_limits`).
/// A spinning guest still traps, after this bound.
pub const TEST_CALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// Build a host around a shared state with the test call budget; returns both so the test can inspect
/// the state after calls.
pub fn host_with(state: FakeState) -> (PluginHost<FakeCtx>, Arc<Mutex<FakeState>>) {
    let limits = Limits { call_budget: TEST_CALL_BUDGET, ..Limits::default() };
    host_with_limits(state, limits)
}


pub fn host_with_limits(
    state: FakeState,
    limits: Limits,
) -> (PluginHost<FakeCtx>, Arc<Mutex<FakeState>>) {
    let state = Arc::new(Mutex::new(state));
    let factory = {
        let state = Arc::clone(&state);
        move |plugin: &str| FakeCtx {
            state: Arc::clone(&state),
            plugin: plugin.to_string(),
        }
    };
    let host = PluginHost::with_limits(factory, limits).expect("plugin host");
    (host, state)
}

pub fn projectile_impact(projectile: i32, entity: Option<i32>, block: Option<BlockPos>) -> Event {
    Event::ProjectileImpact(wit::events::ProjectileImpactEvent {
        projectile, shooter: None, hit_entity: entity, hit_block: block,
    })
}

pub fn entity_mount(entity: i32, vehicle: i32) -> Event {
    Event::EntityMount(wit::events::EntityMountEvent { entity, vehicle, cancelled: false })
}

pub fn player_leash(player: &str, entity: i32, holder: i32) -> Event {
    Event::PlayerLeashEntity(wit::events::PlayerLeashEntityEvent {
        player: player.into(), entity, holder, hand: wit::events::Hand::MainHand, cancelled: false,
    })
}

pub fn entity_pickup(entity: i32, item: i32, stack: Vec<u8>) -> Event {
    Event::EntityPickupItem(wit::events::EntityPickupItemEvent { entity, item, stack, cancelled: false })
}

pub fn entity_drop(entity: i32, stack: Vec<u8>) -> Event {
    Event::EntityDropItem(wit::events::EntityDropItemEvent { entity, stack, cancelled: false })
}

pub fn inventory_drag(player: &str) -> Event {
    Event::InventoryDrag(wit::events::InventoryDragEvent {
        player: player.to_string(),
        menu: wit::events::MenuKind::Player,
        old_cursor: None,
        new_items: Vec::new(),
        cancelled: false,
    })
}

pub fn entity_remove(entity: i32, cause: wit::events::EntityRemoveCause) -> Event {
    Event::EntityRemove(wit::events::EntityRemoveEvent { entity, cause })
}

/// A `gui-click` event for `player` at `slot` (neutral `allow` result).
pub fn gui_click(player: &str, slot: i32) -> Event {
    Event::GuiClick(
        beichen_plugin_host::bindings::beichenmc::plugin::events::GuiClickEvent {
            player: player.to_string(),
            slot,
            input: 0,
            button: 0,
            kind: beichen_plugin_host::bindings::beichenmc::plugin::events::GuiKind::Other,
            items: Vec::new(),
            result: beichen_plugin_host::GuiClickResult::Allow,
        },
    )
}

pub fn chat(player: &str, message: &str) -> Event {
    Event::AsyncChat(wit::events::AsyncChatEvent {
        player: player.to_string(),
        message: message.to_string(),
        cancelled: false,
    })
}

pub fn damage(player: &str, amount: f32) -> Event {
    Event::EntityDamage(wit::events::EntityDamageEvent {
        victim: wit::events::EntityRef::Player(player.to_string()),
        entity_type: "minecraft:player".to_string(),
        damager: None,
        direct: None,
        cause: "minecraft:player_attack".to_string(),
        amount,
        cancelled: false,
    })
}

pub fn cmd_sender(name: &str) -> CommandSender {
    CommandSender {
        kind: SenderKind::Player,
        player: Some(name.to_string()),
        name: name.to_string(),
    }
}

pub fn console_sender() -> CommandSender {
    CommandSender {
        kind: SenderKind::Console,
        player: None,
        name: "CONSOLE".to_string(),
    }
}

// R78-R87 (WIT-D2): the combat seams, the fireball pair, the menu close, the
// new death/loot/anvil fields and the mutable click stacks. The shared fake
// already carries every host method these records need; only the builders the
// round-trip tests use live here.

// R76-R89 (WIT-D1): the spectator surfaces. The other new host methods live in
// their trait's existing `impl` block above (appended, per the append-only rule;
// Rust allows only one `impl Trait for Type`, so the new methods had to join them).
impl wit::spectator::Host for FakeCtx {
    /// R88 — the debug reconcile: recorded with the guest's roster bit.
    fn force_next_debug_tick(&mut self, player: PlayerId, reduced: bool) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("force-debug {player} {reduced}"));
        Ok(true)
    }
}

impl beichen_plugin_host::arena::beichenmc::arena::arena::Host for FakeCtx {
    fn snapshot_region(
        &mut self,
        world: String,
        min_x: i32,
        min_y: i32,
        min_z: i32,
        max_x: i32,
        max_y: i32,
        max_z: i32,
        include_entities: bool,
    ) -> R<Result<u64, String>> {
        self.state.lock().calls.push(format!(
            "snapshot-region {world} {min_x} {min_y} {min_z} {max_x} {max_y} {max_z} {include_entities}"
        ));
        Ok(Ok(1))
    }

    fn bake_schematic(
        &mut self,
        path: String,
        dimension_type: String,
        base_y: i32,
    ) -> R<Result<u64, String>> {
        self.state
            .lock()
            .calls
            .push(format!("bake-schematic {path} {dimension_type} {base_y}"));
        Ok(Ok(1))
    }

    fn start_bake_schematic(
        &mut self,
        path: String,
        dimension_type: String,
        base_y: i32,
    ) -> R<Result<u64, String>> {
        self.state
            .lock()
            .calls
            .push(format!("start-bake-schematic {path} {dimension_type} {base_y}"));
        Ok(Ok(1))
    }

    fn poll_bake_schematic(&mut self, job_id: u64) -> R<Result<Option<u64>, String>> {
        self.state
            .lock()
            .calls
            .push(format!("poll-bake-schematic {job_id}"));
        Ok(Ok(Some(1)))
    }

    fn restore_snapshot(
        &mut self,
        world: String,
        snapshot: u64,
        target_chunk_x: i32,
        target_chunk_z: i32,
        clear_entities: bool,
        spawn_entities: bool,
        mark_dirty: bool,
    ) -> R<Result<beichen_plugin_host::arena::beichenmc::arena::arena::RestoreStats, String>> {
        self.state.lock().calls.push(format!(
            "restore-snapshot {world} {snapshot} {target_chunk_x} {target_chunk_z} {clear_entities} {spawn_entities} {mark_dirty}"
        ));
        Ok(Ok(
            beichen_plugin_host::arena::beichenmc::arena::arena::RestoreStats {
                chunks_total: 1,
                chunks_restored: 1,
                chunks_skipped: 0,
                sections_restored: 1,
                block_entities_restored: 0,
                entities_cleared: 0,
                entities_spawned: 0,
                elapsed_us: 10,
            },
        ))
    }

    fn drop_snapshot(&mut self, snapshot: u64) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("drop-snapshot {snapshot}"));
        Ok(true)
    }

    fn set_chest_loot_table(
        &mut self,
        world: String,
        x: i32,
        y: i32,
        z: i32,
        loot_table: String,
        _seed: Option<i64>,
    ) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("set-chest-loot-table {world} {x} {y} {z} {loot_table}"));
        Ok(true)
    }

    fn set_villager_data(
        &mut self,
        entity_id: i32,
        profession: String,
        level: i32,
        xp: i32,
    ) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("set-villager-data {entity_id} {profession} {level} {xp}"));
        Ok(true)
    }

    fn spawn_item_frame(
        &mut self,
        world: String,
        x: i32,
        y: i32,
        z: i32,
        facing: String,
        item_name: String,
        fixed: bool,
    ) -> R<Option<i32>> {
        self.state.lock().calls.push(format!(
            "spawn-item-frame {world} {x} {y} {z} {facing} {item_name} {fixed}"
        ));
        Ok(Some(1))
    }

    fn set_end_gateway_exit(
        &mut self,
        world: String,
        x: i32,
        y: i32,
        z: i32,
        exit_x: i32,
        exit_y: i32,
        exit_z: i32,
        exact: bool,
    ) -> R<bool> {
        self.state.lock().calls.push(format!(
            "set-end-gateway-exit {world} {x} {y} {z} {exit_x} {exit_y} {exit_z} {exact}"
        ));
        Ok(true)
    }

    fn reset_warden_warning(&mut self, player: String) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("reset-warden-warning {player}"));
        Ok(true)
    }

    fn set_mob_persistent(&mut self, entity_id: i32, persistent: bool) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("set-mob-persistent {entity_id} {persistent}"));
        Ok(true)
    }

    fn set_glowing(&mut self, entity_id: i32, glowing: bool) -> R<bool> {
        self.state
            .lock()
            .calls
            .push(format!("set-glowing {entity_id} {glowing}"));
        Ok(true)
    }

    fn is_creative_menu_item(&mut self, _item_name: String) -> R<bool> {
        Ok(true)
    }

    fn start_run_replay(
        &mut self,
        world: String,
        snapshot: u64,
        target_chunk_x: i32,
        target_chunk_z: i32,
        player: String,
        run_id: String,
        meta_json: String,
    ) -> R<bool> {
        let _ = (world, snapshot, target_chunk_x, target_chunk_z, player, run_id, meta_json);
        Ok(true)
    }

    fn record_run_replay_event(
        &mut self,
        run_id: String,
        kind: String,
        label: String,
    ) -> R<bool> {
        let _ = (run_id, kind, label);
        Ok(true)
    }

    fn start_match_replay(
        &mut self,
        world: String,
        snapshot: u64,
        origin_chunk_x: i32,
        origin_chunk_z: i32,
        mode: String,
        run_id: String,
        roster_json: String,
        meta_json: String,
    ) -> R<bool> {
        let _ = (
            world,
            snapshot,
            origin_chunk_x,
            origin_chunk_z,
            mode,
            run_id,
            roster_json,
            meta_json,
        );
        Ok(true)
    }

    fn start_world_replay(
        &mut self,
        worlds: Vec<String>,
        half_size: u32,
        mode: String,
        run_id: String,
        roster_json: String,
        meta_json: String,
    ) -> R<bool> {
        let _ = (worlds, half_size, mode, run_id, roster_json, meta_json);
        Ok(true)
    }

    fn add_replay_participant(
        &mut self,
        run_id: String,
        uuid: String,
        name: String,
        color: u32,
    ) -> R<bool> {
        let _ = (run_id, uuid, name, color);
        Ok(true)
    }

    fn finish_run_replay(&mut self, run_id: String, summary_json: String) -> R<bool> {
        let _ = (run_id, summary_json);
        Ok(true)
    }
}

impl beichen_plugin_host::udp::beichenmc::udp::udp::Host for FakeCtx {
    fn bind(&mut self, _bind_addr: String) -> R<Result<(u64, String), String>> {
        Ok(Err("udp disabled in FakeCtx".to_string()))
    }
    fn close(&mut self, _handle: u64) -> R<()> {
        Ok(())
    }
    fn recv_batch(
        &mut self,
        _handle: u64,
        _max_count: u32,
    ) -> R<Vec<beichen_plugin_host::udp::beichenmc::udp::udp::Datagram>> {
        Ok(Vec::new())
    }
    fn send_batch(
        &mut self,
        _handle: u64,
        _datagrams: Vec<beichen_plugin_host::udp::beichenmc::udp::udp::Datagram>,
    ) -> R<u32> {
        Ok(0)
    }
}

impl beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::Host for FakeCtx {
    fn get_block_entities(
        &mut self,
        _world: String,
        positions: Vec<beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::BlockPos>,
    ) -> R<Vec<Option<Vec<u8>>>> {
        Ok(vec![None; positions.len()])
    }
    fn get_section_block_entities(
        &mut self,
        _world: String,
        _sx: i32,
        _sy: i32,
        _sz: i32,
    ) -> R<Vec<(beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::BlockPos, Vec<u8>)>> {
        Ok(Vec::new())
    }
    fn set_block_entities(
        &mut self,
        _world: String,
        _entries: Vec<(beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::BlockPos, Vec<u8>)>,
    ) -> R<u32> {
        Ok(0)
    }
    fn set_biomes(
        &mut self,
        _world: String,
        _entries: Vec<(beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::BlockPos, String)>,
    ) -> R<u32> {
        Ok(0)
    }
    fn get_entity_nbt(&mut self, _world: String, _uuid: String) -> R<Option<Vec<u8>>> {
        Ok(None)
    }
    fn spawn_entity_nbt(
        &mut self,
        _world: String,
        _uuid: String,
        _x: f64,
        _y: f64,
        _z: f64,
        _yaw: f32,
        _pitch: f32,
        _copy_from: Option<String>,
        _nbt: Vec<u8>,
    ) -> R<Option<i32>> {
        Ok(None)
    }
    fn merge_entity_nbt(
        &mut self,
        _world: String,
        _uuid: String,
        _has_move: bool,
        _rel_flags: u8,
        _x: f64,
        _y: f64,
        _z: f64,
        _yaw: f32,
        _pitch: f32,
        _nbt: Vec<u8>,
    ) -> R<bool> {
        Ok(false)
    }
    fn set_entity_passengers(
        &mut self,
        _world: String,
        _vehicle_uuid: String,
        _op: u8,
        _passenger_uuids: Vec<String>,
    ) -> R<bool> {
        Ok(false)
    }
    fn delete_entity_by_uuid(&mut self, _world: String, _uuid: String) -> R<bool> {
        Ok(false)
    }
    fn list_markers(
        &mut self,
        _world: String,
    ) -> R<Vec<beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::EntityNbtInfo>> {
        Ok(Vec::new())
    }
    fn tick_blocks(
        &mut self,
        _world: String,
        _positions: Vec<beichen_plugin_host::world_nbt::beichenmc::world_nbt::world_nbt::BlockPos>,
    ) -> R<u32> {
        Ok(0)
    }
    fn ack_block_changes(&mut self, _player: String, _sequence: i32) -> R<()> {
        Ok(())
    }
    fn set_movement_bypass(&mut self, _player: String, _bypass: bool) -> R<()> {
        Ok(())
    }
}

impl beichen_plugin_host::fluid_regions::beichenmc::fluid_regions::fluid_regions::Host
    for FakeCtx
{
    fn put(
        &mut self,
        _dimension: String,
        _key: String,
        _min: beichen_plugin_host::fluid_regions::beichenmc::fluid_regions::fluid_regions::Point,
        _max: beichen_plugin_host::fluid_regions::beichenmc::fluid_regions::fluid_regions::Point,
        _physics: beichen_plugin_host::fluid_regions::beichenmc::fluid_regions::fluid_regions::Rules,
        _ticks: u32,
    ) -> R<Result<(), String>> {
        Ok(Ok(()))
    }

    fn remove(&mut self, _dimension: String, _key: String) -> R<bool> {
        Ok(false)
    }
}

impl beichen_plugin_host::team_nametag::beichenmc::team_nametag::team_nametag::Host for FakeCtx {
    fn set_nametag_visibility(
        &mut self,
        team: String,
        visibility: beichen_plugin_host::team_nametag::beichenmc::team_nametag::team_nametag::NametagVisibility,
    ) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("set-nametag-visibility {team} {visibility:?}"));
        Ok(())
    }
}

impl beichen_plugin_host::skin_mask::beichenmc::skin_mask::skin_mask::Host for FakeCtx {
    fn set_skin_hidden(&mut self, player: String, hidden: bool) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("set-skin-hidden {player} {hidden}"));
        Ok(())
    }
}

impl beichen_plugin_host::skin_mask_bypass::beichenmc::skin_mask_bypass::skin_mask_bypass::Host
    for FakeCtx
{
    fn set_skin_mask_bypass(&mut self, viewer: String, bypass: bool) -> R<()> {
        self.state
            .lock()
            .calls
            .push(format!("set-skin-mask-bypass {viewer} {bypass}"));
        Ok(())
    }
}

impl beichen_plugin_host::bedrock::beichenmc::bedrock::types::Host for FakeCtx {}

impl beichen_plugin_host::bedrock::beichenmc::bedrock::host::Host for FakeCtx {
    fn is_bedrock(&mut self, _player: String) -> R<bool> {
        Ok(false)
    }
    fn device_os(
        &mut self,
        _player: String,
    ) -> R<Option<beichen_plugin_host::bedrock::beichenmc::bedrock::types::BedrockDeviceOs>> {
        Ok(None)
    }
    fn input_mode(
        &mut self,
        _player: String,
    ) -> R<Option<beichen_plugin_host::bedrock::beichenmc::bedrock::types::BedrockInputMode>> {
        Ok(None)
    }
    fn xuid(&mut self, _player: String) -> R<Option<String>> {
        Ok(None)
    }
    fn get_player_info(
        &mut self,
        _player: String,
    ) -> R<Option<beichen_plugin_host::bedrock::beichenmc::bedrock::types::BedrockPlayerInfo>> {
        Ok(None)
    }
}

impl beichen_plugin_host::db_write::beichenmc::db_write::db_write::Host for FakeCtx {
    fn execute(&mut self, _statement: String, _params: Vec<String>) -> R<Result<u64, String>> {
        Ok(Err("no named-statement connection granted".into()))
    }
}

impl beichen_plugin_host::runtime_tuning::beichenmc::runtime_tuning::runtime_tuning::Host
    for FakeCtx
{
    fn view_distance(&mut self) -> R<i32> {
        Ok(10)
    }
    fn max_view_distance(&mut self) -> R<i32> {
        Ok(12)
    }
    fn set_view_distance(&mut self, chunks: i32) -> R<Result<i32, String>> {
        self.state
            .lock()
            .calls
            .push(format!("set-view-distance {chunks}"));
        Ok(Ok(chunks))
    }
    fn mob_cap(&mut self, _category: String) -> R<Option<i32>> {
        Ok(None)
    }
    fn max_mob_cap(&mut self) -> R<i32> {
        Ok(128)
    }
    fn set_mob_cap(&mut self, category: String, limit: i32) -> R<Result<i32, String>> {
        self.state
            .lock()
            .calls
            .push(format!("set-mob-cap {category} {limit}"));
        Ok(Ok(limit))
    }
    fn memory_limit_mb(&mut self) -> R<Option<u64>> {
        Ok(None)
    }
    fn get_pregen_coverage(
        &mut self,
        _world: String,
        _center_x: i32,
        _center_z: i32,
        _radius_blocks: i32,
    ) -> R<
        Option<
            beichen_plugin_host::runtime_tuning::beichenmc::runtime_tuning::runtime_tuning::PregenCoverage,
        >,
    > {
        Ok(None)
    }
}

impl beichen_plugin_host::item_meta::beichenmc::item_meta::item_meta::Host for FakeCtx {
    fn get_item_name(&mut self, _stack: Vec<u8>) -> R<Option<String>> {
        Ok(None)
    }
}

impl beichen_plugin_host::biome_blocks::beichenmc::biome_blocks::biome_blocks::Host for FakeCtx {
    fn set_biome_blocks(
        &mut self,
        _world: String,
        _entries: Vec<(
            beichen_plugin_host::biome_blocks::beichenmc::biome_blocks::biome_blocks::BlockPos,
            String,
        )>,
    ) -> R<u32> {
        Ok(0)
    }
}

impl beichen_plugin_host::FastHostLookup for FakeCtx {}
