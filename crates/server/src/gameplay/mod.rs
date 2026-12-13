//! Gameplay surface — one submodule per behavior area, each owning its
//! serverbound packets. `src/play.rs` routes decoded `ServerboundPlay`
//! variants to `handle_*` here. The `GameMode` trait is the Meetups
//! extension point; `VanillaGame` is the permissive default.

pub use beichen_gameplay_world::blocks;
pub use beichen_gameplay_world::block_pattern;
pub use beichen_gameplay_world::carved_pumpkin;
pub use beichen_gameplay_world::advancements;
pub use beichen_combat::post_effects;
pub use beichen_gameplay_world::player_persist;
pub use beichen_gameplay_world::bonemeal;
pub use beichen_gameplay_world::adventure;
pub use beichen_gameplay_world::beacon;
pub use beichen_gameplay_world::conduit;
pub use beichen_gameplay_world::daylight_detector;
pub use beichen_mobs::creaking_heart;
pub use beichen_gameplay_world::copper_golem_statue;
pub use beichen_gameplay_world::end_gateway;
pub use beichen_combat::combat_tracker_support;
pub use beichen_mobs::beehive;
pub use beichen_gameplay_world::decorated_pot;
pub use beichen_gameplay_world::book;
pub use beichen_state::boss_bar;
pub use beichen_gameplay_world::brewing;
pub use beichen_gameplay_world::brushable;
pub use beichen_gameplay_world::buckets;
pub use beichen_gameplay_world::campfire;
pub use beichen_gameplay_world::cauldron;
pub use beichen_gameplay_world::chiseled_bookshelf;
pub use beichen_combat::combat;
pub use beichen_gameplay_world::chest_loot;
pub use beichen_gameplay_world::containers;
pub use beichen_gameplay_world::crafter;
pub use beichen_combat::enchant_effects;
pub use beichen_gameplay_world::waypoints;
pub use beichen_gameplay_world::skin_update;
pub use beichen_mobs::end_fight;
pub use beichen_gameplay_world::end_structures;
pub use beichen_mobs::entities;
pub use beichen_gameplay_world::entity_events;
pub use beichen_gameplay_world::fluid_push;
pub use beichen_gameplay_world::piston_entities;
pub use beichen_gameplay_world::dispenser;
pub use beichen_gameplay_world::hopper;
pub use beichen_combat::explosion;
pub use beichen_combat::fishing;
pub use beichen_gameplay_world::furnace;
pub use beichen_combat::consume;
pub use beichen_mobs::shoulder;
pub use beichen_gameplay_world::glide;
pub use beichen_combat::spectator;
pub use beichen_combat::health;
pub use beichen_combat::mace;
pub use beichen_combat::spear;
pub use beichen_combat::tridents;
pub use beichen_gameplay_world::inventory;
pub use beichen_gameplay_world::items;
pub use beichen_gameplay_world::command_block;
pub use beichen_gameplay_world::jukebox;
pub use beichen_gameplay_world::sculk_sensor;
pub use beichen_gameplay_world::shelf;
pub use beichen_gameplay_world::sleep;
pub use beichen_gameplay_world::lectern;
pub use beichen_gameplay_world::loot_environment;
pub use beichen_gameplay_world::note_block;
pub use beichen_gameplay_world::hanging;
pub use beichen_gameplay_world::cushion;
pub use beichen_gameplay_world::armor_stand;
pub use beichen_gameplay_world::lightning;
pub use beichen_mobs::thunder;
pub use beichen_gameplay_world::live_features;
pub use beichen_gameplay_world::maps;
pub use beichen_combat::ominous;
pub use beichen_mobs::raids;
pub use beichen_gameplay_world::recipebook;
pub use beichen_gameplay_world::eye_of_ender;
pub use beichen_gameplay_world::interaction;
/// `Player.isWithinBlockInteractionRange` / `isWithinEntityInteractionRange` —
/// the one gate every interaction packet handler uses.
pub use beichen_combat::interaction_range;
pub use beichen_gameplay_world::leash;
pub use beichen_mobs::merchant;
pub use beichen_mobs::mobs;
pub use beichen_gameplay_world::passengers;
pub use beichen_gameplay_world::potent_sulfur;
pub use beichen_combat::projectiles;
pub use beichen_gameplay_world::poses;
pub use beichen_mobs::spawning;
pub use beichen_mobs::spawner;
pub use beichen_gameplay_world::gamerule_values;
pub use beichen_gameplay_world::statistics;
pub use beichen_gameplay_world::vault;
pub use beichen_gameplay_world::vehicle;
pub use beichen_mobs::wandering_trader;
pub use beichen_state::world_names;

use mc_data::math::{BlockPos, Vec3};
use mc_data::block::BlockState;

use crate::server::Server;

pub use beichen_state::hooks::{
    AcquireTradeInfo, DamageInfo, DeathInfo, DeathOutcome, EnchantOffer, EntityAction, EventKind,
    EventMask, GameHooks, GameSlot, GuiClick, HostOps, LeavesDecayInfo, LootInfo, NoopHooks,
    PluginProfileStats, PotionEffectAction, RespawnChoice,
};

pub trait GameMode: Send {
    /// Which hooks this driver overrides — **required** so a new mode
    /// cannot silently forget the mask (an unmasked hook call would build
    /// its args for nothing, and skipped hooks would mis-default). Call
    /// sites guard on `Server::listen_mask`, which `set_game` snapshots
    /// from here. List exactly the methods you override; defaulted
    /// forwarding (e.g. `on_damage_ctx` → `on_damage`) counts at the
    /// *call site's* kind.
    fn listens(&self) -> EventMask;
    /// After `placeNewPlayer` completes (player is in `server.players`).
    fn on_join(&mut self, _server: &mut Server, _player: i32) {}
    /// Before the player is removed (can still read `server.players`).
    fn on_quit(&mut self, _server: &mut Server, _player: i32) {}
    /// `PlayerGameModeChangeEvent` (MONITOR, not cancellable) — observed
    /// after the new gamemode is applied (`Server::set_gamemode`). UHC uses
    /// it for `/uhcspectateback` and `CreativeRandomDropsScen`'s manual-exit
    /// sweep.
    fn on_gamemode_change(&mut self, _server: &mut Server, _player: i32, _mode: i32) {}
    /// The player's rounded health score (`ceil(health + absorption)`) changed
    /// (`EventKind::HealthScore`). Vanilla updates the `health` criterion here.
    fn on_health_score(&mut self, _server: &mut Server, _player: i32, _score: i32) {}
    /// Every tick after entity tracking.
    fn on_tick(&mut self, _server: &mut Server) {}
    /// Server stop, before the final save (`tick::save_on_stop`): the mode's writes and entity cleanup are part of that save, and
    /// every queued file write has landed when the stop returns. Flush mode-owned logs here too.
    /// Not listen-masked (runs once).
    fn on_shutdown(&mut self, _server: &mut Server) {}
    /// Chat message (`message` is mutable — plugins/modes may rewrite the
    /// broadcast text); return true to cancel broadcast.
    fn on_chat(&mut self, _server: &mut Server, _player: i32, _message: &mut String) -> bool { false }
    /// Player death (`Player.damage` → health <= 0).
    fn on_death(&mut self, _server: &mut Server, _player: i32) {}
    /// Damage about to apply; return false to cancel.
    fn on_damage(&mut self, _server: &mut Server, _player: i32, _amount: f32) -> bool { true }
    /// Block break; return false to cancel (block stays, ack sent).
    fn on_block_break(&mut self, _server: &mut Server, _player: i32, _pos: BlockPos, _state: BlockState) -> bool { true }

    /// `BlockBreakEvent.getExpToDrop()` (`ServerPlayerGameMode.destroyBlock`,
    /// Paper patch #9) — the block XP a harvesting player break will award.
    /// `Some(xp)` replaces the vanilla amount (`event.setExpToDrop`); the
    /// vanilla draw still happens, so a vetoed break consumes the same
    /// random as Java's (`block.getExpDrop` runs at event construction).
    /// Default `None` keeps vanilla (`DiamondlessScen` zeroes diamond ore).
    fn on_block_break_exp(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _pos: BlockPos,
        _state: BlockState,
    ) -> Option<i32> {
        None
    }
    /// Block place; return false to cancel.
    /// Block interact (right-click `useWithoutItem` gate — chest open etc.);
    /// return false to cancel the open/activate (`PlayerInteractEvent`
    /// cancel parity: nothing opens, the client prediction is reverted).
    fn on_block_interact(&mut self, _server: &mut Server, _player: i32, _pos: BlockPos) -> bool { true }

