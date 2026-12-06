//! Sulfur cube (B4 C2) — `SulfurCube`.
//!
//! Coverage: spawn size (adult 2 / baby 1, `SulfurCube.setSpawnSize`
//! `SulfurCube`), split-on-death (`AbstractCubeMob.remove`
//! `AbstractCubeMob` + `SulfurCube.getSplitCount`
//! `SulfurCube`: size 2 splits into 2 babies of size 1, size 1
//! never splits), bucket capture/release (`Bucketable.bucketMobPickup` +
//! `SulfurCubeContent`), shearing (`Shearable`, `SulfurCube`)
//! and the `sulfur_cube_hot` contact damage (the `hot` archetype).

use beichen_player::entity::living::{MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::DataComponent;
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "SfCubeT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn cubes(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:sulfur_cube" && !e.removed)
        .map(|e| e.eid)
        .collect()
}

fn mob_state(srv: &TestServer, eid: i32) -> (i32, i64, bool) {
    match &srv.server.entity_of(eid).expect("cube").data {
        EntData::Mob(m) => {
            let (size, from_bucket) = match &m.variant {
                MobVariant::SulfurCube { size, from_bucket, .. } => (*size, *from_bucket),
                _ => panic!("not a sulfur cube"),
            };
            (size, m.age as i64, from_bucket)
        }
        _ => panic!("cube is not a mob"),
    }
}

fn body_item(srv: &TestServer, eid: i32) -> &'static str {
    match &srv.server.entity_of(eid).expect("cube").data {
        EntData::Mob(m) => m.living.equipment[SLOT_BODY].item.name(),
        _ => panic!("cube is not a mob"),
    }
}

fn held(srv: &TestServer) -> Option<String> {
    srv.player(N)
        .inventory
        .main_hand()
        .0
        .as_ref()
        .map(|s| s.item.name().to_string())
}

/// The values of metadata `index` in every `set_entity_data` this client got
/// for `eid`.
fn received(c: &FakeClient, eid: i32, index: u8) -> Vec<EntityDataValue> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .collect()
}

fn item_entities(srv: &TestServer) -> Vec<&'static str> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:item" && !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name()),
            _ => None,
        })
        .collect()
}

/// A bare `/summon` runs `finalizeSpawn` (`SummonCommand`; an
/// NBT argument suppresses it) — `SulfurCube.setSpawnSize` sets
/// size 2 for the default adult. A runtime size write lands on the vanilla
/// metadata index (`ID_SIZE` 18 INT + the baby flip at 16).
#[test]
fn summon_spawns_adult_size_two_with_vanilla_metadata() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 0.5");
    assert!(out.contains("Summoned"), "summon: {out}");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);

    let (size, age, from_bucket) = mob_state(&srv, cube);
    assert_eq!(size, 2, "`SulfurCube.setSpawnSize` adult size 2");
    assert!(age >= 0, "adult (age >= 0)");
    assert!(!from_bucket, "not from a bucket");
    match &srv.server.entity_of(cube).expect("cube").data {
        EntData::Mob(m) => {
            assert_eq!(
                m.living.attributes.value_now("max_health"),
                8.0,
                "`setcubeMobHealth`: 4 * size"
            );
        }
        _ => unreachable!(),
    }

    // A runtime resize writes `ID_SIZE` at index 18 (INT) and the size-1
    // baby flip at index 16 (BOOLEAN) — the vanilla indices of
    // `AbstractCubeMob.ID_SIZE` (`AbstractCubeMob`) and
    // `AgeableMob.DATA_BABY_ID`.
    beichen_server::gameplay::mobs::sulfur_cube::set_size(&mut srv.server, cube, 1);
    c.sync(&mut srv, 4);
    let (size, age, _) = mob_state(&srv, cube);
    assert_eq!(size, 1, "resized");
    assert!(age < 0, "`SulfurCube.setSize(1)` flips the baby flag");
    assert!(received(&c, cube, 18).contains(&EntityDataValue::Int(1)), "ID_SIZE at index 18");
    assert!(
        received(&c, cube, 16).contains(&EntityDataValue::Boolean(true)),
        "baby flag at index 16"
    );
}

