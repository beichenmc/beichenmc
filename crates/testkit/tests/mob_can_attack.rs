//! `Mob.asValidTarget` (`Mob`) stores a target only when this mob's `canAttack` accepts it, and the class
//! overrides apply: `Mob.canAttack` refuses a ghast (`Mob`), `IronGolem.canAttack` refuses a creeper
//! (`IronGolem`), `Dolphin.canAttack` refuses everything while a baby (`Dolphin`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::set_mob_target;
use beichen_testkit::TestServer;

fn setup() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv
}

/// The entity id of the first live entity of `type_name` standing at `x`.
fn eid_at(srv: &TestServer, type_name: &str, x: f64) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == type_name && (e.pos.x - x).abs() < 0.01)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name} at x={x}"))
}

fn target_of(srv: &TestServer, eid: i32) -> Option<i32> {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.ai.state.target.map(|r| r.id),
        _ => None,
    }
}

#[test]
fn a_mob_never_targets_a_ghast() {
    let mut srv = setup();
    srv.cmd("summon minecraft:zombie 2.5 201.0 2.5 {NoAI:1b}");
    srv.cmd("summon minecraft:ghast 6.5 201.0 2.5 {NoAI:1b}");
    let (zombie, ghast) = (eid_at(&srv, "minecraft:zombie", 2.5), eid_at(&srv, "minecraft:ghast", 6.5));
    set_mob_target(&mut srv.server, zombie, Some(ghast));
    assert_eq!(target_of(&srv, zombie), None, "Mob.canAttack refuses a ghast (Mob)");
}

#[test]
fn a_zombie_still_targets_a_cow() {
    let mut srv = setup();
    srv.cmd("summon minecraft:zombie 2.5 201.0 2.5 {NoAI:1b}");
    srv.cmd("summon minecraft:cow 6.5 201.0 2.5 {NoAI:1b}");
    let (zombie, cow) = (eid_at(&srv, "minecraft:zombie", 2.5), eid_at(&srv, "minecraft:cow", 6.5));
    set_mob_target(&mut srv.server, zombie, Some(cow));
    assert_eq!(target_of(&srv, zombie), Some(cow), "an ordinary valid target is still stored");
}

#[test]
fn an_iron_golem_never_targets_a_creeper() {
    let mut srv = setup();
    srv.cmd("summon minecraft:iron_golem 2.5 201.0 2.5 {NoAI:1b}");
    srv.cmd("summon minecraft:creeper 6.5 201.0 2.5 {NoAI:1b}");
    let (golem, creeper) = (eid_at(&srv, "minecraft:iron_golem", 2.5), eid_at(&srv, "minecraft:creeper", 6.5));
    set_mob_target(&mut srv.server, golem, Some(creeper));
    assert_eq!(target_of(&srv, golem), None, "IronGolem.canAttack refuses a creeper (IronGolem)");
}

#[test]
fn a_baby_dolphin_targets_nothing() {
    let mut srv = setup();
    srv.cmd("summon minecraft:dolphin 2.5 201.0 2.5 {NoAI:1b,Age:-24000}");
    srv.cmd("summon minecraft:cow 6.5 201.0 2.5 {NoAI:1b}");
    let (dolphin, cow) = (eid_at(&srv, "minecraft:dolphin", 2.5), eid_at(&srv, "minecraft:cow", 6.5));
    set_mob_target(&mut srv.server, dolphin, Some(cow));
    assert_eq!(target_of(&srv, dolphin), None, "Dolphin.canAttack refuses while a baby (Dolphin)");
}


/// `Warden.canAttack` is `canTargetEntity` (`Warden`): an armor stand is never a target.
#[test]
fn a_warden_never_targets_an_armor_stand() {
    let mut srv = setup();
    srv.cmd("summon minecraft:warden 2.5 201.0 2.5 {NoAI:1b}");
    srv.cmd("summon minecraft:armor_stand 6.5 201.0 2.5");
    let (warden, stand) = (eid_at(&srv, "minecraft:warden", 2.5), eid_at(&srv, "minecraft:armor_stand", 6.5));
    set_mob_target(&mut srv.server, warden, Some(stand));
    assert_eq!(target_of(&srv, warden), None, "canTargetEntity refuses an ARMOR_STAND (Warden)");
}