    /// `PlayerInteractEvent` (LEFT_CLICK_BLOCK) on a dig start. Return false to cancel: the block
    /// stays whole and the client gets the real block back (`sync_block`).
    fn on_block_left_click(&mut self, _server: &mut Server, _player: i32, _pos: BlockPos, _face: u8) -> bool { true }

    /// `RegionJobFinished`: a `region_jobs` job ended. Observe-only.
    fn on_region_job_finished(&mut self, _server: &mut Server, _job: &crate::region_jobs::JobReport) {}

    /// `PlayerInteractEvent` (RIGHT_CLICK_BLOCK) with the click's fuller
    /// context — the clicked `face`, the `hand` and whether the client was
    /// sneaking. Defaults to [`Self::on_block_interact`], so a mode that only
    /// needs the position keeps overriding the simpler hook; the guest path
    /// overrides this one because its event record carries all of it.
    fn on_block_interact_faced(
        &mut self,
        server: &mut Server,
        player: i32,
        pos: BlockPos,
        _face: u8,
        _hand: i32,
    ) -> bool {
        self.on_block_interact(server, player, pos)
    }
    fn on_block_place(&mut self, _server: &mut Server, _player: i32, _pos: BlockPos, _state: BlockState) -> bool { true }
    /// Entity attack; return false to cancel.
    fn on_attack(&mut self, _server: &mut Server, _player: i32, _target: i32) -> bool { true }

    /// A melee hit LANDED on a living target — `EntityDamageByEntityEvent` at
    /// MONITOR with `ignoreCancelled` for the attacker's main-hand item
    /// (`CustomItemManager.onPlayerDamageEntity`, `api/items/
    /// CustomItemManager`: the plugin item's `onAttackEntity`
    /// reads `event.isCritical()`). Fires after the damage applied, so the
    /// item's own cue cannot change whether the hit landed. Masked on
    /// [`EventKind::Attack`].
    fn on_melee_hit(
        &mut self,
        _server: &mut Server,
        _attacker: i32,
        _target: i32,
        _critical: bool,
        _final_damage: f32,
    ) {
    }

    // ---- mode-rich hooks (Meetups). All defaulted → additive. ----

    /// `EntityDamageEvent` position: fired inside `hurt_player` after
    /// creative/gamerule gates, before the armor pipeline consumes `amount`.
    /// `info.amount` is mutable (`event.setDamage`); return false to cancel
    /// the damage entirely.
    fn on_damage_ctx(&mut self, server: &mut Server, info: &mut DamageInfo) -> bool {
        self.on_damage(server, info.victim, info.amount)
    }
    fn on_damage_committed(&mut self, _server: &mut Server, _info: &DamageInfo, _dealt: f32, _absorbed: f32) {}
    /// `PlayerDeathEvent` position: fired inside `die` after the drops list
    /// is captured but before items scatter. The outcome suppresses the
    /// drop scatter and/or the public death message.
    fn on_death_ctx(&mut self, server: &mut Server, info: DeathInfo) -> DeathOutcome {
        self.on_death(server, info.victim);
        DeathOutcome::default()
    }
    /// Mode command dispatch — commands registered into `server.commands`
    /// route here (`PlayerCommandPreprocessEvent`-equivalent for mode
    /// commands). `player` is `None` for console/RCON. Returns
    /// `(handled, output)`: `output` becomes the command output (RCON
    /// reply), and `handled = false` reports the line unclaimed (the
    /// dispatcher answers `UNKNOWN_COMMAND`); handled with empty output
    /// stays silent. Mode chat sends still go through the host as usual.
    fn on_command(
        &mut self,
        _server: &mut Server,
        _player: Option<i32>,
        _label: &str,
        _args: &[String],
    ) -> (bool, String) {
        (false, String::new())
    }
    /// Command tab-completion values owned by the mode — Bukkit's
    /// `BasicCommand#tabComplete`/brigadier `.suggests(...)` provider. The
    /// server walks the declared tree first (`command::suggest`); this hook
    /// answers only the argument positions whose values the mode owns (the
    /// UHC saved-config names for `/cargarconfig <nombre>`,
    /// `HostConfigCommands`). `command` is the full line without
    /// the leading `/`; `None` means "the mode has no opinion" and the
    /// vanilla/provider answer stands.
    fn on_command_suggest(&self, _command: &str) -> Option<Vec<String>> {
        None
    }
    /// `PlayerCommandPreprocessEvent` gate — fired at the command
    /// preprocess site before builtin dispatch; `name`/`args` are mutable
    /// (the rewritten line is what dispatches). Return `true` to cancel
    /// (silently, like Bukkit).
    fn on_command_preprocess(
        &mut self,
        _server: &mut Server,
        _player: Option<i32>,
        _name: &mut String,
        _args: &mut Vec<String>,
    ) -> bool {
        false
    }
    /// `client_command` PERFORM_RESPAWN — the mode picks the respawn shape.
    fn on_respawn(&mut self, _server: &mut Server, _player: i32) -> RespawnChoice {
        RespawnChoice::Default
    }
    /// Post-`respawn()` stash restore (duel losers) — runs after vitals reset
    /// inside `handle_respawn_packet`. Default no-op (vanilla: no stashes).
    fn duel_respawn_hook(&mut self, _server: &mut Server, _player: i32) {}
    /// `PlayerInteractEvent` on air right-click (`use_item` packet);
    /// `stack` is the held item (cloned — the hook reads `custom_data`) and
    /// `hand` is the interacting hand the packet named (0 main, 1 off) —
    /// `ServerGamePacketListenerImpl.handleUseItem` reads
    /// `packet.hand()` and passes it to `ServerPlayerGameMode.useItem`
    /// (`ServerGamePacketListenerImpl`,
    /// `ServerPlayerGameMode`), and Bukkit carries that same hand
    /// on the event. Return false to cancel the use.
    fn on_item_use(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _stack: &mc_protocol::item::ItemStack,
        _hand: u8,
    ) -> bool {
        true
    }
    /// `PlayerItemConsumeEvent` — fired before the consumable applies
    /// (food, potion contents, `on_consume_effects`) and before the stack
    /// decrements (`LivingEntity`). Return `false` to abort the
    /// consume: nothing is applied, the stack stays, the use state clears
    /// and the held slot is resynced (`event.isCancelled()` path).
    fn on_item_consume(&mut self, _server: &mut Server, _player: i32, _item_name: &str) -> bool {
        true
    }
    /// `PlayerItemConsumeEvent` stack variant — full-stack gate (golden-head
    /// custom-id). Default forwards to `on_item_consume(name)` so modes that
    /// only override the name hook keep vanilla behavior.
    fn on_item_consume_stack(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _stack: &mc_protocol::item::ItemStack,
    ) -> bool {
        self.on_item_consume(_server, _player, _stack.item.name())
    }
    /// `PlayerTeleportEvent` duel-dome gate (`DuelManager.onDuelTeleport`) —
    /// pearl/chorus teleports land inside the dome or not at all. `/tp`
    /// never consults this hook. Default-true (vanilla: no domes).
    fn on_teleport_allowed(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _to: Vec3,
    ) -> bool {
        true
    }
    /// Denial follow-up for `on_teleport_allowed == false` — the mode tells
    /// the player why (`game.duel.dome_blocked`). Default no-op.
    fn on_teleport_denied(&mut self, _server: &mut Server, _player: i32) {}
    /// Every actual projectile impact, before its hit effects (ownerless included).
    fn on_projectile_impact(
        &mut self,
        _server: &mut Server,
        _projectile: i32,
        _shooter: Option<i32>,
        _hit_entity: Option<i32>,
        _hit_block: Option<BlockPos>,
    ) {}

    /// Cancellable, pre-mutation entity link/item actions (Paper event semantics).
    fn on_entity_action(
        &mut self,
        _server: &mut Server,
        _action: entity_events::EntityAction<'_>,
    ) -> bool { true }

    /// Paper `EntityRemoveEvent`, delivered after the entity leaves its store.
    fn on_entity_remove(
        &mut self,
        _server: &mut Server,
        _entity: i32,
        _cause: crate::entity::store::RemovalCause,
    ) {}