/// `/summon` with an NBT baby (`Age:-24000`) keeps the baby and sizes it 1
/// (`SulfurCube.setSpawnSize`'s `isBaby()` branch).
#[test]
fn summon_nbt_baby_is_size_one() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 0.5 {Age:-24000}");
    assert!(out.contains("Summoned"), "summon: {out}");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);

    let (size, age, _) = mob_state(&srv, cube);
    assert_eq!(size, 1, "baby size 1");
    assert!(age < 0, "baby (age < 0)");
}

/// A size-2 cube killed with `isDeadOrDying` splits into `getSplitCount()` = 2
/// children of `size / 2` = 1, each `setUpSplitCube`-ed baby
/// (`AbstractCubeMob`, `SulfurCube`).
#[test]
fn size_two_cube_splits_into_two_babies() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 0.5");
    let cube = cubes(&srv)[0];
    assert_eq!(mob_state(&srv, cube).0, 2, "parent size 2");
    c.sync(&mut srv, 2);

    srv.cmd("kill @e[type=minecraft:sulfur_cube]");
    srv.tick_n(45);

    let kids = cubes(&srv);
    assert_eq!(kids.len(), 2, "SPLIT_COUNT = 2 children");
    for kid in &kids {
        let (size, age, _) = mob_state(&srv, *kid);
        assert_eq!(size, 1, "child size = size / 2 = 1");
        assert!(age < 0, "setUpSplitCube sets the child baby");
    }
}

/// A size-1 cube never splits (`AbstractCubeMob.remove`'s `size > 1` guard).
#[test]
fn size_one_cube_does_not_split() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 0.5 {Age:-24000}");
    assert_eq!(cubes(&srv).len(), 1, "baby cube summoned");
    assert_eq!(mob_state(&srv, cubes(&srv)[0]).0, 1, "size 1");
    c.sync(&mut srv, 2);

    srv.cmd("kill @e[type=minecraft:sulfur_cube]");
    srv.tick_n(45);

    assert!(cubes(&srv).is_empty(), "size 1 does not split");
}

/// Swallow a magma block, then bucket the cube with an empty bucket
/// (`SulfurCube.canBePickedUpWithBucket` `SulfurCube`): the
/// result is `sulfur_cube_bucket` carrying the `sulfur_cube_content`
/// component (`Bucketable.bucketMobPickup` + `SulfurCube.saveToBucketTag`
/// `SulfurCube`). Releasing the bucket rebuilds the cube with
/// its body item and the `from_bucket` flag
/// (`MobBucketItem.spawn`, `MobBucketItem`).
#[test]
fn bucket_capture_and_release_round_trip() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sulfur_cube 1.5 201.0 0.5");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);

    // Swallow a magma block (`SulfurCube.equipItem`).
    srv.give(N, "magma_block", 1);
    c.until(&mut srv, "magma block in inventory", 3000, |c| {
        c.inv_slot("magma_block").is_some()
    });
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);
    assert_eq!(body_item(&srv, cube), "minecraft:magma_block", "swallowed magma block");

    // Capture with an empty bucket.
    srv.give(N, "bucket", 1);
    c.until(&mut srv, "bucket in inventory", 3000, |c| c.inv_slot("bucket").is_some());
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);

    assert!(cubes(&srv).is_empty(), "cube captured");
    let bucket = held(&srv).expect("bucket in hand");
    assert_eq!(bucket, "minecraft:sulfur_cube_bucket", "sulfur_cube_bucket result");
    let stack = srv.player(N).inventory.main_hand().0.clone().expect("bucket stack");
    let content = stack
        .patch
        .get_named("sulfur_cube_content")
        .expect("sulfur_cube_content component");
    match content {
        DataComponent::SulfurCubeContent(t) => {
            assert_eq!(
                mc_data::item::Item(t.item as u16).name(),
                "minecraft:magma_block",
                "content holds the swallowed item"
            );
        }
        other => panic!("wrong component value: {other:?}"),
    }
    assert!(
        stack.patch.get_named("bucket_entity_data").is_some(),
        "BUCKET_ENTITY_DATA written"
    );

    // Release it under the player.
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 200.0, z: 0.5 });
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 6);

    let released = cubes(&srv);
    assert_eq!(released.len(), 1, "cube released");
    let (size, _, from_bucket) = mob_state(&srv, released[0]);
    assert_eq!(size, 2, "adult size preserved");
    assert!(from_bucket, "setFromBucket(true)");
    assert_eq!(body_item(&srv, released[0]), "minecraft:magma_block", "content restored");
}

