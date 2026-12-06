//! `Fox.finalizeSpawn` (`Fox`): the variant is `Variant.byBiome` (`Fox`), the snow fox in the
//! `spawns_snow_foxes` biomes and the red fox elsewhere. It is set in `create_mob` before `registerGoals`, so the prey goals
//! of that variant are the ones `setTargetGoals` builds (`Fox`). A natural spawn goes through that path.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelId;
use mc_data::math::Vec3;

const N: &str = "FoxVariant";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, -14.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// A natural fox spawned in the given biome; returns its variant (`0` red, `1` snow).
fn natural_fox_kind(biome: &str) -> i32 {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("fillbiome -15 195 -15 15 215 15 {biome}"));
    let eid = beichen_server::gameplay::mobs::spawn_mob_with_reason(
        &mut srv.server,
        LevelId(0),
        "minecraft:fox",
        Vec3::new(8.5, 201.0, 0.5),
        "natural",
    )
    .expect("the fox spawns");
    match &srv.server.entity_of(eid).expect("fox").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Fox { kind, .. } => kind,
            _ => panic!("not a fox"),
        },
        _ => panic!("fox is not a mob"),
    }
}

#[test]
fn a_natural_fox_on_snowy_plains_is_the_snow_variant() {
    assert_eq!(natural_fox_kind("minecraft:snowy_plains"), 1, "Variant.byBiome picks SNOW in spawns_snow_foxes (Fox)");
}

#[test]
fn a_natural_fox_on_plains_is_the_red_variant() {
    assert_eq!(natural_fox_kind("minecraft:plains"), 0, "Variant.byBiome picks RED elsewhere (Fox)");
}

/// The kind of the fox a `/summon` command created in the given biome (the command runs at the test's floor position).
fn summoned_fox_kind(biome: &str, command: &str) -> i32 {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("fillbiome -15 195 -15 15 215 15 {biome}"));
    srv.cmd(command);
    srv.tick_n(2);
    let fox = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:fox")
        .map(|e| e.eid)
        .expect("the summoned fox");
    match &srv.server.entity_of(fox).expect("fox").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Fox { kind, .. } => kind,
            _ => panic!("not a fox"),
        },
        _ => panic!("fox is not a mob"),
    }
}

/// `/summon` without an NBT argument finalizes (`SummonCommand`), so `Fox.finalizeSpawn` picks the biome variant.
#[test]
fn a_plain_summoned_fox_on_snowy_plains_is_the_snow_variant() {
    assert_eq!(
        summoned_fox_kind("minecraft:snowy_plains", "summon minecraft:fox 8.5 201.0 0.5"),
        1,
        "the plain /summon finalizes and takes the biome variant (Fox)"
    );
}

/// An NBT `/summon` runs with `finalize = false` (`SummonCommand`), so no biome variant; an explicit `Type` loads.
#[test]
fn an_nbt_summoned_fox_loads_its_type_and_skips_the_biome() {
    assert_eq!(
        summoned_fox_kind("minecraft:snowy_plains", "summon minecraft:fox 8.5 201.0 0.5 {Type:\"snow\"}"),
        1,
        "Type:\"snow\" loads the snow variant"
    );
    assert_eq!(
        summoned_fox_kind("minecraft:snowy_plains", "summon minecraft:fox 8.5 201.0 0.5 {}"),
        0,
        "an NBT summon without Type keeps the default red variant (Fox, finalize off)"
    );
}
