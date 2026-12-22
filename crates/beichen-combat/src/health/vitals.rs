#[allow(unused_imports)]
use bytes::Bytes;
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
#[allow(unused_imports)]
use mc_nbt::{Compound, Tag};
#[allow(unused_imports)]
use mc_protocol::item::{DataComponent, ItemStack, Slot};
#[allow(unused_imports)]
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
#[allow(unused_imports)]
use mc_protocol::packets::play_clientbound_world as wp;
#[allow(unused_imports)]
use mc_protocol::{Encode, Identifier};
#[allow(unused_imports)]
use mc_rules::attributes::{self, AttributeMap, EquipmentSlot};
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput, HurtResult};
#[allow(unused_imports)]
use mc_rules::durability;
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, MobEffectInstance, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant::Rand;
#[allow(unused_imports)]
use mc_rules::food::{self, FoodData, FoodTickAction, FoodTickCtx};

#[allow(unused_imports)]
use beichen_player::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::store::EntData;
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::gamerules;

#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::CombatOps as _;
#[allow(unused_imports)]
use super::*;

use std::sync::LazyLock;

use beichen_world::state::CachedWorld4x4;

/// Packed per-`BlockState` environment-contact flags (~28 KiB L1-resident LUT)
/// for [`tick_env`], eliminating 11 separate world scans and per-block string
/// comparisons on every player tick.
const ENV_WATER_NOT_BUBBLE: u16 = 1 << 0;
const ENV_LAVA: u16 = 1 << 1;
const ENV_FIRE: u16 = 1 << 2;
const ENV_BIG_DRIPLEAF: u16 = 1 << 3;
const ENV_BUBBLE_COLUMN: u16 = 1 << 4;
const ENV_POWDER_SNOW: u16 = 1 << 5;
const ENV_SWEET_BERRY_BUSH: u16 = 1 << 6;
const ENV_COBWEB: u16 = 1 << 7;
const ENV_HONEY_BLOCK: u16 = 1 << 8;
const ENV_PRESSURE_PLATE: u16 = 1 << 9;
const ENV_TRIPWIRE: u16 = 1 << 10;
const ENV_CACTUS: u16 = 1 << 11;
const ENV_LIT_CAMPFIRE: u16 = 1 << 12;
const ENV_LIT_SOUL_CAMPFIRE: u16 = 1 << 13;
const ENV_WITHER_ROSE: u16 = 1 << 14;

const ENV_HITBOX_ANY: u16 = ENV_COBWEB
    | ENV_HONEY_BLOCK
    | ENV_PRESSURE_PLATE
    | ENV_TRIPWIRE
    | ENV_CACTUS
    | ENV_LIT_CAMPFIRE
    | ENV_LIT_SOUL_CAMPFIRE;

static ENV_BLOCK_LUT: LazyLock<Box<[u16]>> = LazyLock::new(|| {
    let count = mc_data::block::state_count();
    let water_id = beichen_world::fluid::FluidKind::WATER.id();
    let lava_id = beichen_world::fluid::FluidKind::LAVA.id();
    let mut lut = vec![0u16; count];
    for id in 0..count {
        let state = mc_data::block::BlockState(id as u16);
        let phys = state.physics();
        let name = state.block().name();
        let mut bits = 0u16;
        if phys.has_fluid {
            if phys.fluid_type == water_id && name != "minecraft:bubble_column" {
                bits |= ENV_WATER_NOT_BUBBLE;
            }
            if phys.fluid_type == lava_id {
                bits |= ENV_LAVA;
            }
        }
        match name {
            "minecraft:fire" | "minecraft:soul_fire" => bits |= ENV_FIRE,
            "minecraft:big_dripleaf" => bits |= ENV_BIG_DRIPLEAF,
            "minecraft:bubble_column" => bits |= ENV_BUBBLE_COLUMN,
            "minecraft:powder_snow" => bits |= ENV_POWDER_SNOW,
            "minecraft:sweet_berry_bush" => bits |= ENV_SWEET_BERRY_BUSH,
            "minecraft:cobweb" => bits |= ENV_COBWEB,
            "minecraft:honey_block" => bits |= ENV_HONEY_BLOCK,
            "minecraft:cactus" => bits |= ENV_CACTUS,
            "minecraft:campfire" if state.property("lit") == Some("true") => bits |= ENV_LIT_CAMPFIRE,
            "minecraft:soul_campfire" if state.property("lit") == Some("true") => bits |= ENV_LIT_SOUL_CAMPFIRE,
            "minecraft:wither_rose" => bits |= ENV_WITHER_ROSE,
            _ => {}
        }
        if beichen_world::blocks::misc::is_pressure_plate_name(name) {
            bits |= ENV_PRESSURE_PLATE;
        }
        if beichen_world::blocks::tripwire::is_string(state) {
            bits |= ENV_TRIPWIRE;
        }
        lut[id] = bits;
    }
    lut.into_boxed_slice()
});

#[inline(always)]
fn env_flags(state: mc_data::block::BlockState) -> u16 {
    ENV_BLOCK_LUT.get(state.0 as usize).copied().unwrap_or(0)
}

static EFFECT_INVISIBILITY: LazyLock<u16> = LazyLock::new(|| effect_id("minecraft:invisibility"));
static EFFECT_GLOWING: LazyLock<u16> = LazyLock::new(|| effect_id("minecraft:glowing"));
static EFFECT_WEAVING: LazyLock<u16> = LazyLock::new(|| effect_id("minecraft:weaving"));
static EFFECT_WATER_BREATHING: LazyLock<u16> = LazyLock::new(|| effect_id("minecraft:water_breathing"));
static EFFECT_CONDUIT_POWER: LazyLock<u16> = LazyLock::new(|| effect_id("minecraft:conduit_power"));
static ITEM_TURTLE_HELMET: LazyLock<u16> = LazyLock::new(|| {
    mc_data::item::Item::from_name("minecraft:turtle_helmet")
        .map(|i| i.0)
        .unwrap_or(u16::MAX)
});

/// Ticks of Water Breathing a turtle helmet grants/refreshes (`LivingEntity`).
const TURTLE_HELMET_BREATHING_TICKS: i32 = 200;

// ---------------------------------------------------------------------------
// Per-tick vitals (`Player.tick` + `LivingEntity.aiStep` subsets)
// ---------------------------------------------------------------------------

/// `FoodLevelChangeEvent` gate for one food-level write — `level` is the
/// proposed new level (`FoodData` #1/#2,
/// `SaturationMobEffect` #0). The mode may rewrite `level`
/// (`event.setFoodLevel`, clamped 0..20) or cancel the write by returning
/// `false`; `None` means "keep the current level". Masked on
/// [`EventKind::FoodLevelChange`].
pub fn food_level_change(server: &mut ServerState, eid: i32, level: i32) -> Option<i32> {
    let mut level = level.clamp(0, mc_rules::food::consts::MAX_FOOD);
    if server.listens(beichen_state::hooks::EventKind::FoodLevelChange) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_food_level_change(server.as_host_ops_mut(), eid, &mut level))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return None;
        }
    }
    Some(level.clamp(0, mc_rules::food::consts::MAX_FOOD))
}

/// `FoodData.eat` under the event: add the *difference* the mode allowed
/// (`this.add(event.getFoodLevel() - oldFoodLevel, saturation)`).
/// Returns the applied nutrition delta, or `None` when cancelled.
pub fn food_eat_event(
    server: &mut ServerState,
    eid: i32,
    nutrition: i32,
    saturation: f32,
) -> Option<i32> {
    let old = server.players().players.get(&eid)?.food_data.food_level;
    let new_level = food_level_change(server, eid, old + nutrition)?;
    let delta = new_level - old;
    let p = server.players_mut().players.get_mut(&eid)?;
    p.food_data.eat(delta, saturation);
    p.food = p.food_data.food_level;
    p.saturation = p.food_data.saturation_level;
    // No `set_health` here: `ServerPlayer.doTick`'s gated send
    // (`ServerPlayer`) runs at the END of the tick, after
    // `foodData.tick`; `tick_player`'s tail is that send.
    Some(delta)
}

/// `LivingEntity.aiStep`'s expiry of the last-hurt pointers (`LivingEntity`): `lastHurtMob` is forgotten
/// once its target is dead, and `lastHurtByMob` once its attacker is dead or the hit is more than 100 ticks old
/// (`tickCount - lastHurtByMobTimestamp > 100`). An id that no longer resolves counts as dead, as `!isAlive()` does.
pub(super) fn expire_last_hurt(server: &mut ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let (now, by, mob) = (p.tick_count, p.last_hurt_by_mob, p.last_hurt_mob);
    let by_dead = by.is_some_and(|(id, _)| !is_alive_entity(server, id));
    let mob_dead = mob.is_some_and(|(id, _)| !is_alive_entity(server, id));
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    if mob_dead {
        p.last_hurt_mob = None;
    }
    if let Some((_, ts)) = by {
        if by_dead || now - ts > 100 {
            p.last_hurt_by_mob = None;
        }
    }
}

/// `LivingEntity.isAlive` (`!isRemoved() && getHealth() > 0`) for a player or a store entity. Mobs and armour stands are
/// living (`ArmorStand` is a `LivingEntity`); other store entities are not living, so being present is enough. An id that
/// no longer resolves is not alive.
pub(super) fn is_alive_entity(server: &ServerState, id: i32) -> bool {
    if let Some(p) = server.players().players.get(&id) {
        return !p.dead && p.health > 0.0;
    }
    match server.entity_of(id) {
        Some(e) if !e.removed => match &e.data {
            EntData::Mob(m) => !m.living.dead && m.living.health > 0.0,
            EntData::ArmorStand { health, .. } => *health > 0.0,
            _ => true,
        },
        _ => false,
    }
}