/// `SulfurCube.shear` (`SulfurCube`) drops the swallowed item
/// and starts the 100-tick `pickupTimer`.
#[test]
fn shear_drops_the_swallowed_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sulfur_cube 1.5 201.0 0.5");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);

    srv.give(N, "magma_block", 1);
    c.until(&mut srv, "magma block in inventory", 3000, |c| {
        c.inv_slot("magma_block").is_some()
    });
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);
    assert_eq!(body_item(&srv, cube), "minecraft:magma_block", "swallowed first");

    srv.give(N, "shears", 1);
    c.until(&mut srv, "shears in inventory", 3000, |c| c.inv_slot("shears").is_some());
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);

    assert_eq!(body_item(&srv, cube), "minecraft:air", "body slot cleared");
    assert!(item_entities(&srv).contains(&"minecraft:magma_block"), "magma block dropped");
    match &srv.server.entity_of(cube).expect("cube").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::SulfurCube { pickup_timer, .. } => {
                // `shear` sets 100 (`SulfurCube`); the per-tick
                // `customServerAiStep` countdown has run for the sync ticks.
                assert!(
                    *pickup_timer > 0 && *pickup_timer <= 100,
                    "shear sets pickupTimer = 100 (got {pickup_timer})"
                )
            }
            _ => unreachable!(),
        },
        _ => unreachable!(),
    }
}

/// The `hot` archetype's contact damage (`SulfurCube.applyContactDamage`
/// `SulfurCube`) is `sulfur_cube_hot` at 1.0 — a player inside
/// the cube's box takes damage while a body-less cube deals none.
#[test]
fn hot_archetype_contact_damage_burns_the_player() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // `{NoAI:1b}` pins the cube (its jump goals would wander it out of the
    // player's box) — the NBT summon skips `finalizeSpawn` (`SummonCommand`
    // ), which is irrelevant for the contact-damage path.
    srv.cmd("summon minecraft:sulfur_cube 0.5 201.0 0.5 {NoAI:1b}");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);

    // Control: no body item — no contact damage.
    let before = srv.player(N).health;
    srv.tick_n(20);
    assert_eq!(srv.player(N).health, before, "no body item, no contact damage");

    // Swallow the magma block (`#sulfur_cube_archetype/hot`).
    srv.give(N, "magma_block", 1);
    c.until(&mut srv, "magma block in inventory", 3000, |c| {
        c.inv_slot("magma_block").is_some()
    });
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);
    assert_eq!(body_item(&srv, cube), "minecraft:magma_block", "hot body item");

    // Stand in it: `sulfur_cube_hot` (constant 1.0) through the damage
    // pipeline every few ticks (hurt-time gating).
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tick_n(40);
    assert!(
        srv.player(N).health < before,
        "hot contact damage applied (health {} -> {})",
        before,
        srv.player(N).health
    );
}