    /// Projectile → player hit; `shooter` is the resolved owner eid.
    fn on_projectile_hit(&mut self, _server: &mut Server, _shooter: i32, _victim: i32) {}
    /// `PlayerMoveEvent` gate — false cancels the move (combat locks).
    fn on_move_allowed(&mut self, _server: &mut Server, _player: i32, _to: Vec3) -> bool { true }
    /// Portal travel attempt — return false to cancel (Meetups always cancels).
    /// `portal` is the portal the player entered (`PlayerPortalEvent.getCause`).
    fn on_portal(&mut self, _server: &mut Server, _player: i32, _portal: beichen_player::PortalKind) -> bool { true }
    /// `EntityPortalEvent`: a mob or item about to use a portal; false keeps it in place.
    fn on_entity_portal(&mut self, _server: &mut Server, _entity: i32, _portal: beichen_player::PortalKind) -> bool { true }
    /// `PlayerInteractEvent` LEFT_CLICK_AIR — `ServerboundSwingPacket`
    /// arm-swing (witch wand cycle). `stack` is the main-hand item.
    fn on_swing(&mut self, _server: &mut Server, _player: i32, _stack: &mc_protocol::item::ItemStack) {}
    /// Projectile → block/ground hit (`SnowballBlockDrop`, `VanillaDrops`,
    /// `MysteryEgg` block pickups). `pos` = hit block, `item_name` = the
    /// projectile item id (`snowball`/`egg`/`ender_pearl`/`potion`…).
    fn on_projectile_hit_block(
        &mut self,
        _server: &mut Server,
        _shooter: Option<i32>,
        _pos: mc_data::math::BlockPos,
        _item_name: &str,
    ) {
    }
    /// Click inside a mode-owned GUI menu (`MenuKind::Gui`); `input` is the
    /// raw click-type id so modes can distinguish shift-pickups.
    fn on_gui_click(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _slot: i32,
        _input: i32,
        _button: i32,
    ) -> GuiClick {
        GuiClick::Allow
    }

    /// Dialog button click (`ServerboundCustomClickActionPacket` →
    /// `ServerCommonPacketListenerImpl.handleCustomClickAction`): `id` is the
    /// action identifier, `payload` the dialog inputs the client merged into
    /// the action (`DialogResponseView` equivalent).
    fn on_custom_click(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _id: &str,
        _payload: Option<&mc_nbt::Compound>,
    ) {
    }

    /// `ServerboundResourcePackPacket` in play, fired before the decline check: `id` is the pack UUID,
    /// `action` the `ServerboundResourcePackPacket.Action` ordinal (`configuration::resource_pack_action`).
    fn on_resource_pack_status(&mut self, _server: &mut Server, _player: i32, _id: uuid::Uuid, _action: i32) {}

    /// A play-state `ServerboundCustomPayloadPacket` (`ServerGamePacketListenerImpl.handleCustomPayload`):
    /// `channel` is the channel name and `data` the bytes after it. Called only while a listener is present.
    fn on_plugin_message(&mut self, _server: &mut Server, _player: i32, _channel: &str, _data: &[u8]) {}

    // ---- K3 event seams (`docs/event-hooks.md`). Every hook mirrors one
    // Bukkit event: `Cancellable` events are `-> bool` where **returning
    // false cancels the action** (the same polarity as `on_damage` /
    // `on_block_break`; Bukkit's `isCancelled()` is its negation), and
    // mutable event fields arrive as `&mut` so the mode can rewrite them.

    /// `EntityRegainHealthEvent` — fired inside `LivingEntity.heal`
    /// (`LivingEntity`, Paper patch #20) before the amount is
    /// added, from every heal source (food regen, saturation effect,
    /// instant-health potions, `/heal`). `amount` is the raw heal;
    /// return `false` to drop it (UHC regen nerfs).
    fn on_regain_health(&mut self, _server: &mut Server, _player: i32, _amount: f32) -> bool {
        true
    }

    /// `FoodLevelChangeEvent` — fired before a food-level write
    /// (`FoodData.add`/starvation drain, Paper patch `FoodData` #1/#2,
    /// `SaturationMobEffect` #0). `level` is the proposed new food
    /// level (`event.setFoodLevel`, clamped 0..20 afterwards); return
    /// `false` to keep the current level (the lobby hunger freeze).
    fn on_food_level_change(&mut self, _server: &mut Server, _player: i32, _level: &mut i32) -> bool {
        true
    }

    /// `EntityPotionEffectEvent` — fired before an effect is added, removed
    /// or cleared (`LivingEntity` addEffect,
    /// `LivingEntity` removeAllEffects, plus expiry). `effect` is
    /// the instance being written (`None` for a pure removal; **mutable** —
    /// `SlowFallingNerf` rewrites its duration); return `false` to cancel
    /// the write (class immunities).
    fn on_potion_effect(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _action: PotionEffectAction,
        _effect: Option<&mut mc_rules::effects::MobEffectInstance>,
    ) -> bool {
        true
    }

    /// `CraftItemEvent` — fired when the packed crafting-result slot is
    /// taken (`ServerGamePacketListenerImpl`). `result` is the
    /// stack the recipe produced (`event.getCurrentItem`, mutable);
    /// return `false` to cancel the craft (grid kept, container resynced).
    fn on_craft_item(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _result: &mut mc_protocol::item::ItemStack,
    ) -> bool {
        true
    }

    /// `EnchantItemEvent` — fired by `EnchantmentMenu.clickMenuButton`
    /// (`EnchantmentMenu`, Paper patch #4) after
    /// `getEnchantmentList` picked the offers and before the item or the
    /// lapis is touched. `cost` is the offer's level requirement
    /// (`getExpLevelCost`, `EnchantmentMenu.costs[button]`) and `button` the
    /// clicked offer (`whichButton()`, 0-2; vanilla then charges `button + 1`
    /// levels); `enchants` is `event.getEnchantsToAdd()` (mutable — the UHC
    /// scenarios strip knockback/lunge/fire-aspect entries, and an emptied
    /// list aborts the enchant). `table` is the enchanting table block
    /// (`event.getEnchantBlock()` — the bookshelf-limit recount needs it).
    /// Return `false` to cancel (no XP, no lapis, item kept).
    fn on_enchant_item(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _table: mc_data::math::BlockPos,
        _cost: i32,
        _button: i32,
        _enchants: &mut Vec<EnchantOffer>,
    ) -> bool {
        true
    }

    /// `PrepareAnvilEvent` — fired whenever `AnvilMenu.createResult`
    /// recomputes the output (`AnvilMenu`). `result` is
    /// the computed output (`event.setResult`, mutable — `None` clears it);
    /// not cancellable in Bukkit.
    fn on_prepare_anvil(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _result: &mut Option<mc_protocol::item::ItemStack>,
    ) {
    }

    /// `EntityPickupItemEvent` — fired from `ItemEntity.playerTouch`
    /// (`ItemEntity`) before the stack merges into the inventory.
    /// `stack` is the item entity's stack (`item.setItemStack`, mutable);
    /// return `false` to leave the item on the ground.
    fn on_pickup_item(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _item: i32,
        _stack: &mut mc_protocol::item::ItemStack,
    ) -> bool {
        true
    }

    /// `PlayerPickupArrowEvent` (`arrow_try_pickup`): `player` is about to take the stuck arrow or
    /// trident `arrow`; `false` cancels the pickup for that player only.
    fn on_pickup_arrow(&mut self, _server: &mut Server, _player: i32, _arrow: i32) -> bool {
        true
    }

    /// `PlayerDropItemEvent` — fired from `Player.drop`
    /// (`LivingEntity`) before the item entity spawns; return
    /// `false` to cancel (nothing leaves the inventory).
    fn on_drop_item(&mut self, _server: &mut Server, _player: i32) -> bool {
        true
    }

    /// `EntityExplodeEvent` / `BlockExplodeEvent` — fired from
    /// `ServerExplosion.explode` (`ServerExplosion`, Paper patch #6)
    /// with the blocks the blast would destroy, *after* entity damage
    /// (`hurtEntities`) and before the block-destruction loop.
    /// `blocks` is that list (`event.blockList()`, mutable); return `false`
    /// to cancel the block damage (the explosion packet still goes out).
    fn on_explode(
        &mut self,
        _server: &mut Server,
        _center: Vec3,
        _source: Option<i32>,
        _blocks: &mut Vec<BlockPos>,
    ) -> bool {
        true
    }

    /// `ProjectileHitEvent` against a fireball (`Fireball.onHit`,
    /// `Fireball`) — fired once per landed hit, before the hit
    /// applies and before the explosion (`LargeFireball.onHit`). `fireball` is
    /// the fireball's network eid.
    fn on_fireball_hit(&mut self, _server: &mut Server, _fireball: i32) {}

