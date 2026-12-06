//! The two raid counters (`Stats.RAID_TRIGGER` `Stats`,
//! `Stats.RAID_WIN` `Stats`) and the ominous bottle's effect flags
//! (`OminousBottleAmplifier`).
//!
//! `Raid.absorbRaidOmen` awards `RAID_TRIGGER` only while
//! `!hasFirstWaveSpawned()` (`Raid`); the `VICTORY` branch awards
//! `RAID_WIN` to every hero (`Raid`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{health, raids, statistics};
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::stats::{RAID_TRIGGER, RAID_WIN};
use beichen_world::LevelId;
use mc_data::math::BlockPos;
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "RaidStat";

/// `minecraft:custom_stat` protocol ids (`registries.json`).
const RAID_TRIGGER_ID: i32 = 72;
const RAID_WIN_ID: i32 = 73;

/// A claimed `minecraft:meeting` POI (a bell on the platform's stone) is a
/// village for `ServerLevel.isVillage` (`ServerLevel`).
fn make_village(srv: &mut TestServer, at: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:bell", at.x, at.y, at.z));
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:meeting", |_, _| true, at, 8);
    assert!(claimed.is_some(), "the bell POI is claimed");
}

fn has_effect(srv: &TestServer, player: i32, name: &str) -> bool {
    srv.server
        .players.players
        .get(&player)
        .map(|p| p.effects.values().any(|e| e.effect_data().name == name))
        .unwrap_or(false)
}

fn bad_omen_instance(srv: &TestServer, player: i32) -> MobEffectInstance {
    srv.server
        .players.players
        .get(&player)
        .and_then(|p| {
            p.effects
                .values()
                .find(|i| i.effect_data().name == "minecraft:bad_omen")
        })
        .cloned()
        .expect("bad omen active")
}

/// `Raid.absorbRaidOmen` awards `raid_trigger` on the absorbing player
/// (`Raid`) and sends it through `ClientboundAwardStats`.
#[test]
fn absorbing_a_raid_omen_awards_raid_trigger() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let eid = srv.eid(N);

    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    assert_eq!(
        statistics::value(&srv.server, eid, RAID_TRIGGER),
        0,
        "nothing awarded before the omen is absorbed"
    );
    raids::raid_omen_expired(&mut srv.server, eid);
    assert_eq!(
        statistics::value(&srv.server, eid, RAID_TRIGGER),
        1,
        "the omen absorption awards raid_trigger (Raid)"
    );

    // A second absorption of an already-started raid awards nothing: vanilla
    // gates the award on `!hasFirstWaveSpawned()` (`Raid`), and this
    // raid has not spawned a wave, so it *does* count again — check the
    // counter, not a boolean, so the rule is pinned either way.
    let before = statistics::value(&srv.server, eid, RAID_TRIGGER);
    health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, eid);
    assert_eq!(
        statistics::value(&srv.server, eid, RAID_TRIGGER),
        before + 1,
        "a pre-wave absorption awards again (Raid gated on hasFirstWaveSpawned)"
    );

    // The counter reaches the client through `REQUEST_STATS`
    // (`ServerStatsCounter.sendStats`).
    c.request_stats(&mut srv);
    c.until(&mut srv, "raid_trigger on the wire", 40, |c| {
        c.stat_value(RAID_TRIGGER_ID) == Some(2)
    });
    assert_eq!(
        c.stat_value(RAID_TRIGGER_ID),
        Some(2),
        "the client receives raid_trigger"
    );
    assert_eq!(c.stat_value(RAID_WIN_ID), None, "raid_win is still unset");
}

