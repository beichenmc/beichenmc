//! `FireworkRocketItem` (`FireworkRocketItem`) — `useOn` spawns the
//! rocket at the click location offset `clickedFace * 0.15` and shrinks
//! the stack; `use` while `isFallFlying` attaches the
//! elytra-boost rocket and consumes one (boost
//! `FireworkRocketEntity`), while a grounded `use` PASSes.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "RocketBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 2.5, 201.0, -2.5);
    (srv, c)
}

fn rockets(srv: &TestServer) -> Vec<(i32, Vec3, Option<i32>, Option<i32>)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Firework { owner, attached, .. } => Some((e.eid, e.pos, *owner, *attached)),
            _ => None,
        })
        .collect()
}

/// `useOn`: one rocket at `clickLocation + face * 0.15`, one item
/// consumed (the unconditional `shrink`, `FireworkRocketItem`);
/// the plain rocket (no explosions) rises and expires at its lifetime
/// (`10 * (1 + flightDuration) + rnd(6) + rnd(7)` ticks,
/// `FireworkRocketEntity`) without exploding anything.
#[test]
fn firework_use_on_spawns_a_rocket_at_the_click_location() {
    let (mut srv, mut c) = boot();
    srv.give(N, "firework_rocket", 8);
    c.hold(&mut srv, "firework_rocket");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "firework_rocket");

    // Click the platform-top block (2, 200, 0), face UP, cursor
    // (0.5, 0, 0.5): the click location is (2.5, 200, 0.5) and the rocket
    // spawns 0.15 up the face (`ROCKET_PLACEMENT_OFFSET`). The ack wait
    // may already run one physics tick, hence the 1e-3 slack.
    c.place(&mut srv, BlockPos::new(2, 200, 0), 1);
    let r = rockets(&srv);
    assert_eq!(r.len(), 1, "one rocket spawned: {r:?}");
    let (_, pos, owner, attached) = r[0];
    assert!(
        (pos.x - 2.5).abs() < 1e-3 && (pos.y - 200.15).abs() < 1e-3 && (pos.z - 0.5).abs() < 1e-3,
        "click + face * 0.15: {pos:?}"
    );
    assert_eq!(owner, Some(srv.eid(N)), "owned by the user");
    assert_eq!(attached, None, "free rocket, not attached");
    assert_eq!(srv.count_item(N, "firework_rocket"), before - 1, "one rocket consumed");

    // Lifetime is 20..33 ticks for flight duration 1 (the plain rocket's
    // default `minecraft:fireworks` component).
    srv.tick_n(45);
    assert!(rockets(&srv).is_empty(), "rocket expired at its lifetime");
}

/// `use`: grounded PASSes (nothing spawned, nothing consumed); while fall
/// flying the boost rocket attaches to the player and pushes their delta
/// along the look vector every tick.
#[test]
fn firework_use_boosts_a_fall_flying_player() {
    let (mut srv, mut c) = boot();
    srv.give(N, "firework_rocket", 8);
    c.hold(&mut srv, "firework_rocket");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "firework_rocket");

    // On the ground: `InteractionResult.PASS` (`FireworkRocketItem`).
    c.use_item(&mut srv, 0);
    assert!(rockets(&srv).is_empty(), "grounded use PASSes");
    assert_eq!(srv.count_item(N, "firework_rocket"), before, "PASS consumes nothing");

    // `player.isFallFlying()` — the pose is client-driven in vanilla
    // (the local rocket simulates the boost there too); set it
    // server-side and look straight up so the boost has a +y look vector.
    // `use_item` applies the packet's rotation first (`handleUseItem`).
    c.look_at(&mut srv, Vec3::new(2.5, 203.0, -2.5));
    let eid = srv.eid(N);
    srv.player_mut(N).pose = beichen_player::pose::FALL_FLYING;
    c.use_item(&mut srv, 0);
    let r = rockets(&srv);
    assert_eq!(r.len(), 1, "boost rocket spawned: {r:?}");
    assert_eq!(r[0].3, Some(eid), "attached to the player");
    assert_eq!(r[0].2, Some(eid), "owned by the player");
    assert_eq!(srv.count_item(N, "firework_rocket"), before - 1, "one rocket consumed");

    // `FireworkRocketEntity`: delta grows toward
    // `look * 1.5` each tick — after one boost tick it points up.
    c.sync(&mut srv, 1);
    let d = srv.player(N).delta;
    assert!(d.y > 0.0, "boost pushed the player up: {d:?}");
}