/// `tick_player` — food/regen/starve (`FoodData.tick`), effect ticking
/// (`LivingEntity.tickEffects`), drowning (`LivingEntity.aiStep`), fire
/// (`Entity.baseTick`/`lavaHurt`), fall damage feed, `xp_pickup_delay`
/// countdown, `damage_cooldown_time` decay.
pub fn tick_player(server: &mut ServerState, player_id: i32) {
    expire_last_hurt(server, player_id);
    // `LivingEntity.tick`'s stuck-arrow and stinger countdowns (`LivingEntity`).
    server.tick_stuck_counts(player_id);
    flush_level_up_sound(server, player_id);
    // `Player.aiStep` (`Player`): `if (abilities.flying &&
    // !isPassenger()) resetFallDistance();` runs every tick before
    // `super.aiStep()`. A flying player (creative flight, or a spectator,
    // whose abilities are forced to flying by `GameType.updatePlayerAbilities`)
    // therefore never banks fall distance between ticks: the move packets
    // that descend it only accumulate into `fallDistance` via
    // `checkFallDamage`, and this reset clears it before the next landing
    // test. Runs ahead of the dead/spectator gate because `ServerPlayer.doTick`
    // still calls `super.tick()` for a spectator (`ServerPlayer`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id)
        && p.is_flying
        && p.vehicle.is_none()
    {
        p.fall_distance = 0.0;
    }
    // Snapshot scalars we need before any &mut borrows collide.
    let (
        health,
        food,
        sat,
        pos,
        on_ground,
        fall_dist,
        delta_y,
        gamemode,
        dead,
        mut xp_delay,
        mut invuln,
        sneaking,
    ) = {
        let Some(p) = server.players().players.get(&player_id) else { return };
        (
            p.health,
            p.food,
            p.saturation,
            p.pos,
            p.on_ground,
            p.fall_distance,
            p.delta.y,
            p.gamemode,
            p.dead,
            p.xp_pickup_delay,
            p.damage_cooldown_time,
            p.input_shift,
        )
    };
    let _ = (food, sat, fall_dist, sneaking);
    // `Entity.baseTick`'s first act is `computeSpeed()`
    // (`Entity`): the per-tick position delta into
    // `lastKnownSpeed`, anchored on `lastKnownPosition`. The spear charge
    // reads it through `KineticWeapon.getMotion` (`KineticWeapon`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        let prev = p.last_known_position.unwrap_or(p.pos);
        p.last_known_speed = Vec3::new(p.pos.x - prev.x, p.pos.y - prev.y, p.pos.z - prev.z);
        p.last_known_position = Some(p.pos);
    }
    // `ServerPlayer.tick` (`ServerPlayer`): `TIME_SINCE_DEATH` while
    // alive, `TIME_SINCE_REST` only while awake; both reset on death below
    // (`ServerPlayer`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.stats.tick(!dead, p.sleeping_pos.is_some());
    }
    // `ServerPlayer.doTick` (ServerPlayer): the `health` criterion is
    // `Mth.ceil(health + absorption)`; vanilla re-sets it whenever the float sum
    // moves, and the wire `SetScore` is diffed on the rounded value (W3.3: one
    // broadcast per rounded-health change). Placed before the dead/spectator gate,
    // so a death reports 0 as vanilla does. This is one compare inside the
    // per-player loop `tick_player_shim` already runs.
    if let Some(score) = server.players().players.get(&player_id).map(|p| (p.health + p.absorption).ceil() as i32) {
        let changed = server.players_mut().players.get_mut(&player_id).is_some_and(|p| {
            let differs = p.health_score != Some(score);
            p.health_score = Some(score);
            differs
        });
        if changed {
            server.notify_health_score(player_id, score);
        }
    }
    // `ServerPlayer.tick` (ServerPlayer) counts `damageCooldownTime`
    // down before any gamemode gate, so a hurt window committed by a hit taken
    // while alive keeps decaying while the player spectates or lies dead. Gating
    // the decay behind the spectator return froze a 20-tick window across a
    // spectator phase; once the player was staged back to survival, a same-amount
    // hit inside that stale window was swallowed (LivingEntity).
    if invuln > 0 {
        invuln -= 1;
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.damage_cooldown_time = invuln;
        }
    }

    if dead || gamemode == beichen_player::GAMEMODE_SPECTATOR {
        // `LivingEntity.tick` still reaches `tickEffects` for a spectator:
        // `ServerPlayer.doTick` calls `super.tick()` for one
        // (`ServerPlayer`). A wither or regen placed on a
        // spectator counts down and expires on schedule, and
        // `updateDirtyEffects` (`LivingEntity`) keeps bit 5 set
        // the whole time through the spectator branch of
        // `ServerPlayer.updateInvisibilityStatus`. Dead players are a port
        // artifact (vanilla swaps the corpse for a fresh `ServerPlayer` at
        // respawn); they tick the same way here so a lingering effect still
        // runs out instead of freezing.
        tick_effects(server, player_id);
        // `ServerPlayer.doTick` still ends with its health gate
        // (`ServerPlayer`), outside the `isSpectator` skip,
        // dead or not: a death that happened outside this tick (`/kill` from the
        // deferred-command pass) needs it, or the client never shows the death
        // screen, and a spectator's heal or hunger tick reaches the client only
        // through it. The food tick has already run for a death INSIDE this tick,
        // so this snapshot carries vanilla's saturation.
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.sync_health_if_changed();
            p.sync_xp_if_dirty();
        }
        // Compatibility for a death without a client respawn request. Vanilla's
        // `immediate_respawn` only suppresses the death screen; the client still
        // sends PERFORM_RESPAWN, so this branch must produce the same respawn
        // event, not call the raw `respawn_with` state reset.
        let immediate = dead
            && server.players().players.get(&player_id).is_some_and(|p| p.waiting_for_respawn)
            && gamerules::get_bool(&server.core().gamerules, gamerules::rules::IMMEDIATE_RESPAWN);
        if immediate {
            respawn_killed(server, player_id);
        } else if dead && server.players().players.get(&player_id).is_some_and(|p| p.respawn_chunk_wait.is_some()) {
            // A respawn request is waiting for its target chunks to load (`respawn_chunks_ready`).
            respawn_killed(server, player_id);
        }
        return;
    }
    if xp_delay > 0 {
        xp_delay -= 1;
    }
    {
        let p = server.players_mut().players.get_mut(&player_id).unwrap();
        p.xp_pickup_delay = xp_delay;
    }

    // `Player.aiStep` (`Player`): of the orbs
    // touching the pickup box (player box inflated (1.0, 0.5, 1.0); the vehicle union inflated
    // (1.0, 0.0, 1.0) for a passenger), ONE random orb per tick is touched. Runs after this
    // tick's `takeXpDelay` decrement, as `Player` runs it in `tick` before
    // `aiStep`. Alive and non-spectator players only: the dead/spectator gate returned above,
    // matching vanilla's `getHealth() > 0 && !isSpectator()`.
    server.orb_pickup_scan(player_id);
    let creative = gamemode == beichen_player::GAMEMODE_CREATIVE;

    // --- `LivingEntity.baseTick` → `EnchantmentHelper.tickEffects` (`LivingEntity`),
    //     which runs before `Entity.baseTick`; wired ahead of the env tick below.
    crate::enchant_effects::run_tick(server, player_id);
    // --- LivingEntity.tickEffects (`LivingEntity`) ---
    let freezing = server.players().players.get(&player_id)
        .is_some_and(|p| p.effects.contains_key(&effects::FREEZING));
    tick_effects(server, player_id);

    // --- `Entity.baseTick` air supply / drowning / fire / lava ---
    let powder_snow_contact = tick_env(server, player_id, pos, on_ground, creative, freezing);

    // `ServerPlayer.doTick` (`ServerPlayer`): `super.tick()` (which
    // runs `Entity.baseTick` → `lavaHurt` and the fire block) runs FIRST, and
    // `this.foodData.tick(this)` only after it. Running the food drain before
    // the hurt drained a saturation point one tick early, which is the
    // saturation field the `lava` packet_diff reports.
    // --- FoodData.tick (food/food.rs) ---
    let max_hp = max_health_of(server, player_id);
    // `health` above is the PRE-tick snapshot. `ServerPlayer.doTick` runs
    // `foodData.tick` AFTER `super.tick()`, i.e. after this tick's hurt, so the
    // gates must read the live values: `FoodData.tick`'s regen arm requires
    // `player.isHurt()` (`FoodData`), and `isHurt()` is false once the
    // health reached 0 — reading the snapshot let a player who died this tick be
    // healed back off 0 (the `lava` scenario's trailing 0.333 snapshot).
    let live_health = server.players().players.get(&player_id).map_or(health, |p| p.health);
    let ctx = FoodTickCtx {
        difficulty: difficulty(server),
        natural_health_regeneration: gamerules::get_bool(
            &server.core().gamerules,
            gamerules::rules::NATURAL_HEALTH_REGENERATION,
        ),
        is_hurt: live_health > 0.0 && live_health < max_hp,
        health: live_health,
    };
    // `ServerPlayer.tickRegeneration` (`ServerPlayer`), reached from
    // `Player.aiStep` (`Player`). Vanilla runs it before `FoodData.tick`
    // within the same doTick, so it goes ahead of the exhaustion drain. The gate
    // (peaceful difficulty + `natural_health_regeneration`) and the `tickCount`
    // cadence live in `tick_peaceful_regeneration`: one branch per player per tick.
    let regen = {
        let p = server.players_mut().players.get_mut(&player_id).unwrap();
        mc_rules::food::tick_peaceful_regeneration(&mut p.food_data, p.tick_count, &ctx, max_hp)
    };
    if regen.healed {
        heal_player(server, player_id, 1.0);
    }
    // `FoodData.tick` exhaustion drain runs FIRST (vanilla `FoodData.tick`
    // opens with it, so the regen branches below see the drained
    // saturation). Paper wraps the food-level write in
    // `FoodLevelChangeEvent` and resends `ClientboundSetHealthPacket`
    // either way (`FoodData` #2).
    let drained = {
        let p = server.players_mut().players.get_mut(&player_id).unwrap();
        p.food_data.drain_exhaustion(ctx.difficulty)
    };
    if drained {
        let old = server.players().players.get(&player_id).map(|p| p.food_data.food_level).unwrap_or(0);
        let applied = food_level_change(server, player_id, old - 1);
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            if let Some(level) = applied {
                p.food_data.food_level = level;
            }
            p.food = p.food_data.food_level;
            p.saturation = p.food_data.saturation_level;
        }
    }
    let action = {
        let p = server.players_mut().players.get_mut(&player_id).unwrap();
        p.food_data.tick(&ctx)
    };
    match action {
        FoodTickAction::Heal(n) => heal_player(server, player_id, n),
        FoodTickAction::Starve => {
            hurt_player(
                server,
                player_id,
                mk_simple_source("minecraft:starve"),
                1.0,
                None,
            );
        }
        FoodTickAction::Nothing => {}
    }
    // Mirror the `FoodData` fields onto the wire-facing copies (the peaceful
    // regen above and the drain/regen branches both write `food_data`).
    {
        let p = server.players_mut().players.get_mut(&player_id).unwrap();
        p.food = p.food_data.food_level;
        p.saturation = p.food_data.saturation_level;
        p.exhaustion = p.food_data.exhaustion_level;
        // The wire send is `tick_player`'s tail (`ServerPlayer`,
        // after everything below can still hurt or feed the player).
    }


    // --- `LivingEntity.baseTick` location pass (`LivingEntity`): a block change
    //     runs `runLocationChangedEffects` (soul speed, frost walker).
    crate::enchant_effects::run_location_if_moved(server, player_id);

    // --- `Entity.applyEffectsFromBlocks`'s `stepOn` (`Entity`):
    //    a grounded entity runs the supporting block's `stepOn` —
    //    `TurtleEggBlock.stepOn` (`TurtleEggBlock`).
    if on_ground {
        tick_step_on(server, player_id, pos);
    }
    // --- `Entity.checkFallDamage` — accumulate on descents, land fires
    //    `causeFallDamage` (`Entity-`, Player.checkMovement path
    //    in `handleMovePlayer` lands the same fields).
    // Powder snow's collision shape is the 0.9-high falling box only while
    // `fallDistance > 2.5`; the landing packet zeroes `fall_distance`, so the
    // same tick's server travel drops the box through the now-empty shape and
    // clears `on_ground` before this pass. The banked landing distance and the
    // powder snow inside-block contact still mean the tick landed.
    let landed_in_powder = powder_snow_contact
        && server
            .players()
            .players
            .get(&player_id)
            .is_some_and(|p| p.last_fall_distance > 0.0);
    tick_fall(server, player_id, delta_y, on_ground || landed_in_powder, creative);
    // `PowderSnowBlock.entityInside`'s `makeStuckInBlock` resets the fall
    // distance, but `PowderSnowBlock.fallOn` must observe the banked landing
    // distance first: clear it only once `tick_fall` has run.
    if powder_snow_contact
        && let Some(p) = server.players_mut().players.get_mut(&player_id)
    {
        p.fall_distance = 0.0;
        p.last_fall_distance = 0.0;
    }

    // --- `Entity.lavaHurt` / void damage (`Player.tick` → `belowY` < -64
    //    in 26.1: `Entity.onBelowWorld` at `minY - 64`, per level).
    if pos.y < (server.level(server.player_level(player_id)).spec.min_y - 64) as f64 {
        hurt_player(
            server,
            player_id,
            mk_simple_source("minecraft:out_of_world"),
            4.0,
            None,
        );
    }

    // --- `LivingEntity.aiStep`'s auto-spin-attack block
    //    (`LivingEntity`): the sweep runs with this tick's
    //    movement already in (move packets land before the tick loop).
    crate::combat::tick_auto_spin_attack(server, player_id);

    // `LivingEntity.tick` (`LivingEntity`): the impulse context's grace countdown.
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.impulse_grace = (p.impulse_grace - 1).max(0);
    }

    // --- `LivingEntity` use-item + `Player.tick` cooldowns/attack
    //    strength (`LivingEntity.tick` → `updateUsingItem`,
    //    `ItemCooldowns.tick`, `attackStrengthTicker++`). `complete_use`
    //    may consume the stack.
    tick_use_item(server, player_id);

    // --- `Player.aiStep` → `inventory.tick()` (`Player`,
    //    `Inventory`): every non-empty main-inventory stack
    //    runs `Item.inventoryTick` (lodestone compass tracking).
    server.tick_inventory_items(player_id);
    // --- `MapItem.inventoryTick` → `update` for held maps, then the pending map
    //    updates of the whole container (`Inventory.tick` `EntityEquipment.tick`,
    //    `ServerPlayer`). `maps::render` owns the order.
    server.maps_tick_player(player_id);
    // `Player.tick`'s `this.handleShoulderEntities()` (`Player`) — the
    // shoulder parrot drop on fall/water/flight/sleep (`ServerPlayer`).
    server.handle_shoulder_entities(player_id);
    // `ServerPlayer.rootTick` → `gameMode.tick()` (`ServerPlayer`):
    // bump `gameTicks` and advance/refresh the destroy progress stage.
    server.blocks_tick_destroy(player_id);
    // `ServerPlayer.doTick`'s health packet (`ServerPlayer`) is the
    // LAST thing the tick does with it, after `super.tick()` (the hurts) AND
    // `foodData.tick`. Sending it here means the snapshot carries both
    // in vanilla's order; the gate keeps an unchanged value off the wire.
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.sync_health_if_changed();
        p.sync_xp_if_dirty();
    }
}

