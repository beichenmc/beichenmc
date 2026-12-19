//! The `Consumable.onConsume` effect list (`Consumable`,
//! `world/item/consume_effects/*`) through the real use pipeline: milk's
//! `clear_all_effects` plus its `use_remainder` bucket, honey's
//! `remove_effects` on poison, and chorus fruit's `teleport_randomly`.
//!
//! `ClearAllStatusEffectsConsumeEffect.apply` is `user.removeAllEffects()`
//! (`ClearAllStatusEffectsConsumeEffect`),
//! `RemoveStatusEffectsConsumeEffect.apply` is `removeEffect` per entry
//! (`RemoveStatusEffectsConsumeEffect`), and
//! `TeleportRandomlyConsumeEffect.apply` rolls `pos + (rand-0.5)*diameter`
//! per axis up to 16 times (`TeleportRandomlyConsumeEffect`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "ConsumeA";

const POISON: i32 = 18;
const SPEED: i32 = 0;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Give `item` as the held stack and run the whole use (32-tick drink/eat).
fn eat(srv: &mut TestServer, c: &mut FakeClient, item: &str) {
    srv.give(N, item, 1);
    c.until(srv, &format!("{item} in the mirror"), 300, |c| c.inv_count(item) == 1);
    c.hold(srv, item);
    c.consume(srv);
}

#[test]
fn milk_clears_every_effect_and_leaves_a_bucket() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("effect give {N} minecraft:poison 400 0"));
    srv.cmd(&format!("effect give {N} minecraft:speed 400 1"));
    c.sync(&mut srv, 6);
    assert_eq!(srv.player(N).effects.len(), 2, "setup: poison + speed");

    eat(&mut srv, &mut c, "milk_bucket");

    assert!(
        srv.player(N).effects.is_empty(),
        "milk clears every effect, still {:?}",
        srv.player(N).effects.keys().collect::<Vec<_>>()
    );
    assert!(c.effects.is_empty(), "the client mirror clears too: {:?}", c.effects);
    // `UseRemainder(bucket)` + `ItemUtils.createFilledResult` semantics: the
    // emptied bucket slot becomes the empty bucket (`UseRemainder`,
    // `ItemStack`).
    assert_eq!(srv.count_item(N, "bucket"), 1, "the empty bucket is returned");
    assert_eq!(srv.count_item(N, "milk_bucket"), 0, "the milk bucket is consumed");
    assert_eq!(c.inv_count("bucket"), 1, "the mirror sees the returned bucket");
}

#[test]
fn honey_bottle_removes_poison_and_keeps_the_rest() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("effect give {N} minecraft:poison 400 0"));
    srv.cmd(&format!("effect give {N} minecraft:speed 400 0"));
    c.sync(&mut srv, 6);
    assert_eq!(srv.player(N).effects.len(), 2, "setup: poison + speed");

    eat(&mut srv, &mut c, "honey_bottle");

    let effects: Vec<i32> = srv.player(N).effects.keys().map(|k| *k as i32).collect();
    assert!(!effects.contains(&POISON), "honey removes POISON only, left {effects:?}");
    assert!(effects.contains(&SPEED), "an unrelated effect survives, left {effects:?}");
    assert!(!c.effects.contains_key(&POISON), "the client mirror drops poison: {:?}", c.effects);
    assert!(c.effects.contains_key(&SPEED), "the client mirror keeps speed: {:?}", c.effects);
    assert_eq!(srv.count_item(N, "glass_bottle"), 1, "the glass bottle is returned");
    assert_eq!(srv.count_item(N, "honey_bottle"), 0, "the honey bottle is consumed");
}

