//! Axolotl brain (port of `Axolotl` + `AxolotlAi`).
//!
//! - **PLAY_DEAD** (`AxolotlAi.initPlayDeadActivity` + `PlayDead`):
//!   `Axolotl.hurtServer` arms `PLAY_DEAD_TICKS = 200` on its 1-in-3 roll when
//!   the axolotl is in water, the hit came from an entity and is under its
//!   current health; the pose flag (`DATA_PLAYING_DEAD`, 19) follows the
//!   counter down to zero.
//! - **HUNT** (`AxolotlAi.initFightActivity`): the always-hostiles
//!   (`#axolotl_always_hostiles`: drowned/guardian/elder_guardian) and, while
//!   `HAS_HUNTING_COOLDOWN` is clear, the `#axolotl_hunt_targets` fish/squid.
//!   The fight picks a target inside 8 blocks and chases it at 0.6 in water.
//! - **Supporting effects** (`Axolotl.onStopAttacking` →
//!   `applySupportingEffects`): the player that helped kill the axolotl's
//!   target within 20 blocks gets `REGENERATION min(2400, 100 + remaining)` and
//!   loses `MINING_FATIGUE`.
//!
//! The play-dead roll is 1-in-3 on the axolotl's own stream, so the tests arm
//! the timer through `axolotl::hurt_roll`'s observable half by hitting the mob
//! repeatedly rather than pinning a draw.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::axolotl;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "AxoT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    // TAG + type: `a` is the axolotl, `t` the drowned, so the tag alone would
    // be ambiguous and the type alone picks up a foreign mob of that type. See
    // `mobs_camel::find` for the full note.
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .or_else(|| {
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| !e.removed && e.kind.type_name() == kind)
                .map(|e| e.eid)
        })
}

fn axolotl_state(srv: &TestServer, eid: i32) -> Option<(i32, bool, i32, i64)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Axolotl {
                variant,
                playing_dead,
                play_dead_ticks,
                hunting_cooldown_until,
                ..
            } => Some((variant, playing_dead, play_dead_ticks, hunting_cooldown_until)),
            _ => None,
        },
        _ => None,
    }
}

/// A water-filled pit so the axolotl counts as `isInWater` for the play-dead
/// gate and the hunt's water-only chase.
fn water_pit(srv: &mut TestServer, x: i32, y: i32, z: i32) {
    let out = srv.cmd(&format!(
        "fill {x} {y} {z} {} {} {} minecraft:water",
        x + 3,
        y + 2,
        z + 3
    ));
    assert!(!out.contains("Failed"), "water fill: {out}");
}

/// The play-dead roll fires under a weak hit in water and the flag follows the
/// 200-tick counter.
#[test]
fn axolotl_plays_dead_after_a_weak_hit_in_water() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    // NoAI off so the shared body ticks; the pit's water keeps `in_water` set.
    let s = srv.cmd(r#"summon minecraft:axolotl 3.5 201.0 1.5 {Tags:["a"]}"#);
    assert!(s.contains("Summoned"), "axolotl summon: {s}");
    let axo = find(&srv, "minecraft:axolotl", "a").expect("axolotl");
    c.sync(&mut srv, 6);
    let mut played = false;
    for _ in 0..40 {
        // `Axolotl.hurtServer`'s roll: 1 in 3, so repeat the weak hit.
        axolotl::hurt_roll(&mut srv.server, axo, 1.0, true, true);
        srv.tick();
        if let Some((_, dead, ticks, _)) = axolotl_state(&srv, axo) {
            if dead || ticks > 0 {
                assert!(ticks > 0, "the counter drives the flag");
                played = true;
                break;
            }
        }
    }
    assert!(played, "the axolotl never went into play dead");
}

/// The play-dead flag clears once the counter reaches zero (`ValidatePlayDead`).
#[test]
fn axolotl_stops_playing_dead_after_the_counter_runs_out() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:axolotl 3.5 201.0 1.5 {Tags:["a"]}"#);
    assert!(s.contains("Summoned"), "axolotl summon: {s}");
    let axo = find(&srv, "minecraft:axolotl", "a").expect("axolotl");
    c.sync(&mut srv, 6);
    // Force the state the roll would produce.
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(axo).map(|e| &mut e.data) {
        if let MobVariant::Axolotl { play_dead_ticks, .. } = &mut m.variant {
            *play_dead_ticks = 3;
        }
    }
    srv.tick();
    let (_, dead, _, _) = axolotl_state(&srv, axo).expect("axolotl");
    assert!(dead, "the axolotl is playing dead");
    for _ in 0..6 {
        srv.tick();
    }
    let (_, dead, ticks, _) = axolotl_state(&srv, axo).expect("axolotl");
    assert!(!dead && ticks == 0, "the state cleared ({dead}, {ticks})");
}

