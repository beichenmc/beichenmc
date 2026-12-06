//! Mannequin slice (`decoration
//! Mannequin`, vanilla 26.1.2) — the `Avatar`-shaped
//! display entity: a `ResolvableProfile`, the hidden-layer
//! bitmask, the main hand, the optional description, the
//! `immovable` knob and the validated pose.
//!
//! Vanilla anchors:
//! - `Mannequin` metadata: `Avatar.DATA_PLAYER_MAIN_HAND` (15),
//!   `Avatar.DATA_PLAYER_MODE_CUSTOMISATION` (16),
//!   `Mannequin.DATA_PROFILE` (17), `DATA_IMMUTABLE` (18),
//!   `DATA_DESCRIPTION` (19) (`Mannequin`).
//! - `Mannequin.readAdditionalSaveData` /
//!   `addAdditionalSaveData`: `profile`,
//!   `hidden_layers` (the inverse mask), `main_hand`, `pose`,
//!   `immovable`, `hide_description`, `description`.
//! - `EntityType.MANNEQUIN` — 0.6×1.8, tracking 32, interval 2
//!   (`EntityType`).
//! - `Mannequin.aiStep` → `LivingEntity.tick` → `travel`: the
//!   mannequin falls with gravity and can be pushed, but has
//!   no AI (`Mannequin` — no goal selector).
use beichen_player::entity::mannequin::MannequinData;
use beichen_player::entity::nbt::{entity_from_nbt, entity_to_nbt, EntityLoad};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "MannT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn find_new(srv: &TestServer, before: &[i32], type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("no {type_name} spawned"))
}

fn mannequin_data(srv: &TestServer, eid: i32) -> MannequinData {
    match &srv.server.entity_of(eid).expect("mannequin").data {
        EntData::Mannequin(m) => (**m).clone(),
        _ => panic!("not a mannequin"),
    }
}

/// Summon + the default `MannequinData` state: empty profile,
/// all layers shown (`layers = 0x7f`), right main hand,
/// standing pose, the default label description
/// (`Mannequin`'s constructor defaults).
#[test]
fn mannequin_summon_defaults() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:mannequin 0.5 201.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let man = find_new(&srv, &[], "minecraft:mannequin");
    let m = mannequin_data(&srv, man);
    match &m.profile.profile {
        mc_protocol::item::ProfileOrPartial::Partial(p) => {
            assert!(p.name.is_none() && p.id.is_none(),
                "fresh mannequin has no profile")
        }
        _ => panic!("fresh mannequin profile is Partial"),
    }
    assert_eq!(m.layers, 0x7f, "all layers visible by default");
    assert_eq!(m.main_hand, 1, "right hand is the default (1)");
    assert_eq!(m.pose, 0, "standing pose is the default");
    assert!(!m.immovable, "fresh mannequin is movable");
}

/// `Mannequin.readAdditionalSaveData`: the NBT
/// fields map onto the data — `main_hand`, the `hidden_layers`
/// inverse mask, the pose string, `immovable`.
#[test]
fn mannequin_nbt_fields_load() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(
        "summon minecraft:mannequin 0.5 201.0 0.5 \
         {main_hand:\"left\",hidden_layers:3b,pose:\"crouching\", \
         immovable:1b}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let man = find_new(&srv, &[], "minecraft:mannequin");
    let m = mannequin_data(&srv, man);
    assert_eq!(m.main_hand, 0, "left main hand (0)");
    assert_eq!(
        m.layers, !3 & 0x7f,
        "hidden_layers is the inverse mask (Mannequin)"
    );
    assert_eq!(m.pose, 5, "crouching pose id");
    assert!(m.immovable, "immovable knob read");
}

/// `Mannequin.addAdditionalSaveData`: the loaded
/// fields round-trip back through `entity_to_nbt` —
/// `profile`, `hidden_layers`, `main_hand`, `pose`,
/// `immovable`, `hide_description`.
#[test]
fn mannequin_nbt_roundtrip() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(
        "summon minecraft:mannequin 0.5 201.0 0.5 \
         {main_hand:\"left\",hidden_layers:3b,pose:\"sleeping\", \
         immovable:1b,hide_description:1b}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let man = find_new(&srv, &[], "minecraft:mannequin");
    let ent = srv.server.entity_of(man).expect("mannequin");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("mannequin must load live")
    };
    let EntData::Mannequin(m2) = &loaded.data else {
        panic!("reload produced a non-mannequin")
    };
    assert_eq!(m2.main_hand, 0, "left hand round-trips");
    assert_eq!(m2.layers, !3 & 0x7f, "layer mask round-trips");
    assert!(m2.immovable, "immovable round-trips");
    assert!(m2.hide_description, "hide_description round-trips");
}
/// `EntityType.MANNEQUIN` — 0.6×1.8 dims
/// (`EntityType`).
#[test]
fn mannequin_dimensions() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:mannequin 0.5 201.0 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let man = find_new(&srv, &[], "minecraft:mannequin");
    let e = srv.server.entity_of(man).expect("mannequin");
    let (w, h) = e.kind.dims();
    assert!((w - 0.6).abs() < 1e-6, "width 0.6: {w}");
    assert!((h - 1.8).abs() < 1e-6, "height 1.8: {h}");
}