/// `LivingEntity.tickEffects` (`LivingEntity`, 26.3)
/// ticks each effect from the live map. Its fail-fast iterator aborts when an
/// effect action structurally changes that map (a totem clears and installs fresh
/// effects), so a pre-pass snapshot must never overwrite or expire the new state.
/// `TickAction`s (heal/damage/exhaust/eat) and expiry removal are unchanged.
pub(super) fn tick_effects(server: &mut ServerState, eid: i32) {
    // `entity_age` is the player's own `Entity.tickCount`, not the server's
    // global tick: infinite effects key their cadence on it (`target.tickCount`).
    let entity_age: i32 = {
        let Some(p) = server.players().players.get(&eid) else { return };
        if p.effects.is_empty() {
            return;
        }
        p.tick_count
    };
    // `BadOmenMobEffect.applyEffectTick` — the village conversion is world
    // logic and runs before the engine pass; a conversion removes bad omen and
    // installs raid omen (600 ticks). Snapshot `ids` and `expected_ids` after
    // this step so a conversion does not abort the rest of the effect pass.
    server.raids_bad_omen_tick(eid);
    let ids: Vec<u16> = {
        let Some(p) = server.players().players.get(&eid) else { return };
        p.effects.keys().copied().collect()
    };
    if ids.is_empty() {
        return;
    }
    let mut expected_ids = ids.clone();
    for id in ids.iter().copied() {
        let Some(mut inst) = ({
            let Some(p) = server.players().players.get(&eid) else { break };
            p.effects.get(&id).cloned()
        }) else {
            continue;
        };
        let ctx = {
            let max_hp = max_health_of(server, eid);
            let p = server.players().players.get(&eid).unwrap();
            EffectTickCtx {
                entity_tick_count: entity_age,
                health: p.health,
                max_health: max_hp,
                absorption: p.absorption,
                inverted_heal_and_harm: false,
                is_player: true,
                has_raid_omen_position: p.raid_omen_position.is_some(),
                is_spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
            }
        };
        let (outcome, applied) = inst.tick_server(&ctx);
        // Write back the decremented duration only into the live entry.
        let Some(p) = server.players_mut().players.get_mut(&eid) else { break };
        let Some(cur) = p.effects.get_mut(&id) else { continue };
        *cur = inst.clone();
        match outcome {
            TickOutcome::Applied(action) => apply_player_tick_action(server, eid, action),
            // A final-tick apply: run the action, then take the expiry arm
            // below (`MobEffectInstance.tickServer` applies before it decides
            // the instance ended, `MobEffectInstance`).
            TickOutcome::AppliedAndExpire(action) => {
                apply_player_tick_action(server, eid, action);
                if id == server.raids_raid_omen_effect_id() {
                    server.raids_raid_omen_expired(eid);
                }
                remove_effect_actioned(
                    server,
                    eid,
                    id,
                    beichen_state::hooks::PotionEffectAction::Expired,
                );
            }
            // Duration hit 0 with a hidden instance below: the tick's action runs, then
            // `onEffectUpdated(effect, true)` (`tickServer`'s callback, `LivingEntity`) refreshes the
            // attribute modifiers and resends the instance. The effect stays.
            TickOutcome::Downgraded(action) => {
                if let Some(action) = action {
                    apply_player_tick_action(server, eid, action);
                }
                player_effect_updated(server, eid, id);
            }
            TickOutcome::Expire => {
                // `RaidOmenMobEffect.applyEffectTick` (`RaidOmenMobEffect
                //  Java`) — the omen's last tick creates or extends the
                // raid at the stored position, then clears it.
                if id == server.raids_raid_omen_effect_id() {
                    server.raids_raid_omen_expired(eid);
                }
                // `tickEffects` expiry branch: `EntityPotionEffectEvent`
                // (`Action.EXPIRATION`) — a cancelled event keeps the effect
                // (`if (event.isCancelled()) continue;`).
                remove_effect_actioned(
                    server,
                    eid,
                    id,
                    beichen_state::hooks::PotionEffectAction::Expired,
                );
            }
            TickOutcome::Alive => {
                // `tickEffects` (`LivingEntity`): every 600 ticks the subject's own connection is sent the
                // effect again (`onEffectUpdated(effect, false, null)`).
                if inst.duration % 600 == 0 {
                    if let Some(p) = server.players().players.get(&eid) {
                        p.conn.send_shared(wp::UpdateMobEffect::ID, encode_update_mob_effect(eid, &inst, false));
                    }
                }
            }
        }
        // End the pass if a tick action structurally mutated the effect map
        // (for example, a totem clearing effects and applying fresh ones).
        // Retain all surviving IDs in `expected_ids` and remove `id` only when
        // this iteration's own expiration removed it, so effects at index >= 2
        // continue ticking normally.
        let still_present = server
            .players().players
            .get(&eid)
            .is_some_and(|p| p.effects.contains_key(&id));
        if matches!(outcome, TickOutcome::Expire | TickOutcome::AppliedAndExpire(_)) && !still_present {
            expected_ids.retain(|&x| x != id);
        }
        let Some(p) = server.players().players.get(&eid) else { break };
        if !sync_expected_effect_ids(&p.effects, &mut expected_ids) {
            break;
        }
        let _ = applied;
    }
    // Push the effect-particles metadata (`EFFECT_PARTICLES` +
    // `EFFECT_AMBIENCE` — LivingEntity.updateInvisibleStatus path).
    update_invisibility_status(server, eid);
}

#[inline]
fn effect_map_unchanged(effects: &mc_rules::effects::EffectMap, expected_ids: &[u16]) -> bool {
    effects.len() == expected_ids.len()
        && effects.keys().copied().eq(expected_ids.iter().copied())
}

/// Reconcile `expected_ids` after a tick action or listener mutates `effects`.
/// Returns `false` only when `effects` is empty so the caller can stop early;
/// otherwise keeps the pass going so later effects (e.g. Poison `18`) still
/// tick and decrement even if an effect with `id < 18` added or removed another
/// entry.
#[inline]
fn sync_expected_effect_ids(
    effects: &mc_rules::effects::EffectMap,
    expected_ids: &mut Vec<u16>,
) -> bool {
    if effects.is_empty() {
        expected_ids.clear();
        return false;
    }
    if !effect_map_unchanged(effects, expected_ids) {
        expected_ids.clear();
        expected_ids.extend(effects.keys().copied());
    }
    true
}

/// `ClientboundUpdateMobEffectPacket` body for `inst` on `eid`. `blend` is `onEffectAdded`'s new-instance flag
/// (`ServerPlayer`); `onEffectUpdated` sends the live instance without it.
pub fn encode_update_mob_effect(eid: i32, inst: &MobEffectInstance, blend: bool) -> Bytes {
    let mut body = Vec::with_capacity(24);
    // `MobEffect.STREAM_CODEC` = `ByteBufCodecs.holderRegistry(MOB_EFFECT)`: the plain registry id on the wire
    // (`Registry.getId`, NO +1; the +1 lives in the separate `ByteBufCodecs.holder` codec). `inst.effect` is
    // already the `BuiltInRegistries.MOB_EFFECT` id (`registries.json` order: hunger 16, regen 9, absorption 21).
    wp::UpdateMobEffect {
        effect: inst.effect as i32,
        entity_id: eid,
        amplifier: inst.amplifier,
        duration_ticks: inst.duration,
        ambient: inst.ambient,
        visible: inst.visible,
        show_icon: inst.show_icon,
        blend,
    }
    .encode(&mut body);
    Bytes::from(body)
}

/// `ServerPlayer.onEffectUpdated` (`ServerPlayer`) after `LivingEntity.onEffectUpdated(effect, true)`
/// (`LivingEntity`): the attribute modifiers follow the instance's current amplifier, the live
/// instance is resent, and `EFFECTS_CHANGED` fires.
pub(super) fn player_effect_updated(server: &mut ServerState, eid: i32, effect_id: u16) {
    refresh_attributes(server, eid);
    let Some(p) = server.players().players.get(&eid) else { return };
    let Some(inst) = p.effects.get(&effect_id) else { return };
    let bytes = encode_update_mob_effect(eid, inst, false);
    p.conn.send_shared(wp::UpdateMobEffect::ID, bytes);
    server.adv_effects_changed(eid);
}

/// The effect action of a player's tick. Hunger and saturation map to `Player.causeFoodExhaustion`
/// and `FoodLevelChangeEvent` (`HungerMobEffect`, `SaturationMobEffect` #0).
pub(super) fn apply_player_tick_action(server: &mut ServerState, eid: i32, action: TickAction) {
    match action {
        TickAction::Heal(n) => heal_player(server, eid, n),
        TickAction::Damage { source, amount } => {
            let name = match source {
                effects::DamageType::Magic => "minecraft:magic",
                effects::DamageType::Wither => "minecraft:wither",
                _ => "minecraft:magic",
            };
            hurt_player(server, eid, mk_simple_source(name), amount, None);
        }
        // The creative/spectator gate applies, as for every exhaustion source (`Player`).
        TickAction::Exhaust(n) => cause_exhaustion(server, eid, n),
        // The effect uses the modifier form (`eat(amplification + 1, 1.0F)`).
        TickAction::Eat { nutrition } => {
            let sat = mc_rules::food::consts::saturation_by_modifier(nutrition, 1.0);
            food_eat_event(server, eid, nutrition, sat);
        }
    }
}

/// `ServerPlayer.updateInvisibilityStatus` (`ServerPlayer`):
/// a spectator is always invisible and carries no effect particles
/// (`removeEffectParticles`); everyone else follows
/// `LivingEntity.updateInvisibilityStatus` (`LivingEntity`) -
/// shared-flags bit 5 mirrors `hasEffect(INVISIBILITY)` when the map is
/// non-empty and clears outright when it is, and bit 6 mirrors
/// `isCurrentlyGlowing` (`updateGlowingStatus`, which on the
/// server is `hasEffect(GLOWING)`). The shared `EntityData`
/// items (`EFFECT_PARTICLES` + `EFFECT_AMBIENCE`) go out with the flag
/// change, so callers that only moved the game mode (no effect change)
/// still resend the particle list a spectator just lost.
///
/// Call sites mirror vanilla's: `updateDirtyEffects`
/// (`LivingEntity`, our `tick_effects`), `addEffect` /
/// `removeEffect` (`LivingEntity`), and
/// `ServerPlayer.setGameMode` -> `onUpdateAbilities`
/// (`ServerPlayer`) / `PlayerList.respawn` /
/// `PlayerList.placeNewPlayer`. The last three are the fix for the
/// spectator-mode invisibility leak: only the effect paths recomputed the
/// flag, so `set_gamemode` had to set bit 5 by hand and could never clear
/// it on the way out.
pub fn update_invisibility_status(server: &mut ServerState, eid: i32) {
    let (spectator, particles, ambient) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let spectator = p.gamemode == beichen_player::GAMEMODE_SPECTATOR;
        (
            spectator,
            // A spectator's `removeEffectParticles` writes an empty list;
            // everyone else gets `updateSynchronizedMobEffectParticles`.
            if spectator {
                Vec::new()
            } else {
                p.effects
                    .values()
                    .filter(|i| i.visible)
                    .map(beichen_player::entity::living::effect_particle_color)
                    .collect::<Vec<_>>()
            },
            effects::all_effects_ambient(p.effects.values()),
        )
    };
    let (want_invisible, want_glowing) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        if p.effects.is_empty() {
            (spectator, false)
        } else {
            (
                spectator || p.effects.contains_key(&*EFFECT_INVISIBILITY),
                p.effects.contains_key(&*EFFECT_GLOWING),
            )
        }
    };
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        let (inv, glo) = (beichen_player::shared_flags::INVISIBLE, beichen_player::shared_flags::GLOWING);
        let cur = (p.shared_flag_bits & inv != 0, p.shared_flag_bits & glo != 0);
        if cur != (want_invisible, want_glowing) {
            p.shared_flag_bits = p.shared_flag_bits & !(inv | glo)
                | if want_invisible { inv } else { 0 }
                | if want_glowing { glo } else { 0 };
            p.meta_dirty = true;
        }
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    // `SynchedEntityData.set` only dirties on a VALUE change
    // (`SynchedEntityData`): `tick_effects` reaches this every
    // tick (`updateDirtyEffects`), so the particles+ambience pair goes out
    // only when it moved. `ambient_now` is the
    // `updateSynchronizedMobEffectParticles` semantic — `allAmbient` over
    // the VISIBLE instances, and the empty set reports ambient=false (a
    // player with no effects is not "all ambient").
    let ambient_now = ambient && !particles.is_empty();
    let shadow = (particles, ambient_now);
    if p.effect_particles_shadow.as_ref() != Some(&shadow) {
        let colours = shadow.0.clone();
        p.effect_particles_shadow = Some(shadow);
        let items = vec![
            EntityDataItem::new(
                beichen_player::meta::EFFECT_PARTICLES,
                EntityDataValue::Particles(
                    colours
                        .into_iter()
                        .map(|colour| {
                            mc_protocol::metadata::ParticleOptions::named(
                                "minecraft:entity_effect",
                                mc_protocol::metadata::ParticleData::Color(colour),
                            )
                        })
                        .collect(),
                ),
            ),
            EntityDataItem::new(
                beichen_player::meta::EFFECT_AMBIENCE,
                EntityDataValue::Boolean(ambient_now),
            ),
        ];
        p.meta_dirty = true;
        p.meta_queue.extend(items);
    }
}