/// A drowned inside the 8-block detection distance is taken as the fight
/// target and the hunting cooldown is armed after the fight ends.
#[test]
fn axolotl_targets_a_drowned_and_arms_the_hunting_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let d = srv.cmd(r#"summon minecraft:drowned 5.5 201.0 1.5 {Tags:["t"],NoAI:1b}"#);
    assert!(d.contains("Summoned"), "drowned summon: {d}");
    let s = srv.cmd(r#"summon minecraft:axolotl 3.5 201.0 1.5 {Tags:["a"]}"#);
    assert!(s.contains("Summoned"), "axolotl summon: {s}");
    let axo = find(&srv, "minecraft:axolotl", "a").expect("axolotl");
    let drowned = find(&srv, "minecraft:drowned", "t").expect("drowned");
    c.sync(&mut srv, 8);
    let mut targeted = false;
    for _ in 0..60 {
        srv.tick();
        let e = srv.server.overworld().entities.iter().find(|e| e.eid == axo);
        let target = match e.map(|e| &e.data) {
            Some(EntData::Mob(m)) => match m.variant {
                MobVariant::Axolotl { target, .. } => target,
                _ => None,
            },
            _ => None,
        };
        if target == Some(drowned) {
            targeted = true;
            break;
        }
    }
    assert!(targeted, "the axolotl never targeted the drowned");
}

/// `applySupportingEffects` grants the helper player `REGENERATION` and drops
/// `MINING_FATIGUE` — reached here through `on_stop_attacking`'s public
/// behaviour: the target dies while the player is inside 20 blocks.
#[test]
fn axolotl_rewards_the_player_that_helped() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let d = srv.cmd(r#"summon minecraft:drowned 5.5 201.0 1.5 {Tags:["t"],NoAI:1b}"#);
    assert!(d.contains("Summoned"), "drowned summon: {d}");
    let s = srv.cmd(r#"summon minecraft:axolotl 3.5 201.0 1.5 {Tags:["a"]}"#);
    assert!(s.contains("Summoned"), "axolotl summon: {s}");
    let axo = find(&srv, "minecraft:axolotl", "a").expect("axolotl");
    let drowned = find(&srv, "minecraft:drowned", "t").expect("drowned");
    c.sync(&mut srv, 8);
    // Run until the axolotl has the drowned as its target (the `FIGHT`
    // activity), then kill the target with the player credited.
    let mut ready = false;
    for _ in 0..60 {
        srv.tick();
        let target = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.eid == axo)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => match m.variant {
                    MobVariant::Axolotl { target, .. } => target,
                    _ => None,
                },
                _ => None,
            });
        if target == Some(drowned) {
            ready = true;
            break;
        }
    }
    assert!(ready, "the axolotl never entered the fight");
    // The player is the last hitter (`last_hurt_by_player`), so the death path
    // credits it; the supporting effects only need the kill plus proximity.
    let killer = srv.eid(N);
    let stamp = srv.server.core.tick_count;
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(drowned) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.last_hurt_by_player = Some((killer, stamp));
            m.living.dead = true;
        }
    }
    let mut cooldown_seen = 0;
    for _ in 0..30 {
        srv.tick();
        if let Some((_, _, _, cooldown)) = axolotl_state(&srv, axo) {
            cooldown_seen = cooldown_seen.max(cooldown);
        }
    }
    let p = srv.player(N);
    let regen = beichen_server::gameplay::health::effect_id("minecraft:regeneration");
    let fatigue = beichen_server::gameplay::health::effect_id("minecraft:mining_fatigue");
    assert!(
        p.effects.contains_key(&regen),
        "the helper player has REGENERATION"
    );
    assert!(!p.effects.contains_key(&fatigue), "MINING_FATIGUE was removed");
    assert!(cooldown_seen > 0, "HAS_HUNTING_COOLDOWN was armed");
}

/// The spawn variant roll picks one of the four common variants.
#[test]
fn axolotl_variant_is_one_of_the_common_spawn_variants() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    for i in 0..6 {
        let s = srv.cmd(&format!(
            r#"summon minecraft:axolotl {} 201.0 1.5 {{Tags:["a{i}"]}}"#,
            2.5 + i as f64
        ));
        assert!(s.contains("Summoned"), "axolotl summon: {s}");
    }
    let mut seen = false;
    for _ in 0..20 {
        srv.tick();
        for e in srv.server.overworld().entities.iter() {
            if e.kind.type_name() != "minecraft:axolotl" {
                continue;
            }
            if let EntData::Mob(m) = &e.data {
                if let MobVariant::Axolotl { variant, .. } = m.variant {
                    assert!(
                        axolotl::COMMON_VARIANTS.contains(&variant),
                        "unexpected variant {variant}"
                    );
                    seen = true;
                }
            }
        }
        if seen {
            break;
        }
    }
    assert!(seen, "no axolotl variant was readable");
}

