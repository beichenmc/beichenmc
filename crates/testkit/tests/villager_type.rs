//! Villager type by biome: `VillagerDataHolder.finalizeVillagerType`
//! (`VillagerDataHolder`) on every `finalizeSpawn`,
//! `VillagerType.byBiome` (`VillagerType`), the
//! finalized guard, and the breeding type roll
//! (`Villager.getBreedOffspring`, `Villager`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;

const N: &str = "VillagerType";

/// `VillagerType.BY_BIOME` (`VillagerType`), every entry, plus
/// plains (not in the map: `DEFAULT_TYPE`).
const BY_BIOME: &[(&str, &str)] = &[
    ("minecraft:badlands", "minecraft:desert"),
    ("minecraft:desert", "minecraft:desert"),
    ("minecraft:eroded_badlands", "minecraft:desert"),
    ("minecraft:wooded_badlands", "minecraft:desert"),
    ("minecraft:bamboo_jungle", "minecraft:jungle"),
    ("minecraft:jungle", "minecraft:jungle"),
    ("minecraft:sparse_jungle", "minecraft:jungle"),
    ("minecraft:savanna_plateau", "minecraft:savanna"),
    ("minecraft:savanna", "minecraft:savanna"),
    ("minecraft:windswept_savanna", "minecraft:savanna"),
    ("minecraft:deep_frozen_ocean", "minecraft:snow"),
    ("minecraft:frozen_ocean", "minecraft:snow"),
    ("minecraft:frozen_river", "minecraft:snow"),
    ("minecraft:ice_spikes", "minecraft:snow"),
    ("minecraft:snowy_beach", "minecraft:snow"),
    ("minecraft:snowy_taiga", "minecraft:snow"),
    ("minecraft:snowy_plains", "minecraft:snow"),
    ("minecraft:grove", "minecraft:snow"),
    ("minecraft:snowy_slopes", "minecraft:snow"),
    ("minecraft:frozen_peaks", "minecraft:snow"),
    ("minecraft:jagged_peaks", "minecraft:snow"),
    ("minecraft:swamp", "minecraft:swamp"),
    ("minecraft:mangrove_swamp", "minecraft:swamp"),
    ("minecraft:old_growth_spruce_taiga", "minecraft:taiga"),
    ("minecraft:old_growth_pine_taiga", "minecraft:taiga"),
    ("minecraft:windswept_gravelly_hills", "minecraft:taiga"),
    ("minecraft:windswept_hills", "minecraft:taiga"),
    ("minecraft:taiga", "minecraft:taiga"),
    ("minecraft:windswept_forest", "minecraft:taiga"),
    ("minecraft:plains", "minecraft:plains"),
    ("minecraft:forest", "minecraft:plains"),
];

#[derive(Debug, Clone)]
struct VillagerRow {
    eid: i32,
    age: i32,
    kind: String,
    profession: String,
    finalized: bool,
}

fn villagers(srv: &TestServer) -> Vec<VillagerRow> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| {
            let EntData::Mob(mob) = &e.data else { return None };
            let MobVariant::Villager { kind, profession, finalized, .. } = &mob.variant else {
                return None;
            };
            Some(VillagerRow {
                eid: e.eid,
                age: mob.age,
                kind: kind.clone(),
                profession: profession.clone(),
                finalized: *finalized,
            })
        })
        .collect()
}

/// Stamp every biome cell of the section that holds `y = 201` in chunk
/// (0, 0) with `biome` — the spawn column the tests summon into.
fn set_biome(srv: &mut TestServer, biome: &str) {
    let id = mc_data::synced::biome_id(biome).expect("biome registry id");
    let lc = srv
        .server
        .overworld_mut()
        .world
        .chunks
        .get_mut(&ChunkPos::new(0, 0))
        .expect("spawn chunk loaded");
    let idx = lc.chunk.section_index(201).expect("section holding y 201");
    let section = lc.chunk.section_mut(idx).expect("section present");
    for qx in 0..4 {
        for qy in 0..4 {
            for qz in 0..4 {
                section.biomes.set(qx, qy, qz, id);
            }
        }
    }
}

