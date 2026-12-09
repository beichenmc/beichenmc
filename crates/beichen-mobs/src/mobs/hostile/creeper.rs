//! Creeper family — `creeper` (`Creeper`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (vanilla `Creeper.registerGoals`), the fuse tick
//! (`Creeper.tick`, `Creeper`), the explosion
//! (`explodeCreeper`, `Creeper`) with its lingering cloud
//! (`spawnLingeringCloud`, `Creeper`), the flint-and-steel
//! ignition (`mobInteract`, `Creeper`), lightning charging
//! (`thunderHit`, `Creeper`) and the charged-creeper head drop
//! (`killedEntity`, `Creeper`).

use mc_ai::goals::{
    FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    RandomLookAroundGoal, SwellGoal, TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_data::math::Vec3;

use beichen_player::entity::living::{MobData, MobVariant};
use crate::mobs;
use crate::entities;
use beichen_gameplay_world::WorldOps as _;
use beichen_world::LevelAccess as _;
use beichen_state::misc_state::SoundSource;

/// `Creeper.registerGoals` — `Creeper`.
///
/// The Ocelot/Cat `AvoidEntityGoal`s (goal 3) are not registered: both animal
/// types are unported, so the goal could never find a candidate (documented
/// omission; the remaining goals keep their vanilla priorities).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(1, Box::new(FloatGoal::new()));
    // `SwellGoal` — goal 2.
    goals.add_goal(2, Box::new(SwellGoal::new()));
    // `MeleeAttackGoal(this, 1.0, false)` — goal 4.
    goals.add_goal(4, Box::new(MeleeAttackGoal::new(1.0, false)));
    // `WaterAvoidingRandomStrollGoal(this, 0.8)` — goal 5.
    goals.add_goal(5, Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.8, 0.001)));
    // `LookAtPlayerGoal(this, Player.class, 8.0F)` + `RandomLookAroundGoal`
    // — goal 6.
    goals.add_goal(6, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(6, Box::new(RandomLookAroundGoal::new()));
    // `NearestAttackableTargetGoal<>(this, Player.class, true)` — target 1;
    // `HurtByTargetGoal` — target 2.
    targets.add_goal(
        1,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
    targets.add_goal(2, Box::new(HurtByTargetGoal::new(Vec::new())));
}

/// `Creeper.tick` (`Creeper`) — the fuse, run before
/// `super.tick()` so the explosion resolves before the body tick that could
/// move the creeper away.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((swell_dir, fuse, max_swell, ignited, alive)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Creeper { swell, fuse, max_swell, ignited, .. } = mob.variant else {
            return;
        };
        Some((swell, fuse, max_swell, ignited, !mob.living.dead))
    }) else {
        return;
    };
    if !alive {
        return;
    }

    // `if (this.isIgnited()) this.setSwellDir(1)` (`Creeper`).
    let swell_dir = if ignited {
        set_swell_dir(server, eid, 1);
        1
    } else {
        swell_dir
    };

    // `if (swellDir > 0 && this.swell == 0)` → `playSound(CREEPER_PRIMED);
    // this.gameEvent(GameEvent.PRIME_FUSE)` (`Creeper`).
    if swell_dir > 0 && fuse == 0 {
        let pos = server
            .entity_of(eid)
            .map(|e| e.feet_pos())
            .unwrap_or_default();
        entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.creeper.primed", pos, SoundSource::Hostile, 1.0, 0.5);
        // `Entity.gameEvent(GameEvent.PRIME_FUSE)` (`Entity`)
        // posts at the creeper's own position with itself as the source.
        server.level_ctx(server.entity_level(eid)).game_event(
            beichen_world::game_event::GameEvent::PRIME_FUSE,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
    }

    let mut fuse = fuse + swell_dir;
    if fuse < 0 {
        fuse = 0;
    }
    let explode = fuse >= max_swell;
    if explode {
        fuse = max_swell;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Creeper { fuse: f, .. } = &mut mob.variant {
                *f = fuse;
            }
        }
    }
    if explode {
        explode_creeper(server, eid);
    }
}