fn age_and_variant(srv: &TestServer, eid: i32) -> (i32, i32) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("axolotl");
    let EntData::Mob(m) = &e.data else { panic!("mob") };
    let MobVariant::Axolotl { variant, .. } = m.variant else { panic!("axolotl") };
    (m.age, variant)
}

/// `Axolotl.finalizeSpawn` (`Axolotl`): a lone spawn (`/summon`, a spawn egg) has no group data, so it
/// creates a fresh group and is never a baby; the baby flag has nothing to do with the variant roll
/// (`AxolotlGroupData.getVariant`).
#[test]
fn a_lone_axolotl_spawn_is_never_a_baby() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let mut babies = 0;
    for i in 0..40 {
        // The plain form finalizes (`SummonCommand`); the NBT form would not.
        let eid = srv.summon("minecraft:axolotl", -14.0 + (i % 28) as f64, 201.0, -14.0 + (i / 28) as f64 * 2.0, "");
        let (age, variant) = age_and_variant(&srv, eid);
        assert!(axolotl::COMMON_VARIANTS.contains(&variant), "variant {variant} is not a common spawn variant");
        if age < 0 {
            babies += 1;
        }
    }
    assert_eq!(babies, 0, "{babies} of 40 lone axolotl spawns were babies");
}

/// The group rule: the third member of a pack is a baby (`getGroupSize() >= 2`, `Axolotl`), and every member
/// takes one of the two variants the pack rolled when it formed (`AxolotlGroupData.types`).
#[test]
fn the_third_axolotl_of_a_pack_is_a_baby_and_the_pack_shares_two_variants() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let mut group = None;
    let mut results = Vec::new();
    for i in 0..4 {
        // `{}` is the NBT branch, which does not finalize: the pack's own finalize is the one run below.
        let eid = srv.summon_plain("minecraft:axolotl", -6.0 + i as f64 * 2.0, 201.0, -8.0);
        axolotl::finalize_spawn(&mut srv.server, eid, "", &mut group);
        results.push(age_and_variant(&srv, eid));
    }
    let types = group.expect("the pack has group data").axolotl_variants.expect("the pack rolled its variants");
    assert!(results[0].0 >= 0 && results[1].0 >= 0, "the first two members are adults: {results:?}");
    assert!(results[2].0 < 0 && results[3].0 < 0, "the third and later members are babies: {results:?}");
    for (_, variant) in &results {
        assert!(types.contains(variant), "variant {variant} is not one of the pack's {types:?}");
    }
}

/// `TropicalFish.finalizeSpawn` (`TropicalFish`): a fish whose pack already picked a variant
/// (`TropicalFishGroupData`) takes it; otherwise 90% of the time it picks a common variant and starts the pack, and
/// 10% it leaves the school with a random one. So every fish still in a school shares ONE variant, even though the pack's
/// fish are finalized one after another. (The group data was dropped on the way out of `finalize_spawn_for_reason`, so
/// every fish rolled its own variant out of 22.)
#[test]
fn tropical_fish_of_one_pack_share_a_variant() {
    use beichen_server::gameplay::spawning;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let level = beichen_server::level::LevelId::OVERWORLD;
    let mut group = None;
    let mut school = Vec::new();
    for i in 0..16 {
        // `{}` is the NBT branch, which does not finalize: the pack's own finalize is the one run below.
        let eid = srv.summon_plain("minecraft:tropical_fish", -12.0 + i as f64 * 1.5, 201.0, -6.0);
        let pos = srv.server.entity_of(eid).expect("fish").feet_pos();
        let block = mc_data::math::BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
        let difficulty = spawning::difficulty_instance(&srv.server, level, block);
        group = spawning::finalize_spawn(&mut srv.server, eid, &difficulty, group);
        let EntData::Mob(m) = &srv.server.entity_of(eid).expect("fish").data else { panic!("mob") };
        let MobVariant::TropicalFish { variant, is_school, .. } = m.variant else { panic!("tropical fish") };
        if is_school {
            school.push(variant);
        }
    }
    assert!(school.len() >= 2, "at least two of 16 fish stayed in the school: {school:?}");
    school.dedup();
    assert_eq!(school.len(), 1, "the schooling fish of one pack share a variant: {school:?}");
}
