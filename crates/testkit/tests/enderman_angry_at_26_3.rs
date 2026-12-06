//! `NeutralMob.readPersistentAngerSaveData` (`NeutralMob`): an enderman's saved `angry_at`
//! names its anger target again after a load, when that player is online.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;

const N: &str = "EnderAngerT";

#[test]
fn a_saved_angry_at_names_the_enderman_target_after_a_load() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = beichen_testkit::FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);
    let u = srv.player(N).identity.uuid.as_u128();
    let owner = format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32);
    srv.cmd(&format!("summon minecraft:enderman 5.5 201.0 0.5 {{Tags:[\"e\"],angry_at:{owner},anger_end_time:900000000L}}"));
    // `NeutralMob.readPersistentAngerSaveData` (`NeutralMob`) reads `angry_at` while the mob is created, but
    // the variant's persistent anger target is written by the mob's own tick (`updatePersistentAnger`), and
    // `ServerLevel.tick` only ticks an entity whose chunk is entity-ticking. That promotion is paced by wall-clock io, so
    // a fixed 3-tick read saw `None` whenever the first tick had not run yet under load (5 of 5 failures once the read
    // was taken before any tick). Wait for the condition on the io budget instead; the lookup is by the test's tag.
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|x| !x.removed && x.kind.type_name() == "minecraft:enderman" && x.tags.iter().any(|t| t == "e"))
        .map(|x| x.eid)
        .expect("enderman");
    let anger_of = |s: &beichen_server::Server| match &s.entity_of(e).expect("enderman").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Enderman { anger_target, .. } => *anger_target,
            _ => None,
        },
        _ => None,
    };
    srv.tick_until("the enderman names its saved angry_at target", beichen_testkit::IO_WAIT_TICKS, |s| {
        anger_of(s) == Some(player)
    });
    assert_eq!(anger_of(&srv.server), Some(player), "the saved angry_at names the player again");
}

/// A loaded anger must act, not only sit in the variant: `EnderMan`'s anger goal targets the saved player
/// (`NeutralMob.isAngryAt`, `Enderman`), so the mob's `ai.state.target` is that player.
#[test]
fn a_loaded_angry_enderman_targets_the_saved_player() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = beichen_testkit::FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);
    let u = srv.player(N).identity.uuid.as_u128();
    let owner = format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32);
    srv.cmd(&format!("summon minecraft:enderman 5.5 201.0 0.5 {{Tags:[\"e\"],angry_at:{owner},anger_end_time:900000000L}}"));
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|x| !x.removed && x.kind.type_name() == "minecraft:enderman")
        .map(|x| x.eid)
        .expect("enderman");
    // The anger goal runs on its randomised scan interval, so the target can land any tick within the window.
    let mut target = None;
    for _ in 0..200 {
        srv.tick();
        target = match &srv.server.overworld().entities.iter().find(|x| x.eid == e).expect("enderman").data {
            EntData::Mob(m) => m.ai.state.target.map(|t| t.id),
            _ => None,
        };
        if target == Some(player) {
            break;
        }
    }
    assert_eq!(target, Some(player), "the loaded anger makes the enderman target the saved player within 200 ticks");
}
