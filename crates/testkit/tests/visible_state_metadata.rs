//! Visible mob state changes that the server pushes as `set_entity_data` (the vanilla `SynchedEntityData`
//! dirty packets). Each test changes one family's state after a client has joined, and asserts the index,
//! the serializer's value and the entity the client gets: the fox's flags (`Fox.setFlag`, `Fox`),
//! the wolf's anger end time (`DATA_ANGER_END_TIME`, index 22), the villager's `VillagerData` (index 19,
//! `Villager.setVillagerData`) and the warden's `CLIENT_ANGER_LEVEL` (index 16,
//! `Warden.syncClientAngerLevel`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::{fox, hurt_mob, villagers, warden};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "VisibleMeta";
/// `Fox.setFlag`'s sleeping bit (`Fox`).
const FOX_SLEEPING: i8 = 32;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn mob_of(srv: &TestServer, type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name}"))
}

/// The values of metadata `index` in every `set_entity_data` this client got for `eid`, in order.
fn received(c: &FakeClient, eid: i32, index: u8) -> Vec<EntityDataValue> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .collect()
}

#[test]
fn a_sleeping_fox_reaches_the_client_as_its_flags_byte() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:fox 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let fox_eid = mob_of(&srv, "minecraft:fox");
    c.sync(&mut srv, 2);

    // `Fox.setFlag(SLEEPING, true)` → `entityData.set(DATA_FLAGS_ID, …)` (index 19, BYTE).
    fox::set_flag(&mut srv.server, fox_eid, 32, true);
    c.sync(&mut srv, 2);
    assert_eq!(
        received(&c, fox_eid, 19).last(),
        Some(&EntityDataValue::Byte(FOX_SLEEPING)),
        "the sleeping bit reaches the client on the flags byte"
    );

    // Waking clears it again, and the client gets the cleared byte.
    fox::set_flag(&mut srv.server, fox_eid, 32, false);
    c.sync(&mut srv, 2);
    assert_eq!(received(&c, fox_eid, 19).last(), Some(&EntityDataValue::Byte(0)), "waking clears the byte");
}

#[test]
fn an_angered_wolf_reaches_the_client_with_its_anger_end_time() {
    let (mut srv, mut c) = boot();
    // The AI runs (no NoAI): the anger timer (`NeutralMob`) updates on the AI tick from the hit's target.
    srv.cmd("summon minecraft:wolf 0.5 201 2.5 {}");
    srv.tick_n(2);
    let wolf = mob_of(&srv, "minecraft:wolf");
    let player = srv.eid(N);
    c.sync(&mut srv, 2);

    // A player's hit makes the wild wolf angry (`NeutralMob.startPersistentAngerTimer`).
    hurt_mob(&mut srv.server, wolf, &mk_simple_source("minecraft:player_attack"), 2.0, Some(player));
    srv.tick_n(10);
    c.sync(&mut srv, 2);
    let end = match &srv.server.entity_of(wolf).expect("wolf").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Wolf { anger_end_time, .. } => anger_end_time,
            _ => panic!("a wolf"),
        },
        _ => panic!("a mob"),
    };
    assert!(end > 0, "the hit angers the wolf: end {end}");
    // The end time is re-sampled every tick while the target is present (`Wolf.customServerAiStep` →
    // `updatePersistentAnger(level, true)`), so the journal's last value lags the variant by one push.
    // The client's `isAngry` is `endTime > gameTime`: the latest value it holds must be in the future.
    let game_time = srv.server.overworld().world_ticks.game_time();
    let seen = received(&c, wolf, 22);
    assert!(
        matches!(seen.last(), Some(EntityDataValue::Long(t)) if *t > game_time),
        "the client sees an anger end time past game time {game_time}: {seen:?}"
    );
}

#[test]
fn a_villagers_level_change_reaches_the_client_as_its_villager_data() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:villager 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let villager = mob_of(&srv, "minecraft:villager");
    c.sync(&mut srv, 2);

    // A trade level-up (`Villager.increaseMerchantCareer`) changes the variant's level; the server then
    // pushes `DATA_VILLAGER_DATA`.
    let (kind, profession) = match &mut srv.server.entity_of_mut(villager).expect("villager").data {
        EntData::Mob(m) => match &mut m.variant {
            MobVariant::Villager { kind, profession, level, .. } => {
                *profession = "minecraft:librarian".to_string();
                *level = 2;
                (kind.clone(), profession.clone())
            }
            _ => panic!("a villager"),
        },
        _ => panic!("a mob"),
    };
    villagers::push_villager_data(&mut srv.server, villager);
    c.sync(&mut srv, 2);

    let want = beichen_player::entity::living::villager_data_value(&kind, &profession, 2);
    assert_eq!(received(&c, villager, 19).last(), Some(&want), "VillagerData (index 19) carries profession and level");
}

#[test]
fn a_wardens_client_anger_level_reaches_the_client() {
    let (mut srv, mut c) = boot();
    // A survival player is a valid target (`Warden.canTargetEntity`), and the warden's AI must run.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("summon minecraft:warden 0.5 201 2.5");
    srv.tick_n(2);
    let warden_eid = mob_of(&srv, "minecraft:warden");
    let player = srv.eid(N);
    c.sync(&mut srv, 2);

    // A player's disturbance raises the warden's anger (`Warden.increaseAngerAt`), and the client anger
    // level follows on the warden's AI tick (`syncClientAngerLevel`).
    warden::increase_anger_at(&mut srv.server, warden_eid, Some(player), 80, false);
    // `Warden.customServerAiStep` syncs the client anger on `tickCount % 20 == 0` (`Warden`).
    srv.tick_n(25);
    c.sync(&mut srv, 2);

    let level = warden::active_anger(&srv.server, warden_eid);
    assert!(level > 0, "the hit raises the warden's anger: {level}");
    assert_eq!(
        received(&c, warden_eid, 16).last(),
        Some(&EntityDataValue::Int(level)),
        "CLIENT_ANGER_LEVEL (INT, index 16) reaches the client"
    );
}