/// `LivingEntity.canFreeze` (`LivingEntity`) for a player:
/// not a spectator, no `freeze_immune_wearables` in the armor slots
/// (leather armour — `EquipmentSlotGroup.ARMOR`), and `Entity.canFreeze`
/// (`Entity`): players are not in
/// `freeze_immune_entity_types`.
pub(super) fn player_can_freeze(server: &ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    if p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
        return false;
    }
    for slot in 0..4 {
        if let Some(stack) = p.inventory.armor(slot).0.as_ref() {
            if mc_data::tags::item_contains("minecraft:freeze_immune_wearables", stack.item.0) {
                return false;
            }
        }
    }
    beichen_state::entity_util::entity_can_freeze("minecraft:player")
}

/// `InsideBlockEffectType.FIRE_IGNITE` on a player (`BaseFireBlock.fireIgnite`):
/// a negative `remainingFireTicks` — the ignition immunity window of
/// `-getFireImmuneTicks()` (`Entity`) — climbs by exactly 1 per contact tick,
/// while a player already at zero or above additionally climbs the level
/// random's `nextInt(1, 3)` per tick; whenever the result reaches zero the
/// entity ignites for 8 seconds (`igniteForSeconds(8)` = 160 ticks). A one-tick
/// graze therefore only nudges the window up without igniting, and sustained
/// contact ignites as the window closes. Shared by the fire block and the lit
/// campfire passes in [`tick_env`].
pub(super) fn player_fire_ignite(server: &mut ServerState, eid: i32) {
    let negative = server.players().players.get(&eid).is_some_and(|p| p.fire_ticks < 0);
    if negative {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.fire_ticks += 1;
        }
    } else {
        // `RandomSource.nextInt(1, 3)` — 1 or 2 — drawn on the level random only
        // for a player whose window already closed (`BaseFireBlock`).
        let level = server.players().players.get(&eid).map(|p| p.level);
        let ramp = level.map(|l| server.level_mut(l).world_ticks.random.next_int_bound(2) + 1).unwrap_or(1);
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.fire_ticks += ramp;
        }
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        if p.fire_ticks >= 0 {
            // `igniteForSeconds(8)`: the burn is a ceiling (`max`), never a raise.
            p.fire_ticks = p.fire_ticks.max(160);
        }
    }
}

/// What a dry turtle-helmet wearer needs for its Water Breathing instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurtleRefresh {
    /// No instance: grant one (the only path that sends a packet).
    Apply,
    /// Our own instance decayed below 200: pin it back without a packet —
    /// the client already holds this instance; re-sending every dry tick
    /// would be redundant churn (granting already sent the 200-tick one).
    Pin,
    /// A stronger, longer, infinite or differently-flagged instance
    /// governs; the helmet's amp-0/200 refresh must not shorten or replace it.
    Leave,
}

fn turtle_refresh(inst: Option<&MobEffectInstance>) -> TurtleRefresh {
    match inst {
        None => TurtleRefresh::Apply,
        Some(inst)
            if inst.amplifier == 0
                && !inst.ambient
                && !inst.visible
                && inst.show_icon
                && !inst.is_infinite()
                && inst.duration > 0
                && inst.duration < TURTLE_HELMET_BREATHING_TICKS =>
        {
            TurtleRefresh::Pin
        }
        _ => TurtleRefresh::Leave,
    }
}

/// `LivingEntity.aiStep`'s turtle-helmet refresh (`Items.TURTLE_HELMET` on
/// the head slot, eyes out of the water): Water Breathing I for 200 ticks,
/// icon shown, no particles, not ambient. Only called dry from [`tick_env`],
/// so a submerged wearer gets no free air — the dry-granted instance counts
/// down underwater through `tick_effects` and expiry resumes the drain.
fn tick_turtle_helmet(server: &mut ServerState, eid: i32) {
    let action = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let worn = p
            .inventory
            .armor(0)
            .0
            .as_ref()
            .is_some_and(|s| s.count > 0 && s.item.0 == *ITEM_TURTLE_HELMET);
        if !worn {
            return;
        }
        turtle_refresh(p.effects.get(&*EFFECT_WATER_BREATHING))
    };
    match action {
        TurtleRefresh::Leave => {}
        TurtleRefresh::Pin => {
            if let Some(p) = server.players_mut().players.get_mut(&eid)
                && let Some(inst) = p.effects.get_mut(&*EFFECT_WATER_BREATHING)
            {
                inst.duration = TURTLE_HELMET_BREATHING_TICKS;
            }
        }
        TurtleRefresh::Apply => {
            if let Some(effect) = effects::MobEffect::from_name("minecraft:water_breathing") {
                apply_effect(
                    server,
                    eid,
                    MobEffectInstance::with_details(
                        effect,
                        TURTLE_HELMET_BREATHING_TICKS,
                        0,
                        false,
                        false,
                        true,
                    ),
                );
            }
        }
    }
}