    /// `ProjectileLaunchEvent` (Paper) for a player-owned projectile, fired from
    /// `entities::notify_projectile_launch` once the entity is in the store.
    /// `projectile` is its network id, `shooter` the launching player's eid,
    /// `kind` its entity type name. Observe-only.
    fn on_projectile_launch(&mut self, _server: &mut Server, _projectile: i32, _shooter: i32, _kind: &str) {}

    /// `ContainerOpenEvent` (`containers::plugin_open_viewers`): `viewers` holds every player in `level`
    /// and is the audience of the open's lid animation, sound and block event. A hook may narrow it.
    fn on_container_open(
        &mut self,
        _server: &mut Server,
        _opener: i32,
        _level: crate::level::LevelId,
        _pos: mc_data::math::BlockPos,
        _container: &str,
        _viewers: &mut Vec<i32>,
        _silent: &mut bool,
    ) {
    }
    /// `InventoryChangedEvent` (`inventory::notify_inventory_changes`): one player's slots that changed this
    /// tick, ascending, as `(slot, before, after)`. Observe-only.
    fn on_inventory_changed(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
    }
    /// `EnderChestChangedEvent` (`inventory::notify_ender_chest_changes`): one player's ender-chest slots
    /// that changed this tick, ascending, as `(slot, before, after)`. Observe-only.
    fn on_ender_chest_changed(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
    }
    /// `GuiClickAppliedEvent`: the free GUI of `player` after an allowed click ran the click engine;
    /// `items` are read from its open menu by the bridge. Observe-only.
    fn on_gui_click_applied(&mut self, _server: &mut Server, _player: i32) {}

    /// `ExplosionPrimeEvent` — fired from `LargeFireball.onHit`
    /// (`LargeFireball`) before `level.explode`, with the vanilla
    /// radius and fire flag. Returns `None` to cancel the explosion, else the
    /// radius and fire flag the explosion uses (`setRadius` / `setFire`).
    fn on_explosion_prime(
        &mut self,
        _server: &mut Server,
        _fireball: i32,
        radius: f32,
        fire: bool,
    ) -> Option<(f32, bool)> {
        Some((radius, fire))
    }

    /// `PotionSplashEvent` — fired from `ThrownSplashPotion.onHit`
    /// (`ThrownSplashPotion`) after the impacted entities were
    /// collected, before the effects land. Return `false` to cancel
    /// (`return !event.isCancelled()`, Paper `ThrownSplashPotion`
    /// patch #3).
    fn on_potion_splash(
        &mut self,
        _server: &mut Server,
        _thrower: Option<i32>,
        _pos: Vec3,
    ) -> bool {
        true
    }

    /// `PlayerItemHeldEvent` — fired on a hotbar switch
    /// (`ServerGamePacketListenerImpl.handleSetCarriedItem`,
    /// `ServerGamePacketListenerImpl`). `slot` is the requested
    /// 0..8 slot; return `false` to veto the switch (the old slot is
    /// re-sent to the client).
    fn on_item_held(&mut self, _server: &mut Server, _player: i32, _slot: i32) -> bool {
        true
    }

    // ---- combat telemetry seams (`EventKind::CombatTelemetry`) -----------
    //
    // The collect-only pair `CombatSwapTelemetry` + `CombatPacketTimer`
    // (2.3.99-2.3.101-B). All six are observe-only and default to no-ops;
    // the call sites are masked on [`EventKind::CombatTelemetry`], so a mode
    // that does not collect pays one bit test and nothing else.

    /// The `HELD_ITEM_SLOT` client packet reached the server — the packet
    /// clock's `onSlot` (`CombatPacketTimer`, 2.3.100-B). Fires
    /// before the switch is vetted, because the packet arrived either way.
    fn on_hotbar_packet(&mut self, _server: &mut Server, _player: i32) {}

    /// `CLIENT_TICK_END` — the packet clock's `onTickEnd`
    /// (`CombatPacketTimer`, 2.3.100-B): the end-of-tick packet is
    /// the only reliable per-tick beat a client sends.
    fn on_client_tick_end(&mut self, _server: &mut Server, _player: i32) {}

    /// The `ATTACK` client packet arrived — the packet clock's `onAttack`
    /// (`CombatPacketTimer`, 2.3.100-B). Fires before the attack
    /// resolves so the ring is stamped when the hit is processed.
    fn on_attack_packet(&mut self, _server: &mut Server, _player: i32) {}

    /// `PlayerItemHeldEvent` at MONITOR with `ignoreCancelled` — the applied
    /// switch, `from` → `to` (`CombatSwapTelemetry.onSlotChange`,
    /// `telemetry/CombatSwapTelemetry`, 2.3.99-B). Fires only
    /// when the switch was not vetoed, after the packet hook above.
    fn on_slot_change(&mut self, _server: &mut Server, _player: i32, _from: i32, _to: i32) {}

    /// `EntityDamageByEntityEvent` at MONITOR with `ignoreCancelled` where
    /// both sides are players (`CombatSwapTelemetry.onPvpHit`,
    /// `telemetry/CombatSwapTelemetry`, 2.3.99-B).
    fn on_pvp_hit(&mut self, _server: &mut Server, _attacker: i32, _victim: i32) {}

    /// `PlayerShieldDisableEvent` at MONITOR with `ignoreCancelled`
    /// (`CombatSwapTelemetry.onShieldDisable`,
    /// `telemetry/CombatSwapTelemetry`, 2.3.99-B): a player's
    /// weapon disabled `victim`'s shield. Fired after the disable applied.
    fn on_shield_disarm(&mut self, _server: &mut Server, _attacker: i32, _victim: i32) {}

    // ---- U3 event seams (`docs/event-hooks.md`). -------------------------

