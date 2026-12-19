//! Server half of `ConsumeEffect.apply(level, stack, user)` for a player
//! (`world/item/consume_effects/*`, `Consumable.onConsume`
//! `Consumable`). The rules layer sequences the effect list and
//! rolls the probabilities ([`mc_rules::consumables::apply_consume_effects`]);
//! this module supplies the world side of each effect.
//!
//! The user's random stream is `user.getRandom()` — the player's own
//! `Entity.random` (`Entity`), i.e. `Player.random` here — so the
//! probability roll and the blink draws never touch the shared game stream.

use mc_data::math::{BlockPos, Vec3};
use mc_rules::consumables::{ConsumeTarget, TELEPORT_RANDOMLY_ATTEMPTS};
use mc_rules::effects::MobEffectInstance;


use crate::health;
use beichen_state::misc_state::SoundSource;
use beichen_state::ServerState;
use crate::host::CombatOps as _;

/// `SoundSource.PLAYERS` ordinal (`entities.rs` SoundSource table).
pub const SOUND_SOURCE_PLAYERS: SoundSource = SoundSource::Players;

/// `minecraft:item.chorus_fruit.teleport` — `SoundEvents.CHORUS_FRUIT_TELEPORT`.
pub const CHORUS_FRUIT_TELEPORT: &str = "minecraft:item.chorus_fruit.teleport";

/// `EntityEvent` 46 — `level.broadcastEntityEvent(this, (byte)46)`
/// (`LivingEntity`, the `showParticles` arm).
const TELEPORT_PARTICLES_EVENT: u8 = 46;

/// `ConsumeTarget` over one player.
pub struct PlayerConsumer<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub eid: i32,
}

impl PlayerConsumer<'_> {
    /// Run `f` with the player's own random stream (`user.getRandom()`) and
    /// write the advanced state back (`with_entity_random`).
    fn with_random<R>(&mut self, f: impl FnOnce(&mut mc_random::GameRng) -> R) -> R {
        crate::host::with_entity_random(self.server, self.eid, |_, rng| f(rng))
    }
}

impl ConsumeTarget for PlayerConsumer<'_> {
    fn next_float(&mut self) -> f32 {
        self.with_random(|rng| rand::Rng::random::<f32>(rng))
    }

    fn add_effect(&mut self, effect: MobEffectInstance) -> bool {
        health::apply_effect(self.server, self.eid, effect)
    }

    fn remove_effect(&mut self, effect_id: u16) -> bool {
        health::remove_effect(self.server, self.eid, effect_id)
    }

    fn remove_all_effects(&mut self) -> bool {
        health::clear_effects(self.server, self.eid)
    }

    fn teleport_randomly(&mut self, diameter: f32, directional_particles: bool) -> bool {
        teleport_randomly(self.server, self.eid, diameter, directional_particles)
    }

    fn play_sound(&mut self, sound: &str) -> bool {
        // `level.playSound(null, user.blockPosition(), sound, user.getSoundSource(),
        // 1.0F, 1.0F)` — `Player.getSoundSource()` is PLAYERS (`Player`),
        // and the BlockPos overload centres on the block (`Level.playSound`).
        let Some(p) = self.server.players().players.get(&self.eid) else { return false };
        let center = block_center(p.pos);
        self.server.broadcast_actor_sound(p.level, sound, center, SOUND_SOURCE_PLAYERS, 1.0, 1.0, Some(self.eid));
        true
    }
}

/// `Vec3.atCenterOf(BlockPos.containing(pos))` — the cell centre `Level.playSound`
/// uses for a `BlockPos` (`user.blockPosition()` is the floored position).
pub fn block_center(pos: Vec3) -> Vec3 {
    let b = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    Vec3::new(b.x as f64 + 0.5, b.y as f64 + 0.5, b.z as f64 + 0.5)
}

