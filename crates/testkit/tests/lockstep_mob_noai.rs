//! Living-entity `travel` gate: a `NoAI` mob on the SERVER never travels.
//!
//! `LivingEntity.aiStep` calls `travel` only through
//! `if (this.getControllingPassenger() instanceof Player controller &&
//! this.isAlive()) { travelRidden(...) } else if (this.canSimulateMovement() &&
//! this.isEffectiveAi()) { this.travel(input); }`
//! (`LivingEntity`), and `Mob` narrows the predicate:
//! `public boolean isEffectiveAi() { return super.isEffectiveAi() &&
//! !this.isNoAi(); }` (`Mob`). `LivingEntity.isEffectiveAi` is
//! `!this.level().isClientSide`-style `!isNoAi()` only on the client, so on a
//! dedicated server a `{NoAI:1b}` mob does not call `travel` at all: gravity,
//! drag and collision never run on it, and its Motion stays at whatever the
//! summon gave it.
//!
//! Oracle fixture (`tools/lockstep`, scenario `mob_fall_noai`, dedicated
//! oracle): `summon minecraft:zombie 0.5 221.0 0.5 {Tags:["ls"],NoAI:1b}`
//! followed by `tick step 1..5` keeps `Pos [0.5d, 221.0d, 0.5d]` and
//! `Motion [0.0d, 0.0d, 0.0d]` on every tick. The same body WITHOUT
//! `NoAI` falls (`Motion.y -0.0784000015258789` on tick 1). The port fell for
//! both before this fix, i.e. it ran `travel` on a `NoAI` mob.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "NoAiT";

/// The live eid of the zombie carrying `tag`, or `None` when it is gone.
///
/// Resolved by TAG, not by "the first zombie in the store". The test world is
/// a real 26.2 save (`run/worlds/oracle-copy`) whose chunks around spawn
/// already hold stored mobs, and one of those is a zombie 232 blocks from the
/// player — beyond `MobCategory.MONSTER.getDespawnDistance()` (128), so
/// `Mob.checkDespawn` (`Mob`) discards it the moment the despawn
/// pass sees a player. Under parallel load that stored chunk's entity read
/// lands on the summon's tick, the far zombie joins the store, and a
/// first-match lookup returned ITS eid — which is then discarded exactly as
/// vanilla does. That was this test's `zombie alive` flake, not an entity-id
/// change: the summoned mob keeps both its eid and its uuid (verified over 80
/// concurrent boots).
fn tagged_zombie(srv: &TestServer, tag: &str) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| {
            !e.removed
                && matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:zombie")
                && e.tags.iter().any(|t| t == tag)
        })
        .map(|e| e.eid)
}