/// The `VICTORY` branch awards `raid_win` to every hero
/// (`Raid`). Drives the smallest raid vanilla allows (omen 1 on
/// EASY, three waves) to its end.
#[test]
fn a_won_raid_awards_raid_win() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    srv.cmd("forceload add -48 -48 48 48");
    srv.cmd("fill -47 199 -47 47 199 47 minecraft:bedrock");
    srv.cmd("fill -47 200 -47 47 200 47 minecraft:stone");
    srv.cmd("fill -47 201 -47 47 215 47 minecraft:air");
    srv.cmd("difficulty easy");
    // `Raider.die` grants the hero to any player killer, creative included
    // (`Raider`), and creative keeps the viewer alive.
    srv.cmd(&format!("gamemode creative {N}"));
    make_village(&mut srv, BlockPos::new(0, 200, 0));

    let player = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    health::remove_effect(&mut srv.server, player, omen.id);
    let raid_id = srv
        .server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .keys()
        .copied()
        .next()
        .expect("raid created");
    assert_eq!(
        statistics::value(&srv.server, player, RAID_TRIGGER),
        1,
        "the absorbing omen awarded raid_trigger"
    );

    // Kill every wave as it arrives (the same shape `raids.rs` uses).
    let src = health::mk_simple_source("minecraft:player_attack");
    for _ in 0..4000 {
        let alive: Vec<i32> = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
            .map(|r| r.group_raiders().values().flatten().copied().collect::<Vec<i32>>())
            .unwrap_or_default()
            .into_iter()
            .filter(|eid| {
                srv.server
                    .entity_of(*eid)
                    .is_some_and(|e| !e.removed && matches!(&e.data, EntData::Mob(m) if !m.living.dead))
            })
            .collect();
        let victory = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
            .map(|r| r.is_victory())
            .unwrap_or(false);
        if victory {
            break;
        }
        if alive.is_empty() {
            srv.tick();
            continue;
        }
        for eid in alive {
            beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 1000.0, Some(player));
            for name in ["minecraft:bad_omen", "minecraft:raid_omen"] {
                if let Some(eff) = MobEffect::from_name(name) {
                    health::remove_effect(&mut srv.server, player, eff.id);
                }
            }
        }
    }
    assert!(
        raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
            .map(|r| r.is_victory())
            .unwrap_or(false),
        "the raid reached VICTORY"
    );
    assert!(has_effect(&srv, player, "minecraft:hero_of_the_village"), "the hero effect");
    assert_eq!(
        statistics::value(&srv.server, player, RAID_WIN),
        1,
        "the victory awards raid_win to the hero (Raid)"
    );
}

/// `OminousBottleAmplifier.onConsume` (`OminousBottleAmplifier`)
/// creates `new MobEffectInstance(BAD_OMEN, 120000, value, false, false, true)`
/// — ambient **false**, visible **false**, showIcon **true**.
#[test]
fn the_ominous_bottle_effect_is_invisible() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.give(N, "ominous_bottle", 1);
    c.hold(&mut srv, "ominous_bottle");
    // The platform has no village POI, so `BadOmenMobEffect` never converts the
    // effect into a raid omen here.
    let eid = srv.eid(N);
    // A village would convert bad_omen into raid_omen on the same tick
    // (`BadOmenMobEffect`); the platform has no POI, so the effect
    // survives for the assertion.
    c.use_item(&mut srv, 0);
    // The bottle's `consumable` has no `consume_seconds`, so it drinks for the
    // 1.6 s default (`Consumable.DEFAULT_CONSUME_SECONDS`, 32 ticks) before
    // `onConsume` runs.
    c.until_server(&mut srv, "the bottle is drunk", 60, |s| {
        s.players.players
            .get(&eid)
            .map(|p| p.effects.values().any(|i| i.effect_data().name == "minecraft:bad_omen"))
            .unwrap_or(false)
    });
    let inst = bad_omen_instance(&srv, eid);
    assert_eq!(inst.amplifier, 0, "`ominous_bottle_amplifier` 0");
    assert_eq!(inst.duration, 120_000, "EFFECT_DURATION");
    assert!(!inst.ambient, "ambient false (OminousBottleAmplifier)");
    assert!(
        !inst.visible,
        "visible false — no swirl particles (OminousBottleAmplifier)"
    );
    assert!(inst.show_icon, "showIcon true");
    // And the flags reach the wire: `ClientboundUpdateMobEffect` carries them
    // verbatim (`ServerPlayer.onEffectAdded` → `ClientboundUpdateMobEffectPacket`).
    c.until(&mut srv, "the bad omen effect packet", 20, |c| {
        c.effect_flags.contains_key(&i32::from(inst.effect))
    });
    let flags = c
        .effect_flags
        .get(&i32::from(inst.effect))
        .copied()
        .expect("the bad_omen UpdateMobEffect reached the client");
    assert_eq!(
        flags,
        (false, false, true),
        "(ambient, visible, show_icon) — OminousBottleAmplifier"
    );
}