/// `TeleportRandomlyConsumeEffect.apply` (`TeleportRandomlyConsumeEffect`) for a
/// player: up to 16 candidates, each dismounting first, each landed by
/// `LivingEntity.randomTeleport(xx, yy, zz, true, CONSUMABLE_DOES_NOT_TELEPORT_TO)`. On success
/// the teleport game event, the `item.chorus_fruit.teleport` sound at the new spot
/// (`SoundSource.PLAYERS`), the `directionalParticles` level event 2017, `resetFallDistance` and
/// `resetCurrentImpulseContext` follow. Returns whether the player blinked.
pub fn teleport_randomly(server: &mut ServerState, eid: i32, diameter: f32, directional_particles: bool) -> bool {
    let lvl = server.player_level(eid);
    let (old, y_rot, x_rot) = match server.players().players.get(&eid) {
        Some(p) => (p.pos, p.y_rot, p.x_rot),
        None => return false,
    };
    let min_y = server.level(lvl).spec.min_y as f64;
    let logical_height = server.level(lvl).spec.logical_height as f64;
    for _ in 0..TELEPORT_RANDOMLY_ATTEMPTS {
        let target = crate::host::with_entity_random(server, eid, |_, rng| {
            mc_rules::consumables::teleport_randomly_attempt(rng, old, diameter, min_y, logical_height)
        });
        // `if (user.isPassenger()) user.stopRiding();`.
        if server.players().players.get(&eid).is_some_and(|p| p.vehicle.is_some()) {
            server.passenger_op(beichen_state::hooks::PassengerOp::Dismount { entity: eid });
        }
        // Duel-dome containment (`DuelManager.onDuelTeleport`, a PlayerTeleportEvent
        // hook with no vanilla counterpart): a denied blink ends the effect.
        if server.listens(beichen_state::hooks::EventKind::TeleportAllowed) {
            let mut g = server.take_game_slot();
            let allow = g.as_mut().map(|g| g.on_teleport_allowed(server.as_host_ops_mut(), eid, target)).unwrap_or(true);
            if !allow {
                if server.listens(beichen_state::hooks::EventKind::TeleportDenied) {
                    if let Some(g) = g.as_mut() {
                        g.on_teleport_denied(server.as_host_ops_mut(), eid);
                    }
                }
                let _ = server.swap_game_slot(g);
                return false;
            }
            let _ = server.swap_game_slot(g);
        }
        if random_teleport_player(server, eid, lvl, target, y_rot, x_rot) {
            // `level.gameEvent(GameEvent.TELEPORT, oldPos,...)`.
            server.emit_game_event(lvl, 
                beichen_world::game_event::GameEvent::TELEPORT,
                old,
                beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
            );
            // `level.playSound(null, user.getX(), …, CHORUS_FRUIT_TELEPORT, PLAYERS)`
            //  — at the entity's exact position, volume and pitch 1.
            let now = server.players().players.get(&eid).map(|p| p.pos).unwrap_or(old);
            server.broadcast_actor_sound(lvl, CHORUS_FRUIT_TELEPORT, now, SOUND_SOURCE_PLAYERS, 1.0, 1.0, Some(eid));
            // `if (directionalParticles) level.levelEvent(2017, origin,
            // BlockUtil.clampedPackDifferenceInPosition(origin, target, 127, 127, 127))`
            // (`TeleportRandomlyConsumeEffect`).
            if directional_particles {
                let origin = BlockPos::new(old.x.floor() as i32, old.y.floor() as i32, old.z.floor() as i32);
                let target_pos = BlockPos::new(now.x.floor() as i32, now.y.floor() as i32, now.z.floor() as i32);
                let packed = beichen_state::entity_util::clamped_pack_difference_in_position(origin, target_pos, 127);
                crate::host::with_acting(server, eid, |server| server.broadcast_level_event_at(lvl, 2017, origin, packed));
            }
            // `user.resetFallDistance()`.
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.fall_distance = 0.0;
                p.last_fall_distance = 0.0;
            }
            // `user.resetCurrentImpulseContext()`.
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                p.impulse_impact = None;
                p.impulse_grace = 0;
            }
            return true;
        }
    }
    false
}

