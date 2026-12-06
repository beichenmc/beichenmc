//! Villager data persistence (M6): the profession/variant/level, XP, food
//! level and the `MerchantOffers` list survive `stop` + restart.
//!
//! Vanilla anchors: `Villager.addAdditionalSaveData`
//! (`Villager`: `VillagerData`, `VillagerDataFinalized`,
//! `FoodLevel`, `Gossips`, `Xp`, `LastRestock`, …), `Villager
//! .readAdditionalSaveData`, `AbstractVillager
//! .addAdditionalSaveData` (the `Offers` list) and the synched
//! `DATA_VILLAGER_DATA` accessor (`Villager`).

use std::path::{Path, PathBuf};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

/// A dir under the system temp dir, removed on drop (the entity-persistence
/// harness shape).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-villager-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `/summon minecraft:villager` with an explicit NBT payload (explicit NBT
/// skips `finalizeSpawn`, `SummonCommand`): two librarian offers,
/// a taiga variant, profession level 3 and 40 XP.
const VILLAGER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:taiga\",profession:\"minecraft:librarian\",level:3},",
    "VillagerDataFinalized:true,Xp:40,FoodLevel:7b,",
    "Offers:{Recipes:[",
    "{buy:{id:\"minecraft:paper\",count:24},sell:{id:\"minecraft:emerald\",count:1},",
    "maxUses:12,xp:2,priceMultiplier:0.05F},",
    "{buy:{id:\"minecraft:emerald\",count:9},buyB:{id:\"minecraft:book\",count:1},",
    "sell:{id:\"minecraft:bookshelf\",count:1},maxUses:12,uses:3,xp:5,priceMultiplier:0.2F}",
    "]}}"
);

fn villager_of<'a>(
    s: &'a beichen_server::Server,
    uuid: &uuid::Uuid,
) -> Option<(&'a MobVariant, i32)> {
    let level = s.overworld();
    let e = level.entities.iter().find(|e| e.uuid == *uuid)?;
    match &e.data {
        EntData::Mob(mob) => Some((&mob.variant, mob.age)),
        _ => None,
    }
}

