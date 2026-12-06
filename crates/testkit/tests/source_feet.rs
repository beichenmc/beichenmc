//! A hit with no raw source position reports its direct entity's feet as the source position
//! (`DamageSource.getSourcePosition`, `DamageSource`: `directEntity.position()`, and `Entity.position()`
//! is the feet). The wire sends only the raw position (`ClientboundDamageEventPacket`), so this is the value
//! the shield and knockback read. Ours used the physics centre for mob melee until the centre was replaced by the feet.
//!
//! - An arrow is the direct entity (`DamageSources.arrow`, `DamageSources`).
//! - A zombie's melee is `mobAttack(this)` (`DamageSources`).

use beichen_player::entity::store::EntData;
use beichen_player::GAMEMODE_SURVIVAL;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "SourceFeet";
const FEET_Y: f64 = 201.0;
/// Arrow store centre offset above its feet (`default_half_extents` 0.25).
const ARROW_HALF_Y: f64 = 0.25;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 23000");
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    srv.settle_entities();
    (srv, c)
}

/// An ownerless arrow fired at the player: the player is the victim, so the arrow must not have the player as owner
/// (arrows never hit their owner). The logged source position is the arrow's feet; its centre is 0.25 above that, so
/// the tolerance separates the two.
#[test]
fn an_arrow_hit_reports_the_arrow_feet_as_its_source_position() {
    let (mut srv, _c) = boot();
    srv.server.clear_player_damage_log();
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: None,
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(-1.0, FEET_Y + ARROW_HALF_Y, 0.5),
        Vec3::new(3.0, 0.0, 0.0),
        0.0,
        0.0,
        None,
    );
    srv.tick_until("the arrow hits the player", 40, |s| {
        s.player_damage_log().iter().any(|d| d.damage_type == "minecraft:arrow")
    });
    let hit = srv
        .server
        .player_damage_log()
        .iter()
        .find(|d| d.damage_type == "minecraft:arrow")
        .expect("an arrow damage entry");
    let sp = hit.source_pos.expect("a direct entity gives a source position");
    assert!(
        (sp.y - FEET_Y).abs() < 0.1,
        "the arrow's source position is its feet (y {FEET_Y}), not its centre (y {}): got {}",
        FEET_Y + ARROW_HALF_Y,
        sp.y
    );
}

/// A zombie's melee is `mobAttack(this)`: the zombie is the direct entity, so the logged source position is its feet.
/// Its physics centre is about 0.98 above them, which this tolerance rejects.
#[test]
fn a_zombie_melee_hit_reports_the_zombie_feet_as_its_source_position() {
    let (mut srv, _c) = boot();
    let zombie = srv.summon_eid("minecraft:zombie", 1.5, FEET_Y, 0.5, "");
    srv.server.clear_player_damage_log();
    srv.tick_until("the zombie hits the player", 300, |s| {
        s.player_damage_log().iter().any(|d| d.attacker == Some(zombie))
    });
    let hit = srv
        .server
        .player_damage_log()
        .iter()
        .find(|d| d.attacker == Some(zombie))
        .expect("a zombie damage entry");
    assert_eq!(hit.damage_type, "minecraft:mob_attack", "a zombie's melee is mob_attack");
    let sp = hit.source_pos.expect("a direct entity gives a source position");
    assert!(
        (sp.y - FEET_Y).abs() < 0.05,
        "the zombie's source position is its feet (y {FEET_Y}), not its centre: got {}",
        sp.y
    );
}