/// `LivingEntity.randomTeleport(xx, yy, zz, showParticles = true, CONSUMABLE_DOES_NOT_TELEPORT_TO)`
/// for a player (`LivingEntity`, 26.3): the shared landing search
/// ([`crate::gameplay::mobs::random_teleport_landing`]) on the player's pose box, then the move and
/// the particle event. `Player.canRandomlyTeleportTo` is the base `true`.
/// `BlockTags.CONSUMABLE_DOES_NOT_TELEPORT_TO` is a constant with no 26.3 data file, so the
/// avoidance check is empty, as it is in vanilla.
fn random_teleport_player(server: &mut ServerState, eid: i32, lvl: beichen_state::level::LevelId, target: Vec3, y_rot: f32, x_rot: f32) -> bool {
    let pose = server.players().players.get(&eid).map(|p| p.pose).unwrap_or(0);
    // `EntityDimensions.makeBoundingBox` for the current pose, at the origin: width and height.
    let dims = beichen_player::movement::player_box(pose, Vec3::default());
    let (width, height) = (dims.max_x - dims.min_x, dims.max_y - dims.min_y);
    let Some(landing) = server.random_teleport_landing(
        lvl,
        target.x,
        target.y,
        target.z,
        width,
        height,
        Some("minecraft:consumable_does_not_teleport_to"),
    ) else {
        return false;
    };
    server.teleport_player(eid, lvl, landing, y_rot, x_rot);
    // `if (showParticles) level.broadcastEntityEvent(this, (byte)46)`.
    server.broadcast_entity_event(eid, TELEPORT_PARTICLES_EVENT);
    true
}

// ---------------------------------------------------------------------------
// The held-use cadence (`ItemStack.onUseTick`, `LivingEntity.updateUsingItem`)
// and the finish sounds (`FoodProperties.onConsume`, `Consumable.onConsume`)
// ---------------------------------------------------------------------------

/// `Consumable.onConsume`'s completion particle count (`Consumable`:
/// `emitParticlesAndSounds(random, user, stack, 16)`).
pub const COMPLETION_PARTICLE_COUNT: i32 = 16;
/// `ItemStack.onUseTick`'s per-eligible-tick count
/// (`ItemStack`: `emitParticlesAndSounds(…, 5)`).
pub const USE_TICK_PARTICLE_COUNT: i32 = 5;

/// `SoundSource.NEUTRAL` ordinal (`Entities` table: MASTER 0, MUSIC 1,
/// RECORDS 2, WEATHER 3, BLOCKS 4, HOSTILE 5, NEUTRAL 6).
const SOUND_SOURCE_NEUTRAL: SoundSource = SoundSource::Neutral;

/// `LivingEntity.spawnItemParticles` (`LivingEntity`). Vanilla draws each particle's velocity and
/// offset from the user's `Entity.random`, then calls `level().addParticle(...)`. On the server that is
/// `Level.addParticle`'s empty body (`Level`), and `ServerLevel` does not override it, so no packet is
/// sent: each client simulates the eating and breaking particles itself from the user's item-use state. The draws
/// stay, so the random stream advances exactly as vanilla's does.
pub fn spawn_item_particles(server: &mut ServerState, eid: i32, stack: &mc_protocol::item::ItemStack, count: i32) {
    if stack.is_empty() || count <= 0 {
        return;
    }
    crate::host::with_entity_random(server, eid, |_, rng| {
        for _ in 0..count {
            // Four draws per particle, in `spawnItemParticles`' order: velocity x and y, offset y, offset x.
            for _ in 0..4 {
                let _ = rand::Rng::random::<f32>(rng);
            }
        }
    });
}

