//! The llama's ranged attack: `RangedAttackGoal(this, 1.25, 40, 20.0F)`
//! (`Llama`) → `performRangedAttack` → `Llama.spit`
//! (`Llama`), with the two target goals that make it fire
//! (`LlamaAttackWolfGoal` @2, `LlamaHurtByTargetGoal` @1) and the
//! `didSpit` stop.
//!
//! Vanilla anchors: `Llama.registerGoals`,
//! `LlamaAttackWolfGoal`, `LlamaHurtByTargetGoal`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "LlamaBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn summon(srv: &mut TestServer, what: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`: a plain llama rolls its strength and variant
    // (`Llama.finalizeSpawn`, `Llama`), which this ranged test reads.
    srv.summon_plain(what, x, y, z)
}

fn summon_nbt(srv: &mut TestServer, what: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    let (x, y, z) = (coord(x), coord(y), coord(z));
    let cmd = if nbt.is_empty() {
        format!("summon {what} {x} {y} {z}")
    } else {
        format!("summon {what} {x} {y} {z} {{{nbt}}}")
    };
    let out = srv.cmd(&cmd);
    assert!(out.contains("Summoned"), "summon {what} failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == format!("minecraft:{what}"))
        .map(|e| e.eid)
        .last()
        .unwrap_or_else(|| panic!("{what} missing after summon"))
}

fn spit_owner(srv: &TestServer, eid: i32) -> Option<Option<i32>> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        EntData::LlamaSpit { owner, .. } => Some(*owner),
        _ => None,
    }
}

fn first_spit(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::LlamaSpit { .. }))
        .map(|e| e.eid)
}

fn llama_did_spit(srv: &TestServer, eid: i32) -> bool {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.ai.state.did_spit,
        _ => false,
    }
}

/// A llama retaliates (`LlamaHurtByTargetGoal`) with its spit: the
/// `RangedAttackGoal` fires `Llama.spit`, the spit carries the llama as its
/// owner and the target takes 1.0 damage.
#[test]
fn llama_spits_at_its_attacker() {
    let (mut srv, mut c) = boot();
    // Pin both RNG halves before the summon so the llama's own stream (the
    // `RangedAttackGoal`/`HurtByTargetGoal` rolls and `LlamaSpit`'s spread
    // draws) replays exactly. `setup_platform` arms the per-entity counter
    // (`entities::pin_entity_streams`); `reset_game_rng` restarts it.
    srv.server.reset_game_rng();
    // The llama stands 1.5 blocks east: inside the player's
    // `entity_interaction_range` (3.0 + margin), so the bot's hit lands, and
    // close enough that `Llama.spit`'s `inaccuracy = 10` (`Llama`)
    // cannot throw the shot outside the player's box. The deviation is
    // `0.172 * distance` per axis, so at ~2.5 blocks after the knockback it
    // stays under the player's half-width plus the per-tick sweep
    // (0.3 + 0.425 = 0.725) whatever draw the pinned stream yields. At the old
    // 3-block start the projectile travelled ~5 blocks and a single unlucky
    // draw missed — a load-dependent flake, not a server bug.
    let llama = summon(&mut srv, "llama", 2.0, 201.0, 0.5);
    srv.tick_n(4);
    // The zombie-immune check needs a settled AI state; attack it from the
    // bot so `HurtByTargetGoal` acquires the player.
    c.attack(&mut srv, llama);
    // Tick-based wait instead of a fixed `tick_n`: the attack barrier above
    // returns after however many ticks the socket needed, so the old fixed
    // count measured a different window on a loaded gate host.
    srv.tick_until("the llama acquired the player", 40, |s| {
        s.overworld().entities.iter().any(|e| {
            e.eid == llama
                && matches!(&e.data, EntData::Mob(m) if m.ai.state.target.is_some())
        })
    });
    let has_target = match srv.server.entity_of(llama).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.ai.state.target.is_some(),
        _ => false,
    };
    assert!(has_target, "the llama retaliates after being hit");

    let health_before = srv.health(N);
    srv.tick_until("llama spat", 240, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::LlamaSpit { .. }))
    });
    let spit = first_spit(&srv).expect("a llama_spit exists");
    assert_eq!(
        spit_owner(&srv, spit),
        Some(Some(llama)),
        "the spit is owned by the llama"
    );
    assert!(
        llama_did_spit(&srv, llama),
        "`Llama.didSpit` is set by the spit"
    );
    // The spit flies at the player: 1.0 damage (`LlamaSpit.onHitEntity`).
    let mut got_hit = false;
    for _ in 0..60 {
        srv.tick_n(2);
        if srv.health(N) < health_before {
            got_hit = true;
            break;
        }
    }
    assert!(
        got_hit,
        "the spit damaged the attacker: {} -> {}",
        health_before,
        srv.health(N)
    );
}

