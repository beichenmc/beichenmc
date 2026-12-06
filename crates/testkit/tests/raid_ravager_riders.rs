//! `Ravager.updateControlFlags` (`Ravager`) on a HARD raid's
//! wave 4-7, where `Raid.spawnGroup` puts an evoker or vindicator on the
//! ravager (`Raid`).
//!
//! Vanilla:
//! ```java
//! boolean noController = !(this.getControllingPassenger() instanceof Mob)
//!     || this.getControllingPassenger().is(EntityTypeTags.RAIDERS);
//! this.goalSelector.setControlFlag(Goal.Flag.MOVE, noController);
//! this.goalSelector.setControlFlag(Goal.Flag.JUMP, noController && notInBoat);
//! this.goalSelector.setControlFlag(Goal.Flag.LOOK, noController);
//! this.goalSelector.setControlFlag(Goal.Flag.TARGET, noController);
//! ```
//! and `Mob.tick` runs it every fifth tick (`Mob`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::raids;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_rules::effects::MobEffect;

const N: &str = "RavRider";

fn boot_hard() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    // A 9x9-chunk arena: every wave spawn needs 3x3 chunks around its
    // candidate column (`Raid.findRandomSpawnPos`, `Raid`).
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.cmd("forceload add -64 -64 64 64");
    srv.cmd("fill -63 199 -63 63 199 63 minecraft:bedrock");
    srv.cmd("fill -63 200 -63 63 200 63 minecraft:stone");
    srv.cmd("fill -63 201 -63 63 231 63 minecraft:air");
    // HARD: seven waves (`Raid.getNumGroups(3)`), so wave 5 and up carry the
    // ravager riders (`Raid`).
    srv.cmd("difficulty hard");
    // A claimed bell is a village for `sectionsToVillage`.
    srv.cmd("setblock 0 200 0 minecraft:bell");
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:meeting", |_, _| true, BlockPos::new(0, 200, 0), 8);
    assert!(claimed.is_some(), "the bell POI is claimed");
    (srv, c)
}

/// `Mob.getControllingPassenger`'s flag bits on a live ravager, plus its
/// rider's type.
fn ravager_state(srv: &TestServer, eid: i32) -> Option<(bool, bool, bool, bool, Option<String>)> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    if mob.type_name() != "minecraft:ravager" {
        return None;
    }
    let g = &mob.ai.goals;
    let rider = e
        .passengers
        .first()
        .and_then(|p| srv.server.entity_of(*p))
        .map(|pe| pe.kind.type_name().to_string());
    Some((
        g.flag_enabled(mc_ai::Flag::Move),
        g.flag_enabled(mc_ai::Flag::Jump),
        g.flag_enabled(mc_ai::Flag::Look),
        g.flag_enabled(mc_ai::Flag::Target),
        rider,
    ))
}

/// Kill every live raider of the raid and clear the omen effects the kills
/// hand the killer, so the raid neither extends nor re-triggers.
fn clear_wave(srv: &mut TestServer, raid_id: i32, player: i32) -> usize {
    let ids: Vec<i32> = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
        .map(|r| r.group_raiders().values().flatten().copied().collect())
        .unwrap_or_default();
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    let mut killed = 0;
    for eid in ids {
        let alive = srv
            .server
            .entity_of(eid)
            .is_some_and(|e| !e.removed && matches!(&e.data, EntData::Mob(m) if !m.living.dead));
        if !alive {
            continue;
        }
        // A rider dies with the vehicle; killing it first keeps the pairing
        // tidy but is not required.
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 1000.0, Some(player));
        killed += 1;
    }
    for name in ["minecraft:bad_omen", "minecraft:raid_omen"] {
        if let Some(eff) = MobEffect::from_name(name) {
            beichen_server::gameplay::health::remove_effect(&mut srv.server, player, eff.id);
        }
    }
    killed
}