    /// Downcast hook for the plugin wrapper. Only `PluginGame` overrides it,
    /// which is how a `Server`-holding call site reaches the guest host
    /// (`plugins::dispatch_loot_to_guests`); every other mode returns `None`.
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        None
    }

    /// `LootGenerateEvent` — fired with the generated drop list before it is
    /// spawned (`LootModifierListener.onEntityDeath`/`onBlockDropItem`
    /// synthetic bridges; `event.getLoot()`/`setLoot`). Takes no `Server` so
    /// the world-side block-drop path can fire it from inside a `LevelCtx`
    /// borrow. `info.drops` is mutable in place.
    fn on_loot(&mut self, _info: LootInfo<'_>) {}

    /// `LeavesDecayEvent` — a decaying leaf is about to drop and be removed
    /// (`LeavesBlock.randomTick`, Paper patch `LeavesBlock`).
    /// Takes no `Server` for the same reason as [`Self::on_loot`]: the world
    /// path runs inside a `LevelCtx` borrow. The hook adds stacks to
    /// `info.extra_drops`, which are spawned at the block centre after the
    /// vanilla drops (`AppleRateListener.onLeavesDecay`'s
    /// `dropItemNaturally`, `AppleRateListener`).
    fn on_leaves_decay(&mut self, _info: LeavesDecayInfo<'_>) {}

    /// `ItemSpawnEvent` — fired from `spawn_item_entity` before the item
    /// entity is created; `stack` is mutable (`event.getEntity()
    /// .getItemStack()`, `CobwebsNerf`/`WindChargesNerf` split it and drop
    /// the overflow themselves).
    fn on_item_spawn(
        &mut self,
        _server: &mut Server,
        _level: crate::level::LevelId,
        _pos: Vec3,
        _stack: &mut mc_protocol::item::ItemStack,
    ) {
    }

    /// `EntityDeathEvent` (non-player) — fired from the mob death path
    /// before the dropped experience is awarded. Return `false` to suppress
    /// the XP (`event.setDroppedExp(0)`).
    fn on_entity_death(&mut self, _server: &mut Server, _eid: i32, _kind: &str) -> bool {
        true
    }
    /// `PlayerItemDamageEvent` — fired from `damage_item` before
    /// the durability point is consumed (`ItemStack.hurtAndBreak`,
    /// `ItemStack`). `amount` is the durability being
    /// consumed (1 per vanilla hit); return `false` to cancel the
    /// write (`UnbreakableScen`).
    fn on_item_damage(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _item_name: &str,
        _amount: i32,
    ) -> bool {
        true
    }
    /// `EntityDamageEvent` on a non-player entity — fired
    /// from `hurt_mob` before the armor pipeline
    /// (`LivingEntity.hurtServer`, `LivingEntity`)
    /// and from `hurt_item_entity` (the eid-less item form).
    /// `damager` is the attacking player's eid (resolved
    /// from the source's causing entity — a projectile's
    /// *owner*), `direct` the direct entity's eid
    /// (`source.getDirectEntity()`, the projectile that
    /// landed the hit), `amount` the damage about to enter
    /// the pipeline, mutable. Return `false` to cancel.
    fn on_entity_damage(
        &mut self,
        _server: &mut Server,
        _eid: i32,
        _entity_type: &str,
        _damage_type: &str,
        _damager: Option<i32>,
        _direct: Option<i32>,
        _amount: &mut f32,
    ) -> bool {
        true
    }
    /// `EntityDeathEvent` on a non-player entity — fired
    /// at the moment the entity's death completes (the
    /// dragon's 200-tick death animation ends, or any
    /// store mob's `die`), before the entity is removed.
    /// `killer` is the credited player eid (`getKiller`
    /// — `lastHurtByPlayer`), which may be `None` for
    /// environment kills. `drops` is the pre-drop list
    /// (mutable — `CircusScen` appends the spawn egg).
    /// The DragonRush win path rides this hook.
    fn on_mob_death(
        &mut self,
        _server: &mut Server,
        _eid: i32,
        _entity_type: &str,
        _killer: Option<i32>,
        _drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) {
    }
    /// `BlockDropItemEvent` — fired from `break_block` after the
    /// block is destroyed and before the drop half runs
    /// (`Block.playerDestroy`, `Block`). `drops` is
    /// the vanilla drop list (`event.getDrops()`, mutable in
    /// place) and `pos`/`state` name the broken block;
    /// return `false` to leave the ground empty
    /// (`event.setDropItems(false)` — scenario drop rewrites).
    fn on_block_drop_item(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _pos: mc_data::math::BlockPos,
        _state: BlockState,
        _drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) -> bool {
        true
    }

    /// `CreatureSpawnEvent` — fired from `summon_mob_raw`
    /// (`gameplay::mobs`) for every creature birth: natural
    /// spawns, spawn-egg summons, and scenario trap spawns.
    /// `reason` names the Bukkit `SpawnReason` (`natural`,
    /// `trap`); return `false` cancels the spawn entirely.
    fn on_creature_spawn(
        &mut self,
        _server: &mut Server,
        _level: crate::level::LevelId,
        _mob: &str,
        _pos: mc_data::math::Vec3,
        _reason: &str,
    ) -> bool {
        true
    }

    // ---- U4 T1 batch 3 hooks (scenario ports) ---------------------------

    /// `PlayerAdvancementDoneEvent` — fired for a real advancement grant
    /// after rewards and before the chat announcement. `advancement` is the full registry key
    /// (e.g. `minecraft:story/mine_diamond`); recipe unlocks are filtered out
    /// by the caller, matching `event.getAdvancement().getKey()
    /// .getKey().startsWith("recipes/")`. `AdvancedTacticsScen`.
    fn on_advancement(&mut self, _server: &mut Server, _player: i32, _advancement: &str) {}

    /// The name an advancement announcement shows for `player`, replacing the
    /// profile name vanilla puts in `chat.type.advancement.*`
    /// (`AdvancementType.createAnnouncement`, `AdvancementType`,
    /// broadcast from `PlayerAdvancements.award`,
    /// `PlayerAdvancements`). `None` keeps the profile name.
    ///
    /// UHC uses it for Teams Reveal: until the reveal the nick is the `<obf>`
    /// scramble (`AdvancementListener.formatAdvancementMessage`,
    /// `AdvancementListener`, 2.3.98-B), so the logro cannot betray
    /// who got it.
    fn advancement_name(&self, _server: &Server, _player: i32) -> Option<mc_protocol::text::Text> {
        None
    }

    /// The name a chat line shows for `player`, replacing the profile name in
    /// the chat-type argument (`ServerGamePacketListenerImpl.chat`) and in the
    /// LPC `{name}` token. `None` keeps the profile name.
    ///
    /// UHC uses it for Teams Reveal: the chat identity is the `<obf>` scramble
    /// with no team colour or crown while the nicks are hidden
    /// (`ChatListener.playerIdentity`, `ChatListener`, 2.3.98-B).
    fn chat_name(&self, _server: &Server, _player: i32) -> Option<mc_protocol::text::Text> {
        None
    }

    /// `PlayerInteractEntityEvent` on an `AbstractVillager` — the trade
    /// screen is about to open. Return `false` to cancel
    /// (`BarebonesScen`).
    fn on_villager_interact(&mut self, _server: &mut Server, _player: i32, _villager: i32) -> bool {
        true
    }

    /// `PlayerTradeEvent` — a merchant offer was taken. Not cancellable.
    fn on_trade(&mut self, _server: &mut Server, _player: i32) {}

    /// `VillagerAcquireTradeEvent` — `villager` is about to acquire one
    /// generated offer (`AbstractVillager.tryAcquireTrade`, Paper patch
    /// `AbstractVillager`
    /// #5: the event is built per offer inside
    /// `addOffersFromItemListings[WithoutDuplicates]` and
    /// `event.isCancelled()` skips the `merchantOffers.add`). The hook runs
    /// before the offer joins the trader's list, for the new-villager list,
    /// the level-up list and the profession-change list alike.
    fn on_villager_acquire_trade(
        &mut self,
        _server: &mut Server,
        _villager: i32,
        _info: AcquireTradeInfo<'_>,
    ) {
    }

    /// `InventoryClickEvent` — a container click with the pre-click stacks.
    /// Return `false` to cancel (`BarebonesScen`, `ColdWeaponsScen`).
    fn on_inventory_click(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _current: Option<&mc_protocol::item::ItemStack>,
        _cursor: Option<&mc_protocol::item::ItemStack>,
    ) -> bool {
        true
    }


    /// `InventoryClickEvent` with the click's full context — the raw slot,
    /// which inventory it landed in, the `ClickType` and its button. Defaults
    /// to [`Self::on_inventory_click`], so a mode that only gates on the
    /// stacks keeps the simpler hook; the guest path overrides this one.
    ///
    /// `input` is the wire `ContainerInput` (0 pickup, 1 quick-move,
    /// 2 swap, 3 clone, 4 throw, 5 quick-craft, 6 pickup-all) and `button`
    /// the click button (-999 for a drop). `player_inventory` is true when
    /// the slot is in the player's own 46 rather than the container's grid.
    ///
    /// `current` and `cursor` are the pre-click stacks handed back MUTABLE
    /// (`event.setCurrentItem` / `event.setCursor`): the call site writes a
    /// rewrite into the live slot and cursor before the click engine reads
    /// them (R85).
    fn on_inventory_click_ctx(
        &mut self,
        server: &mut Server,
        player: i32,
        slot: i32,
        player_inventory: bool,
        input: i32,
        button: i8,
        current: &mut Option<mc_protocol::item::ItemStack>,
        cursor: &mut Option<mc_protocol::item::ItemStack>,
    ) -> bool {
        let _ = (slot, player_inventory, input, button);
        self.on_inventory_click(server, player, current.as_ref(), cursor.as_ref())
    }

    /// `InventoryClickEvent` with the click's stacks handed back MUTABLE —
    /// `event.setCurrentItem` / `event.setCursor`. Runs before the click
    /// engine reads the slots, so a rewrite lands in the click the client
    /// made (`MaceEnchantNerf.onInventoryClick`,
    /// `MaceEnchantNerf`, 2.3.96-B). Masked on
    /// [`EventKind::InventoryClick`].
    fn on_inventory_click_stacks(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _current: &mut Option<mc_protocol::item::ItemStack>,
        _cursor: &mut Option<mc_protocol::item::ItemStack>,
    ) {
    }

    /// `InventoryDragEvent`: pre-commit quick-craft distribution.
    /// False rejects the entire transaction and resynchronizes the active menu.
    fn on_inventory_drag(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _menu_kind: &crate::menu::MenuKind,
        _old_cursor: Option<&mc_protocol::item::ItemStack>,
        _new_items: &[(i32, mc_protocol::item::ItemStack)],
    ) -> bool {
        true
    }

    /// `PrepareItemCraftEvent` — the crafting result was recomputed;
    /// `result` is mutable (`None` clears the preview) and `matrix` is the
    /// grid (`getMatrix()`, up to 9 ingredients). Not cancellable.
    fn on_prepare_item_craft(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _matrix: &[mc_protocol::item::ItemStack],
        _result: &mut Option<mc_protocol::item::ItemStack>,
    ) {
    }

    /// `PlayerToggleSneakEvent` — the sneak state edge (`sneaking` is the
    /// new state). `BidenBlastScen` charges on the way in and fires on
    /// the way out.
    fn on_sneak(&mut self, _server: &mut Server, _player: i32, _sneaking: bool) {}

    /// `PlayerInteractEntityEvent` — `handleInteract` before the
    /// type-specific `Entity.interact` runs. `false` cancels the
    /// interact entirely (`DisableEndCrystalsScen` denies the crystal
    /// and removes it). `entity_id` may name a player.
    fn on_entity_interact(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _entity_id: i32,
        _hand: u8,
    ) -> bool {
        true
    }

    /// `PlayerStartSpectatingEntityEvent` — Paper's spectator camera change
    /// (`ServerPlayer`, fired from `ServerPlayer.setCamera` when the
    /// camera becomes another entity). `false` rolls the camera back and skips
    /// the teleport/`SetCamera` packets (`event.setCancelled(true)`).
    fn on_spectate_start(&mut self, _server: &mut Server, _player: i32, _target: i32) -> bool {
        true
    }

    /// `AbstractContainerMenu.removed` — the open menu is closing.
    /// The mode-specific write-back for mode-owned menus whose `locals`
    /// back a persistent store (the UHC shared team inventory).
    /// `team`/`rows`/`slots` are the `MenuKind::TeamInventory`'s
    /// identity and top-grid contents; other menus pass `None`.
    /// Default no-op.
    fn on_menu_close(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _menu: &crate::menu::Menu,
    ) {
    }

    // ---- UHC catch-up wave 2 seams ---------------------------------------

    /// `PlayerFishEvent` — `state` is the Bukkit `State` name (`fishing` for
    /// the cast, `caught_fish` for a landed catch), `caught` the caught stack
    /// (`event.getCaught()`, mutable) and `None` otherwise. Return `false` to
    /// cancel: a cancelled cast spawns no hook, a cancelled catch spawns no
    /// item (`FishingHook`).
    fn on_fish(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _state: &str,
        _caught: &mut Option<mc_protocol::item::ItemStack>,
    ) -> bool {
        true
    }

    /// `WeatherChangeEvent` (`thunder == false`) / `ThunderChangeEvent`
    /// (`thunder == true`) — the level's flag is about to flip to `to`.
    /// Return `false` to keep the previous state.
    fn on_weather_change(&mut self, _server: &mut Server, _world: &str, _thunder: bool, _to: bool) -> bool {
        true
    }

    /// `WorldLoadEvent` — `Server::add_level` finished creating `world`.
    fn on_world_load(&mut self, _server: &mut Server, _world: &str) {}

    /// `PlayerChangedWorldEvent` at MONITOR with `ignoreCancelled`
    /// (`LogEvents.onDimensionChange`, `LogEvents`): the player
    /// already stands in `to`; `from` is the level they left. Masked on
    /// [`EventKind::DimensionChange`].
    fn on_dimension_change(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _from: crate::level::LevelId,
        _to: crate::level::LevelId,
    ) {
    }

    /// `PortalCreateEvent` — a fire completed a portal frame. No `&mut Server`
    /// (the write runs inside a `LevelCtx` borrow, the same shape `on_loot`
    /// uses). Return `false` to leave the frame unlit.
    fn portal_create_allowed(&mut self, _pos: BlockPos, _reason: &str) -> bool {
        true
    }

    /// `portal_create_allowed` with the level the fire is in
    /// (R-NEW-longcat-AuditWorldDispatch). The default forwards to
    /// [`Self::portal_create_allowed`], so a mode that does not defer keeps
    /// its verdict. A mode with a guest listener overrides this to queue the
    /// creation: the fire path runs inside a `LevelCtx` borrow and cannot hand
    /// a guest the `Server`, so the lighting is decided on the next `on_tick`.
    fn portal_create_allowed_in(&mut self, _level: crate::level::LevelId, pos: BlockPos, reason: &str) -> bool {
        self.portal_create_allowed(pos, reason)
    }

    /// `InventoryPickupItemEvent` — a hopper is about to pull `stack` off the
    /// ground at `pos`. Return `false` to leave it there.
    fn hopper_pickup_allowed(&mut self, _pos: BlockPos, _stack: &mc_protocol::item::ItemStack) -> bool {
        true
    }
}

/// Default: vanilla permissive behavior.
pub struct VanillaGame;
impl GameMode for VanillaGame {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY
    }
}

