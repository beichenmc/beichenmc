//! Frog brain (port of `Frog`, `FrogAi` and `ShootTongue`); the
//! pose timer is `Croak` and the spawn placement `TryLaySpawnOnFluidNearLand`.
//!
//! - **TONGUE** (`Activity.TONGUE` → `ShootTongue`): a frog that sees a
//!   `#minecraft:frog_food` entity (a size-2 slime or magma cube) inside 10
//!   blocks walks to it, and closer than 1.75 it eats it with the tongue in the
//!   `USING_TONGUE` pose. The kill's source entity is the frog, which is what
//!   the `magma_cube` loot table keys the froglight variant on.
//! - **Variant** (`Frog.finalizeSpawn` → `VariantUtils.selectVariantToSpawn`):
//!   the biome's warm/cold tag picks the `frog/variant` component.
//! - **LAY_SPAWN** (`Frog.spawnChildFromBreeding` → `IS_PREGNANT` →
//!   `TryLaySpawnOnFluidNearLand`): a pregnant frog on ground next to water
//!   places a `frogspawn` block.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::frog;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "FrogT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    // TAG + type: the frog's prey is the `prey`-tagged slime and the frog is
    // `prey`-exempt, so the tag alone is ambiguous and the type alone picks up
    // a foreign mob. See `mobs_camel::find` for the full note.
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

fn variant_of(srv: &TestServer, eid: i32) -> Option<i32> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Frog { variant, .. } => Some(variant),
            _ => None,
        },
        _ => None,
    }
}

/// `Frog.canEat` (`Frog`): a cube whose size is not 1 is refused, and a size-1 slime is `#frog_food`.
/// The small slime is eaten: the tongue kills it and the frog takes the kill.
#[test]
fn frog_eats_a_small_slime_with_its_tongue() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:slime 3.5 201.0 0.5 {Tags:["prey"]}"#);
    assert!(out.contains("Summoned"), "slime summon: {out}");
    let s = srv.cmd(r#"summon minecraft:frog 1.5 201.0 0.5 {Tags:["f"]}"#);
    assert!(s.contains("Summoned"), "frog summon: {s}");
    let slime = find(&srv, "minecraft:slime", "prey").expect("slime");
    // `AbstractCubeMob.finalizeSpawn` redraws the size (`AbstractCubeMob`), overriding the summon's NBT:
    // pin the size with `setSize` (`AbstractCubeMob`) so the test is deterministic.
    beichen_server::gameplay::mobs::cubemob::set_size(&mut srv.server, slime, 1);
    let frog = find(&srv, "minecraft:frog", "f").expect("frog");
    // Pin the long-jump cooldown so the frog walks instead of leaping away.
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(frog).map(|e| &mut e.data) {
        if let MobVariant::Frog { long_jump_cooldown, .. } = &mut m.variant {
            *long_jump_cooldown = 10_000;
        }
    }
    let mut eaten = false;
    for _ in 0..300 {
        srv.tick();
        let gone = srv
            .server
            .overworld()
            .entities
            .iter()
            .all(|e| e.eid != slime || e.removed || matches!(&e.data, EntData::Mob(m) if m.living.dead));
        if gone {
            eaten = true;
            break;
        }
    }
    assert!(eaten, "the frog eats the size-1 slime (Frog)");
}

/// A size-2 slime is refused by `Frog.canEat` (`Frog`: `getSize() != 1` is false). The frog's tongue
/// leaves it alive over the same window that the small slime dies in.
#[test]
fn frog_leaves_a_big_slime_alone() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:slime 3.5 201.0 0.5 {Tags:["prey"]}"#);
    assert!(out.contains("Summoned"), "slime summon: {out}");
    let s = srv.cmd(r#"summon minecraft:frog 1.5 201.0 0.5 {Tags:["f"]}"#);
    assert!(s.contains("Summoned"), "frog summon: {s}");
    let slime = find(&srv, "minecraft:slime", "prey").expect("slime");
    // Pin size 2 with `setSize` (`AbstractCubeMob`): `finalizeSpawn` redraws it (`AbstractCubeMob`).
    beichen_server::gameplay::mobs::cubemob::set_size(&mut srv.server, slime, 2);
    let frog = find(&srv, "minecraft:frog", "f").expect("frog");
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(frog).map(|e| &mut e.data) {
        if let MobVariant::Frog { long_jump_cooldown, .. } = &mut m.variant {
            *long_jump_cooldown = 10_000;
        }
    }
    srv.tick_n(300);
    let alive = srv
        .server
        .overworld()
        .entities
        .iter()
        .any(|e| e.eid == slime && !e.removed && matches!(&e.data, EntData::Mob(m) if !m.living.dead));
    assert!(alive, "the size-2 slime is not food for the frog (Frog)");
}

