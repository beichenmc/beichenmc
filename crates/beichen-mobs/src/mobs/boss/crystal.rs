//! `EndCrystal` behavior (`EndCrystal`, 26.1.2).
//!
//! Vanilla anchors:
//! - ctor + spawn state: `EndCrystal`.
//! - `tick`: `time++`, `applyEffectsFromBlocks`, `handlePortal`,
//!   the dragon-fight fire write.
//! - `hurtServer`: invulnerable/dragon-source rejection, KILLED
//!   removal, 6.0 `BLOCK` explosion unless the damage is explosive, then
//!   `onDestroyedBy` → `EnderDragonFight.onCrystalDestroyed`.
//! NOTE: `EndCrystal.tick` never calls `super.tick()`/`Entity.baseTick`, so
//! the crystal has NO fire-tick countdown and NO `checkBelowWorld` discard.

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_rules::damage::DamageSource;

use beichen_player::entity::store::EntData;
use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;

/// Spawn a crystal (`EntityType.END_CRYSTAL.create` + `setInvulnerable` +
/// `addFreshEntity`, `EndSpikeFeature`).
///
/// `pos` is the physics CENTER (`NonPlayerEntity.pos`); vanilla positions
/// are feet (`EntityType.END_CRYSTAL.sized(2.0F, 2.0F)`, `EntityType`).
pub fn spawn_crystal(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    invulnerable: bool,
    beam: Option<BlockPos>,
) -> i32 {
    // `EndCrystal`: `this.time = this.random.nextInt(100000)` — a
    // per-entity entropy draw the port does not model (client animation
    // phase only); the age starts at 0.
    let data = EntData::Crystal(Box::new(beichen_player::entity::crystal::CrystalData::new(
        beam,
        // `defineSynchedData`: `DATA_SHOW_BOTTOM` starts true
        // (`EndCrystal`); only NBT can clear it.
        true,
    )));
    // `snapTo(x, y, z, yaw, 0)` (`EndSpikeFeature`) — the port's
    // crystal model carries no spawn yaw (`spawn_crystal` callers pass none).
    let eid = crate::entities::spawn_entity(
        server,
        level,
        data,
        pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    if let Some(e) = server.entity_of_mut(eid) {
        // `endCrystal.setInvulnerable(config.isCrystalInvulnerable())`
        // (`EndSpikeFeature`).
        e.permanently_invulnerable = invulnerable;
        // `EndCrystal` also sets `blocksBuilding = true`; the port has
        // no reader for it (piston-push/`move` model).
    }
    eid
}

/// `EndCrystal.tick` (`EndCrystal`).
pub fn tick_crystal(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    // `this.time++` (`EndCrystal`).
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Crystal(crystal) = &mut e.data else { return };
        crystal.age += 1;
    }
    // `this.applyEffectsFromBlocks()` (`EndCrystal`): the only
    // inside-block effects a crystal can meet are `FIRE_IGNITE`/`LAVA_IGNITE`
    // + `hurt(inFire, 1.0)`/`lavaHurt` (`BaseFireBlock`,
    // `LavaFluid`), and `EntityType.END_CRYSTAL.fireImmune()`
    // (`EntityType`) makes every `#is_fire` source a no-op in
    // `Entity.isInvulnerableToBase` (`Entity`) — fire immunity also
    // skips the ignition (`BaseFireBlock.fireIgnite`). `handlePortal`
    //  is ticked for players only in this port. Nothing observable
    // remains, so the effects pass is skipped.

    // `EndCrystal`: with a dragon fight in the level, the block at
    // the crystal's `blockPosition()` burns while it is air.
    if server.level(level).dragon_fight.is_none() {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    // `BlockPos.containing(this.position())` — vanilla `position()` is the
    // feet.
    let pos = crate::entities::block_pos_of(e.feet_pos());
    if !server.level(level).world.block_state(pos).is_air() {
        return;
    }
    // `BaseFireBlock.getState(this.level(), pos)` (`EndCrystal`).
    let state = beichen_world::fire::state_for_position(&mut server.level_ctx(level), pos);
    // `setBlockAndUpdate` — flags 3 (`Level.setBlockAndUpdate`).
    server.set_block(level, pos, state, beichen_world::update::flags::UPDATE_ALL);
}

/// `EndCrystal.hurtServer` (`EndCrystal`).
///
/// `amount` is deliberately unused: a non-invulnerable crystal is one-hit
/// (vanilla ignores the damage value).
pub fn hurt_crystal(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    amount: f32,
    player: Option<i32>,
) -> bool {
    let _ = amount;
    let level = server.entity_level(eid);
    let (feet, removed, invulnerable) = {
        let Some(e) = server.entity_of(eid) else { return false };
        (e.feet_pos(), e.removed, e.is_invulnerable())
    };
    // `this.isInvulnerableToBase(source)` (`EndCrystal`) →
    // `Entity.isInvulnerableToBase` (`Entity`):
    // removed; `invulnerable` unless the source bypasses invulnerability or
    // is a creative player; and `#is_fire` sources (the crystal is
    // fire-immune, `EntityType`).
    let creative_player = player
        .and_then(|p| server.players().players.get(&p))
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    if removed
        || (invulnerable && !source.is("bypasses_invulnerability") && !creative_player)
        || source.is("is_fire")
    {
        return false;
    }
    // `source.getEntity() instanceof EnderDragon` (`EndCrystal`) —
    // `getEntity()` is the causing entity; `DamageSource` exposes it as the
    // entity-type query.
    let causing_is_dragon = source
        .causing
        .and_then(|q| q.entity_type_name)
        .is_some_and(|n| n == "minecraft:ender_dragon");
    if causing_is_dragon {
        return false;
    }
    // `this.remove(Entity.RemovalReason.KILLED)` (`EndCrystal`).
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    if !source.is("is_explosion") {
        // `level.explode(this, damageSource, null, this.getX(), this.getY(),
        // this.getZ(), 6.0F, false, Level.ExplosionInteraction.BLOCK)`
        // (`EndCrystal`).
        // The blast centers on the crystal's
        // feet (vanilla `getX/Y/Z` = position).
        //
        // The crystal is the blast's direct source (`this`), skipped by `hurtEntities`
        // (`ServerExplosion`). The blast's damage source is `explosion(this, source.getEntity())`
        // (`EndCrystal`): the attacking entity (`player`: the melee attacker, or the projectile's owner)
        // is the causing entity, so a player's blast honours `gamerule pvp` and team `friendlyFire`. Only a player
        // owner is threaded: the port's blast `owner` also drives mob-only rules (`mobGriefing` on vehicles), which a
        // crystal's own blast (indirect source `null`) never triggers.
        //
        // `BLOCK` → `getDestroyType(GameRules.BLOCK_EXPLOSION_DROP_DECAY)`
        // (`ServerLevel`), whose vanilla
        // default is `true`
        // (`GameRules`).
        let drop_decay = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::BLOCK_EXPLOSION_DROP_DECAY,
        );
        let interaction = mc_rules::explosion::block_interaction(
            mc_rules::explosion::ExplosionInteraction::Block,
            drop_decay,
        );
        let blast_owner = player.filter(|p| server.players().players.contains_key(p));
        crate::entities::explode_at_owned(
            server,
            level,
            feet,
            6.0,
            "minecraft:explosion",
            interaction,
            Some(eid),
            blast_owner,
            false,
        );
    }
    // `this.onDestroyedBy(level, source)` (`EndCrystal`) →
    // `EnderDragonFight.onCrystalDestroyed`.
    crate::end_fight::on_crystal_destroyed(server, eid, player);
    true
}

/// Write `DATA_BEAM_TARGET` (`EndCrystal`).
pub fn set_beam_target(server: &mut beichen_state::ServerState, eid: i32, target: Option<BlockPos>) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Crystal(crystal) = &mut e.data else { return };
    crystal.beam_target = target;
    // `getEntityData().set(DATA_BEAM_TARGET, ...)` — synched index 8
    // (`EndCrystal`, base `Entity` owns 0-7). The sync pass sends the
    // diff on the next tick (`NonPlayerEntity::full_meta` index 8 carries the
    // full state for fresh pairings).
    e.push_meta(EntityDataItem::new(
        8,
        EntityDataValue::OptionalBlockPos(target),
    ));
}

/// Write `DATA_SHOW_BOTTOM` (`EndCrystal`; synched index 9).
pub fn set_show_bottom(server: &mut beichen_state::ServerState, eid: i32, bottom: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Crystal(crystal) = &mut e.data else { return };
    crystal.show_bottom = bottom;
    e.push_meta(EntityDataItem::new(9, EntityDataValue::Boolean(bottom)));
}