/// `LlamaAttackWolfGoal` (`Llama`): a wolf inside the goal's own
/// follow distance — `getFollowDistance() * 0.25` of the 16-block
/// `FOLLOW_RANGE` attribute, so 4 blocks — becomes the llama's target and gets
/// spat at. The `16` in its constructor is the RANDOM INTERVAL, not a radius.
#[test]
fn llama_targets_a_wolf() {
    let (mut srv, _c) = boot();
    let llama = summon(&mut srv, "llama", 0.5, 201.0, 0.5);
    // 3 blocks away: inside the 4-block wolf range. `NoAI` pins the wolf so
    // `WolfAvoidEntityGoal` cannot walk it out of that range before the
    // 16-tick interval rolls a target; the llama's own goal is unaffected.
    let wolf = summon_nbt(&mut srv, "wolf", 3.5, 201.0, 0.5, "NoAI:1b");
    srv.tick_n(5);
    // The wolf goal runs on a 16-tick interval; give it a few rolls.
    let mut targeted = false;
    for _ in 0..40 {
        srv.tick_n(5);
        targeted = match srv.server.entity_of(llama).map(|e| &e.data) {
            Some(EntData::Mob(m)) => m
                .ai
                .state
                .target
                .as_ref()
                .map(|t| t.id == wolf)
                .unwrap_or(false),
            _ => false,
        };
        if targeted {
            break;
        }
    }
    assert!(targeted, "the llama targets the wolf");
    srv.tick_until("spat at the wolf", 240, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::LlamaSpit { .. }))
    });
    let spit = first_spit(&srv).expect("a llama_spit exists");
    // The spit flies toward the wolf, not the llama's own feet.
    let (spit_pos, llama_pos) = {
        let s = srv.server.entity_of(spit).unwrap().pos;
        let l = srv.server.entity_of(llama).unwrap().pos;
        (s, l)
    };
    assert!(
        spit_pos.x > llama_pos.x - 0.01,
        "the spit left the llama toward +x: {spit_pos:?} vs {llama_pos:?}"
    );
    let _ = Vec3::default();
}

/// The `getFollowDistance() * 0.25` override (`Llama`) is what
/// bounds the wolf search: a wolf 6 blocks out is inside the 16-block
/// `FOLLOW_RANGE` attribute but outside the 4-block goal range, so the llama
/// never picks it up (the `16` is the goal's random interval).
#[test]
fn a_wolf_outside_a_quarter_of_the_follow_range_is_not_targeted() {
    let (mut srv, _c) = boot();
    let llama = summon(&mut srv, "llama", 0.5, 201.0, 0.5);
    let wolf = summon_nbt(&mut srv, "wolf", 6.5, 201.0, 0.5, "NoAI:1b");
    srv.tick_n(5);
    for _ in 0..40 {
        srv.tick_n(5);
        let targeted = match srv.server.entity_of(llama).map(|e| &e.data) {
            Some(EntData::Mob(m)) => {
                m.ai.state.target.as_ref().map(|t| t.id == wolf).unwrap_or(false)
            }
            _ => false,
        };
        assert!(!targeted, "6 blocks is outside LlamaAttackWolfGoal's 4-block range");
    }
    assert!(
        !srv.server
            .overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::LlamaSpit { .. })),
        "no spit without a target"
    );
}

/// `Llama.didSpit` cancels the chase: after one spit the hurt-by target is
/// dropped (the port applies `LlamaHurtByTargetGoal.canContinueToUse` in
/// `horse::pre_tick`).
#[test]
fn llama_drops_its_target_after_spitting() {
    let (mut srv, mut c) = boot();
    let llama = summon(&mut srv, "llama", 3.5, 201.0, 0.5);
    srv.tick_n(4);
    c.attack(&mut srv, llama);
    srv.tick_until("llama spat", 240, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::LlamaSpit { .. }))
    });
    // The stop runs on the *next* tick's `pre_tick` (the goal's
    // `canContinueToUse` is read after the spit tick).
    srv.tick_n(2);
    assert!(!llama_did_spit(&srv, llama), "the flag is cleared after the stop");
    let target = match srv.server.entity_of(llama).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.ai.state.target.clone(),
        _ => None,
    };
    assert!(
        target.is_none(),
        "the spit ends the hurt-by chase: {target:?}"
    );
}
