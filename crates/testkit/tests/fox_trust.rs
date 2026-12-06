//! Fox trust (`Fox.trusts`, `Fox`): a player on the fox's trusted list is not avoided (the player
//! avoider's `!trusts(entity)`, `Fox`), and an untrusted survival player is.
//!
//! The random stroll (`WaterAvoidingRandomStrollGoal`, priority 11) moves a fox on its own, so the trusted and
//! untrusted behaviour is compared between two foxes in the same run, not against an absolute distance.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "TrustBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // Survival: a survival player is what the fox's player avoider (`AVOID_PLAYERS`, `Fox`) frightens.
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

/// Horizontal distance from the player to the fox.
fn gap(srv: &TestServer, fox: i32) -> f64 {
    let p = srv.player(N).pos;
    let f = srv.server.entity_of(fox).expect("fox").pos;
    ((f.x - p.x).powi(2) + (f.z - p.z).powi(2)).sqrt()
}

/// Puts the player on the fox's trusted list, slot 0 (`Fox.addTrustedEntity`, `Fox`).
fn trust(srv: &mut TestServer, fox: i32, uuid: uuid::Uuid) {
    let e = srv.server.entity_of_mut(fox).expect("fox");
    let EntData::Mob(m) = &mut e.data else { panic!("mob") };
    let MobVariant::Fox { trusted, .. } = &mut m.variant else { panic!("fox") };
    *trusted = [Some(uuid), None];
}

/// `Fox`: the player avoider runs for an untrusted survival player, so the fox moves away from it.
#[test]
fn a_fox_flees_a_survival_player_it_does_not_trust() {
    let (mut srv, _c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 3.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    let start = gap(&srv, fox);
    srv.tick_n(60);
    let end = gap(&srv, fox);
    assert!(end >= start + 2.0, "the untrusted player makes the fox back off ({start:.2} -> {end:.2})");
}

/// `Fox`: `!trusts(entity)` keeps a trusted player out of the avoider. Two foxes at the same distance, one
/// trusting the player and one not, run side by side: the trusted one gains clearly less distance.
#[test]
fn a_fox_does_not_flee_a_player_it_trusts() {
    let (mut srv, _c) = boot();
    let trusted = srv.summon_eid("minecraft:fox", 3.5, 201.0, 0.5, "{}");
    let untrusted = srv.summon_eid("minecraft:fox", -2.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    let uuid = srv.player(N).identity.uuid;
    trust(&mut srv, trusted, uuid);
    let (t0, u0) = (gap(&srv, trusted), gap(&srv, untrusted));
    srv.tick_n(60);
    let (t1, u1) = (gap(&srv, trusted), gap(&srv, untrusted));
    assert!(
        t1 - t0 + 2.0 <= u1 - u0,
        "the trusted fox gains less distance than the untrusted one ({t0:.2} -> {t1:.2} vs {u0:.2} -> {u1:.2})"
    );
}

/// `Fox.readAdditionalSaveData` (`Fox`): a `Trusted` entry (a UUID int array) loads into the trusted
/// list. A fox summoned with the entry in its NBT is compared with an untrusted fox, as above.
#[test]
fn a_fox_loaded_with_a_trusted_entry_does_not_flee_that_player() {
    let (mut srv, _c) = boot();
    let w = srv.player(N).identity.uuid.as_u128();
    let ints = [(w >> 96) as u32 as i32, (w >> 64) as u32 as i32, (w >> 32) as u32 as i32, w as u32 as i32];
    let nbt = format!("{{Trusted:[[I;{},{},{},{}]]}}", ints[0], ints[1], ints[2], ints[3]);
    let trusted = srv.summon_eid("minecraft:fox", 3.5, 201.0, 0.5, &nbt);
    let untrusted = srv.summon_eid("minecraft:fox", -2.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    let (t0, u0) = (gap(&srv, trusted), gap(&srv, untrusted));
    srv.tick_n(60);
    let (t1, u1) = (gap(&srv, trusted), gap(&srv, untrusted));
    assert!(
        t1 - t0 + 2.0 <= u1 - u0,
        "the loaded trusted fox gains less distance than the untrusted one ({t0:.2} -> {t1:.2} vs {u0:.2} -> {u1:.2})"
    );
}

/// `Fox.DefendTrustedTargetGoal` (`Fox`): a trusted player whose last attacker is new makes the fox
/// defend it (`setDefending(true)`), and the fox then hits the attacker. The zombie's hit is set directly as a
/// melee hit records it (`LivingEntity.setLastHurtByMob` on the player, `setLastHurtMob` on the zombie).
#[test]
fn a_fox_defends_a_trusted_player_from_its_attacker() {
    let (mut srv, _c) = boot();
    srv.cmd("time set 13000");
    let fox = srv.summon_eid("minecraft:fox", 2.5, 201.0, 0.5, "{}");
    let zombie = srv.summon_eid("minecraft:zombie", 5.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    let uuid = srv.player(N).identity.uuid;
    trust(&mut srv, fox, uuid);
    let player_eid = srv.player(N).eid;
    srv.player_mut(N).last_hurt_by_mob = Some((zombie, 100));
    {
        let e = srv.server.entity_of_mut(zombie).expect("zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("mob") };
        m.living.last_hurt_mob = Some((player_eid, 100));
    }
    let mut defending = false;
    for _ in 0..100 {
        srv.tick();
        defending |= fox_defending(&srv, fox);
    }
    assert!(defending, "the trusted player's attacker makes the fox defend");
    let health = {
        let e = srv.server.entity_of(zombie).expect("zombie");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        m.living.health
    };
    assert!(health < 20.0, "the fox hits the attacker (zombie health {health})");
}

fn fox_defending(srv: &TestServer, fox: i32) -> bool {
    let e = srv.server.entity_of(fox).expect("fox");
    let EntData::Mob(m) = &e.data else { panic!("mob") };
    let MobVariant::Fox { defending, .. } = m.variant else { panic!("fox") };
    defending
}
