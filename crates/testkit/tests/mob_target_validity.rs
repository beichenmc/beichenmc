//! `Mob.setTarget` / `Mob.getTarget` and `asValidTarget` (`Mob`): a mob never keeps a
//! target that became invalid. Two gates do it in vanilla and both used to be missing here:
//!
//! - `setTarget` stores `asValidTarget(target)`, which is `null` for a creative/spectator player
//!   (`Mob`). The port's `AiAction::SetTarget` dispatch only ran the zombified-piglin
//!   anger hook and never wrote the target at all, and never validated.
//! - `getTarget` re-applies `asValidTarget` on every read, so a target that *becomes* invalid
//!   disappears without needing a fresh `setTarget`.
//!
//! `canBeSeenAsEnemy` (`LivingEntity`) is the other half: `!isInvulnerable() &&
//! !isSpectator() && isAlive()`. The port's player view ignored spectating and death, so a zombie
//! kept attacking a dead player.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "TargetValidity";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    // Night, so the zombie's daylight burn does not interfere with the target checks.
    srv.cmd("time set 18000");
    (srv, c)
}

fn summon_kind(srv: &mut TestServer, kind: &str, at: &str) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let out = srv.cmd(&format!("summon {kind} {at}"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing after summon"))
}

fn summon_zombie(srv: &mut TestServer) -> i32 {
    // `{}` skips `finalizeSpawn`: a plain zombie can be a baby chicken jockey,
    // whose size and passenger change the targeting assertions.
    summon_kind(srv, "minecraft:zombie", "3.5 201.0 0.5 {}")
}

/// The zombie `summon_zombie` spawned, selected by its spawn position. A bare `@e[type=minecraft:zombie,limit=1]` picks
/// whichever zombie the store lists first, and the world copy has natural zombies of its own (`TestServer::eids_of`), so it
/// could slow one of those and leave the test's zombie free to stroll.
const SPAWN_ZOMBIE: &str = "@e[type=minecraft:zombie,x=3.5,y=201.0,z=0.5,distance=..0.5,limit=1]";

/// The target the mob's shared body holds, as the readers see it.
fn target_of(srv: &TestServer, eid: i32) -> Option<Option<i32>> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).map(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

/// A zombie acquires the player as its target: `NearestAttackableTargetGoal` reaching
/// `Mob.setTarget`, which is the behaviour the old dispatch never performed.
#[test]
fn a_zombie_acquires_the_player_as_its_target() {
    let (mut srv, _c) = boot();
    let z = summon_zombie(&mut srv);
    let pid = srv.eid(N);
    let got = (1..=200).any(|_| {
        srv.tick();
        target_of(&srv, z) == Some(Some(pid))
    });
    assert!(got, "the zombie targeted the player");
}

/// A player who turns creative stops being a valid target (`Mob.asValidTarget`, `Mob`),
/// even though the target id never changes and no new `setTarget` is queued.
#[test]
fn a_creative_player_is_no_longer_a_target() {
    let (mut srv, mut c) = boot();
    let z = summon_zombie(&mut srv);
    let pid = srv.eid(N);
    assert!(
        (1..=200).any(|_| {
            srv.tick();
            target_of(&srv, z) == Some(Some(pid))
        }),
        "fixture: the zombie targeted the player first"
    );
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    let cleared = (1..=40).any(|_| {
        srv.tick();
        target_of(&srv, z) == Some(None)
    });
    assert!(cleared, "the creative player is no longer a valid target");
}

/// A dead player is no longer a target: `canBeSeenAsEnemy` needs `isAlive()`
/// (`LivingEntity`), which the port's player view used to ignore.
#[test]
fn a_dead_player_is_no_longer_a_target() {
    let (mut srv, mut c) = boot();
    let z = summon_zombie(&mut srv);
    let pid = srv.eid(N);
    assert!(
        (1..=200).any(|_| {
            srv.tick();
            target_of(&srv, z) == Some(Some(pid))
        }),
        "fixture: the zombie targeted the player first"
    );
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    let cleared = (1..=40).any(|_| {
        srv.tick();
        target_of(&srv, z) == Some(None)
    });
    assert!(cleared, "a dead player is not a valid target");
}

/// `Creeper.setTarget` (`Creeper`) returns before `super.setTarget` for a goat, so the
/// goat is never stored and the creeper keeps the target it had. A zombie still takes a goat, so the
/// refusal belongs to the creeper alone. `alert_others` and `HurtByTargetGoal` reach this write.
#[test]
fn a_creeper_refuses_a_goat_target_and_keeps_its_old_one() {
    let (mut srv, _c) = boot();
    let creeper = summon_kind(&mut srv, "minecraft:creeper", "3.5 201.0 0.5");
    let goat = summon_kind(&mut srv, "minecraft:goat", "5.5 201.0 0.5");
    let zombie = summon_kind(&mut srv, "minecraft:zombie", "7.5 201.0 0.5");
    let pid = srv.eid(N);
    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, creeper, Some(pid));
    assert_eq!(target_of(&srv, creeper), Some(Some(pid)), "the creeper targets the player");
    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, creeper, Some(goat));
    assert_eq!(
        target_of(&srv, creeper),
        Some(Some(pid)),
        "a goat is refused and the creeper keeps the player"
    );
    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, zombie, Some(goat));
    assert_eq!(target_of(&srv, zombie), Some(Some(goat)), "a zombie takes the goat");
}