/// Hit a bodied cube (magma block swallowed) and return its horizontal velocity
/// right after the swing. `sprint` sets the sprint flag the way `uhc_melee_live.rs`
/// does: after the sync, right before the swing, since a movement packet clears it.
fn hit_bodied_cube(sprint: bool) -> (f64, f64) {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 0.5 {NoAI:1b}");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);
    srv.give(N, "magma_block", 1);
    c.until(&mut srv, "magma block in inventory", 3000, |c| c.inv_slot("magma_block").is_some());
    c.set_held(&mut srv, 0);
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);
    assert_eq!(body_item(&srv, cube), "minecraft:magma_block", "bodied before the hit");

    // Full attack charge, then the look and the sprint flag right before the swing.
    c.sync(&mut srv, 15);
    c.look_at(&mut srv, Vec3 { x: 2.5, y: 201.5, z: 0.5 });
    {
        let p = srv.server.players.players.get_mut(&pid).expect("player");
        p.input_sprint = sprint;
        if sprint {
            p.shared_flag_bits |= beichen_player::shared_flags::SPRINTING;
        }
    }
    c.attack(&mut srv, cube);
    c.sync(&mut srv, 2);
    let v = srv.server.entity_of(cube).expect("cube").vel;
    (v.x, v.z)
}

/// A sprint hit adds the melee extra push (`Player`, `comesFromEffect
/// = true`). On a bodied cube that push reaches `knockback_mob` and the sulfur
/// override (`SulfurCube`), so the sprint hit must leave the cube
/// moving faster horizontally than a standing hit on an identical cube.
#[test]
fn sprint_hit_on_a_bodied_cube_adds_the_sulfur_extra_push() {
    let standing = hit_bodied_cube(false);
    let sprint = hit_bodied_cube(true);
    let speed = |v: (f64, f64)| (v.0 * v.0 + v.1 * v.1).sqrt();
    assert!(
        speed(sprint) > speed(standing) + 0.01,
        "the sprint extra push must add to the sulfur hit: standing {standing:?}, sprint {sprint:?}"
    );
}

/// Stab a bare or bodied cube through `spear::handle_stab` (the STAB action's call,
/// as in `enchant_lunge.rs`) and return its horizontal velocity change.
fn stab_cube(bodied: bool) -> (f64, f64) {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 0.5 {NoAI:1b}");
    let cube = cubes(&srv)[0];
    c.sync(&mut srv, 2);
    if bodied {
        srv.give(N, "magma_block", 1);
        c.until(&mut srv, "magma block in inventory", 3000, |c| c.inv_slot("magma_block").is_some());
        c.set_held(&mut srv, 0);
        c.interact_entity(&mut srv, cube, 0);
        c.sync(&mut srv, 4);
        assert_eq!(body_item(&srv, cube), "minecraft:magma_block", "bodied before the stab");
    }
    srv.give(N, "diamond_spear", 1);
    c.hold(&mut srv, "diamond_spear");
    c.sync(&mut srv, 4);
    {
        let p = srv.server.players.players.get_mut(&pid).expect("player");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        // Aim down at the cube body (y 201.5): a level look at eye height 202.62 passes over it.
        p.x_rot = 29.2;
    }
    let before = srv.server.entity_of(cube).expect("cube").vel;
    beichen_server::gameplay::spear::handle_stab(&mut srv.server, pid);
    let v = srv.server.entity_of(cube).expect("cube").vel;
    (v.x - before.x, v.z - before.z)
}

/// A stab's knockback reaches a bodied cube's `SulfurCube.knockback` override
/// (`SulfurCube`), which replaces the plain push. The same
/// stab on a bodied and a bare cube at one spot must therefore push them differently.
#[test]
fn stab_on_a_bodied_cube_takes_the_sulfur_override() {
    let bare = stab_cube(false);
    assert!(
        bare.0.abs() + bare.1.abs() > 1e-3,
        "the stab must reach the bare cube: {bare:?}"
    );
    let bodied = stab_cube(true);
    let diff = ((bodied.0 - bare.0).powi(2) + (bodied.1 - bare.1).powi(2)).sqrt();
    assert!(
        diff > 1e-3,
        "a body item must change the stab push: bare {bare:?}, bodied {bodied:?}"
    );
}

