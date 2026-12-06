//! The species channel (`SpeciesView`) carries `TamableAnimal` state for every tamed pet, not just
//! the cat: the same snapshot is what a `TamableView` goal reads (`TamableAnimal,
//! 233-238`). A wolf, a cat and a parrot each fill it after a goal pass with their own tame flag,
//! owner and ordered-to-sit flag, and a species without the taming system (a cow) leaves it empty.
//!
//! The point of the test is the channel's shape: adding a tamed species must not add a slot to
//! `GoalCtx`. It reads the snapshot the server writes, `Mob.ai.state.species`, after a real tick.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "TamableSlot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// The `Owner` int array of the connected player's UUID, the NBT shape `summon` reads.
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    let w = [(u >> 96) as u32, (u >> 64) as u32, (u >> 32) as u32, u as u32];
    format!("[I;{},{},{},{}]", w[0] as i32, w[1] as i32, w[2] as i32, w[3] as i32)
}

/// Summons `kind` at (1.5, 201, 0.5) with `nbt` (a body without braces), returning its entity id.
fn summon(srv: &mut TestServer, kind: &str, nbt: &str) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let out = srv.cmd(&format!("summon {kind} 1.5 201.0 0.5 {{Sitting:1b,{nbt}}}"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing after summon"))
}

/// The `TamableAnimal` snapshot the server wrote for `eid` after its last goal pass:
/// `(tame, owner, ordered_to_sit)`, or `None` when the species does not fill the slot.
fn tamable_of(srv: &TestServer, eid: i32) -> Option<(bool, Option<u128>, bool)> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| {
        match &e.data {
            EntData::Mob(m) => m.ai.state.species.tamable.map(|t| (t.tame, t.owner, t.ordered_to_sit)),
            _ => None,
        }
    })
}

/// A tamed wolf owned by the player, ordered to sit, fills the tamable slot.
#[test]
fn a_tamed_wolf_fills_the_tamable_slot() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:wolf", &format!("Tame:1b,Owner:{owner}"));
    srv.tick();
    let got = tamable_of(&srv, eid).expect("a tamed wolf fills the tamable slot");
    assert!(got.0, "the wolf is tame");
    assert_eq!(got.1, Some(srv.player(N).identity.uuid.as_u128()), "the owner is the player");
    assert!(got.2, "Sitting:1b is orderedToSit");
}

/// A tamed parrot fills the same slot, with its own fields.
#[test]
fn a_tamed_parrot_fills_the_tamable_slot() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:parrot", &format!("Tame:1b,Owner:{owner}"));
    srv.tick();
    let got = tamable_of(&srv, eid).expect("a tamed parrot fills the tamable slot");
    assert!(got.0, "the parrot is tame");
    assert_eq!(got.1, Some(srv.player(N).identity.uuid.as_u128()), "the owner is the player");
    assert!(got.2, "Sitting:1b is orderedToSit");
}

/// A cat fills the tamable slot and its own pose slot; the two are separate fields of one view.
#[test]
fn a_cat_fills_the_tamable_and_the_cat_slots() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:cat", &format!("Tame:1b,Owner:{owner}"));
    srv.tick();
    let got = tamable_of(&srv, eid).expect("a cat fills the tamable slot");
    assert!(got.0 && got.2, "tame and ordered to sit");
    let pose = srv.server.overworld().entities.iter().find(|e| e.eid == eid).and_then(|e| {
        match &e.data {
            EntData::Mob(m) => Some(m.ai.state.species.cat.is_some()),
            _ => None,
        }
    });
    assert_eq!(pose, Some(true), "the cat's own pose slot is filled too");
}

/// A mob without the taming system leaves the slot empty: the channel is opt-in per species, not a
/// widening of every mob's state.
#[test]
fn an_untamable_mob_leaves_the_tamable_slot_empty() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "minecraft:cow", "");
    srv.tick();
    assert_eq!(tamable_of(&srv, eid), None, "a cow has no TamableAnimal state");
    // Fixture: the summoned mob really is a cow, so the empty slot is the species' answer, not a
    // missing entity.
    let is_cow = srv.server.overworld().entities.iter().any(|e| {
        e.eid == eid && matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Cow { .. }))
    });
    assert!(is_cow, "fixture: the summoned mob is a cow");
}