/// `Wolf.tryToTame` (`Wolf`) and the owner's sit toggle (`Wolf`) both
/// `setTarget(null)`: a tamed wolf drops the target it held, and so does a sit toggle.
#[test]
fn a_wolf_drops_its_target_on_tame_and_on_the_owner_sit_toggle() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let pid = srv.eid(N);
    // NoAI keeps the wolf still, so the owner's clicks below stay within interaction reach.
    let out = srv.cmd("summon minecraft:wolf 1.5 201 1.5 {Tame:0b,NoAI:1b}");
    assert!(out.contains("Summoned"), "summon wolf: {out}");
    let wolf = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:wolf")
        .map(|e| e.eid)
        .expect("the wolf is live");
    // Each failed roll consumes one bone (`Wolf.mobInteract`), so 64 bones cover the loop below.
    srv.give(N, "bone", 64);
    c.hold(&mut srv, "bone");
    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, wolf, Some(pid));
    assert_eq!(target_of(&srv, wolf), Some(Some(pid)), "the wolf targets the player");
    for _ in 0..64 {
        if wolf_tamed(&srv, wolf) {
            break;
        }
        // A target alone is not anger, but the goals can start the persistent anger timer for it; an angry wolf
        // refuses bones (`Wolf`), so keep it calm and keep the target the test is about.
        if let EntData::Mob(m) = &mut srv.server.entity_of_mut(wolf).expect("wolf").data
            && let beichen_player::entity::living::MobVariant::Wolf { anger_end_time, .. } = &mut m.variant
        {
            *anger_end_time = 0;
        }
        beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, wolf, Some(pid));
        c.interact_entity(&mut srv, wolf, 0);
        srv.tick_n(1);
    }
    assert!(wolf_tamed(&srv, wolf), "the wolf tamed");
    assert_eq!(target_of(&srv, wolf), Some(None), "a tamed wolf drops its target");
    // `Wolf.tryToTame` ends with `setOrderedToSit(true)` (`Wolf`).
    assert!(wolf_sitting(&srv, wolf), "a bone-tamed wolf is ordered to sit");

    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, wolf, Some(pid));
    c.interact_entity(&mut srv, wolf, 0);
    assert!(!wolf_sitting(&srv, wolf), "the owner's click toggled sit off (Wolf)");
    assert_eq!(target_of(&srv, wolf), Some(None), "the owner's sit toggle drops its target");
}

fn wolf_tamed(srv: &TestServer, eid: i32) -> bool {
    matches!(
        srv.server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, beichen_player::entity::living::MobVariant::Wolf { tame: true, .. })
    )
}

fn wolf_sitting(srv: &TestServer, eid: i32) -> bool {
    matches!(
        srv.server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, beichen_player::entity::living::MobVariant::Wolf { sitting: true, .. })
    )
}