/// `LivingEntity.aiStep` — drowning (`airSupply` decays underwater),
/// fire in lava/fire blocks.
fn tick_env(server: &mut ServerState, eid: i32, pos: Vec3, on_ground: bool, creative: bool, freezing: bool) -> bool {
    // `Entity.applyEffectsFromBlocks` (`Entity`): `wasOnFire` is read
    // BEFORE the inside-block collector runs (powder snow, fire, lava — and a
    // death the lava causes, whose `clearFire` puts it out). The extinguish
    // sound is decided against it after the rain clear, at the end of the
    // collector section below.
    let (level, was_on_fire, hidden, spectator, pose, scale) = match server.players().players.get(&eid) {
        Some(p) => (
            p.level,
            p.fire_ticks > 0,
            p.hidden_by_default,
            p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
            p.pose,
            p.scale(),
        ),
        None => return false,
    };
    let head = Vec3 { x: pos.x, y: pos.y + beichen_player::pose_eye_height_scaled(pose, scale), z: pos.z };
    let head_block = block_pos_of(head);
    let feet_block = block_pos_of(pos);
    let above_feet = BlockPos::new(feet_block.x, feet_block.y + 1, feet_block.z);
    // `ServerPlayer.onInsideBlock` → `CriteriaTriggers.ENTER_BLOCK`
    // (`ServerPlayer`, called from `Entity.checkInsideBlocks`
    // `Entity`): every non-air block the player's box is inside.
    server.adv_entered_block_cells(eid, &[feet_block, head_block]);

    // Single fused `CachedWorld4x4` scan for feet/above-feet/head AND the deflated
    // player hitbox, using the ~28 KiB L1-resident `ENV_BLOCK_LUT` instead of
    // 11 separate world scans and per-block string comparisons.
    let hitbox = beichen_player::movement::player_box_scaled(pose, pos, scale);
    let x0 = (hitbox.min_x + 1.0e-5).floor() as i32;
    let x1 = (hitbox.max_x - 1.0e-5).floor() as i32;
    let y0 = (hitbox.min_y + 1.0e-5).floor() as i32;
    let y1 = (hitbox.max_y - 1.0e-5).floor() as i32;
    let z0 = (hitbox.min_z + 1.0e-5).floor() as i32;
    let z1 = (hitbox.max_z - 1.0e-5).floor() as i32;

    let (
        feet_st,
        above_st,
        feet_flags,
        above_flags,
        head_in_water,
        mut cobweb_state,
        mut honey_cells,
        mut plate_cells,
        mut wire_cells,
        powder_cells,
        mut cactus,
        mut campfire_damage,
        fire_hitbox,
        lava_hitbox,
    ) = {
        let cached = CachedWorld4x4::new(&server.level(level).world);
        let feet_st = cached.block_state(feet_block);
        let above_st = cached.block_state(above_feet);
        let head_st = if head_block == above_feet {
            above_st
        } else if head_block == feet_block {
            feet_st
        } else {
            cached.block_state(head_block)
        };
        let feet_flags = env_flags(feet_st);
        let above_flags = env_flags(above_st);
        let head_flags = env_flags(head_st);
        // `Entity.updateFluidOnEyes`: eye is underwater only when below the
        // fluid's actual surface height inside `head_block` (and not a bubble column).
        let head_in_water = (head_flags & ENV_WATER_NOT_BUBBLE) != 0
            && beichen_world::fluid::fluid_cell(head_st).is_some_and(|c| {
                c.kind.is_water()
                    && head.y
                        < head_block.y as f64
                            + beichen_world::fluid::fluid_surface_height(&|bp| cached.block_state(bp), head_block, c) as f64
            });

        let mut cobweb_state = None;
        let mut honey_cells: Vec<(BlockPos, mc_data::block::BlockState)> = Vec::new();
        let mut plate_cells: Vec<BlockPos> = Vec::new();
        let mut wire_cells: Vec<BlockPos> = Vec::new();
        let mut powder_cells: Vec<BlockPos> = Vec::new();
        let mut cactus = false;
        let mut campfire_damage = 0.0_f32;
        let mut fire_hitbox = false;
        let mut lava_hitbox = false;

        let scan_plates_or_damage = !hidden || !spectator;
        for x in x0..=x1 {
            for y in y0..=y1 {
                for z in z0..=z1 {
                    let cell = BlockPos::new(x, y, z);
                    let st = cached.block_state(cell);
                    let f = env_flags(st);
                    if (f & ENV_FIRE) != 0 {
                        fire_hitbox = true;
                    }
                    if (f & ENV_LAVA) != 0 && !lava_hitbox {
                        // `EntityFluidInteraction`'s lava scan (`Entity`):
                        // contact needs the fluid's actual surface — `y +
                        // getHeight` (`FlowingFluid`) — to reach the box
                        // bottom, so a box hovering above a low flow never
                        // burns while an edge of it dipping under the surface
                        // always does.
                        if let Some(fc) = beichen_world::fluid::fluid_cell(st) {
                            if fc.kind.is_lava() {
                                let surface = cell.y as f64
                                    + beichen_world::fluid::fluid_surface_height(&|bp| cached.block_state(bp), cell, fc) as f64;
                                if surface > hitbox.min_y {
                                    lava_hitbox = true;
                                }
                            }
                        }
                    }
                    if (f & ENV_POWDER_SNOW) != 0 {
                        powder_cells.push(cell);
                    }
                    if (f & ENV_HITBOX_ANY) == 0 {
                        continue;
                    }
                    if cobweb_state.is_none() && (f & ENV_COBWEB) != 0 {
                        cobweb_state = Some(st);
                    }
                    if (f & ENV_HONEY_BLOCK) != 0 {
                        honey_cells.push((cell, st));
                    }
                    if scan_plates_or_damage {
                        if (f & ENV_PRESSURE_PLATE) != 0 {
                            if !hidden {
                                plate_cells.push(cell);
                            }
                        } else if !spectator && !hidden && (f & ENV_TRIPWIRE) != 0 {
                            wire_cells.push(cell);
                        } else if !spectator {
                            if (f & ENV_CACTUS) != 0 {
                                cactus = true;
                            } else if (f & ENV_LIT_SOUL_CAMPFIRE) != 0 {
                                campfire_damage = campfire_damage.max(2.0);
                            } else if (f & ENV_LIT_CAMPFIRE) != 0 {
                                campfire_damage = campfire_damage.max(1.0);
                            }
                        }
                    }
                }
            }
        }
        (
            feet_st,
            above_st,
            feet_flags,
            above_flags,
            head_in_water,
            cobweb_state,
            honey_cells,
            plate_cells,
            wire_cells,
            powder_cells,
            cactus,
            campfire_damage,
            fire_hitbox,
            lava_hitbox,
        )
    };
    let powder_snow_contact = !powder_cells.is_empty();
    let _ = (&mut cobweb_state, &mut honey_cells, &mut plate_cells, &mut wire_cells, &mut cactus, &mut campfire_damage);

    let in_water = head_in_water;
    // `Entity.isInLava`/`lavaHurt` (`Entity`) and the `FIRE_IGNITE` cell scan
    // (`Entity.applyEffectsFromBlocks`) run over the whole player box: any
    // hitbox cell the fire fills ignites, and lava contact follows the
    // fluid surface reaching the box bottom — not just the feet centre.
    let in_lava = lava_hitbox;
    let on_fire = fire_hitbox || in_lava;

    // `BigDripleafBlock.entityInside` (`BigDripleafBlock`) on the player.
    if !hidden && (feet_flags & ENV_BIG_DRIPLEAF) != 0 {
        server.big_dripleaf_entity_tilt(level, feet_block, pos.y, on_ground);
    }

    // `BubbleColumnBlock.entityInside` (`BubbleColumnBlock`) on feet + above_feet.
    if ((feet_flags | above_flags) & ENV_BUBBLE_COLUMN) != 0 {
        for (cell, state, flags) in [(feet_block, feet_st, feet_flags), (above_feet, above_st, above_flags)] {
            if (flags & ENV_BUBBLE_COLUMN) == 0 {
                continue;
            }
            let above = server
                .level(level)
                .world
                .block_state(BlockPos::new(cell.x, cell.y + 1, cell.z));
            let nothing_above = above.collision_shape().is_empty() && !above.physics().has_fluid;
            let drag_down = state.property("drag") == Some("true");
            let Some(p) = server.players_mut().players.get_mut(&eid) else { break };
            if nothing_above {
                p.delta.y = beichen_state::entity_util::above_bubble_column_y(p.delta.y, drag_down);
            } else {
                p.delta.y = beichen_state::entity_util::inside_bubble_column_y(p.delta.y, drag_down);
                p.fall_distance = 0.0;
                p.last_fall_distance = 0.0;
            }
        }
    }

    // `PowderSnowBlock.entityInside` (`PowderSnowBlock`) over the whole player
    // box (`Entity.checkInsideBlocks` visits every block the box overlaps): any
    // overlapped powder snow cell sets `isInPowderSnow`, applies the powder
    // `makeStuckInBlock` modifier and, for a burning entity, is destroyed.
    // The fall distance reset from `makeStuckInBlock` is applied after
    // `tick_fall` so `PowderSnowBlock.fallOn` sees the banked landing distance.
    if powder_snow_contact {
        let can_freeze = player_can_freeze(server, eid);
        let burning_now = server.players().players.get(&eid).is_some_and(|p| p.fire_ticks > 0);
        if burning_now {
            for &cell in &powder_cells {
                server.destroy_block_in_level(level, cell, false, None);
            }
        }
        let mut mult = None;
        for &cell in &powder_cells {
            let state = server.level(level).world.block_state(cell);
            if let Some(m) = mc_physics::stuck_modifiers(state, false, true) {
                mult = Some(m);
                break;
            }
        }
        let mult = mult.unwrap_or_default();
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.stuck_speed_multiplier = mult;
            p.is_in_powder_snow = true;
            if can_freeze {
                p.ticks_frozen = (p.ticks_frozen + 1)
                    .min(beichen_state::entity_util::BASE_TICKS_REQUIRED_TO_FREEZE);
            }
            p.fire_ticks = 0;
        }
    }

    // `SweetBerryBushBlock.entityInside` (`SweetBerryBushBlock`) on feet + above_feet.
    if ((feet_flags | above_flags) & ENV_SWEET_BERRY_BUSH) != 0 {
        for (st, flags) in [(feet_st, feet_flags), (above_st, above_flags)] {
            if (flags & ENV_SWEET_BERRY_BUSH) == 0 {
                continue;
            }
            let age = st.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
            let mv = server.players().players.get(&eid).map(|p| p.delta).unwrap_or(Vec3::ZERO);
            if let Some(mult) = mc_physics::stuck_modifiers(st, false, true) {
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    p.fall_distance = 0.0;
                    p.last_fall_distance = 0.0;
                    p.stuck_speed_multiplier = mult;
                }
            }
            if age != 0
                && mv.x * mv.x + mv.z * mv.z > 0.0
                && (mv.x.abs() >= 0.003000000026077032 || mv.z.abs() >= 0.003000000026077032)
            {
                hurt_player(server, eid, mk_simple_source("minecraft:sweet_berry_bush"), 1.0, None);
            }
        }
    }

    // Cobweb `entityInside` on the player.
    if let Some(st) = cobweb_state {
        let weaving = server
            .players().players
            .get(&eid)
            .is_some_and(|p| !p.effects.is_empty() && p.effects.contains_key(&*EFFECT_WEAVING));
        if let Some(mult) = mc_physics::stuck_modifiers(st, weaving, true) {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.fall_distance = 0.0;
                p.last_fall_distance = 0.0;
                p.stuck_speed_multiplier = mult;
            }
        }
    }

    // `HoneyBlock.entityInside` (`HoneyBlock`) on the player.
    if !honey_cells.is_empty() {
        let game_time = server.level(level).world_ticks.game_time();
        for (cell, st) in honey_cells {
            let Some((feet_y, x, z, on_ground, vel)) = server
                .players().players
                .get(&eid)
                .map(|p| (p.pos.y, p.pos.x, p.pos.z, p.on_ground, p.delta))
            else {
                break;
            };
            if !beichen_world::blocks::misc::honey_is_sliding_down(cell, feet_y, x, z, on_ground, vel.y, 0.6) {
                continue;
            }
            if game_time % 20 == 0 {
                server.adv_slide_down_block(eid, st);
            }
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.delta = beichen_world::blocks::misc::honey_slide_velocity(vel);
                p.fall_distance = 0.0;
                p.last_fall_distance = 0.0;
            }
            if server.level_mut(level).world_ticks.random.next_int_bound(5) == 0 {
                server.broadcast_actor_sound(
                    level,
                    "minecraft:block.honey_block.slide",
                    Vec3::new(x, feet_y, z),
                    SoundSource::Neutral,
                    1.0,
                    1.0,
                    Some(eid),
                );
            }
        }
    }

    // `BasePressurePlateBlock`, `TripWireBlock`, `CactusBlock`, and lit `CampfireBlock`.
    if cactus {
        hurt_player(server, eid, mk_simple_source("minecraft:cactus"), 1.0, None);
    }
    if campfire_damage > 0.0 {
        player_fire_ignite(server, eid);
        hurt_player(server, eid, mk_simple_source("minecraft:campfire"), campfire_damage, None);
    }
    if !plate_cells.is_empty() || !wire_cells.is_empty() {
        crate::host::with_acting(server, eid, |server| {
            for cell in plate_cells {
                server.pressure_plate_entity_inside(level, cell, Some(eid));
            }
            for cell in wire_cells {
                server.string_entity_inside(level, cell);
            }
        });
    }

    // `WitherRoseBlock.entityInside` (`WitherRoseBlock`) on feet + above_feet.
    if ((feet_flags | above_flags) & ENV_WITHER_ROSE) != 0 && server.core().config.difficulty != "peaceful" {
        for flags in [feet_flags, above_flags] {
            if (flags & ENV_WITHER_ROSE) == 0 {
                continue;
            }
            let immune = server
                .players().players
                .get(&eid)
                .map(|p| {
                    p.gamemode == beichen_player::GAMEMODE_CREATIVE
                        || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
                })
                .unwrap_or(true);
            if immune {
                continue;
            }
            let effect = mc_rules::effects::MobEffect::from_name("minecraft:wither").expect("wither effect");
            apply_effect(server, eid, mc_rules::effects::MobEffectInstance::new(effect, 40));
        }
    }

    // `LivingEntity.aiStep`'s freezing section (`LivingEntity`):
    // Only check armor on a cold player. Expiry still contributes one
    // frozen tick but no longer suppresses thawing.
    {
        let Some(p) = server.players().players.get(&eid) else { return powder_snow_contact };
        let ticks = p.ticks_frozen;
        if ticks > 0 || p.is_in_powder_snow || freezing {
            let can_freeze = player_can_freeze(server, eid);
            let cold = p.is_in_powder_snow || p.effects.contains_key(&effects::FREEZING);
            let accumulated = if freezing && can_freeze {
                (ticks + 1).min(beichen_state::entity_util::BASE_TICKS_REQUIRED_TO_FREEZE)
            } else {
                ticks
            };
            let (new_ticks, hurt) = beichen_state::entity_util::freezing_step(
                accumulated, cold, can_freeze, p.tick_count,
            );
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.ticks_frozen = new_ticks;
                p.is_in_powder_snow = false;
                if new_ticks != ticks {
                    p.meta_dirty = true;
                    p.meta_queue
                        .push(mc_protocol::metadata::EntityDataItem::new(
                            7,
                            mc_protocol::metadata::EntityDataValue::Int(new_ticks),
                        ));
                }
            }
            if hurt {
                hurt_player(server, eid, mk_simple_source("minecraft:freeze"), 1.0, None);
            }
        }
    }

    // Turtle helmet refresh (`LivingEntity.aiStep`): only while the eyes are
    // out of the water (the same `in_water` the drain below uses); submerged
    // wearers just count the dry-granted instance down to expiry.
    if !in_water {
        tick_turtle_helmet(server, eid);
    }

    // Drowning (`LivingEntity.baseTick` — air -1/tick underwater, gradual +4/tick
    // refill out of water, damage + reset air to 0 whenever air reaches -20;
    // `drowning_damage` gamerule gates damage).
    let water_breathing = in_water
        && server.players().players.get(&eid).is_some_and(|p| {
            !p.effects.is_empty()
                && (p.effects.contains_key(&*EFFECT_WATER_BREATHING)
                    || p.effects.contains_key(&*EFFECT_CONDUIT_POWER))
        });
    let skip_drain = in_water && !water_breathing && {
        let bonus = server
            .players().players
            .get(&eid)
            .map(|p| p.attributes.value_of_now(&attributes::OXYGEN_BONUS))
            .unwrap_or(0.0);
        bonus > 0.0 && server.game_rng().next_f64() >= 1.0 / (bonus + 1.0)
    };
    let mut drown_damage_due = false;
    {
        let p = server.players_mut().players.get_mut(&eid).unwrap();
        if in_water {
            if !water_breathing && !creative && !spectator {
                if !skip_drain {
                    p.air_supply -= 1;
                    p.meta_dirty = true;
                }
                if p.air_supply <= -20 {
                    p.air_supply = 0;
                    p.drowning_ticks = 0;
                    p.meta_dirty = true;
                    drown_damage_due = true;
                }
            }
        } else {
            p.drowning_ticks = 0;
            if p.air_supply < 300 {
                p.air_supply = (p.air_supply + 4).min(300);
                p.meta_dirty = true;
            }
        }
    }
    if drown_damage_due
        && gamerules::get_bool(&server.core().gamerules, gamerules::rules::DROWNING_DAMAGE)
    {
        hurt_player(server, eid, mk_simple_source("minecraft:drown"), 2.0, None);
    }
    // Fire (`Entity.baseTick`/`lavaHurt`): lava hurts 4.0/tick gated by
    // `damage_cooldown_time` and ignites for 15 s (`lavaIgnite` →
    // `igniteForSeconds(15)` = 300 ticks); standing in fire ignites 1 s;
    // burning ticks damage 1.0 every 20 while not in lava. Creative players burn
    // too: `lavaIgnite` and `fireIgnite` have no game-mode gate
    // (`Entity`, `BaseFireBlock`); `hurt` refuses the
    // damage to a creative player.
    if in_lava {
        // `LavaFluid.entityInside` → `LAVA_IGNITE` + `lavaHurt` (both every
        // tick; `hurt` self-throttles on `damage_cooldown_time` = 20) and halves
        // `fallDistance` every tick in lava so sinking/bobbing in lava never
        // accumulates lethal fall damage upon touching a solid block. Only the
        // live accumulation is halved: `last_fall_distance` is the landing
        // snapshot `move_player` banked for `tick_fall`, and vanilla
        // `Entity.move`'s `checkFallDamage` consumes `fallDistance` before the
        // landing tick's `Entity.baseTick` lava reduction, so halving the
        // snapshot here would apply the lava discount twice.
        {
            let p = server.players_mut().players.get_mut(&eid).unwrap();
            if p.fall_distance != 0.0 {
                p.fall_distance *= 0.5;
            }
            if p.fire_ticks < 300 {
                p.fire_ticks = 300;
            }
        }
        if gamerules::get_bool(&server.core().gamerules, gamerules::rules::FIRE_DAMAGE) {
            // `Entity.lavaHurt` (`Entity`): the burn sound plays
            // only when `hurtServer` RETURNED TRUE —
            // `if (... && this.hurtServer(level, damageSources().lava(), 4.0F)
            //   && this.shouldPlayLavaHurtSound() && !this.isSilent())`, then
            // `serverLevel.playSound(null, x, y, z, SoundEvents.GENERIC_BURN,
            // getSoundSource(), 0.4F, 2.0F + random.nextFloat() * 0.4F)`.
            // `hurtServer` returns false for a hit the invulnerability window
            // absorbed (`damage <= lastHurt`), so the sound is NOT per tick:
            // the client hears one burn per landed hit, at the player's own
            // source (PLAYERS = 7) and including the player itself (`except`
            // is `null` here, unlike `makeSound`). We played nothing, so lava
            // was silent and packet_diff `bucket` read 9 hurt_on_fire sounds
            // (one per tick, from the unconditional hurt-sound broadcast)
            // against the oracle's single `entity.generic.burn`.
            let landed = hurt_player_full(server, eid, mk_simple_source("minecraft:lava"), 4.0, None, None)
                .is_some_and(|r| r.success);
            if landed {
                let pitch = 2.0 + server.game_rng().next_f32() * 0.4;
                hurt_sound_at(server, eid, "minecraft:entity.generic.burn", 0.4, pitch);
            }
        }
    } else if on_fire {
        // `BaseFireBlock.entityInside` → `FIRE_IGNITE` (`fireIgnite`:
        // players ramp remainingFireTicks +1..3/tick while <0, then
        // `igniteForSeconds(8)` = 160) + `hurt(in_fire, fireDamage)` per
        // tick (throttled by `damage_cooldown_time` inside `hurt`).
        player_fire_ignite(server, eid);
        if gamerules::get_bool(&server.core().gamerules, gamerules::rules::FIRE_DAMAGE) {
            hurt_player(server, eid, mk_simple_source("minecraft:in_fire"), 1.0, None);
        }
    }
    // `LayeredCauldronBlock.entityInside` and `WaterFluid.entityInside` both only
    // act on burning players (`EXTINGUISH` + lower cauldron fill level when burning).
    {
        let burning = server.players().players.get(&eid).is_some_and(|p| p.fire_ticks > 0);
        if burning {
            let half = (beichen_player::movement::PLAYER_WIDTH * scale) / 2.0;
            let body = Aabb::new(
                pos.x - half,
                pos.y,
                pos.z - half,
                pos.x + half,
                pos.y + beichen_player::movement::PLAYER_HEIGHT * scale,
                pos.z + half,
            );
            let in_cauldron = server.layered_cauldron_inside(level, body, true);
            if (in_cauldron || mc_physics::is_in_water(body, &CachedWorld4x4::new(&server.level(level).world)))
                && let Some(p) = server.players_mut().players.get_mut(&eid)
            {
                p.fire_ticks = p.fire_ticks.min(0);
            }
        }
    }
    // `Entity.applyEffectsFromBlocks` (`Entity`): after the
    // collector, `if (isInRain()) clearFire();` (`isInRain`, : rain
    // at the feet block or the box's top cell), and THEN
    // `if (wasOnFire && !isOnFire()) playEntityOnFireExtinguishedSound()`.
    // `wasOnFire` was read before the collector, so a death the lava caused
    // (`die` → `clearFire`, `ServerPlayer`) sounds here, after the
    // burn; a death from outside the collector (`/kill`, the burning tick)
    // happens with no `wasOnFire` window and stays silent.
    if server.players().players.get(&eid).is_some_and(|p| p.fire_ticks > 0)
        && player_in_rain(server, eid)
        && let Some(p) = server.players_mut().players.get_mut(&eid)
    {
        p.fire_ticks = 0;
    }
    if was_on_fire && server.players().players.get(&eid).is_some_and(|p| p.fire_ticks <= 0) {
        // `playEntityOnFireExtinguishedSound`: volume 0.7, pitch
        // `1.6 + (rand - rand) * 0.4`, on `getSoundSource()` = PLAYERS
        // (`Player`), `playSound(null, …)` to everyone in range.
        let pitch = 1.6 + (server.game_rng().next_f32() - server.game_rng().next_f32()) * 0.4;
        hurt_sound_at(server, eid, "minecraft:entity.generic.extinguish_fire", 0.7, pitch);
    }
    // `fireIgnite`'s immunity window re-arms outside contact: a fresh entity
    // starts at `-getFireImmuneTicks()` (`Entity`, 20 for players) and vanilla
    // never restores the window once spent, but a negative value left behind by
    // a graze must not wear down over repeated contacts — out of fire and lava
    // the window resets to the full 20-tick immunity on the next tick.
    if !on_fire && !in_lava {
        let p = server.players_mut().players.get_mut(&eid).unwrap();
        if p.fire_ticks <= 0 {
            p.fire_ticks = -20;
        }
    }
    // Burning damage tick (`remainingFireTicks % 20 == 0 && !isInLava` →
    // `on_fire` 1.0), then decrement (`Entity.baseTick`).
    let burn_now = {
        let p = server.players_mut().players.get_mut(&eid).unwrap();
        if p.fire_ticks > 0 && !creative {
            let burn = p.fire_ticks % 20 == 0 && !in_lava;
            p.fire_ticks -= 1;
            burn
        } else {
            if p.fire_ticks > 0 {
                p.fire_ticks -= 1;
            }
            false
        }
    };
    if burn_now && gamerules::get_bool(&server.core().gamerules, gamerules::rules::FIRE_DAMAGE) {
        hurt_player(server, eid, mk_simple_source("minecraft:on_fire"), 1.0, None);
    }
    // `setSharedFlagOnFire(remainingFireTicks > 0)`.
    {
        let p = server.players_mut().players.get_mut(&eid).unwrap();
        let burning = p.fire_ticks > 0;
        let bit = beichen_player::shared_flags::ON_FIRE;
        let cur = p.shared_flag_bits & bit != 0;
        if cur != burning {
            p.shared_flag_bits = if burning { p.shared_flag_bits | bit } else { p.shared_flag_bits & !bit };
            p.meta_dirty = true;
        }
    }
    powder_snow_contact
}