/// Bridges legacy `GameMode` implementations (e.g. testkit mocks) onto `GameHooks`.
pub struct LegacyGameModeAdapter(pub Box<dyn GameMode>);

impl GameHooks for LegacyGameModeAdapter {
    fn listens(&self) -> EventMask {
        self.0.listens()
    }
    fn on_join(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_join(server, player)
    }
    fn on_quit(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_quit(server, player)
    }
    fn on_gamemode_change(&mut self, host: &mut dyn HostOps, player: i32, mode: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_gamemode_change(server, player, mode)
    }
    fn on_health_score(&mut self, host: &mut dyn HostOps, player: i32, score: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_health_score(server, player, score)
    }
    fn on_tick(&mut self, host: &mut dyn HostOps) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_tick(server)
    }
    fn on_shutdown(&mut self, host: &mut dyn HostOps) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_shutdown(server)
    }
    fn on_chat(&mut self, host: &mut dyn HostOps, player: i32, message: &mut String) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_chat(server, player, message)
    }
    fn on_death(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_death(server, player)
    }
    fn on_damage(&mut self, host: &mut dyn HostOps, player: i32, amount: f32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_damage(server, player, amount)
    }
    fn on_block_break(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos, state: BlockState) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_break(server, player, pos, state)
    }
    fn on_block_break_exp(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos, state: BlockState) -> Option<i32> {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_break_exp(server, player, pos, state)
    }
    fn on_block_interact(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_interact(server, player, pos)
    }
    fn on_block_left_click(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos, face: u8) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_left_click(server, player, pos, face)
    }
    fn on_region_job_finished(&mut self, host: &mut dyn HostOps, job: &crate::region_jobs::JobReport) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_region_job_finished(server, job)
    }
    fn on_block_interact_faced(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos, face: u8, hand: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_interact_faced(server, player, pos, face, hand)
    }
    fn on_block_place(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos, state: BlockState) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_place(server, player, pos, state)
    }
    fn on_attack(&mut self, host: &mut dyn HostOps, player: i32, target: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_attack(server, player, target)
    }
    fn on_melee_hit(&mut self, host: &mut dyn HostOps, attacker: i32, target: i32, critical: bool, final_damage: f32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_melee_hit(server, attacker, target, critical, final_damage)
    }
    fn on_damage_ctx(&mut self, host: &mut dyn HostOps, info: &mut DamageInfo) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_damage_ctx(server, info)
    }
    fn on_damage_committed(&mut self, host: &mut dyn HostOps, info: &DamageInfo, dealt: f32, absorbed: f32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_damage_committed(server, info, dealt, absorbed);
    }
    fn on_death_ctx(&mut self, host: &mut dyn HostOps, info: DeathInfo) -> DeathOutcome {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_death_ctx(server, info)
    }
    fn on_command(&mut self, host: &mut dyn HostOps, player: Option<i32>, label: &str, args: &[String]) -> (bool, String) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_command(server, player, label, args)
    }
    fn on_command_suggest(&self, command: &str) -> Option<Vec<String>> {
        self.0.on_command_suggest(command)
    }
    fn on_command_preprocess(&mut self, host: &mut dyn HostOps, player: Option<i32>, name: &mut String, args: &mut Vec<String>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_command_preprocess(server, player, name, args)
    }
    fn on_respawn(&mut self, host: &mut dyn HostOps, player: i32) -> RespawnChoice {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_respawn(server, player)
    }
    fn duel_respawn_hook(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.duel_respawn_hook(server, player)
    }
    fn on_item_use(&mut self, host: &mut dyn HostOps, player: i32, stack: &mc_protocol::item::ItemStack, hand: u8) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_item_use(server, player, stack, hand)
    }
    fn on_item_consume(&mut self, host: &mut dyn HostOps, player: i32, item_name: &str) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_item_consume(server, player, item_name)
    }
    fn on_item_consume_stack(&mut self, host: &mut dyn HostOps, player: i32, stack: &mc_protocol::item::ItemStack) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_item_consume_stack(server, player, stack)
    }
    fn on_teleport_allowed(&mut self, host: &mut dyn HostOps, player: i32, to: Vec3) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_teleport_allowed(server, player, to)
    }
    fn on_teleport_denied(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_teleport_denied(server, player)
    }
    fn on_projectile_impact(&mut self, host: &mut dyn HostOps, projectile: i32, shooter: Option<i32>, hit_entity: Option<i32>, hit_block: Option<BlockPos>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_projectile_impact(server, projectile, shooter, hit_entity, hit_block)
    }
    fn on_entity_action(&mut self, host: &mut dyn HostOps, action: EntityAction<'_>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_entity_action(server, action)
    }
    fn on_entity_remove(&mut self, host: &mut dyn HostOps, entity: i32, cause: crate::entity::store::RemovalCause) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_entity_remove(server, entity, cause)
    }
    fn on_projectile_hit(&mut self, host: &mut dyn HostOps, shooter: i32, victim: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_projectile_hit(server, shooter, victim)
    }
    fn on_move_allowed(&mut self, host: &mut dyn HostOps, player: i32, to: Vec3) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_move_allowed(server, player, to)
    }
    fn on_portal(&mut self, host: &mut dyn HostOps, player: i32, portal: beichen_player::PortalKind) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_portal(server, player, portal)
    }
    fn on_entity_portal(&mut self, host: &mut dyn HostOps, entity: i32, portal: beichen_player::PortalKind) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_entity_portal(server, entity, portal)
    }
    fn on_swing(&mut self, host: &mut dyn HostOps, player: i32, stack: &mc_protocol::item::ItemStack) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_swing(server, player, stack)
    }
    fn on_projectile_hit_block(&mut self, host: &mut dyn HostOps, shooter: Option<i32>, pos: mc_data::math::BlockPos, item_name: &str) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_projectile_hit_block(server, shooter, pos, item_name)
    }
    fn on_gui_click(&mut self, host: &mut dyn HostOps, player: i32, slot: i32, input: i32, button: i32) -> GuiClick {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_gui_click(server, player, slot, input, button)
    }
    fn on_custom_click(&mut self, host: &mut dyn HostOps, player: i32, id: &str, payload: Option<&mc_nbt::Compound>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_custom_click(server, player, id, payload)
    }
    fn on_resource_pack_status(&mut self, host: &mut dyn HostOps, player: i32, id: uuid::Uuid, action: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_resource_pack_status(server, player, id, action)
    }
    fn on_plugin_message(&mut self, host: &mut dyn HostOps, player: i32, channel: &str, data: &[u8]) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_plugin_message(server, player, channel, data)
    }
    fn on_regain_health(&mut self, host: &mut dyn HostOps, player: i32, amount: f32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_regain_health(server, player, amount)
    }
    fn on_food_level_change(&mut self, host: &mut dyn HostOps, player: i32, level: &mut i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_food_level_change(server, player, level)
    }
    fn on_potion_effect(&mut self, host: &mut dyn HostOps, player: i32, action: PotionEffectAction, effect: Option<&mut mc_rules::effects::MobEffectInstance>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_potion_effect(server, player, action, effect)
    }
    fn on_craft_item(&mut self, host: &mut dyn HostOps, player: i32, result: &mut mc_protocol::item::ItemStack) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_craft_item(server, player, result)
    }
    fn on_enchant_item(&mut self, host: &mut dyn HostOps, player: i32, table: mc_data::math::BlockPos, cost: i32, button: i32, enchants: &mut Vec<EnchantOffer>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_enchant_item(server, player, table, cost, button, enchants)
    }
    fn on_prepare_anvil(&mut self, host: &mut dyn HostOps, player: i32, result: &mut Option<mc_protocol::item::ItemStack>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_prepare_anvil(server, player, result)
    }
    fn on_pickup_item(&mut self, host: &mut dyn HostOps, player: i32, item: i32, stack: &mut mc_protocol::item::ItemStack) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_pickup_item(server, player, item, stack)
    }
    fn on_pickup_arrow(&mut self, host: &mut dyn HostOps, player: i32, arrow: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_pickup_arrow(server, player, arrow)
    }
    fn on_drop_item(&mut self, host: &mut dyn HostOps, player: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_drop_item(server, player)
    }
    fn on_explode(&mut self, host: &mut dyn HostOps, center: Vec3, source: Option<i32>, blocks: &mut Vec<BlockPos>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_explode(server, center, source, blocks)
    }
    fn on_fireball_hit(&mut self, host: &mut dyn HostOps, fireball: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_fireball_hit(server, fireball)
    }
    fn on_projectile_launch(&mut self, host: &mut dyn HostOps, projectile: i32, shooter: i32, kind: &str) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_projectile_launch(server, projectile, shooter, kind)
    }
    fn on_container_open(&mut self, host: &mut dyn HostOps, opener: i32, level: crate::level::LevelId, pos: mc_data::math::BlockPos, container: &str, viewers: &mut Vec<i32>, silent: &mut bool) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_container_open(server, opener, level, pos, container, viewers, silent)
    }
    fn on_inventory_changed(&mut self, host: &mut dyn HostOps, player: i32, changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)]) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_inventory_changed(server, player, changes)
    }
    fn on_ender_chest_changed(&mut self, host: &mut dyn HostOps, player: i32, changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)]) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_ender_chest_changed(server, player, changes)
    }
    fn on_gui_click_applied(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_gui_click_applied(server, player)
    }
    fn on_explosion_prime(&mut self, host: &mut dyn HostOps, fireball: i32, radius: f32, fire: bool) -> Option<(f32, bool)> {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_explosion_prime(server, fireball, radius, fire)
    }
    fn on_potion_splash(&mut self, host: &mut dyn HostOps, thrower: Option<i32>, pos: Vec3) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_potion_splash(server, thrower, pos)
    }
    fn on_item_held(&mut self, host: &mut dyn HostOps, player: i32, slot: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_item_held(server, player, slot)
    }
    fn on_hotbar_packet(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_hotbar_packet(server, player)
    }
    fn on_client_tick_end(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_client_tick_end(server, player)
    }
    fn on_attack_packet(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_attack_packet(server, player)
    }
    fn on_slot_change(&mut self, host: &mut dyn HostOps, player: i32, from: i32, to: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_slot_change(server, player, from, to)
    }
    fn on_pvp_hit(&mut self, host: &mut dyn HostOps, attacker: i32, victim: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_pvp_hit(server, attacker, victim)
    }
    fn on_shield_disarm(&mut self, host: &mut dyn HostOps, attacker: i32, victim: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_shield_disarm(server, attacker, victim)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        self.0.as_any_mut()
    }
    fn on_loot(&mut self, info: LootInfo<'_>) {
        self.0.on_loot(info)
    }
    fn on_leaves_decay(&mut self, info: LeavesDecayInfo<'_>) {
        self.0.on_leaves_decay(info)
    }
    fn on_item_spawn(&mut self, host: &mut dyn HostOps, level: crate::level::LevelId, pos: Vec3, stack: &mut mc_protocol::item::ItemStack) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_item_spawn(server, level, pos, stack)
    }
    fn on_entity_death(&mut self, host: &mut dyn HostOps, eid: i32, kind: &str) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_entity_death(server, eid, kind)
    }
    fn on_item_damage(&mut self, host: &mut dyn HostOps, player: i32, item_name: &str, amount: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_item_damage(server, player, item_name, amount)
    }
    fn on_entity_damage(&mut self, host: &mut dyn HostOps, eid: i32, entity_type: &str, damage_type: &str, damager: Option<i32>, direct: Option<i32>, amount: &mut f32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_entity_damage(server, eid, entity_type, damage_type, damager, direct, amount)
    }
    fn on_mob_death(&mut self, host: &mut dyn HostOps, eid: i32, entity_type: &str, killer: Option<i32>, drops: &mut Vec<mc_protocol::item::ItemStack>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_mob_death(server, eid, entity_type, killer, drops)
    }
    fn on_block_drop_item(&mut self, host: &mut dyn HostOps, player: i32, pos: mc_data::math::BlockPos, state: BlockState, drops: &mut Vec<mc_protocol::item::ItemStack>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_block_drop_item(server, player, pos, state, drops)
    }
    fn on_creature_spawn(&mut self, host: &mut dyn HostOps, level: crate::level::LevelId, mob: &str, pos: mc_data::math::Vec3, reason: &str) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_creature_spawn(server, level, mob, pos, reason)
    }
    fn on_advancement(&mut self, host: &mut dyn HostOps, player: i32, advancement: &str) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_advancement(server, player, advancement)
    }
    fn advancement_name(&self, host: &dyn HostOps, player: i32) -> Option<mc_protocol::text::Text> {
        let server = host.as_any().downcast_ref::<Server>().expect("Server HostOps");
        self.0.advancement_name(server, player)
    }
    fn chat_name(&self, host: &dyn HostOps, player: i32) -> Option<mc_protocol::text::Text> {
        let server = host.as_any().downcast_ref::<Server>().expect("Server HostOps");
        self.0.chat_name(server, player)
    }
    fn on_villager_interact(&mut self, host: &mut dyn HostOps, player: i32, villager: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_villager_interact(server, player, villager)
    }
    fn on_trade(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_trade(server, player)
    }
    fn on_villager_acquire_trade(&mut self, host: &mut dyn HostOps, villager: i32, info: AcquireTradeInfo<'_>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_villager_acquire_trade(server, villager, info)
    }
    fn on_inventory_click(&mut self, host: &mut dyn HostOps, player: i32, current: Option<&mc_protocol::item::ItemStack>, cursor: Option<&mc_protocol::item::ItemStack>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_inventory_click(server, player, current, cursor)
    }
    fn on_inventory_click_ctx(&mut self, host: &mut dyn HostOps, player: i32, slot: i32, player_inventory: bool, input: i32, button: i8, current: &mut Option<mc_protocol::item::ItemStack>, cursor: &mut Option<mc_protocol::item::ItemStack>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_inventory_click_ctx(server, player, slot, player_inventory, input, button, current, cursor)
    }
    fn on_inventory_click_stacks(&mut self, host: &mut dyn HostOps, player: i32, current: &mut Option<mc_protocol::item::ItemStack>, cursor: &mut Option<mc_protocol::item::ItemStack>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_inventory_click_stacks(server, player, current, cursor)
    }
    fn on_inventory_drag(&mut self, host: &mut dyn HostOps, player: i32, menu_kind: &crate::menu::MenuKind, old_cursor: Option<&mc_protocol::item::ItemStack>, new_items: &[(i32, mc_protocol::item::ItemStack)]) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_inventory_drag(server, player, menu_kind, old_cursor, new_items)
    }
    fn on_prepare_item_craft(&mut self, host: &mut dyn HostOps, player: i32, matrix: &[mc_protocol::item::ItemStack], result: &mut Option<mc_protocol::item::ItemStack>) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_prepare_item_craft(server, player, matrix, result)
    }
    fn on_sneak(&mut self, host: &mut dyn HostOps, player: i32, sneaking: bool) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_sneak(server, player, sneaking)
    }
    fn on_entity_interact(&mut self, host: &mut dyn HostOps, player: i32, entity_id: i32, hand: u8) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_entity_interact(server, player, entity_id, hand)
    }
    fn on_spectate_start(&mut self, host: &mut dyn HostOps, player: i32, target: i32) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_spectate_start(server, player, target)
    }
    fn on_menu_close(&mut self, host: &mut dyn HostOps, player: i32, menu: &crate::menu::Menu) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_menu_close(server, player, menu)
    }
    fn on_fish(&mut self, host: &mut dyn HostOps, player: i32, state: &str, caught: &mut Option<mc_protocol::item::ItemStack>) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_fish(server, player, state, caught)
    }
    fn on_weather_change(&mut self, host: &mut dyn HostOps, world: &str, thunder: bool, to: bool) -> bool {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_weather_change(server, world, thunder, to)
    }
    fn on_world_load(&mut self, host: &mut dyn HostOps, world: &str) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_world_load(server, world)
    }
    fn on_dimension_change(&mut self, host: &mut dyn HostOps, player: i32, from: crate::level::LevelId, to: crate::level::LevelId) {
        let server = host.as_any_mut().downcast_mut::<Server>().expect("Server HostOps");
        self.0.on_dimension_change(server, player, from, to)
    }
    fn portal_create_allowed(&mut self, pos: BlockPos, reason: &str) -> bool {
        self.0.portal_create_allowed(pos, reason)
    }
    fn portal_create_allowed_in(&mut self, level: crate::level::LevelId, pos: BlockPos, reason: &str) -> bool {
        self.0.portal_create_allowed_in(level, pos, reason)
    }
    fn hopper_pickup_allowed(&mut self, pos: BlockPos, stack: &mc_protocol::item::ItemStack) -> bool {
        self.0.hopper_pickup_allowed(pos, stack)
    }
}