/// `FireworkRocketEntity.tick` plays the launch sound once, on the first tick,
/// unless the rocket is silent (`FireworkRocketEntity`). `explode`
/// sends only event 17; the blast is played client-side with the rocket's own
/// silent flag, so the server sends no blast `Sound` for either.
#[test]
fn silent_firework_rocket_plays_no_launch_sound_and_no_server_blast() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let stack = ItemStack {
        item: Item::from_name("minecraft:firework_rocket").expect("firework rocket"),
        count: 1,
        patch: Default::default(),
    };
    let at = |x: f64| Vec3::new(x, 202.0, 0.5);
    entities::spawn_firework(&mut srv.server, LevelId::OVERWORLD, at(2.5), None, None, &stack);
    let silent = entities::spawn_firework(&mut srv.server, LevelId::OVERWORLD, at(4.5), None, None, &stack);
    // Set before any tick, so the first-tick launch branch sees the flag.
    srv.server.entity_of_mut(silent).expect("the silent rocket is tracked").silent = true;
    c.clear_journal();
    srv.tick_n(45);
    c.sync(&mut srv, 4);
    let heard = |name: &str| {
        c.all::<wp::Sound>().iter().filter(|s| s.sound == SoundEvent::named(name)).count()
    };
    assert_eq!(heard("minecraft:entity.firework_rocket.launch"), 1, "only the plain rocket launches");
    assert_eq!(heard("minecraft:entity.firework_rocket.blast"), 0, "no server blast; the client plays it from event 17");
    assert!(rockets(&srv).is_empty(), "both rockets expired");
}

/// `FireworkRocketEntity.tick` (`FireworkRocketEntity`): an attached
/// rocket rides its player at `getHandHoldingItemAngle` (`Entity`,
/// `yRot ± 80` scaled 0.5: right `+80`, left `-80`) only while the player is
/// fall-flying; a player who stopped gliding keeps the rocket on his position
/// (`handAngle = Vec3.ZERO`). Looking along +z (yaw 0) makes the x offset
/// `∓0.5·sin 80° ≈ ∓0.492` for the right and left hand.
#[test]
fn an_attached_rocket_offsets_by_the_main_arm_only_while_gliding() {
    let (mut srv, mut c) = boot();
    srv.give(N, "firework_rocket", 8);
    c.hold(&mut srv, "firework_rocket");
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3::new(2.5, 201.0, -1.5));
    srv.player_mut(N).pose = beichen_player::pose::FALL_FLYING;
    c.use_item(&mut srv, 0);
    let rocket_dx = |srv: &TestServer| {
        let r = rockets(srv);
        assert_eq!(r.len(), 1, "boost rocket spawned: {r:?}");
        r[0].1.x - srv.player(N).pos.x
    };

    srv.player_mut(N).main_hand = 1;
    c.sync(&mut srv, 1);
    let right = rocket_dx(&srv);
    assert!((right + 0.5 * 80f64.to_radians().sin()).abs() < 0.01, "right hand offset {right}");

    srv.player_mut(N).main_hand = 0;
    c.sync(&mut srv, 1);
    let left = rocket_dx(&srv);
    assert!((left - 0.5 * 80f64.to_radians().sin()).abs() < 0.01, "left hand offset {left}");

    srv.player_mut(N).pose = beichen_player::pose::STANDING;
    c.sync(&mut srv, 1);
    let standing = rocket_dx(&srv);
    assert!(standing.abs() < 0.01, "a non-gliding player keeps the rocket on him: {standing}");
}

#[test]
fn summoned_firework_int_array_colors_damages_nearby_mob() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let husk = srv.summon_eid("minecraft:husk", 2.5, 201.0, 0.5, "{NoAI:1b,Health:20.0f}");
    let out = srv.cmd(
        r#"summon minecraft:firework_rocket 2.5 201.0 0.5 {LifeTime:2,FireworksItem:{id:"minecraft:firework_rocket",count:1,components:{"minecraft:fireworks":{flight_duration:1,explosions:[{shape:"small_ball",colors:[I;16711680]}]}}}}"#,
    );
    assert!(out.contains("Summoned"), "firework summon: {out}");
    srv.tick_n(10);
    let hp = match &srv.server.entity_of(husk).expect("husk alive").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    };
    assert!(
        hp < 20.0,
        "summoned firework_rocket with IntArray colors must deal AoE damage on detonation (husk hp={hp})"
    );
}