/// `Entity.isInRain` (`Entity`) for a player: `isRainingAt` at
/// the feet block or at the bounding box's top cell.
pub(super) fn player_in_rain(server: &mut ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    let level = p.level;
    let feet = BlockPos::new(
        p.pos.x.floor() as i32,
        p.pos.y.floor() as i32,
        p.pos.z.floor() as i32,
    );
    let top = BlockPos::new(
        feet.x,
        (p.pos.y + beichen_player::movement::PLAYER_HEIGHT * p.scale()).floor() as i32,
        feet.z,
    );
    let (raining, sea) = {
        let l = server.level(level);
        (l.world.weather.raining, l.spec.sea_level)
    };
    if !raining {
        return false;
    }
    server.is_raining_at(level, raining, feet, sea)
        || server.is_raining_at(level, raining, top, sea)
}

/// `Entity.checkFallDamage` — fall-distance accumulation + landing damage.
/// Movement packets maintain `p.fall_distance`; here we only fire the
/// landing damage when `on_ground` transitions true and the accumulated
/// distance beats `safe_fall_distance` (`Attributes.SAFE_FALL_DISTANCE` = 3).
/// `Entity.getOnPosLegacy()` (`Entity`) → the supporting
/// block's `stepOn`. `Player.isSteppingCarefully` is the sneak key.
pub(super) fn tick_step_on(server: &mut ServerState, eid: i32, pos: Vec3) {
    use beichen_world::blocks::step_on::{self, StepOnEffect, StepOnKind};
    let Some(p) = server.players().players.get(&eid) else { return };
    // `applyEffectsFromBlocks` is skipped for a spectator (`Entity.isAffectedByBlocks`, `Entity`).
    // The sneak key (`Entity.isSteppingCarefully`, `Entity`) is NOT a gate on the call: the table
    // applies it per arm, so a sneaking player still reaches the sculk sensor and shrieker (no sneak check in
    // `SculkSensorBlock.stepOn` / `SculkShriekerBlock.stepOn`).
    if p.gamemode == beichen_player::GAMEMODE_SPECTATOR || !p.on_ground {
        return;
    }
    let (level, delta, sneaking, hidden) =
        (p.level, p.delta, p.input_shift, p.hidden_by_default);
    let pos = Vec3::new(pos.x, pos.y + p.step_contact_dy, pos.z);
    let on_pos = step_on::on_pos_legacy(pos);
    let state = server.level(level).world.block_state(on_pos);
    let kind = step_on::classify(state);
    if kind == StepOnKind::None {
        return;
    }
    // SuperVanish's NoTurtleEggBreaking and NoSculkSensorDetection cancel physical
    // contact, including the direct sculk path that bypasses vibration validation.
    if hidden
        && matches!(
            kind,
            StepOnKind::TurtleEgg
                | StepOnKind::SculkSensor
                | StepOnKind::CalibratedSculkSensor
                | StepOnKind::SculkShrieker
        )
    {
        return;
    }
    let stepper = step_on::Stepper {
        stepping_carefully: sneaking,
        living: true,
        player: true,
        warden: false,
        entity_type_name: "minecraft:player",
        delta,
        position: pos,
        entity: eid,
    };
    if let Some(effect) = step_on::try_step_on_pure(state, stepper) {
        if effect != StepOnEffect::Nothing {
            crate::host::with_acting(server, eid, |server| {
                apply_step_on_effect(server, eid, pos, effect);
            });
        }
        return;
    }
    crate::host::with_acting(server, eid, |server| {
        let effect = server.block_step_on(level, on_pos, state, stepper);
        apply_step_on_effect(server, eid, pos, effect);
    });
}

/// The host half of [`beichen_world::blocks::step_on::step_on`]: the two arms
/// that touch the server's entity stores — `MagmaBlock.stepOn`'s
/// `hurt(hotFloor, 1.0F)` (`MagmaBlock`) and
/// `SlimeBlock.stepOn`'s delta damping (`SlimeBlock`).
pub fn apply_step_on_effect(
    server: &mut ServerState,
    eid: i32,
    _pos: Vec3,
    effect: beichen_world::blocks::step_on::StepOnEffect,
) {
    use beichen_world::blocks::step_on::StepOnEffect;
    match effect {
        StepOnEffect::Nothing => {}
        StepOnEffect::HotFloor => {
            // `MagmaBlock.stepOn`'s `entity.hurt(damageSources().hotFloor(),
            // 1.0F)` (`MagmaBlock`) — `LivingEntity` only, which the
            // table already gated.
            if server.players().players.contains_key(&eid) {
                hurt_player(server, eid, mk_simple_source("minecraft:hot_floor"), 1.0, None);
            } else {
                let src = mk_simple_source("minecraft:hot_floor");
                server.hurt_mob(eid, &src, 1.0, None);
            }
        }
        StepOnEffect::DampHorizontal(scale) => {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.delta = Vec3::new(p.delta.x * scale, p.delta.y, p.delta.z * scale);
            } else if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(e.vel.x * scale, e.vel.y, e.vel.z * scale);
            }
        }
    }
}