fn bed(srv: &mut TestServer, x: i32) {
    srv.cmd(&format!("setblock {x} 201 0 minecraft:red_bed[part=head,facing=south]"));
    srv.cmd(&format!("setblock {x} 201 -1 minecraft:red_bed[part=foot,facing=south]"));
}

/// Summon one villager and return its row (the one new eid). An empty `nbt`
/// is a bare `/summon`, which runs `finalizeSpawn`; a compound skips it
/// (`SummonCommand`).
fn summon_villager(srv: &mut TestServer, at: &str, nbt: &str) -> VillagerRow {
    let before: Vec<i32> = villagers(srv).iter().map(|v| v.eid).collect();
    let cmd = if nbt.is_empty() {
        format!("summon minecraft:villager {at}")
    } else {
        format!("summon minecraft:villager {at} {nbt}")
    };
    let out = srv.cmd(&cmd);
    assert!(out.contains("Summoned"), "summon failed: {out}");
    villagers(srv)
        .into_iter()
        .find(|v| !before.contains(&v.eid))
        .expect("the summoned villager exists")
}

#[test]
fn villagers_take_the_type_of_the_biome_at_their_feet() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    for (i, (biome, want)) in BY_BIOME.iter().enumerate() {
        set_biome(&mut srv, biome);
        let at = format!("{} 201 {}", (i % 8) as i32 + 1, (i / 8) as i32 * 2 + 1);
        let v = summon_villager(&mut srv, &at, "");
        assert_eq!(v.kind, *want, "villager summoned in {biome}");
        assert!(v.finalized, "finalizeVillagerType sets VillagerDataFinalized ({biome})");
        assert_eq!(v.profession, "minecraft:none", "a summoned villager is unemployed ({biome})");
    }
}

#[test]
fn a_finalized_saved_villager_keeps_its_type_in_any_biome() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    set_biome(&mut srv, "minecraft:desert");
    let v = summon_villager(
        &mut srv,
        "1 201 1",
        "{VillagerData:{type:\"minecraft:taiga\",profession:\"minecraft:none\",level:1},VillagerDataFinalized:1b}",
    );
    assert_eq!(v.kind, "minecraft:taiga", "`VillagerDataFinalized` skips `finalizeVillagerType`");
}

#[test]
fn a_bred_child_takes_its_type_from_the_biome_or_a_parent() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The idle window (`villager_schedule.json`), as in `villager_breed.rs`.
    srv.cmd("time set 11000");
    set_biome(&mut srv, "minecraft:desert");
    for x in [4, 6, 8] {
        bed(&mut srv, x);
    }
    // Two finalized parents of different types: the child's roll picks the
    // biome (desert), the mother (taiga) or the father (jungle).
    for (x, kind) in [(4, "taiga"), (6, "jungle")] {
        let out = srv.cmd(&format!(
            "summon minecraft:villager {x} 201 3 {{FoodLevel:12,VillagerData:{{type:\"minecraft:{kind}\",profession:\"minecraft:none\",level:1}},VillagerDataFinalized:1b}}"
        ));
        assert!(out.contains("Summoned"), "summon failed: {out}");
    }
    srv.tick_n(40);
    srv.tick_n(600);
    let now = villagers(&srv);
    let babies: Vec<&VillagerRow> = now.iter().filter(|v| v.age < 0).collect();
    assert_eq!(babies.len(), 1, "exactly one baby villager ({now:?})");
    let child = babies[0];
    assert!(
        ["minecraft:desert", "minecraft:taiga", "minecraft:jungle"].contains(&child.kind.as_str()),
        "the child's type is the biome's or a parent's ({})",
        child.kind
    );
    assert!(child.finalized, "`getBreedOffspring` finalizes the child");
    assert_eq!(child.profession, "minecraft:none", "the child is unemployed");
    let parents: Vec<(&str, &str)> = now
        .iter()
        .filter(|v| v.age > 0)
        .map(|v| (v.kind.as_str(), v.profession.as_str()))
        .collect();
    assert_eq!(parents.len(), 2, "two parents ({parents:?})");
    assert!(
        parents.contains(&("minecraft:taiga", "minecraft:none"))
            && parents.contains(&("minecraft:jungle", "minecraft:none")),
        "the parents keep their finalized types ({parents:?})"
    );
}