#[test]
fn chorus_fruit_teleports_within_its_diameter() {
    let (mut srv, mut c) = boot();
    let before = srv.player(N).pos;

    eat(&mut srv, &mut c, "chorus_fruit");
    c.sync(&mut srv, 8);

    let after = srv.player(N).pos;
    // `TeleportRandomlyConsumeEffect` with the default diameter 16 draws each
    // horizontal axis as `pos + (rand-0.5)*16`, so x and z move by at most 8
    // (`TeleportRandomlyConsumeEffect`). y is not bounded by the
    // diameter: `randomTeleport` walks down to the first motion-blocking block
    // (`LivingEntity`).
    let dx = (after.x - before.x).abs();
    let dz = (after.z - before.z).abs();
    assert!(
        dx > 1e-9 || dz > 1e-9 || (after.y - before.y).abs() > 1e-9,
        "chorus fruit moves the player: {before:?} -> {after:?}"
    );
    assert!(dx <= 8.0 + 1e-6, "x displacement {dx} exceeds diameter/2");
    assert!(dz <= 8.0 + 1e-6, "z displacement {dz} exceeds diameter/2");
    // The landing is a free box on solid ground: `randomTeleport` walks DOWN to
    // the first motion-blocking block (`LivingEntity`), so the
    // feet cell is air and the cell below it is solid — anywhere below the
    // candidate, not only on the test platform.
    let feet = srv.block_name(mc_data::math::BlockPos::new(
        after.x.floor() as i32,
        after.y.floor() as i32,
        after.z.floor() as i32,
    ));
    let below = srv.block_name(mc_data::math::BlockPos::new(
        after.x.floor() as i32,
        after.y.floor() as i32 - 1,
        after.z.floor() as i32,
    ));
    assert!(feet.contains("air"), "the landing cell is free, got {feet} at {after:?}");
    assert!(!below.contains("air"), "the landing stands on a solid block, got {below} at {after:?}");
    assert_eq!(srv.count_item(N, "chorus_fruit"), 0, "the fruit is consumed");
}

/// `TeleportRandomlyConsumeEffect.apply` with the default `directionalParticles` (true)
/// sends `levelEvent(2017, origin, BlockUtil.clampedPackDifferenceInPosition(origin, target,
/// 127, 127, 127))` after the blink (`TeleportRandomlyConsumeEffect`). Origin is
/// the block the player stood in; target is the block after the blink.
/// `ServerLevel.levelEvent` reaches players within 64 blocks of the event position, so a
/// client standing at the origin sees the burst while the blinking player, now far away, does
/// not (vanilla `PlayerList.broadcast(..., 64.0, ...)`).
#[test]
fn chorus_blink_sends_the_directional_portal_burst() {
    let (mut srv, mut c) = boot();
    let mut watcher = FakeClient::connect(&mut srv, "BurstWatch");
    srv.tp("BurstWatch", 0.5, 201.0, 0.5);
    watcher.sync(&mut srv, 4);
    let before = srv.player(N).pos;
    eat(&mut srv, &mut c, "chorus_fruit");
    c.sync(&mut srv, 8);
    watcher.sync(&mut srv, 2);
    let after = srv.player(N).pos;
    let origin = BlockPos::new(before.x.floor() as i32, before.y.floor() as i32, before.z.floor() as i32);
    let target = BlockPos::new(after.x.floor() as i32, after.y.floor() as i32, after.z.floor() as i32);
    let bursts: Vec<_> = watcher.all::<wp::LevelEvent>().into_iter().filter(|e| e.event_type == 2017).collect();
    assert_eq!(bursts.len(), 1, "one directional burst after the blink: {bursts:?}");
    assert_eq!(bursts[0].pos, origin, "the burst is centred on the origin block");
    // `clampedPackDifferenceInPosition`: each axis delta + 127 in one byte, x high, z low. The
    // packed value is taken at the landing, before the fall; x and z do not change after it.
    let data = bursts[0].data;
    let dx = ((data >> 16) & 0xFF) - 127;
    let dz = (data & 0xFF) - 127;
    assert_eq!(target.x - origin.x, dx, "packed x delta matches the landing");
    assert_eq!(target.z - origin.z, dz, "packed z delta matches the landing");
    assert!(dx.abs() <= 8 && dz.abs() <= 8, "the blink stays within diameter/2: dx={dx} dz={dz}");
}

/// `LivingEntity.randomTeleport` clamps the candidate into the world border (`worldBorder.clampVec3ToBound`,
/// `LivingEntity`), so a blink never lands outside it. A 4x4 border around the player makes
/// almost every one of the 16x16 candidates fall outside: every landing must still be inside the wall.
/// (`/worldborder center 0 0` puts the centre on the block centre, 0.5, so the walls are -1.5 and 2.5.)
#[test]
fn chorus_fruit_never_blinks_outside_the_world_border() {
    let (mut srv, mut c) = boot();
    srv.cmd("worldborder center 0 0");
    srv.cmd("worldborder set 4");
    srv.cmd(&format!("tp {N} 0.5 201 0.5"));
    c.sync(&mut srv, 8);
    for round in 0..6 {
        srv.cmd(&format!("tp {N} 0.5 201 0.5"));
        c.sync(&mut srv, 4);
        eat(&mut srv, &mut c, "chorus_fruit");
        c.sync(&mut srv, 4);
        let p = srv.player(N).pos;
        let b = srv.server.overworld().border.bounds();
        assert!(
            p.x >= b.min_x && p.x < b.max_x && p.z >= b.min_z && p.z < b.max_z,
            "round {round}: the blink left the border {b:?}: {p:?}"
        );
    }
}