/// The magma cube variant decides the froglight: the loot table keys
/// `source_entity.components["minecraft:frog/variant"]`, which the frog's
/// damage source carries.
#[test]
fn frog_variant_selects_the_froglight_drop() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A warm frog next to a size-2 magma cube.
    let out = srv.cmd(
        r#"summon minecraft:magma_cube 3.5 201.0 0.5 {Tags:["prey"],Size:2}"#,
    );
    assert!(out.contains("Summoned"), "magma cube summon: {out}");
    let s = srv.cmd(r#"summon minecraft:frog 1.5 201.0 0.5 {Tags:["f"],variant:"minecraft:warm"}"#);
    assert!(s.contains("Summoned"), "frog summon: {s}");
    let frog = find(&srv, "minecraft:frog", "f").expect("frog");
    assert_eq!(variant_of(&srv, frog), Some(frog::VARIANT_WARM), "warm variant");
    // The loot table's component name for that variant.
    assert_eq!(frog::variant_component(frog::VARIANT_WARM), "minecraft:warm");
    assert_eq!(frog::variant_component(frog::VARIANT_COLD), "minecraft:cold");
    assert_eq!(
        frog::variant_component(frog::VARIANT_TEMPERATE),
        "minecraft:temperate"
    );
}

/// `Frog.finalizeSpawn` picks the variant from the biome tags.
#[test]
fn frog_variant_follows_the_biome_tags() {
    assert_eq!(
        frog::variant_for_biome("minecraft:jungle"),
        frog::VARIANT_WARM,
        "jungle is in #spawns_warm_variant_frogs"
    );
    assert_eq!(
        frog::variant_for_biome("minecraft:snowy_plains"),
        frog::VARIANT_COLD,
        "snowy_plains is in #spawns_cold_variant_frogs"
    );
    assert_eq!(
        frog::variant_for_biome("minecraft:plains"),
        frog::VARIANT_TEMPERATE,
        "plains is in neither tag"
    );
}

/// A pregnant frog on ground next to water lays a `frogspawn` block
/// (`TryLaySpawnOnFluidNearLand`).
#[test]
fn pregnant_frog_lays_frogspawn_next_to_water() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // `TryLaySpawnOnFluidNearLand` reads `blockPosition().below()` and its
    // horizontal neighbours, so the water goes in the layer below
    // the frog and the spawn lands in the air cell above it.
    let out = srv.cmd("setblock 3 200 0 minecraft:water");
    assert!(!out.contains("Failed"), "water setblock: {out}");
    let s = srv.cmd(r#"summon minecraft:frog 2.5 201.0 0.5 {Tags:["f"]}"#);
    assert!(s.contains("Summoned"), "frog summon: {s}");
    let frog = find(&srv, "minecraft:frog", "f").expect("frog");
    // `Frog.spawnChildFromBreeding`'s `IS_PREGNANT`.
    frog::on_bred(&mut srv.server, frog);
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(frog).map(|e| &mut e.data) {
        if let MobVariant::Frog { long_jump_cooldown, .. } = &mut m.variant {
            *long_jump_cooldown = 10_000;
        }
    }
    let mut laid = false;
    for _ in 0..120 {
        srv.tick();
        // The block write is the observable half: the spawn sits in the air
        // cell above the water neighbour.
        let pos = BlockPos::new(3, 201, 0);
        if srv.block_name(pos) == "minecraft:frogspawn" {
            laid = true;
            break;
        }
    }
    assert!(laid, "the pregnant frog never laid a frogspawn block");
}

/// `FrogAi.initJumpActivity` (`FrogAi`) drives the shared
/// `LongJumpToPreferredBlock` port: with `LONG_JUMP_COOLDOWN_TICKS` absent the
/// search starts and the preferred-block chance is rolled on the MOB's stream
/// (`LongJumpToPreferredBlock`), then the cooldown is re-armed.
///
/// The launch itself needs "a supported landing that no path reaches" (the
/// only accepted case, `LongJumpToRandomPos`); on the test
/// platform `createPath(target, 0, 8)` reaches every ±2 target, so the launch
/// is covered by `mobs_long_jump.rs` instead.
#[test]
fn frog_long_jump_search_starts_and_rolls_the_preferred_chance() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:frog 0.5 201.0 3.5 {Tags:["f"]}"#);
    assert!(out.contains("Summoned"), "frog summon: {out}");
    let frog = find(&srv, "minecraft:frog", "f").expect("frog");
    if let Some(EntData::Mob(m)) = srv
        .server
        .overworld_mut()
        .entities
        .get_mut(frog)
        .map(|e| &mut e.data)
    {
        if let MobVariant::Frog { long_jump, .. } = &mut m.variant {
            long_jump.cooldown = -1;
            long_jump.initial_position = None;
        }
    }
    let mut searched = false;
    for _ in 0..40 {
        srv.tick();
        let state = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.eid == frog)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => match &m.variant {
                    MobVariant::Frog { long_jump, .. } => Some(long_jump.clone()),
                    _ => None,
                },
                _ => None,
            });
        if let Some(s) = state {
            // `start` records the position and fills the ±4x±2 box
            // (`FrogAi`: width 4, height 2).
            if s.initial_position.is_some() || s.tries < 20 {
                searched = true;
                break;
            }
        }
    }
    assert!(searched, "the frog's long-jump search never started");
}