pub(super) fn tick_fall(server: &mut ServerState, eid: i32, _delta_y: f64, on_ground: bool, creative: bool) {
    if creative {
        // `Player.causeFallDamage` returns false under `mayfly`, so a creative
        // landing deals nothing — but the banked distance is not erased by the
        // gamemode. Vanilla resets `fallDistance` only on a landing packet
        // (`Entity.checkFallDamage`, mirrored by `move_player`'s snapshot+zero
        // for every mode) and every tick while flying (`Player.aiStep`, the
        // `is_flying` reset above); a creative player who is merely falling
        // accumulates like anyone else, and a mace smash reads that bank.
        // Drop only the landing snapshot, so a fall that already landed in
        // creative cannot be re-spent by a later switch to survival.
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.last_fall_distance = 0.0;
        }
        return;
    }
    if !on_ground {
        return;
    }
    // Landing check — `fallDistance` was already zeroed by `move_player`'s
    // on_ground write; fire damage when the *accumulated* distance before
    // reset exceeded safe distance. Movement packets zero it eagerly, so
    // track the pre-reset value: `p.last_fall_distance` snapshot taken in
    // `move_player` (play.rs) before clearing.
    let fall = server.players().players.get(&eid).map(|p| p.last_fall_distance).unwrap_or(0.0);
    if fall <= 0.0 {
        return;
    }
    {
        let p = server.players_mut().players.get_mut(&eid).unwrap();
        p.last_fall_distance = 0.0;
    }
    let Some((pos, pose, scale, descending)) = server
        .players()
        .players
        .get(&eid)
        .map(|p| (p.pos, p.pose, p.scale(), p.input_shift))
    else {
        return;
    };
    let level = server.player_level(eid);
    let (below, land_on) = {
        let cached = CachedWorld4x4::new(&server.level(level).world);
        let below = supporting_landing_block_scaled(&cached, pos, pose, scale, descending);
        let land_on = mc_physics::BlockGetter::block_state(&cached, below);
        (below, land_on)
    };
    spawn_landing_particles(server, eid, below, land_on.0 as i32, fall);
    // `Block.fallOn` runs the block's own override before `causeFallDamage`: farmland's trample comes first (`FarmlandBlock`).
    server.farmland_fall_on_player(level, below, fall, eid);
    hurt_player_from_fall(server, eid, fall, land_on);
}

/// Resolve the supporting block under a landing player's full footprint via
/// `mc_physics::find_supporting_block` (matching `kinematics::check_supporting_block`),
/// so narrow/offset blocks such as pointed dripstone stalagmite tips are found
/// even when the player's center X/Z sits outside that block's cell.
#[cfg(test)]
fn supporting_landing_block<G: mc_physics::BlockGetter>(
    world: &G,
    pos: Vec3,
    pose: i32,
    descending: bool,
) -> BlockPos {
    supporting_landing_block_scaled(world, pos, pose, 1.0, descending)
}

fn supporting_landing_block_scaled<G: mc_physics::BlockGetter>(
    world: &G,
    pos: Vec3,
    pose: i32,
    scale: f64,
    descending: bool,
) -> BlockPos {
    let bb = beichen_player::movement::player_box_scaled(pose, pos, scale);
    let search = Aabb::new(bb.min_x, bb.min_y - 0.001, bb.min_z, bb.max_x, bb.min_y, bb.max_z);
    let ctx = Some(mc_physics::EntityCtx::moving(pos.y, descending));
    mc_physics::find_supporting_block(search, pos, world, ctx).unwrap_or_else(|| {
        block_pos_of(Vec3 {
            x: pos.x,
            y: pos.y - 0.001,
            z: pos.z,
        })
    })
}

/// `LivingEntity.checkFallDamage` / `ServerPlayer.checkFallDamage`:
/// - Normal landing on a non-air block (`fall > 0.0`): emits
///   `BlockParticleOption(BLOCK, onState)` with `count = (150 * min(0.2 + fall / 15, 2.5))`.
/// - First landing after a mace smash (`spawn_extra_particles_on_fall`): also
///   emits the extra smash burst (`clamp(50 * fall, 0, 200)` with 0.3 spread)
///   and clears the flag.
pub(super) fn spawn_landing_particles(server: &mut ServerState, eid: i32, below: mc_data::math::BlockPos, state: i32, fall: f64) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let extra = p.spawn_extra_particles_on_fall;
    p.spawn_extra_particles_on_fall = false;
    if fall <= 0.0 || state == 0 {
        return;
    }
    let safe_fall = p.attributes.value("safe_fall_distance").max(0.0);
    let emit_normal = fall > safe_fall;
    if !emit_normal && !extra {
        return;
    }
    let level = p.level;
    let (px, py, pz) = (p.pos.x, p.pos.y, p.pos.z);
    let send_burst = |server: &ServerState, x: f64, y: f64, z: f64, spread: (f32, f32, f32), speed: f32, count: i32| {
        if count <= 0 {
            return;
        }
        use mc_protocol::Encode;
        use mc_protocol::packets::play_clientbound_world as wp;
        let mut body = Vec::with_capacity(64);
        wp::LevelParticles::uniform(
            mc_protocol::metadata::ParticleOptions::named("minecraft:block", mc_protocol::metadata::ParticleData::BlockState(state)),
            x,
            y,
            z,
            spread,
            speed,
            count,
        )
        .encode(&mut body);
        let bytes = bytes::Bytes::from(body);
        for viewer in server.players().players.values() {
            if viewer.level != level {
                continue;
            }
            let (dx, dy, dz) = (viewer.pos.x - x, viewer.pos.y - y, viewer.pos.z - z);
            if dx * dx + dy * dy + dz * dz <= 32.0 * 32.0 {
                viewer.conn.send_shared(wp::LevelParticles::ID, bytes.clone());
            }
        }
    };
    if emit_normal {
        let normal_scale = (0.2 + fall / 15.0).min(2.5);
        let normal_count = (150.0 * normal_scale) as i32;
        send_burst(server, px, py, pz, (0.0, 0.0, 0.0), 0.15, normal_count);
    }
    if extra {
        let extra_count = (50.0 * fall).clamp(0.0, 200.0) as i32;
        let (bx, by, bz) = (below.x as f64 + 0.5, below.y as f64 + 1.0, below.z as f64 + 0.5);
        send_burst(server, bx, by, bz, (0.3, 0.3, 0.3), 0.15, extra_count);
    }
}

/// `LivingEntity.applyPostImpulseGraceTime(40)` (`LivingEntity`): the grace a
/// mace smash or a wind-charge blast arms before its fall is measured.
pub const POST_IMPULSE_GRACE_TICKS: i32 = 40;

/// `LivingEntity.setIgnoreFallDamageFromCurrentImpulse(ignore, pos)` (`LivingEntity`)
/// for a player: `true` arms the grace and records `pos` as the new impact point; `false` zeroes
/// the grace and keeps the existing impact point.
pub fn set_ignore_fall_damage_from_current_impulse(server: &mut ServerState, eid: i32, ignore: bool, pos: Vec3) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    if ignore {
        // Keep the lower impact Y across chained mid-air wind charges (or while grace is active),
        // matching `MaceItem.calculateImpactPosition`, so a second boost mid-jump does not raise the
        // fall-damage floor and hurt the player on landing back at their launch height.
        let impact = match p.impulse_impact {
            Some(prev) if prev.y <= pos.y && (!p.on_ground || p.impulse_grace > 0) => prev,
            _ => pos,
        };
        p.impulse_grace = p.impulse_grace.max(POST_IMPULSE_GRACE_TICKS);
        p.impulse_impact = Some(impact);
    } else {
        p.impulse_grace = 0;
    }
}

/// `Block.fallOn` for a player landing: each event of the landing block ([`mc_rules::fall::landing_events`]) in vanilla's
/// order. A `causeFallDamage` runs [`hurt_player_cause`]; the landing sounds (`PowderSnowBlock.fallOn`, `HoneyBlock.fallOn`)
/// play to the players around the feet, the damage-only honey sound when that call hurt, and the honey slide packet
/// (`HoneyBlock`) is broadcast to the trackers. Split out of [`tick_fall`] so the landing and a vehicle's
/// `propagateFallToPassengers` (`Entity`) share one path.
pub fn hurt_player_from_fall(server: &mut ServerState, eid: i32, fall: f64, land_on: mc_data::block::BlockState) {
    use mc_rules::fall::LandingEvent;
    let sneaking = server.players().players.get(&eid).is_some_and(|p| p.input_shift);
    let mut damaged = false;
    for event in mc_rules::fall::landing_events(land_on, fall, sneaking) {
        match event {
            LandingEvent::CauseFallDamage { distance, modifier, source } => {
                damaged = hurt_player_cause(server, eid, distance, modifier, source);
            }
            LandingEvent::Sound(sound) => play_player_landing_sound(server, eid, sound, 1.0, 1.0),
            LandingEvent::SoundIfDamaged(sound) if damaged => play_player_landing_sound(server, eid, sound, 0.5, 0.75),
            LandingEvent::SoundIfDamaged(_) => {}
            LandingEvent::EntityEvent(id) => server.broadcast_entity_event(eid, id),
        }
    }
}

/// `Entity.playSound(sound, volume, pitch)` for a player: the sound at its feet on the `PLAYERS` source. `big`/`small` are
/// the player's own fall sounds (`Player.getFallSounds`, `Player`).
pub(super) fn play_player_landing_sound(server: &mut ServerState, eid: i32, sound: &str, volume: f32, pitch: f32) {
    let name = match sound {
        "big" => "minecraft:entity.player.big_fall",
        "small" => "minecraft:entity.player.small_fall",
        other => other,
    };
    let Some(pos) = server.players().players.get(&eid).map(|p| p.pos) else { return };
    let source = server.entity_sound_source(eid);
    server.broadcast_actor_sound(server.player_level(eid), name, pos, source, volume, pitch, Some(eid));
}

/// `LivingEntity.causeFallDamage(distance, damageModifier, source)` for a player (`LivingEntity`): the
/// impulse clamp of a mace smash or wind charge, `calculateFallDamage` with the player's `safe_fall_distance` and
/// `fall_damage_multiplier`, then the `hurt`. Armour, Feather Falling and the `fall_damage` gamerule are applied by
/// `hurt_player`. Returns whether the fall hurt (`calculateFallDamage` gave damage), which the honey damage sound reads.
pub fn hurt_player_cause(server: &mut ServerState, eid: i32, distance: f64, modifier: f32, source: &'static str) -> bool {
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::FALL_DAMAGE) {
        return false;
    }
    let (safe, mult, pos) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
        (p.attributes.value("safe_fall_distance"), p.attributes.value("fall_damage_multiplier"), p.pos)
    };
    // While an impulse context is set (a mace smash, `MaceItem`) the fall is measured from its impact point.
    let (impulse, grace) = server.players().players.get(&eid).map(|p| (p.impulse_impact, p.impulse_grace)).unwrap_or((None, 0));
    let (damage, impulse_cleared) =
        mc_rules::fall::cause_fall_damage(distance, pos.y, impulse.map(|v| v.y), modifier, safe, mult, false);
    // `resetCurrentImpulseContext` on a landing above the impact point or on damage;
    // `tryResetCurrentImpulseContext` otherwise, which clears only once the grace ran out.
    if impulse.is_some() && (impulse_cleared || grace == 0 || damage > 0) {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.impulse_impact = None;
            p.impulse_grace = 0;
        }
    }
    if damage > 0 {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.last_hurt_fall_distance = distance;
        }
        hurt_player(server, eid, mk_simple_source(source), damage as f32, None);
    }
    damage > 0
}

pub(super) fn block_pos_of(v: Vec3) -> mc_data::math::BlockPos {
    beichen_state::entity_util::block_pos_of(v)
}

pub(super) fn max_health_of(server: &mut ServerState, eid: i32) -> f32 {
    server
        .players_mut().players
        .get_mut(&eid)
        .map(|p| p.attributes.value("max_health") as f32)
        .unwrap_or(20.0)
}

/// Bare damage source of one type, no attacker (`DamageSources` factory
/// subset — e.g. `damageSources().fall()`, `.starve()`, `.genericKill()`).
pub fn mk_simple_source(name: &str) -> DamageSource<'static> {
    DamageSource {
        ty: damage::damage_type(name)
            .or_else(|| damage::damage_type("minecraft:generic"))
            .unwrap(),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    }
}