/// `Consumable.emitParticlesAndSounds` (`Consumable`): the item's
/// `has_consume_particles` spawns `count` item particles, and the consume sound
/// plays at `(eatBoolean ? 0.5 : 1.0, triangle(1.0, 0.2))` for EAT or
/// `(0.5, randomBetween(0.9, 1.0))` for DRINK, both from the user's own random
/// stream.
pub fn emit_particles_and_sounds(
    server: &mut ServerState,
    eid: i32,
    stack: &mc_protocol::item::ItemStack,
    consumable: &mc_rules::consumables::Consumable,
    count: i32,
) {
    if consumable.has_consume_particles {
        spawn_item_particles(server, eid, stack, count);
    }
    let (volume, pitch) = crate::host::with_entity_random(server, eid, |_, rng| {
        mc_rules::consumables::consume_sound_params(rng, consumable)
    });
    let pos = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
    // `user.playSound(consumeSound, volume, pitch)` — `Player.getSoundSource()` is PLAYERS (`Player`), and
    // `Player.playSound` passes the player itself as the excluded source (`Player`), so the eater does not
    // hear this sound. The food sounds below are `level.playSound(null, …)` and do reach the eater.
    beichen_state::replay::actions::bite(
        server, eid, &consumable.sound, volume, pitch,
        if consumable.has_consume_particles { count } else { 0 },
    );
    server.broadcast_sound_except(server.player_level(eid), eid, &consumable.sound, pos, SOUND_SOURCE_PLAYERS, volume, pitch);
}

/// `ItemStack.onUseTick`'s consumable arm (`ItemStack`) — run
/// before the countdown decrement, with the pre-decrement remaining ticks.
/// `Consumable.shouldEmitParticlesAndSounds` gates it (`Consumable`).
pub fn use_tick(server: &mut ServerState, eid: i32, remaining: i32, stack: &mc_protocol::item::ItemStack) {
    let item = beichen_state::entity_util::consumables_parse(stack);
    let Some(consumable) = item.consumable else { return };
    if !mc_rules::consumables::should_emit_particles_and_sounds(&consumable, remaining) {
        return;
    }
    emit_particles_and_sounds(server, eid, stack, &consumable, USE_TICK_PARTICLE_COUNT);
}

/// The two `FoodProperties.onConsume` sounds (`FoodProperties`):
/// the consumable's own sound at NEUTRAL / volume 1.0 / `triangle(1.0, 0.4)`,
/// then the player-only burp at PLAYERS / 0.5 / `randomBetween(0.9, 1.0)`.
/// Runs only for a food component (the listener's `FoodProperties` gate).
pub fn food_consume_sounds(
    server: &mut ServerState,
    eid: i32,
    consumable: &mc_rules::consumables::Consumable,
) {
    let (eat_pitch, burp_pitch) = crate::host::with_entity_random(server, eid, |_, rng| {
        // `random.triangle(1.0F, 0.4F)` = `1.0 + 0.4 * (a - b)` (`RandomSource`).
        let eat = 1.0 + 0.4 * (rand::Rng::random::<f32>(rng) - rand::Rng::random::<f32>(rng));
        let burp = rand::Rng::random_range(rng, 0.9f32..1.0);
        (eat, burp)
    });
    let pos = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
    let level = server.player_level(eid);
    server.broadcast_actor_sound(level, &consumable.sound, pos, SOUND_SOURCE_NEUTRAL, 1.0, eat_pitch, Some(eid));
    let burp_delay = server.level_knobs(level).purpur.player_burp_delay;
    if burp_delay > 0 {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.burp_delay_ticks = burp_delay;
            p.burp_pitch = burp_pitch;
        }
    } else {
        server.broadcast_actor_sound(level, "minecraft:entity.player.burp", pos, SOUND_SOURCE_PLAYERS, 0.5, burp_pitch, Some(eid));
    }
}