/// `Creeper.setSwellDir(int)` — `Creeper` (the synched
/// `DATA_SWELL_DIR`).
pub fn set_swell_dir(server: &mut beichen_state::ServerState, eid: i32, dir: i32) -> i32 {
    let Some(e) = server.entity_of_mut(eid) else {
        return dir;
    };
    let mut changed = false;
    if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
        if let MobVariant::Creeper { swell, .. } = &mut mob.variant {
            if *swell != dir {
                changed = true;
            }
            *swell = dir;
        }
    }
    // `SynchedEntityData.set` queues the diff for `sendChanges`
    // (`ServerEntity.sendChanges`); without it the client never sees the
    // swell animation (the pre-explosion expand is driven by
    // `DATA_SWELL_DIR` + `DATA_IS_IGNITED`).
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Int(dir),
            ));
        }
    }
    dir
}

/// `Creeper.explodeCreeper` (`Creeper`) + `spawnLingeringCloud`
/// .
///
/// The blast itself is the shared `ServerExplosion` port
/// (`entities::explode_at_owned`) with `Level.ExplosionInteraction.MOB`.
pub fn explode_creeper(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, pos, powered, radius, effects)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Creeper { powered, explosion_radius, .. } = mob.variant else {
            return;
        };
        // `level.explode(this, this.getX(), this.getY(), this.getZ(), …)` —
        // `getY()` is the feet position; the store keeps the physics center.
        let (_, h) = mob.dims();
        let effects: Vec<mc_rules::effects::MobEffectInstance> =
            mob.living.effects.values().cloned().collect();
        Some((
            e.level,
            Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z),
            powered,
            explosion_radius,
            effects,
        ))
    }) else {
        return;
    };
    // `this.dead = true` (`Creeper`) before `level.explode`: the creeper is no longer alive while it blasts.
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            mob.living.dead = true;
        }
    }

    // `Level.ExplosionInteraction.MOB` (`Creeper`)
    // honors both griefing and the mob drop-decay rule (`ServerLevel`).
    use beichen_world::gamerules::{get_bool, rules};
    use mc_rules::explosion::{ExplosionInteraction, block_interaction};
    let interaction = block_interaction(
        ExplosionInteraction::Mob { mob_griefing: get_bool(&server.core().gamerules, rules::MOB_GRIEFING) },
        get_bool(&server.core().gamerules, rules::MOB_EXPLOSION_DROP_DECAY),
    );
    // `float explosionMultiplier = this.isPowered() ? 2.0F : 1.0F` (`Creeper`).
    entities::explode_at_owned(
        server,
        level,
        pos,
        radius as f32 * if powered { 2.0 } else { 1.0 },
        // A living source is also the indirect source (`Explosion`);
        // with both present `DamageSources.explosion` picks `PLAYER_EXPLOSION`
        // (`DamageSources`).
        "minecraft:player_explosion",
        interaction,
        Some(eid),
        Some(eid),
        false,
    );

    // `spawnLingeringCloud` (`Creeper`) — only when the creeper
    // had active effects.
    if !effects.is_empty() {
        entities::spawn_creeper_cloud(server, level, pos, effects, eid);
    }

    // `triggerOnDeathMobEffects(level, RemovalReason.KILLED)` + `discard()`
    // (`Creeper`).
    mobs::discard_mob(server, eid);
}

