//! A bee's attack path, end to end (`Bee`): `BeeAttackGoal` (priority 0, `Bee`)
//! closes on the player the bee is angry at, `Bee.doHurtTarget` lands the sting — stinger,
//! poison on normal/hard, `HasStung`, `stopBeingAngry` — and `customServerAiStep` runs the
//! bee's own death countdown afterwards. The anger and target half is `bee_anger_26_3` and the sting
//! tail alone is `mobs_bee_sting`; this file is the live-route proof: hurt a bee with a player's hit
//! and let the AI do the rest.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world::SetEntityData;

const N: &str = "BeeAttackT";
const OBS: &str = "BeeAttackO";

/// The bee's state, read from the store.
#[derive(Clone, Copy, Debug)]
struct Bee {
    has_stung: bool,
    time_since_sting: i32,
    rolling: bool,
    anger_end_time: i64,
    anger_target: Option<i32>,
    /// The AI's live target (`Mob.ai.state.target`).
    target: Option<i32>,
    alive: bool,
}

fn bee_state(srv: &TestServer, eid: i32) -> Option<Bee> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let MobVariant::Bee { has_stung, time_since_sting, rolling, anger_end_time, anger_target, .. } =
        &mob.variant
    else {
        return None;
    };
    Some(Bee {
        has_stung: *has_stung,
        time_since_sting: *time_since_sting,
        rolling: *rolling,
        anger_end_time: *anger_end_time,
        anger_target: *anger_target,
        target: mob.ai.state.target.as_ref().map(|t| t.id),
        alive: !mob.living.is_dead_or_dying() && !e.removed,
    })
}

/// The last value of metadata `index` that `c` holds for entity `eid` (`None` = never sent).
fn last_meta(c: &FakeClient, eid: i32, index: u8) -> Option<EntityDataValue> {
    c.all::<SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .next_back()
}

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 4.5, 201.0, 4.5);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    obs.sync(&mut srv, 4);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c, obs)
}

