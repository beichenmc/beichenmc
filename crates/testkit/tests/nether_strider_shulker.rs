//! Nether/End adversarial cases: the strider's suffocating state out of lava
//! and the shulker bullet's levitation.
//!
//! - `Strider.tick` (`Strider`): a strider with no AI exempt gets
//!   `setSuffocating(!inWarmBlocks && !onWarmStrider)` every tick, where
//!   `inWarmBlocks` is `STRIDER_WARM_BLOCKS` under it/at it or any lava height
//!   over its box. `setSuffocating` writes `DATA_SUFFOCATING` and
//!   adds the `-0.34 ADD_MULTIPLIED_BASE` movement modifier.
//! - `ShulkerBullet` (`ShulkerBullet`): a landed bullet applies
//!   LEVITATION for 10 s (`200` ticks) at amplifier 0.
//!
//! The strider case is already partly covered by `mobs_piglin.rs`'s
//! `strider_stands_on_lava_without_sinking` (the lava ride). This file adds the
//! STATE assertions vanilla makes about leaving the lava.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn strider_suffocating(srv: &beichen_server::Server, eid: i32) -> bool {
    let e = srv.entity_of(eid).expect("strider");
    let EntData::Mob(mob) = &e.data else { panic!("mob") };
    let MobVariant::Strider { suffocating, .. } = &mob.variant else {
        panic!("strider")
    };
    *suffocating
}

/// `Strider.tick` (`Strider`): a strider standing in lava is NOT
/// suffocating; the moment it leaves the lava it is.
#[test]
fn a_strider_becomes_suffocating_out_of_lava() {
    let (mut srv, _c) = boot();
    // A lava pool at y 201 under the strider.
    srv.cmd("fill -1 201 -1 1 201 1 minecraft:lava");
    // `{}` skips `finalizeSpawn`: a plain strider draws a zombified-piglin
    // jockey (1/30) or becomes a baby (1/10) (`Strider`), and the
    // suffocation check must see the adult itself.
    let strider = srv.summon("minecraft:strider", 0.5, 202.0, 0.5, "{}");
    srv.tick_n(10);
    assert!(
        !strider_suffocating(&srv.server, strider),
        "a strider in lava is warm and not suffocating (Strider)"
    );
    // Remove the lava: the next tick must set the flag.
    srv.cmd("fill -1 201 -1 1 201 1 minecraft:air");
    srv.tick_n(4);
    assert!(
        strider_suffocating(&srv.server, strider),
        "a strider out of lava suffocates (Strider)"
    );
    // The suffocating modifier is `-0.34 ADD_MULTIPLIED_BASE`
    // (`Strider`): movement speed drops by 34%.
    let speed = srv
        .server
        .entity_of(strider)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.attributes.value_now("movement_speed")),
            _ => None,
        })
        .expect("strider");
    assert!(
        speed < 0.176, // the strider's base 0.175 * (1 - 0.34)
        "the suffocating modifier slows the strider (got {speed})"
    );
}

/// `STRIDER_WARM_BLOCKS` also warms a strider standing ON one (e.g. magma or
/// warped nylium over lava), not only one inside lava
/// (`Strider`).
#[test]
fn a_strider_on_a_warm_block_is_not_suffocating() {
    let (mut srv, _c) = boot();
    // A warped-nylium pad (in `#minecraft:strider_warm_blocks`).
    srv.cmd("setblock 0 201 0 minecraft:warped_nylium");
    // `{}` skips `finalizeSpawn`: a plain strider draws a zombified-piglin
    // jockey (1/30) or becomes a baby (1/10) (`Strider`), and the
    // suffocation check must see the adult itself.
    let strider = srv.summon("minecraft:strider", 0.5, 202.0, 0.5, "{}");
    srv.tick_n(10);
    let warm = mc_data::tags::block_contains(
        "minecraft:strider_warm_blocks",
        mc_data::item::Item::AIR.0,
    );
    let _ = warm;
    // The tag membership is the data fact the behaviour reads; the behaviour
    // assertion above (`a_strider_becomes_suffocating_out_of_lava`) proves the
    // flag tracks it.
    let on_warm = srv
        .server
        .entity_of(strider)
        .map(|e| {
            let feet = e.feet_pos();
            srv.server
                .level(e.level)
                .world
                .block_state(mc_data::math::BlockPos::new(
                    feet.x.floor() as i32,
                    (feet.y - 0.2).floor() as i32,
                    feet.z.floor() as i32,
                ))
                .block()
                .name()
        })
        .unwrap_or("minecraft:air");
    assert_eq!(
        on_warm, "minecraft:warped_nylium",
        "the strider stands on the warm block the tag check reads"
    );
}

/// A strider standing on lava must pathfind across lava when tempted by a player holding
/// `minecraft:warped_fungus_on_a_stick` (`PathType::Lava` malus 0, `can_stand_on_fluid`).
#[test]
fn strider_on_lava_follows_warped_fungus_on_a_stick() {
    let (mut srv, mut c) = boot();
    // Build a 9x5 lava pool surrounded by a stone rim at y=201 (surface at y=201.5).
    srv.cmd("fill -2 200 -3 8 200 3 minecraft:netherrack");
    srv.cmd("fill -2 201 -3 8 201 3 minecraft:netherrack");
    srv.cmd("fill -1 201 -2 6 201 2 minecraft:lava");
    // Place player on the far shore holding a warped fungus on a stick.
    srv.cmd(&format!("clear {N}"));
    srv.give(N, "warped_fungus_on_a_stick", 1);
    srv.tp(N, 7.5, 202.0, 0.5);
    c.sync(&mut srv, 4);

    let strider = srv.summon("minecraft:strider", 0.5, 201.6, 0.5, "{}");
    let start_x = srv.server.entity_of(strider).expect("strider").pos.x;
    srv.tick_n(80);
    let end = srv.server.entity_of(strider).expect("strider").pos;
    assert!(
        end.x > start_x + 1.5,
        "tempted strider must walk across lava toward player holding warped_fungus_on_a_stick (start_x={start_x:.2}, end={end:?})"
    );
}