/// Eating suspicious stew applies every entry in `DataComponent::SuspiciousStewEffects`
/// at amplifier 0, restores hunger (6 food, 7.2 saturation), syncs `UpdateMobEffect`
/// to the client mirror, and returns the empty `bowl`.
#[test]
fn suspicious_stew_applies_regeneration_fire_resistance_and_saturation() {
    // 1. Oxeye Daisy recipe: Regeneration 160 ticks, amplifier 0.
    let (mut srv, mut c) = boot();
    srv.player_mut(N).food = 10;
    srv.player_mut(N).saturation = 0.0;
    srv.player_mut(N).food_data.food_level = 10;
    srv.player_mut(N).food_data.saturation_level = 0.0;
    let regen_id = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:regeneration")
        .expect("regeneration") as i32;
    let fire_res_id = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:fire_resistance")
        .expect("fire_resistance") as i32;
    let sat_id = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:saturation")
        .expect("saturation") as i32;

    srv.cmd(&format!(
        "give {N} minecraft:suspicious_stew[minecraft:suspicious_stew_effects=[{{id:\"minecraft:regeneration\",duration:160}}]] 1"
    ));
    c.until(&mut srv, "regen stew in mirror", 300, |c| c.inv_count("suspicious_stew") == 1);
    c.hold(&mut srv, "suspicious_stew");
    c.consume(&mut srv);
    c.sync(&mut srv, 2);

    let regen = srv
        .player(N)
        .effects
        .get(&(regen_id as u16))
        .expect("eating oxeye daisy stew must apply regeneration");
    assert_eq!(regen.amplifier, 0);
    assert!(regen.duration > 140 && regen.duration <= 160, "duration={}", regen.duration);
    assert!(
        c.effects.contains_key(&regen_id),
        "client mirror must receive UpdateMobEffect for regeneration: {:?}",
        c.effects
    );
    assert_eq!(srv.player(N).food, 16, "stew restores 6 food");
    assert_eq!(srv.count_item(N, "bowl"), 1, "bowl remainder returned");
    assert_eq!(srv.count_item(N, "suspicious_stew"), 0, "stew consumed");

    // 2. Multi-effect stew: Fire Resistance (80 ticks) + Saturation (7 ticks).
    let (mut srv, mut c) = boot();
    srv.player_mut(N).food = 6;
    srv.player_mut(N).saturation = 0.0;
    srv.player_mut(N).food_data.food_level = 6;
    srv.player_mut(N).food_data.saturation_level = 0.0;
    srv.cmd(&format!(
        "give {N} minecraft:suspicious_stew[minecraft:suspicious_stew_effects=[{{id:\"minecraft:fire_resistance\",duration:80}},{{id:\"minecraft:saturation\",duration:7}}]] 1"
    ));
    c.until(&mut srv, "multi stew in mirror", 300, |c| c.inv_count("suspicious_stew") == 1);
    c.hold(&mut srv, "suspicious_stew");
    c.consume(&mut srv);
    c.sync(&mut srv, 8);

    assert!(
        srv.player(N).effects.contains_key(&(fire_res_id as u16)),
        "fire_resistance applied"
    );
    assert!(
        c.effects.contains_key(&fire_res_id),
        "client mirror received fire_resistance: {:?}",
        c.effects
    );
    assert!(
        !srv.player(N).effects.contains_key(&(sat_id as u16)),
        "7-tick saturation already finished ticking"
    );
    assert!(
        srv.player(N).food > 12,
        "saturation stew adds food beyond the base +6 (6 -> 12+), got {}",
        srv.player(N).food
    );
    assert_eq!(srv.count_item(N, "bowl"), 1, "bowl remainder returned");
}