/// Summon a zombie with the given NBT extras, tick the server `ticks` times
/// and return `(pos, vel)` of THAT zombie.
fn fall(nbt: &str, ticks: u32) -> (Vec3, Vec3) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A player keeps the platform chunk inside the simulation distance — the
    // entity-tick gate (`DistanceManager`, `crates/beichen-world/src/tickets.rs`)
    // is what makes the mob tick at all.
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    // A tag no other mob in the save carries, so the lookup can only ever
    // resolve the mob this test summoned.
    let tag = format!("ls_noai_{}", if nbt.contains("NoAI:1b") { "on" } else { "off" });
    let out = srv.cmd(&format!(
        "summon minecraft:zombie 0.5 221.0 0.5 {{Tags:[\"{tag}\"],{nbt}}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = tagged_zombie(&srv, &tag)
        .unwrap_or_else(|| panic!("the summoned zombie is not in the store: {out}"));
    srv.tick_n(ticks);
    let e = srv
        .server
        .entity_of(eid)
        .unwrap_or_else(|| panic!("zombie alive: eid {eid} (tag {tag}) gone after {ticks} ticks"));
    (e.pos, e.vel)
}

/// `NoAI:1b` — `Mob.isEffectiveAi()` is false, so `aiStep` skips `travel`
/// (`LivingEntity`, `Mob`): the zombie hangs in the
/// air with zero delta movement, tick after tick.
///
/// The absolute position is not asserted: the summon's spawn settle (the
/// `EntityType.create` + `moveTo` box placement) is vanilla's own step and not
/// what this test is about. What is asserted is that `travel` never runs —
/// the position and the delta movement are identical at tick 1 and tick 5,
/// which is impossible for any body that took gravity even once and would
/// have started a fall.
#[test]
fn a_no_ai_mob_never_travels() {
    let (early_pos, early_vel) = fall("NoAI:1b", 1);
    let (pos, vel) = fall("NoAI:1b", 5);
    assert_eq!(
        (pos.x, pos.y, pos.z),
        (early_pos.x, early_pos.y, early_pos.z),
        "a NoAI mob does not move: travel is gated on isEffectiveAi"
    );
    assert_eq!(
        (vel.x, vel.y, vel.z),
        (early_vel.x, early_vel.y, early_vel.z),
        "and gravity never reaches its delta movement"
    );
    assert_eq!(
        (vel.x, vel.y, vel.z),
        (0.0, 0.0, 0.0),
        "a NoAI mob never acquires a delta movement at all"
    );
}

/// Control: the same body with AI enabled falls, so the assertion above is
/// about the `NoAI` gate and not about the fixture.
#[test]
fn an_ai_mob_falls_from_the_same_height() {
    let (_, vel) = fall("NoAI:0b", 1);
    // Vanilla, tick 1: `Motion [0.0d, -0.0784000015258789d, 0.0d]`
    // (the lockstep scenario `mob_fall` oracle string).
    assert!(
        (vel.y - -0.0784000015258789).abs() < 1e-12,
        "an AI mob takes gravity on tick 1, got {}",
        vel.y
    );
}

/// A just-summoned mob keeps its eid and uuid when its chunk's stored entity
/// payload lands afterwards — the `PersistentEntitySectionManager` merge rule.
///
/// `processPendingLoads` instantiates a chunk's stored entities through
/// `addEntityUuid`, which REFUSES a UUID the store already knows
/// (`PersistentEntitySectionManager`): vanilla never replaces a
/// live entity with a loaded copy, it drops the copy. So a player can never
/// watch a summoned mob vanish and come back under a new id because an entity
/// read landed. If the port cleared the chunk's live entities before
/// instantiating, exactly that would happen — the flake dsflash-StructSpawns
/// read as "re-added under NEW entity ids (6 -> 11 with one zombie alive)".
///
/// The test feeds the summoned mob's OWN serialized compound back through the
/// landing path: the strongest form of the duplicate, since the payload and
/// the live entry carry the same UUID.
#[test]
fn a_landing_entity_payload_keeps_the_live_summons_identity() {
    use beichen_player::entity::store::EntData;
    use beichen_world::state::EntityChunkState;
    use mc_data::math::ChunkPos;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("time set 18000");
    let tag = "ls_landing";
    let out = srv.cmd(&format!(
        "summon minecraft:zombie 0.5 221.0 0.5 {{Tags:[\"{tag}\"],NoAI:1b}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = tagged_zombie(&srv, tag).expect("the summoned zombie is in the store");
    let uuid = srv.server.entity_of(eid).expect("zombie").uuid;
    srv.tick_n(1);

    // The summoned mob's own stored form — the duplicate the merge must refuse.
    let payload = vec![beichen_player::entity::nbt::entity_to_nbt(
        srv.server.entity_of(eid).expect("zombie"),
    )];
    let pos = ChunkPos::new(0, 0);
    srv.server
        .overworld_mut()
        .world
        .entity_chunks
        .insert(pos, EntityChunkState::Loaded(payload.clone()));
    let landed = srv
        .server
        .overworld_mut()
        .world
        .take_entities(pos)
        .unwrap_or_default();
    assert_eq!(landed.len(), 1, "the payload reached the landing call");
    let added = srv.server.instantiate_entity_chunk(
        beichen_server::level::LevelId::OVERWORLD,
        pos,
        landed,
    );
    assert_eq!(
        added, 0,
        "the duplicate UUID is refused, not re-instantiated (addEntityUuid)"
    );

    // The live incarnation is untouched.
    let after = srv.server.entity_of(eid).unwrap_or_else(|| {
        panic!("the summoned zombie (eid {eid}, uuid {uuid}) is gone after the payload landed")
    });
    assert_eq!(after.uuid, uuid, "the summoned zombie kept its uuid");
    let still = tagged_zombie(&srv, tag).expect("the summoned zombie is still tagged");
    assert_eq!(still, eid, "the summoned zombie kept its eid");
    let near: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:zombie")
                && {
                    let (dx, dz) = (e.pos.x - 0.5, e.pos.z - 0.5);
                    dx * dx + dz * dz < 64.0 && (e.pos.y - 221.0).abs() < 8.0
                }
        })
        .map(|e| e.eid)
        .collect();
    assert_eq!(near, vec![eid], "exactly the summoned zombie stands there");
}