#[test]
fn villager_profession_and_offers_survive_restart() {
    let dir = TempDir::new("persist");
    let world_dir = dir.path().to_path_buf();

    // ---- session 1: summon with explicit data, then stop
    let uuid = {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        srv.setup_platform();
        let out = srv.cmd(&format!("summon minecraft:villager 0 201 0 {VILLAGER_NBT}"));
        assert!(out.contains("Summoned"), "summon failed: {out}");
        srv.tick_n(2);
        let uuid = {
            let e = srv
                .server
                .overworld()
                .entities
                .iter()
                .find(|e| e.kind.type_name() == "minecraft:villager")
                .expect("villager spawned");
            let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
            let MobVariant::Villager { profession, kind, level, xp, food_level, offers, .. } =
                &mob.variant
            else {
                panic!("not a villager variant")
            };
            assert_eq!(kind, "minecraft:taiga");
            assert_eq!(profession, "minecraft:librarian");
            assert_eq!(*level, 3);
            assert_eq!(*xp, 40);
            assert_eq!(*food_level, 7);
            assert_eq!(offers.len(), 2, "both offers live");
            assert_eq!(offers.get(0).unwrap().get_cost_a().count, 24);
            assert_eq!(offers.get(1).unwrap().get_cost_b().count, 1);
            e.uuid
        };
        // `MinecraftServer.stopServer` — entity chunks stored.
        srv.server.save_all();
        drop(srv);
        uuid
    };

    // ---- session 2: the villager comes back from the entity region file
    let mut srv = TestServer::over_world(world_dir.clone()).expect("reboot");
    srv.setup_platform();
    srv.tick_n(4);
    let (variant, _age) = villager_of(&srv.server, &uuid).expect("villager reloaded");
    let MobVariant::Villager { profession, kind, level, xp, food_level, finalized, offers, .. } =
        variant
    else {
        panic!("reloaded entity is not a villager")
    };
    assert_eq!(kind, "minecraft:taiga", "variant survives");
    assert_eq!(profession, "minecraft:librarian", "profession survives");
    assert_eq!(*level, 3, "profession level survives");
    assert_eq!(*xp, 40, "villager XP survives");
    assert_eq!(*food_level, 7, "food level survives");
    assert!(*finalized, "VillagerDataFinalized survives");
    assert_eq!(offers.len(), 2, "offers survive");
    let a = offers.get(0).expect("offer 0");
    assert_eq!(a.get_cost_a().item.name(), "minecraft:paper");
    assert_eq!(a.get_cost_a().count, 24);
    assert_eq!(a.get_result().item.name(), "minecraft:emerald");
    assert_eq!(a.max_uses, 12);
    assert_eq!(a.xp, 2);
    let b = offers.get(1).expect("offer 1");
    assert_eq!(b.get_cost_a().item.name(), "minecraft:emerald");
    assert_eq!(b.get_cost_a().count, 9);
    assert_eq!(b.get_cost_b().item.name(), "minecraft:book");
    assert_eq!(b.get_result().item.name(), "minecraft:bookshelf");
    assert_eq!(b.uses, 3, "uses survive");
    assert_eq!(b.xp, 5);
    // The synched `VillagerData` serializer value the client receives is
    // built from the same fields (registry ids 0 when the registry is not
    // known to the port).
    let items = {
        let mut out = beichen_player::entity::store::MetaOut::collecting();
        let e = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.uuid == uuid)
            .expect("villager");
        let EntData::Mob(mob) = &e.data else { panic!() };
        mob.metadata(&mut out);
        out.into_items()
    };
    assert!(
        items.iter().any(|i| i.index == 19
            && matches!(
                i.value,
                mc_protocol::metadata::EntityDataValue::VillagerData { level: 3, .. }
            )),
        "villager data serializer at index 19: {items:?}"
    );
    assert!(
        items.iter().any(|i| i.index == 20
            && matches!(i.value, mc_protocol::metadata::EntityDataValue::Boolean(true))),
        "VillagerDataFinalized at index 20"
    );
    let _ = BlockPos::new(0, 201, 0);
}

/// `Villager.addAdditionalSaveData` writes `LastGossipDecay` and
/// `readAdditionalSaveData` reads it (`Villager`): the decay clock
/// survives a restart, so the next 24000-tick decay stays on schedule.
#[test]
fn the_gossip_decay_clock_survives_restart() {
    let dir = TempDir::new("gossip-decay");
    let world_dir = dir.path().to_path_buf();

    // ---- session 1: summon, set the decay clock to a known tick, stop
    let uuid = {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        srv.setup_platform();
        let out = srv.cmd(&format!("summon minecraft:villager 0 201 0 {VILLAGER_NBT}"));
        assert!(out.contains("Summoned"), "summon failed: {out}");
        srv.tick_n(2);
        let (uuid, eid) = {
            let e = srv
                .server
                .overworld()
                .entities
                .iter()
                .find(|e| e.kind.type_name() == "minecraft:villager")
                .expect("villager spawned");
            (e.uuid, e.eid)
        };
        {
            let e = srv.server.overworld_mut().entities.get_mut(eid).expect("villager live");
            let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
            let MobVariant::Villager { last_gossip_decay, .. } = &mut mob.variant else {
                panic!("not a villager variant")
            };
            *last_gossip_decay = 4321;
        }
        srv.server.save_all();
        drop(srv);
        uuid
    };

    // ---- session 2: the clock comes back from the entity region file
    let mut srv = TestServer::over_world(world_dir.clone()).expect("reboot");
    srv.setup_platform();
    srv.tick_n(4);
    let (variant, _age) = villager_of(&srv.server, &uuid).expect("villager reloaded");
    let MobVariant::Villager { last_gossip_decay, .. } = variant else {
        panic!("reloaded entity is not a villager")
    };
    assert_eq!(*last_gossip_decay, 4321, "LastGossipDecay survives the restart");
}
