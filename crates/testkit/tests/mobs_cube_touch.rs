//! Cube-mob contact damage (`AbstractCubeMob.playerTouch` → `dealDamage`, `AbstractCubeMob`), driven
//! by the player's pickup touch (`Player.aiStep`, `Player`). A cube with AI hits a survival player it
//! has in reach for `getAttackDamage()`: the ATTACK_DAMAGE attribute (the size) plus `MagmaCube`'s `+ 2.0F`
//! (`MagmaCube`). A tiny magma cube still hits (`MagmaCube.canDealDamage`, `MagmaCube`); a
//! tiny slime does not (`AbstractCubeMob.canDealDamage`, `AbstractCubeMob`). A NoAI cube never does.

use beichen_player::GAMEMODE_SURVIVAL;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "CubeTouch";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 18000");
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    srv.settle_entities();
    (srv, c)
}

/// Ticks until the player's health drops below its starting value, returning the drop, or `None` when no
/// hit lands within `limit` ticks.
fn first_hit(srv: &mut TestServer, limit: u32) -> Option<f32> {
    let before = srv.health(N);
    for _ in 0..limit {
        srv.tick_n(1);
        let now = srv.health(N);
        if now < before {
            return Some(before - now);
        }
    }
    None
}

/// A size-3 magma cube (`Size:2` loads as size 3) that has the player in reach hits for `3 + 2 = 5`.
#[test]
fn a_magma_cube_hits_the_survival_player_it_touches() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:magma_cube", 2.0, 201.0, 0.5, "{Size:2}");
    let drop = first_hit(&mut srv, 200).expect("the magma cube hits within 200 ticks");
    assert!((drop - 5.0).abs() < 0.01, "a size-3 magma cube hits for size + 2 = 5 ({drop})");
}

/// A tiny magma cube (size 1) still hits, for `1 + 2 = 3`: `MagmaCube.canDealDamage` is `isEffectiveAi()` alone.
#[test]
fn a_tiny_magma_cube_still_hits() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:magma_cube", 2.0, 201.0, 0.5, "{Size:0}");
    let drop = first_hit(&mut srv, 200).expect("the tiny magma cube hits within 200 ticks");
    assert!((drop - 3.0).abs() < 0.01, "a size-1 magma cube hits for 1 + 2 = 3 ({drop})");
}

/// A size-3 slime hits for its size (`Slime.setSize` sets ATTACK_DAMAGE to the size, no `+ 2`).
#[test]
fn a_slime_hits_for_its_size() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:slime", 2.0, 201.0, 0.5, "{Size:2}");
    let drop = first_hit(&mut srv, 200).expect("the slime hits within 200 ticks");
    assert!((drop - 3.0).abs() < 0.01, "a size-3 slime hits for 3 ({drop})");
}

/// `AbstractCubeMob.canDealDamage` is `!isTiny() && isEffectiveAi()`: a tiny slime never touches.
#[test]
fn a_tiny_slime_never_touches() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:slime", 2.0, 201.0, 0.5, "{Size:0}");
    assert!(first_hit(&mut srv, 200).is_none(), "a size-1 slime deals no contact damage");
}

/// `isEffectiveAi()` gates the touch: a NoAI magma cube in reach never hits.
#[test]
fn a_noai_magma_cube_never_touches() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:magma_cube", 2.0, 201.0, 0.5, "{Size:2,NoAI:1b}");
    assert!(first_hit(&mut srv, 200).is_none(), "a NoAI magma cube deals no contact damage");
}

#[test]
fn a_magma_cube_touches_a_player_across_the_spatial_cell_edge() {
    let (mut srv, _c) = boot();
    srv.tp(N, -0.6, 201.0, 0.5);
    // The cube's center is in cell 0; the player's feet are in cell -1.
    srv.summon_eid("minecraft:magma_cube", 0.6, 201.0, 0.5, "{Size:0}");
    assert_eq!(first_hit(&mut srv, 2), Some(3.0));
}

#[test]
fn magma_cube_drops_magma_cream_only_when_size_above_one() {
    let (mut srv, _c) = boot();
    use beichen_player::entity::store::EntData;
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.tp(N, 0.5, 201.0, 12.5);
    let killer = srv.eid(N);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");

    // Kill several large magma cubes (NBT Size:3 -> live size 4 > 1). The
    // `entities/magma_cube` table rolls -2..=1 magma cream when `slime_size >= 2`
    // (25% chance per cube), so 24 large cubes reliably yield magma cream.
    let mut large_creams = 0i32;
    let mut large_xp_orbs = 0i32;
    for i in 0..24 {
        let eid = srv.summon_eid(
            "minecraft:magma_cube",
            0.5 + (i % 4) as f64,
            201.0,
            0.5,
            "{Size:3,NoAI:1b}",
        );
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 100.0, Some(killer));
        srv.tick_n(22);
    }
    for e in srv.server.overworld().entities.iter() {
        match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:magma_cream" => {
                large_creams += stack.count;
            }
            EntData::Orb { value, count, .. } => {
                large_xp_orbs += *value * (*count as i32);
            }
            _ => {}
        }
    }
    assert!(
        large_creams > 0,
        "large magma cubes (size 4) must drop minecraft:magma_cream (got 0 across 24 kills)"
    );
    assert!(
        large_xp_orbs >= 24 * 4,
        "large magma cubes (size 4) must drop size-scaled XP (got {large_xp_orbs})"
    );

    // Clear items/orbs and verify tiny magma cubes (NBT Size:0 -> live size 1)
    // NEVER drop magma cream.
    let (mut srv2, _c2) = boot();
    srv2.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv2.tp(N, 0.5, 201.0, 12.5);
    let killer2 = srv2.eid(N);
    for i in 0..24 {
        let eid = srv2.summon_eid(
            "minecraft:magma_cube",
            0.5 + (i % 4) as f64,
            201.0,
            0.5,
            "{Size:0,NoAI:1b}",
        );
        beichen_server::gameplay::mobs::hurt_mob(&mut srv2.server, eid, &src, 100.0, Some(killer2));
        srv2.tick_n(22);
    }
    let tiny_creams: i32 = srv2
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:magma_cream" => {
                Some(stack.count)
            }
            _ => None,
        })
        .sum();
    assert_eq!(tiny_creams, 0, "tiny magma cubes (size 1) must not drop magma cream");
}