#[cfg(test)]
mod game_slot_tests {
    //! `GameSlot`'s restore cell (`BMC-42`): the fault-recovery adoption, the
    //! nested/repeated takes it must survive, and the installed-mode-wins edge a
    //! checked-out hook opens when it installs a replacement and then unwinds.
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{EventMask, GameHooks, GameSlot, HostOps};

    /// Records drops so a test can tell when the slot let go of a mode.
    struct Logged {
        name: &'static str,
        drops: Arc<Mutex<Vec<&'static str>>>,
        shutdowns: Arc<AtomicUsize>,
    }

    impl GameHooks for Logged {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY
        }

        fn on_shutdown(&mut self, _host: &mut dyn HostOps) {
            self.shutdowns.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Drop for Logged {
        fn drop(&mut self) {
            self.drops.lock().unwrap().push(self.name);
        }
    }

    type Log = Arc<Mutex<Vec<&'static str>>>;

    fn mode(name: &'static str, drops: &Log) -> Box<dyn GameHooks> {
        Box::new(Logged {
            name,
            drops: Arc::clone(drops),
            shutdowns: Arc::new(AtomicUsize::new(0)),
        })
    }

    fn drained(drops: &Log) -> Vec<&'static str> {
        drops.lock().unwrap().clone()
    }