/// `mk_simple_source` that fails instead of falling back to generic —
/// for `/damage`, where an unknown type must error (`DamageCommand`
/// validates the type argument). `DamageType` owns its data, so any
/// `&str` works (no actual leaking despite the name — it mirrors the
/// vanilla "resolve-or-throw" shape).
pub fn mk_simple_source_leaked(name: &str) -> Option<DamageSource<'static>> {
    let ty = damage::damage_type(name)?;
    Some(DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    })
}
/// `Player.giveExperiencePoints` (`Player`) for any sign of `amount`: `increaseScore` writes the synced
/// score first, then the level bar ([`mc_rules::experience::ExperienceBar::give_points`]). Each level it gains
/// runs the level-up sound gate at the level it reached ([`note_level_up`]).
pub fn give_experience_points(p: &mut beichen_player::Player, amount: i32) {
    p.score = p.score.wrapping_add(amount);
    p.meta_dirty = true;
    p.meta_queue.push(EntityDataItem::new(beichen_player::meta::SCORE, EntityDataValue::Int(p.score)));
    let mut bar = mc_rules::experience::ExperienceBar { level: p.xp_level, progress: p.xp_progress, total: p.xp_total };
    let levels_after = bar.give_points(amount);
    p.xp_level = bar.level;
    p.xp_progress = bar.progress;
    p.xp_total = bar.total;
    for level in levels_after {
        note_level_up(p, level);
    }
    p.xp_dirty = true;
}

/// `Player.giveExperienceLevels` (`Player`): the level change (a level that goes negative resets the bar),
/// then the level-up sound gate for a gain.
pub fn give_experience_levels(p: &mut beichen_player::Player, amount: i32) {
    let mut bar = mc_rules::experience::ExperienceBar { level: p.xp_level, progress: p.xp_progress, total: p.xp_total };
    bar.give_levels(amount);
    p.xp_level = bar.level;
    p.xp_progress = bar.progress;
    p.xp_total = bar.total;
    if amount > 0 {
        note_level_up(p, p.xp_level);
    }
    p.xp_dirty = true;
}

/// `Player.giveExperienceLevels` (`Player`) for one gained level: when the sound is due, queue it
/// and stamp `lastLevelUpTime`. [`tick_player`] broadcasts the queued sound on the next tick, where the server is.
pub fn note_level_up(p: &mut beichen_player::Player, level: i32) {
    if let Some(volume) = level_up_sound_volume(level, p.last_level_up_tick, p.tick_count) {
        p.pending_level_up_volume = Some(volume);
        p.last_level_up_tick = p.tick_count;
    }
}

/// The `entity.player.levelup` volume for a level gain to `level`, or `None` when no sound plays. Vanilla plays it
/// when `level % 5 == 0` and `lastLevelUpTime < tickCount - 100` (`Player`), at `vol * 0.75` with
/// `vol = level > 30 ? 1.0 : level / 30.0`, pitch 1.0 (`Player`). `lastLevelUpTime` starts at 0, so
/// vanilla plays no sound before tick 101 (kept as is).
pub fn level_up_sound_volume(level: i32, last_level_up_tick: i32, tick_count: i32) -> Option<f32> {
    let due = level % 5 == 0 && (last_level_up_tick as f32) < tick_count as f32 - 100.0;
    due.then(|| {
        let vol = if level > 30 { 1.0 } else { level as f32 / 30.0 };
        vol * 0.75
    })
}

/// Broadcast the level-up sound that [`note_level_up`] queued, at the player's feet, on the PLAYERS source
/// (`Level.playSound(null, getX(), getY(), getZ(), PLAYER_LEVELUP, getSoundSource(), volume, 1.0)`, `Player`).
pub(super) fn flush_level_up_sound(server: &mut ServerState, player_id: i32) {
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(volume) = p.pending_level_up_volume.take() else { return };
    let (pos, level) = (p.pos, p.level);
    server.broadcast_actor_sound(level, "minecraft:entity.player.levelup", pos, SoundSource::Players, volume, 1.0, Some(player_id));
}

/// Called from `Server::tick` — run `tick_player` for every player, then bump
/// that player's `Entity.tickCount`.
///
/// Vanilla order: `ServerGamePacketListenerImpl.tickPlayer` → `ServerPlayer.doTick`
/// (food, regen, effects), then `ServerLevel.tickNonPassenger` →
/// `entity.tickCount++` (`ServerLevel`). The bump is
/// therefore after the player's doTick-side work, and it applies to dead and
/// spectator players too, since the level ticks every `ServerPlayer`.
pub fn tick_player_shim(server: &mut ServerState) {
    let ids: Vec<i32> = server.players().players.keys().copied().collect();
    for id in ids {
        tick_player(server, id);
        if let Some(p) = server.players_mut().players.get_mut(&id) {
            p.tick_count = p.tick_count.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_rules::effects::{EffectMap, EffectTickCtx, MobEffectInstance, TickAction, TickOutcome};

    fn inst(name: &str, duration: i32, amplifier: i32) -> (u16, MobEffectInstance) {
        let eff = effects::MobEffect::from_name(name).expect("known vanilla effect");
        (
            eff.id,
            MobEffectInstance::with_details(eff, duration, amplifier, false, true, true),
        )
    }

    #[test]
    fn effect_map_unchanged_tracks_mid_pass_expiry_and_multi_effect_coexistence() {
        // Speed, Strength, Regeneration, Poison — higher-index effects must
        // keep ticking alongside lower-index buffs and after one expires.
        let mut map = EffectMap::new();
        let (speed_id, speed) = inst("minecraft:speed", 100, 1);
        let (str_id, strength) = inst("minecraft:strength", 1, 0);
        let (regen_id, regen) = inst("minecraft:regeneration", 100, 0);
        let (poison_id, poison) = inst("minecraft:poison", 100, 0);
        map.insert(speed_id, speed);
        map.insert(str_id, strength);
        map.insert(regen_id, regen);
        map.insert(poison_id, poison);

        let ids: Vec<u16> = map.keys().copied().collect();
        let mut expected_ids = ids.clone();
        let mut regen_healed = false;
        let mut poison_damaged = false;

        for id in ids {
            let mut cur = map.get(&id).cloned().expect("effect present");
            let ctx = EffectTickCtx {
                entity_tick_count: 50,
                health: 10.0,
                max_health: 20.0,
                absorption: 0.0,
                inverted_heal_and_harm: false,
                is_player: true,
                has_raid_omen_position: false,
                is_spectator: false,
            };
            let (outcome, _) = cur.tick_server(&ctx);
            *map.get_mut(&id).unwrap() = cur;
            match outcome {
                TickOutcome::Applied(TickAction::Heal(_))
                | TickOutcome::AppliedAndExpire(TickAction::Heal(_)) => regen_healed = true,
                TickOutcome::Applied(TickAction::Damage { .. })
                | TickOutcome::AppliedAndExpire(TickAction::Damage { .. }) => poison_damaged = true,
                _ => {}
            }
            if matches!(outcome, TickOutcome::Expire | TickOutcome::AppliedAndExpire(_)) {
                map.remove(&id);
                expected_ids.retain(|&x| x != id);
            }
            assert!(
                effect_map_unchanged(&map, &expected_ids),
                "effect pass must not abort at effect id {id}"
            );
        }

        assert!(regen_healed, "Regeneration must heal even with Speed/Strength active");
        assert!(poison_damaged, "Poison must tick even with Speed/Strength/Regen active");
        assert!(!map.contains_key(&str_id), "Strength (duration 1) should have expired");
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn effect_map_unchanged_detects_structural_mutation() {
        let mut map = EffectMap::new();
        let (speed_id, speed) = inst("minecraft:speed", 100, 0);
        let (regen_id, regen) = inst("minecraft:regeneration", 100, 0);
        map.insert(speed_id, speed);
        map.insert(regen_id, regen);
        let expected: Vec<u16> = map.keys().copied().collect();
        assert!(effect_map_unchanged(&map, &expected));

        // Simulate a totem clearing effects and installing Regeneration + Absorption.
        map.clear();
        let (regen2_id, regen2) = inst("minecraft:regeneration", 900, 1);
        let (abs_id, abs) = inst("minecraft:absorption", 100, 1);
        map.insert(regen2_id, regen2);
        map.insert(abs_id, abs);
        assert!(!effect_map_unchanged(&map, &expected));
    }

    #[test]
    fn turtle_helmet_refresh_pins_only_its_own_instance() {
        let eff = effects::MobEffect::from_name("minecraft:water_breathing").expect("known vanilla effect");
        let turtle =
            |duration, amplifier| MobEffectInstance::with_details(eff, duration, amplifier, false, false, true);
        // No instance dry: grant once (packet path).
        assert_eq!(turtle_refresh(None), TurtleRefresh::Apply);
        // Its own decayed instance pins back to 200, so submerging after any
        // dry spell still yields the full 200 ticks of breathing.
        assert_eq!(turtle_refresh(Some(&turtle(1, 0))), TurtleRefresh::Pin);
        assert_eq!(turtle_refresh(Some(&turtle(199, 0))), TurtleRefresh::Pin);
        assert_eq!(turtle_refresh(Some(&turtle(200, 0))), TurtleRefresh::Leave);
        // Stronger / longer / infinite / differently-flagged instances are
        // never shortened, downgraded or replaced by the helmet refresh.
        assert_eq!(turtle_refresh(Some(&turtle(50, 1))), TurtleRefresh::Leave);
        let potion = MobEffectInstance::with_details(eff, 3600, 0, false, true, true);
        assert_eq!(turtle_refresh(Some(&potion)), TurtleRefresh::Leave);
        let infinite = MobEffectInstance::with_details(eff, -1, 0, false, false, true);
        assert_eq!(turtle_refresh(Some(&infinite)), TurtleRefresh::Leave);
    }

    #[test]
    fn sync_expected_effect_ids_continues_when_earlier_effect_mutates_map() {
        let mut map = EffectMap::new();
        let (speed_id, speed) = inst("minecraft:speed", 100, 0);
        let (poison_id, poison) = inst("minecraft:poison", 100, 0);
        assert!(speed_id < poison_id, "speed id should precede poison id");
        map.insert(speed_id, speed);
        map.insert(poison_id, poison);
        let mut expected: Vec<u16> = map.keys().copied().collect();

        // Earlier effect's tick action adds a new effect (Resistance).
        let (res_id, res) = inst("minecraft:resistance", 60, 0);
        map.insert(res_id, res);
        assert!(!effect_map_unchanged(&map, &expected));
        assert!(
            sync_expected_effect_ids(&map, &mut expected),
            "non-empty mutation must continue so Poison still ticks"
        );
        assert!(effect_map_unchanged(&map, &expected));

        // Clearing the map stops the pass cleanly.
        map.clear();
        assert!(!sync_expected_effect_ids(&map, &mut expected));
        assert!(expected.is_empty());
    }

    struct SingleBlockGetter {
        pos: BlockPos,
        state: mc_data::block::BlockState,
    }

    impl mc_physics::BlockGetter for SingleBlockGetter {
        fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
            if pos == self.pos {
                self.state
            } else {
                mc_data::block::BlockState::AIR
            }
        }
    }

    #[test]
    fn supporting_landing_block_detects_off_center_dripstone_tip() {
        let tip = mc_data::block::Block::from_name("minecraft:pointed_dripstone")
            .expect("pointed_dripstone")
            .default_state()
            .with_property("vertical_direction", "up")
            .expect("vertical_direction")
            .with_property("thickness", "tip")
            .expect("thickness")
            .with_property("waterlogged", "false")
            .expect("waterlogged");
        let drip_pos = BlockPos::new(1, 0, 0);
        let world = SingleBlockGetter {
            pos: drip_pos,
            state: tip,
        };
        // At (1, 0, 0), the column-offset stalagmite tip occupies world
        // x[1.42916..1.80416], z[0.29583..0.67083], top y=0.6875.
        // A player standing at x=2.05 has their center in air cell (2, 0, 0)
        // while their 0.6-wide footprint [1.75..2.35] overlaps the tip.
        let pos = Vec3::new(2.05, 0.6875, 0.48);
        assert_eq!(block_pos_of(Vec3::new(pos.x, pos.y - 0.001, pos.z)), BlockPos::new(2, 0, 0));
        assert_eq!(supporting_landing_block(&world, pos, 0, false), drip_pos);
    }
}