/// Swallow a TNT block (`#sulfur_cube_archetype/explosive`, `explosion` fuse 120,
/// power 3) the way the hot test does, and return the cube.
fn swallow_tnt(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    // `{NoAI:1b}` keeps the cube from wandering out of the test spot.
    srv.cmd("summon minecraft:sulfur_cube 0.5 201.0 0.5 {NoAI:1b}");
    let cube = cubes(srv)[0];
    c.sync(srv, 2);
    srv.give(N, "tnt", 1);
    c.until(srv, "tnt in inventory", 3000, |c| c.inv_slot("tnt").is_some());
    c.set_held(srv, 0);
    c.interact_entity(srv, cube, 0);
    c.sync(srv, 4);
    assert_eq!(body_item(srv, cube), "minecraft:tnt", "explosive body item");
    cube
}

/// `SulfurCube.isPrimed()`'s fuse (`fuse`, `NO_FUSE` = -1).
fn fuse_of(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("cube").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::SulfurCube { fuse, .. } => *fuse,
            _ => panic!("not a sulfur cube"),
        },
        _ => panic!("cube is not a mob"),
    }
}

fn alive(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| !e.removed)
}

/// `primeTime(false)` lights the long fuse (`SulfurCube`); the
/// fuse counts down in `tickFuse` and the cube detonates on the tick it reaches
/// zero (`SulfurCube`), so it is still standing one tick earlier.
#[test]
fn tnt_cube_detonates_when_the_primed_fuse_runs_out() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let cube = swallow_tnt(&mut srv, &mut c);
    assert!(beichen_server::gameplay::mobs::sulfur_cube::prime_time(&mut srv.server, cube, false));
    assert_eq!(fuse_of(&srv, cube), 120, "explosion fuse from the archetype");
    srv.tick_n(119);
    assert!(alive(&srv, cube), "fuse at 1 is still burning");
    srv.tick_n(1);
    assert!(!alive(&srv, cube), "fuse hit 0: the cube explodes and is discarded");
}

/// `hurtServer`'s fire arm (`SulfurCube`): fire damage primes with
/// `primeTime(false)` (the full 120-tick fuse), and the hit is not absorbed.
#[test]
fn fire_damage_primes_the_full_fuse() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let cube = swallow_tnt(&mut srv, &mut c);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:on_fire");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, cube, &src, 1.0, None);
    assert_eq!(fuse_of(&srv, cube), 120, "fire primes with the full fuse");
}

/// `hurtServer`'s explosion arm (`SulfurCube`): explosion damage
/// primes with `primeTime(true)` (`PrimedTnt.getRandomShortFuse`, 15..=44 for a
/// 120 fuse), and `#sulfur_cube_with_block_immune_to` (`#is_explosion`) is
/// absorbed, so the hit reports as landed (`return true`).
#[test]
fn explosion_damage_primes_a_short_fuse_and_is_absorbed() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let cube = swallow_tnt(&mut srv, &mut c);
    let before = srv.server.entity_of(cube).map(|e| e.pos).expect("cube");
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:explosion");
    let landed = beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, cube, &src, 10.0, None);
    assert!(landed, "the block-immune absorb reports the hit as landed");
    let fuse = fuse_of(&srv, cube);
    assert!((15..=44).contains(&fuse), "short fuse for an imminent blast: {fuse}");
    let after = srv.server.entity_of(cube).map(|e| e.pos).expect("cube");
    assert_eq!(before.y, after.y, "absorbed explosion: the cube is not hurled vertically");
}

/// `SulfurCube.split`: a primed cube does not split on death (`getSplitCount`
/// is 0 while `isPrimed()`), and `tickFuse` makes it discard rather than die.
#[test]
fn primed_cube_does_not_split_when_it_detonates() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let before = cubes(&srv).len();
    let cube = swallow_tnt(&mut srv, &mut c);
    assert!(beichen_server::gameplay::mobs::sulfur_cube::prime_time(&mut srv.server, cube, false));
    srv.tick_n(120);
    assert!(!alive(&srv, cube));
    assert_eq!(cubes(&srv).len(), before, "no split babies from a detonated cube");
}