/// The whole route: a player's hit angers the bee (`HurtByTargetGoal` → `updatePersistentAnger`), the
/// anger target goal selects the player, `BeeAttackGoal` flies in and stings, the sting clears the anger
/// (`Bee`), and the bee dies of its own sting within `STING_DEATH_COUNTDOWN` (1200) ticks
/// (`Bee`).
#[test]
fn a_hurt_bee_flies_at_the_player_stings_and_dies_of_its_sting() {
    let (mut srv, _c, mut obs) = boot();
    let player = srv.eid(N);
    let bee = srv.summon_eid("minecraft:bee", 2.5, 201.0, 0.5, "");

    // `HurtByTargetGoal.canUse` needs `lastHurtByMob`; `LivingEntity.hurtServer` stamps it from the
    // attacker (`hurt_mob`'s `attacker` argument).
    let src = mk_simple_source("minecraft:player_attack");
    assert!(hurt_mob(&mut srv.server, bee, &src, 1.0, Some(player)), "the bee takes the hit");

    // `BeeHurtByOtherGoal.start` targets the attacker and `updatePersistentAnger` records it as the
    // persistent anger target with a 400..=780 tick timer (`Bee`, `NeutralMob`).
    srv.tick_n(2);
    let s = bee_state(&srv, bee).expect("bee alive");
    assert_eq!(s.target, Some(player), "the hurt bee targets the player");
    assert_eq!(s.anger_target, Some(player), "and is persistently angry at it");
    assert!(s.anger_end_time > 0, "the anger timer is running, end time {}", s.anger_end_time);
    assert!(!s.has_stung && !s.rolling, "an angry bee that has not stung yet");
    // `DATA_ANGER_END_TIME` (index 19, `Bee`) reaches the observer with the timer's
    // end (`neutral::push_anger_end`).
    obs.until(&mut srv, "the observer holds the bee's anger end time", 10, |cl| {
        matches!(last_meta(cl, bee, 19), Some(EntityDataValue::Long(e)) if e > 0)
    });

    // `BeeAttackGoal` (speed 1.4, tracking) closes the two-block gap and `MeleeAttackGoal`'s 20-tick
    // can-use cooldown bounds the wait.
    let mut stung = false;
    for _ in 0..200 {
        srv.tick();
        if srv.player(N).stuck.stingers > 0 {
            stung = true;
            break;
        }
    }
    assert!(stung, "the angry bee reaches the player and stings it");

    // `Bee.doHurtTarget` (`Bee`): one stinger, poison on normal, `HasStung`.
    assert_eq!(srv.player(N).stuck.stingers, 1, "the sting leaves one stinger");
    let poison = beichen_server::gameplay::health::effect_id("minecraft:poison");
    let instance = srv.player(N).effects.get(&poison).expect("the sting poisons the player");
    assert_eq!(instance.duration, 10 * 20, "normal difficulty: 10 s of poison");
    assert_eq!(instance.amplifier, 0);
    let s = bee_state(&srv, bee).expect("bee alive");
    assert!(s.has_stung, "a landed sting sets HasStung");
    assert!(!s.rolling, "a stung bee stops rolling (`Bee.aiStep`'s `!hasStung()`)");
    assert!(s.alive, "the bee is alive right after the sting");

    // `Bee.doHurtTarget` (`Bee`) → `NeutralMob.stopBeingAngry` (`NeutralMob`): the
    // anger and the target are gone at once, one sting per anger.
    assert_eq!(s.anger_end_time, -1, "the sting clears the anger end time");
    assert_eq!(s.anger_target, None, "and the persistent anger target");
    assert_eq!(s.target, None, "and the live target");
    obs.until(&mut srv, "the observer holds anger end time -1", 10, |cl| {
        last_meta(cl, bee, 19) == Some(EntityDataValue::Long(-1))
    });
    // The composed flags byte (`Bee`): has-stung (4) only — roll (2) is cleared by the
    // sting and this bee carries no nectar (8).
    obs.until(&mut srv, "the observer holds HasStung and no roll on the bee", 10, |cl| {
        last_meta(cl, bee, 18) == Some(EntityDataValue::Byte(4))
    });

    // `Bee.customServerAiStep` (`Bee`): `timeSinceSting` counts up each tick, and the
    // fifth-tick roll against `clamp(1200 - timeSinceSting, 1, 1200)` must have killed it by 1205.
    srv.tick_n(10);
    let s = bee_state(&srv, bee).expect("bee still present");
    assert!(s.time_since_sting >= 10, "the stung bee counts its ticks, got {}", s.time_since_sting);
    let mut died = false;
    for _ in 0..1300 {
        srv.tick();
        match bee_state(&srv, bee) {
            Some(s) if !s.alive => {
                assert!(s.time_since_sting <= 1205, "the roll kills by 1205 ticks");
                died = true;
                break;
            }
            None => {
                died = true;
                break;
            }
            _ => {}
        }
    }
    assert!(died, "a stung bee dies of its sting within STING_DEATH_COUNTDOWN");
}

/// `Bee.customServerAiStep`'s countdown alone, from a bee that spawns already stung: the roll kills it
/// within 1205 ticks of its first stung tick, and the counter is plain unsaved state (`Bee`),
/// so `HasStungb` in NBT starts it at zero.
#[test]
fn a_bee_that_spawns_stung_dies_within_the_countdown() {
    let (mut srv, _c, _obs) = boot();
    let bee = srv.summon_eid("minecraft:bee", 2.5, 201.0, 0.5, "{HasStung:1b}");
    let s = bee_state(&srv, bee).expect("bee");
    assert!(s.has_stung, "HasStung comes from NBT");
    assert_eq!(s.time_since_sting, 0, "timeSinceSting is not saved, so a loaded bee starts at zero");
    assert!(s.alive);

    let mut died = false;
    for _ in 0..1300 {
        srv.tick();
        match bee_state(&srv, bee) {
            Some(s) if !s.alive => {
                assert!(s.time_since_sting <= 1205, "the roll kills by 1205 ticks, died at {}", s.time_since_sting);
                died = true;
                break;
            }
            None => {
                died = true;
                break;
            }
            _ => {}
        }
    }
    assert!(died, "a stung bee dies of its sting within STING_DEATH_COUNTDOWN (1200) ticks");
}