/// `Creeper.mobInteract` (`Creeper`): a `#creeper_igniters`
/// stack in hand (flint and steel, fire charge) ignites the creeper, plays the
/// matching use sound and consumes one durability — or one item for the
/// non-damageable fire charge.
///
/// `Mob.interact`'s distance gate runs in the caller (`play::handle_interact`).
pub fn mob_interact(server: &mut beichen_state::ServerState, eid: i32, player: i32, hand: i32) -> bool {
    let Some(stack) = mobs::player_hand_stack(server, player, hand) else {
        return false;
    };
    if !mc_data::tags::item_contains("minecraft:creeper_igniters", stack.item.0) {
        return false;
    }
    let is_fire_charge = stack.item.name() == "minecraft:fire_charge";
    let sound = if is_fire_charge {
        "minecraft:item.firecharge.use"
    } else {
        "minecraft:item.flintandsteel.use"
    };
    // `this.random.nextFloat() * 0.4F + 0.8F` (`Creeper`) — the
    // creeper's own `Entity.random` stream.
    let pitch = server
        .entity_random(eid)
        .map(|rng| rng.next_f32() * 0.4 + 0.8)
        .unwrap_or(1.0);
    let pos = server
        .entity_of(eid)
        .map(|e| e.feet_pos())
        .unwrap_or_default();
    entities::broadcast_sound(server, server.entity_level(eid), sound, pos, SoundSource::Hostile, 1.0, pitch);
    ignite(server, eid);
    // `ItemStack.shrink(1)` / `ItemStack.hurtAndBreak(1, player, slot)`.
    if is_fire_charge {
        mobs::shrink_hand(server, player, hand, 1);
    } else {
        beichen_gameplay_world::items::hurt_hand(server, player, hand as u8, 1);
    }
    true
}

/// `Creeper.ignite()` — `Creeper`.
pub fn ignite(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Creeper { ignited, .. } = &mut mob.variant {
                *ignited = true;
            }
        }
    }
    // `DATA_IS_IGNITED` (18) diff to the client.
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::Boolean(true),
        ));
    }
}

/// `Creeper.thunderHit` (`Creeper`): the lightning bolt sets
/// `DATA_IS_POWERED`.
///
/// Called by `gameplay::lightning`'s `thunder_hit` pass for every bolt
/// strike that lands on a creeper; the powered state is also reachable
/// through `/summon … {powered:1b}` and the `powered` save field.
pub fn thunder_hit(server: &mut beichen_state::ServerState, eid: i32) {
    let mut changed = false;
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Creeper { powered, .. } = &mut mob.variant {
                if !*powered {
                    changed = true;
                }
                *powered = true;
            }
        }
    }
    // `DATA_IS_POWERED` (17) diff to the client.
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                17,
                mc_protocol::metadata::EntityDataValue::Boolean(true),
            ));
        }
    }
}

/// `Creeper.isPowered()` (`Creeper`).
pub fn is_powered(mob: &MobData) -> bool {
    matches!(mob.variant, MobVariant::Creeper { powered: true, .. })
}

/// `Creeper.doHurtTarget` (`Creeper`) — the attack reports
/// success but deals no damage: the creeper's damage is its explosion.
pub fn do_hurt_target() -> bool {
    true
}

/// `Creeper.killedEntity` (`Creeper`): a powered creeper's
/// kill rolls the `minecraft:charged_creeper/root` table (the vanilla mob
/// head drop), once per creeper (`droppedSkulls`).
pub fn killed_entity(server: &mut beichen_state::ServerState, killer: i32, victim: i32, _victim_type: &str) {
    {
        let Some(e) = server.entity_of(killer) else { return };
        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return };
        if !is_powered(mob) || mob.dropped_skulls {
            return;
        }
    }
    let Some((pos, victim_info, killer_info)) = (|| {
        let pos = server.entity_of(victim)?.feet_pos();
        let victim_info = mobs::mob_entity_info(server, victim)?;
        let killer_info = mobs::mob_entity_info(server, killer)?;
        Some((pos, victim_info, killer_info))
    })() else {
        return;
    };
    // `dropFromLootTable(level, source, false, BuiltInLootTables
    // .CHARGED_CREEPER, …)` — no `killing_blow` (the `false` argument), the
    // victim is `this_entity`, the creeper the attacker.
    let loot_level = server.entity_level(victim);
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence("minecraft:charged_creeper/root");
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(loot_level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(loot_level, sequence.as_deref());
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        this_entity: Some(&victim_info),
        attacker: Some(&killer_info),
        direct_attacker: Some(&killer_info),
        origin: Some([pos.x, pos.y, pos.z]),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let drops = tables.named_table_drops_with_enchantments(
        "minecraft:charged_creeper/root",
        &ctx,
        &enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(loot_level, stream);
    for stack in drops {
        entities::drop_item(server, victim, stack, true, 40);
    }
    if let Some(e) = server.entity_of_mut(killer) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            mob.dropped_skulls = true;
        }
    }
}