    /// Drop a taken handle while a panic unwinds: the fault path that parks.
    fn unwind_with(handle: GameSlot) {
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _handle = handle;
            panic!("hook panicked with the game taken out");
        }));
        assert!(caught.is_err(), "the unwind was caught");
    }

    /// A nested empty take cannot overwrite the mode: the game is already out, so the
    /// second handle is empty, and returning the first restores the same mode, dropped once.
    #[test]
    fn nested_empty_takes_keep_the_one_game() {
        let drops: Log = Log::default();
        let mut slot = GameSlot::new(Some(mode("game", &drops)));
        let outer = slot.take();
        let inner = slot.take();
        assert!(inner.is_none(), "the slot was already empty");
        drop(inner);
        assert!(outer.is_some(), "the empty take left the taken game alone");
        slot = outer;
        assert!(slot.is_some(), "the mode is back in the slot");
        assert!(drained(&drops).is_empty(), "nothing was dropped");
        slot.adopt_parked();
        assert!(slot.is_some(), "an adoption with nothing parked keeps the mode");
    }

    /// Two adoptions in a row take the parked game once: the second finds an empty
    /// cell and the slot's own game untouched.
    #[test]
    fn two_adoptions_take_the_parked_game_once() {
        let drops: Log = Log::default();
        let mut slot = GameSlot::new(Some(mode("game", &drops)));
        unwind_with(slot.take());
        assert!(slot.is_none(), "the unwinding handle parked the game instead of dropping it");
        assert!(drained(&drops).is_empty(), "a parked game is not dropped");
        slot.adopt_parked();
        assert!(slot.is_some(), "the recovery boundary adopts the parked game");
        slot.adopt_parked();
        assert!(slot.is_some(), "a second adoption keeps it");
        assert!(drained(&drops).is_empty(), "neither adoption dropped the game");
    }

    /// A handle dropped on the normal path (no unwind) still drops the mode: the
    /// restore cell is only for a panic that lost the return path.
    #[test]
    fn an_unreturned_handle_drops_the_game_on_a_normal_drop() {
        let drops: Log = Log::default();
        let mut slot = GameSlot::new(Some(mode("game", &drops)));
        drop(slot.take());
        assert!(slot.is_none());
        slot.adopt_parked();
        assert!(slot.is_none(), "a normal drop parks nothing to adopt");
        assert_eq!(drained(&drops), ["game"], "the mode was dropped exactly once");
    }

    /// Installed-mode-wins: a hook that installs a replacement and then unwinds
    /// leaves the replacement in the slot and the checked-out mode parked. The
    /// recovery boundary clears the obsolete parked mode, so a later adoption
    /// after the replacement is consumed cannot resurrect it.
    #[test]
    fn an_installed_replacement_wins_over_the_parked_mode() {
        let drops: Log = Log::default();
        let mut slot = GameSlot::new(Some(mode("old", &drops)));
        let taken = slot.take();
        slot.set(mode("new", &drops));
        unwind_with(taken);
        assert!(slot.is_some(), "the replacement is still installed");
        slot.adopt_parked();
        assert!(slot.is_some(), "the installed replacement wins");
        assert_eq!(drained(&drops), ["old"], "the obsolete parked mode is cleared at recovery");
        let consumed = slot.take().into_inner().expect("the replacement was installed");
        drop(consumed);
        assert_eq!(drained(&drops), ["old", "new"]);
        slot.adopt_parked();
        assert!(slot.is_none(), "a later adoption does not resurrect the obsolete mode");
    }
}