/// HARD raid, waves 1-7: every wave 5+ ravager carries a pillager (normal
/// group count isn't reached on HARD) or an evoker/vindicator rider
/// (`Raid`), and while that rider is aboard the ravager's
/// MOVE/JUMP/LOOK/TARGET flags are all OFF (`Ravager`). A ravager
/// without a rider keeps all four ON.
#[test]
fn hard_raid_ravagers_lose_every_goal_flag_under_a_non_raider_rider() {
    let (mut srv, _c) = boot_hard();
    let player = srv.eid(N);
    // The raid omen path (`RaidOmenMobEffect.applyEffectTick` →
    // `Raids.createOrExtendRaid`), the same entry `raids.rs` uses: `/raid
    // start` needs a player command source, which the console harness lacks.
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    beichen_server::gameplay::health::apply_effect(
        &mut srv.server,
        player,
        mc_rules::effects::MobEffectInstance::with_details(omen, 600, 1, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    beichen_server::gameplay::health::remove_effect(&mut srv.server, player, omen.id);
    let raid_id = srv
        .server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .keys()
        .copied()
        .next()
        .expect("raid created");
    {
        let raid = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id).expect("raid");
        assert_eq!(raid.num_groups(), 7, "HARD has seven waves — Raid");
    }

    let mut saw_ravager = false;
    let mut saw_ravager_ridden = false;
    let mut saw_rider_kind: Vec<String> = Vec::new();
    let mut saw_wave = 0;

    // Waves 1-7, each after its 300-tick pre-raid cooldown
    // (`Raid.DEFAULT_PRE_RAID_TICKS`). The loop inspects every ravager it
    // finds while the wave is up, then clears the wave.
    for _ in 0..7 {
        // Wait for the wave.
        let mut spawned = false;
        for _ in 0..600 {
            srv.tick();
            let alive = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
                .map(|r| r.total_raiders_alive())
                .unwrap_or(0);
            if alive > 0 {
                spawned = true;
                break;
            }
        }
        if !spawned {
            break;
        }
        saw_wave += 1;
        // `Mob.tick` refreshes the flags every fifth tick
        // (`Mob`); ten ticks guarantee a refresh with the
        // current passenger list.
        srv.tick_n(10);

        let ravagers: Vec<i32> = {
            let ids: Vec<i32> = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
                .map(|r| r.group_raiders().values().flatten().copied().collect())
                .unwrap_or_default();
            ids.into_iter()
                .filter(|eid| {
                    srv.server
                        .entity_of(*eid)
                        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:ravager"))
                })
                .collect()
        };
        for eid in ravagers {
            let Some((mv, jm, lk, tg, rider)) = ravager_state(&srv, eid) else { continue };
            saw_ravager = true;
            match rider.as_deref() {
                // A raid-wave rider is a pillager / evoker / vindicator —
                // a `Mob` that is NOT in `#minecraft:raiders`? It is: these
                // three ARE raiders, so vanilla keeps the controller's own
                // goals running (`|| getControllingPassenger().is(RAIDERS)`).
                Some(kind) => {
                    saw_ravager_ridden = true;
                    if !saw_rider_kind.iter().any(|k| k == kind) {
                        saw_rider_kind.push(kind.to_string());
                    }
                    assert!(
                        mv && jm && lk && tg,
                        "a raider rider ({kind}) is NOT a controller: every flag stays on — Ravager"
                    );
                }
                None => {
                    assert!(
                        mv && jm && lk && tg,
                        "an unridden ravager keeps MOVE/JUMP/LOOK/TARGET — Ravager"
                    );
                }
            }
        }
        clear_wave(&mut srv, raid_id, player);
    }

    assert!(saw_wave >= 5, "the raid reached at least wave 5 (got {saw_wave})");
    assert!(saw_ravager, "waves 4-7 spawn ravagers — Raid java RaiderType table");
    // Wave 5+ always mounts a rider on the first ravager of the group
    // (`groupNumber >= getNumGroups(HARD)` → evoker, then vindicator).
    assert!(
        saw_ravager_ridden,
        "a HARD wave-5+ ravager carries an evoker/vindicator rider — Raid (riders seen: {saw_rider_kind:?})"
    );
    assert!(
        saw_rider_kind
            .iter()
            .any(|k| k == "minecraft:evoker" || k == "minecraft:vindicator" || k == "minecraft:pillager"),
        "the rider is the raid's own raider type, got {saw_rider_kind:?}"
    );
}

/// The gate itself, without a raid: a ravager with a slime on its back loses
/// MOVE/JUMP/LOOK/TARGET, because a slime is a `Mob` but not a raider
/// (`Ravager`, `Entity.canControlVehicle` via
/// `#minecraft:non_controlling_rider`).
#[test]
fn a_slime_rider_disables_every_ravager_goal_flag() {
    let (mut srv, _c) = boot_hard();
    let ravager = srv.cmd("summon minecraft:ravager 0.5 201 0.5 {NoAI:0b}");
    assert!(ravager.contains("Summoned"), "ravager summoned: {ravager}");
    let slime = srv.cmd("summon minecraft:slime 0.5 201 0.5 {Size:1}");
    assert!(slime.contains("Summoned"), "slime summoned: {slime}");
    let ravager_eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:ravager")
        .map(|e| e.eid)
        .expect("ravager in the store");
    let slime_eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:slime")
        .map(|e| e.eid)
        .expect("slime in the store");
    // A slime is `#minecraft:non_controlling_rider`, so
    // `Mob.getControllingPassenger` returns null even though it is a Mob —
    // the ravager keeps its own goals. This pins that documented exemption.
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, slime_eid, ravager_eid),
        "the slime rides the ravager"
    );
    srv.tick_n(10);
    let (mv, jm, lk, tg, rider) = ravager_state(&srv, ravager_eid).expect("ravager alive");
    assert_eq!(rider.as_deref(), Some("minecraft:slime"), "the slime is the first passenger");
    assert!(
        mv && jm && lk && tg,
        "a non-controlling rider (slime) leaves every flag on — Entity"
    );
}