/// Invisibility is not an enemy gate. `LivingEntity.canBeSeenAsEnemy` (`LivingEntity`)
/// is `!isInvulnerable() && canBeSeenByAnyone()`; invisibility only scales the range a mob notices
/// the player from, through `getVisibilityPercent`. With no armour the cover is 0.1, so
/// the factor is `0.7 * 0.1 = 0.07` and a zombie's 35-block follow range shrinks to 2.45 blocks
/// (`TargetingConditions`, floored at 2 blocks). The port used to fold invisibility into
/// `can_be_seen_as_enemy`, so no mob ever targeted an invisible player.
#[test]
fn an_invisible_player_is_targeted_inside_the_reduced_range() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("effect give {N} minecraft:invisibility 300 0"));
    let z = summon_zombie(&mut srv);
    srv.cmd(&format!("effect give {SPAWN_ZOMBIE} minecraft:slowness 1000 127"));
    // The zombie stands at x=3.5; the player at x=1.5 is 2.0 blocks away, inside 2.45.
    srv.tp(N, 1.5, 201.0, 0.5);
    let pid = srv.eid(N);
    let got = (1..=200).any(|_| {
        srv.tick();
        target_of(&srv, z) == Some(Some(pid))
    });
    assert!(got, "an invisible player inside the reduced range is targeted");
}

/// Outside the reduced range the invisible player is not targeted. The same position is then
/// targeted once the effect is gone, so the negative result comes from the range and not from the
/// fixture (a visible player at 4 blocks is inside the zombie's full 35-block follow range).
#[test]
fn an_invisible_player_outside_the_reduced_range_is_not_targeted() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("effect give {N} minecraft:invisibility 300 0"));
    let z = summon_zombie(&mut srv);
    // A zombie strolls while it has no target and could walk across the 2.45-block boundary in 200
    // ticks. Slowness at amplifier 127 clamps its movement speed to zero, so it holds its position.
    srv.cmd(&format!("effect give {SPAWN_ZOMBIE} minecraft:slowness 1000 127"));
    // The player at x=-0.5 is 4.0 blocks from the zombie: outside 2.45, inside 35.
    srv.tp(N, -0.5, 201.0, 0.5);
    let pid = srv.eid(N);
    let early = (1..=200).any(|_| {
        srv.tick();
        target_of(&srv, z) == Some(Some(pid))
    });
    assert!(!early, "an invisible player outside the reduced range is not targeted");
    srv.cmd(&format!("effect clear {N} minecraft:invisibility"));
    c.sync(&mut srv, 2);
    let visible = (1..=200).any(|_| {
        srv.tick();
        target_of(&srv, z) == Some(Some(pid))
    });
    assert!(visible, "the same position is targeted once the player is visible");
}

/// `Player.canBeSeenAsEnemy` (`Player`) is `!abilities.invulnerable && canBeSeenByAnyone()`: a creative
/// player is never a candidate, so a creative player standing nearer does not shield a survival player from the zombie's
/// nearest-target search (`ServerEntityGetter.getNearestEntity`, `TargetingConditions.test`, `TargetingConditions`).
#[test]
fn a_creative_player_nearer_than_a_survival_player_does_not_shield_it() {
    let (mut srv, _c) = boot();
    let mut rival = FakeClient::connect(&mut srv, "TargetRival");
    srv.tp("TargetRival", 4.5, 201.0, 0.5);
    rival.sync(&mut srv, 4);
    srv.cmd("gamemode creative TargetRival");
    rival.sync(&mut srv, 2);
    let z = summon_zombie(&mut srv);
    let pid = srv.eid(N);
    let rival_eid = srv.eid("TargetRival");
    let mut picked_rival = false;
    let got = (1..=300).any(|_| {
        srv.tick();
        if target_of(&srv, z) == Some(Some(rival_eid)) {
            picked_rival = true;
        }
        target_of(&srv, z) == Some(Some(pid))
    });
    assert!(!picked_rival, "a creative player is never the zombie's target");
    assert!(got, "the zombie targets the survival player past the creative one");
}
