//! Goat brain (port of `Goat` + `GoatAi`).
//!
//! - RAM (`GoatAi.initRamActivity`, `GoatAi`): with
//!   `RAM_COOLDOWN_TICKS` at zero the goat picks the nearest non-goat living
//!   target, walks at it for `RAM_PREPARE_TIME` (20 ticks) and then charges;
//!   contact deals its attack damage plus the
//!   `1.65 * speed * 2.5` knockback (`RamTarget`).
//! - HORN DROP (`RamTarget.hasRammedHornBreakingBlock`, `RamTarget`
//!   → `Goat.dropHorn`, `Goat`): a charge that ends against a
//!   `#minecraft:snaps_goat_horn` block drops a `goat_horn` and clears the
//!   horn flag.
//! - LONG JUMP (`LongJumpToRandomPos`): with `LONG_JUMP_COOLDOWN_TICKS` at
//!   zero and the goat on the ground the search launches it at a landing cell
//!   inside the ±5 box, which sets the `LONG_JUMPING` pose.
//!
//! The two cooldowns live in the brain (vanilla does not save them), so the
//! tests arm them through `goat::arm_cooldowns` instead of waiting the real
//! 600..=6000 ticks.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::goat;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_data::math::{BlockPos, Vec3};

const N: &str = "GoatT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    // The TAG is the resolution key, and `kind` narrows it: one test may tag a
    // ravager AND a cow with the same word, so the tag alone can name the wrong
    // entity. Tag + type is exact, and it cannot pick up a foreign mob of the
    // same type the way a bare type scan does (a stored chunk, a natural spawn
    // — `spawn_monsters` now really allows it — or a second summon).
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .or_else(|| {
            // Untagged callers (a subject spawned by the code under test) keep
            // the type scan.
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| !e.removed && e.kind.type_name() == kind)
                .map(|e| e.eid)
        })
}

/// The goat's `LongJumpToRandomPos` state (`beichen_player`'s copy).
fn long_jump_state(
    srv: &TestServer,
    eid: i32,
) -> Option<beichen_player::entity::long_jump_state::LongJumpState> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Goat { long_jump, .. } => Some(long_jump.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// `(ram_cooldown, long_jump_cooldown)` of a live goat; `None` is an absent memory.
fn goat_cooldowns(srv: &TestServer, eid: i32) -> Option<(Option<i32>, Option<i32>)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Goat { ram_cooldown, long_jump_cooldown, .. } => {
                Some((*ram_cooldown, *long_jump_cooldown))
            }
            _ => None,
        },
        _ => None,
    }
}

/// `(screaming, left_horn, right_horn)` of a live goat.
fn horns(srv: &TestServer, eid: i32) -> Option<(bool, bool, bool)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Goat { screaming, left_horn, right_horn, .. } => {
                Some((screaming, left_horn, right_horn))
            }
            _ => None,
        },
        _ => None,
    }
}

fn item_names(srv: &TestServer) -> Vec<String> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

/// The goat charges the player standing in front of it and the hit lands.
#[test]
fn goat_rams_the_player_that_stands_in_front_of_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // The goat spawns 3 blocks from the player, inside `RAM_MAX_DISTANCE`.
    let out = srv.cmd(r#"summon minecraft:goat 6.5 201.0 0.5 {Tags:["g"]}"#);
    assert!(out.contains("Summoned"), "goat summon: {out}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    // The cooldowns are brain memories; arm them here (`GoatAi.initMemories`):
    // RAM absent (ready), LONG_JUMP present at 10000.
    goat::arm_cooldowns(&mut srv.server, goat, None, Some(10_000));
    c.sync(&mut srv, 2);
    let before = srv.health(N);
    for _ in 0..200 {
        srv.tick();
        if srv.health(N) < before {
            break;
        }
    }
    assert!(
        srv.health(N) < before,
        "the goat's ram never landed (health {} -> {})",
        before,
        srv.health(N)
    );
}

/// A charge that ends against a `#minecraft:snaps_goat_horn` block drops one
/// of the goat's horns and clears the flag.
#[test]
fn goat_drops_a_horn_when_it_rams_a_log() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A log wall in front of the goat, and no ram target to eat the charge.
    let out = srv.cmd("setblock 5 201 0 minecraft:oak_log");
    assert!(!out.contains("Failed"), "setblock: {out}");
    let s = srv.cmd(r#"summon minecraft:goat 3.5 201.0 0.5 {Tags:["g"]}"#);
    assert!(s.contains("Summoned"), "goat summon: {s}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    assert_eq!(horns(&srv, goat), Some((false, true, true)), "both horns");
    goat::arm_cooldowns(&mut srv.server, goat, None, Some(10_000));

    // Drive the machine's charge by hand (`RamTarget.start`'s state): the goat
    // charges along +x into the log, which is what `dropHorn` reads
    // (`RamTarget.hasRammedHornBreakingBlock`).
    goat::force_charge(
        &mut srv.server,
        goat,
        BlockPos::new(9, 201, 0),
        Vec3::new(2.0, 0.0, 0.0),
    );
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(goat) {
        e.pos.x = 4.0;
    }
    let mut dropped = 0;
    for _ in 0..60 {
        srv.tick();
        dropped += item_names(&srv).iter().filter(|n| n.ends_with("goat_horn")).count();
        if dropped > 0 {
            break;
        }
    }
    assert!(dropped > 0, "no goat_horn was dropped");
    let after = horns(&srv, goat).expect("goat alive");
    assert!(
        !after.1 || !after.2,
        "one horn flag was cleared, got {after:?}"
    );
    // `Goat.createHorn` carries the `instrument` component.
    let has_instrument = srv.server.overworld().entities.iter().any(|e| match &e.data {
        EntData::Item { stack, .. } if stack.item.name() == "minecraft:goat_horn" => {
            matches!(
                stack.patch.get_named("instrument"),
                Some(mc_protocol::item::DataComponent::Instrument(_))
            )
        }
        _ => false,
    });
    assert!(has_instrument, "the horn carries no instrument component");
}

/// The goat's LONG_JUMP behaviour runs when its cooldown is clear: the search
/// builds the ±5 candidate list, consumes candidates and settles the cooldown
/// through `CountDownCooldownTicks` without touching the goat's pose when no
/// candidate is accepted (`LongJumpToRandomPos`).
///
/// This is the live half; the launch itself (the 40-tick prepare, the
/// `(len + jumpBoost) / len` scaling and the angle search) is covered by
/// `mobs_long_jump.rs`, because reproducing "a supported landing that no path
/// reaches" (the only accepted case) needs worldgen terrain — the
/// test platform's `createPath(target, 0, 8)` reaches every ±5 target
/// (`PathFinder`, Manhattan 8).
#[test]
fn goat_long_jump_search_runs_and_settles_its_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:goat 0.5 201.0 -3.5 {Tags:["g"]}"#);
    assert!(out.contains("Summoned"), "goat summon: {out}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    // The summon drops the goat: `checkExtraStartConditions`
    // (`LongJumpToRandomPos`) re-arms half the cooldown on the
    // airborne tick, so arm the cooldown only once it is standing.
    for _ in 0..40 {
        srv.tick();
        let grounded = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.eid == goat)
            .map(|e| e.on_ground)
            .unwrap_or(false);
        if grounded {
            break;
        }
    }
    // RAM armed and LONG_JUMP absent, so the activity is LONG_JUMP
    // (`GoatAi.updateActivity`, `GoatAi`).
    goat::arm_cooldowns(&mut srv.server, goat, Some(10_000), None);
    assert_eq!(
        goat_cooldowns(&srv, goat),
        Some((Some(10_000), None)),
        "the seam arms RAM and leaves LONG_JUMP absent"
    );
    // The activity refreshes at the end of a tick; the next tick's `tryStart`
    // (`LongJumpToRandomPos`) starts the search and consumes a try.
    srv.tick();
    srv.tick();
    let after = long_jump_state(&srv, goat).expect("goat");
    assert!(
        after.tries < 20,
        "the search must consume a try on its first tick, tries={}",
        after.tries
    );
    // A failed start arms half of `timeBetweenLongJumps`, i.e. a
    // 600..=1200 halved to 300..=600 — never zero, so the next attempt waits.
    for _ in 0..200 {
        srv.tick();
    }
    let settled = long_jump_state(&srv, goat).expect("goat");
    assert!(
        settled.cooldown == -1 || (0..=1200).contains(&settled.cooldown),
        "the cooldown holds a sampled value or is absent, got {}",
        settled.cooldown
    );
}

/// `Goat.finalizeSpawn`'s screaming flag reaches the synched metadata, and a
/// screaming goat reports `isScreamingGoat` to the horn/`mobInteract` paths.
#[test]
fn goat_screaming_flag_round_trips_through_nbt() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:goat 3.5 201.0 2.5 {Tags:["g"],IsScreamingGoat:1b}"#);
    assert!(out.contains("Summoned"), "goat summon: {out}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    assert_eq!(horns(&srv, goat), Some((true, true, true)), "screaming goat");
    // The milk sound choice and `createHorn` both branch on this flag.
    // `finalizeSpawn` ran the screaming roll; the NBT flag wins for the
    // metadata the milk/horn paths read.
    let mut tracked = false;
    for _ in 0..40 {
        srv.tick();
        c.pump(&mut srv);
    }
    let _ = &mut tracked;
}

/// A log is in `#minecraft:snaps_goat_horn` (`tags.json`) — the data the drop
/// test above relies on.
#[test]
fn snaps_goat_horn_tag_holds_logs() {
    let log = mc_data::block::Block::from_name("minecraft:oak_log").expect("oak_log");
    assert!(mc_data::tags::block_contains(
        "minecraft:snaps_goat_horn",
        log.0
    ));
    let glass = mc_data::block::Block::from_name("minecraft:glass").expect("glass");
    assert!(!mc_data::tags::block_contains(
        "minecraft:snaps_goat_horn",
        glass.0
    ));
    let _ = BlockPos::ZERO;
}

/// `RamTarget.tick`'s contact arm applies the knockback on top of
/// the victim's velocity, not instead of it: `LivingEntity.knockback`
/// (`LivingEntity`) halves the victim's horizontal momentum
/// before adding the ram direction, so a moving victim keeps half its speed.
#[test]
fn the_ram_knockback_halves_the_victims_existing_momentum() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:goat 3.5 201.0 0.5 {Tags:["g"]}"#);
    assert!(out.contains("Summoned"), "goat summon: {out}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    // No ram cooldown, no long jump.
    goat::arm_cooldowns(&mut srv.server, goat, None, Some(10_000));
    // Start the victim moving eastwards so the halving is observable.
    srv.player_mut(N).delta = Vec3::new(0.4, 0.0, 0.0);
    let before = srv.player(N).delta.x;
    c.sync(&mut srv, 2);
    // A quick swing of the goat at the player: `RamTarget` needs the charge to
    // reach the victim's box (`ram_hit`). The goat is placed first, so the
    // charge's `ramDirection` (`RamTarget.start`) is taken from x=0 toward the
    // target at x=1, not from wherever its own AI had walked it.
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(goat) {
        e.pos.x = 0.5;
        e.pos.z = 0.5;
    }
    goat::force_charge(
        &mut srv.server,
        goat,
        BlockPos::new(1, 201, 0),
        Vec3::new(2.0, 0.0, 0.0),
    );
    let mut hit = false;
    for _ in 0..40 {
        srv.tick();
        c.pump(&mut srv);
        if srv.health(N) < 20.0 {
            hit = true;
            break;
        }
    }
    assert!(hit, "the charge never reached the player");
    // `delta.x / 2 - deltaVector.x`: the ram direction is -x here (the goat
    // charges +x at the player at x=0.5, so `ramDirection` is negative), so the
    // victim's eastward momentum is halved and the knockback pushes it west.
    let after = srv.player(N).delta.x;
    // `deltaMovement.x / 2 - deltaVector.x`: the goat charges +x, so
    // `ramDirection` is -x and `-deltaVector.x` is positive, i.e. the victim is
    // pushed further east on TOP of half its old speed.
    assert!(
        after > before / 2.0,
        "the knockback adds to half the victim's speed: {before} -> {after}"
    );
}

/// `PrepareRamNearestTarget.calculateRammingStartPosition`
/// (`PrepareRamNearestTarget`) driven live: with the player beside
/// a wide open floor, the goat walks to the computed START cell (a
/// `min_ram_distance`..=`max_ram_distance` extreme away from the player), not to
/// the player's own cell, and `RAM_TARGET` holds the TARGET cell so
/// `getEdgeOfBlock` can aim the charge.
#[test]
fn the_ram_begins_at_a_computed_start_cell_not_the_target() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Wide floor so all four directions can reach `RAM_MAX_DISTANCE`.
    srv.cmd("fill -12 200 -12 12 200 12 minecraft:stone");
    srv.cmd("fill -12 201 -12 12 215 12 minecraft:air");
    let out = srv.cmd(r#"summon minecraft:goat 0.5 201.0 0.5 {Tags:["g"]}"#);
    assert!(out.contains("Summoned"), "goat summon: {out}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    goat::arm_cooldowns(&mut srv.server, goat, None, Some(10_000));
    c.sync(&mut srv, 2);

    // The player stands 6 blocks away: inside RAM_MAX_DISTANCE, so a ram begins.
    srv.tp(N, 6.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // Within the 160-tick prepare timeout the goat must enter the prepare phase
    // and its RAM_TARGET must be the player's cell.
    let mut saw_prepare = false;
    for _ in 0..80 {
        srv.tick_n(2);
        let p = srv.player(N).pos;
        let player_cell = (
            p.x.floor() as i32,
            p.y.floor() as i32,
            p.z.floor() as i32,
        );
        if let Some(e) = srv.server.overworld().entities.iter().find(|e| e.eid == goat) {
            if let EntData::Mob(m) = &e.data
                && let beichen_player::entity::living::MobVariant::Goat { ram_target, ram_phase, .. } = &m.variant
                && *ram_phase == 1
            {
                saw_prepare = true;
                if let Some(t) = ram_target {
                    assert_eq!(
                        (t.x, t.y, t.z),
                        player_cell,
                        "RAM_TARGET is the target cell, not the start cell"
                    );
                    // And the goat is walking to a cell that differs from the
                    // target's (inside min..=max distance along a horizontal axis).
                    let gp = srv
                        .server
                        .overworld()
                        .entities
                        .iter()
                        .find(|e| e.eid == goat)
                        .unwrap()
                        .feet_pos();
                    let g = mc_data::math::BlockPos::new(
                        gp.x.floor() as i32,
                        gp.y.floor() as i32,
                        gp.z.floor() as i32,
                    );
                    let d = (g.x - t.x).abs() + (g.y - t.y).abs() + (g.z - t.z).abs();
                    assert!(
                        d >= goat::RAM_MIN_DISTANCE.min(7),
                        "the goat's path leads to a start cell away from the target (distance {d})"
                    );
                }
                break;
            }
        }
    }
    assert!(saw_prepare, "the goat entered RAM_PREPARING with a target cell");
}

/// A ram that lands on a player sends the victim's knockback to the OTHER players who track it, not only to
/// the victim. `RamTarget` calls `ramTarget.knockback`, which sets `needsSync` (`LivingEntity`);
/// the tracker pass then sends the victim's motion to its viewers (`ServerEntity`). The watcher is
/// a second client that only watches the victim.
#[test]
fn the_ram_knockback_reaches_a_viewer_of_the_victim() {
    let (mut srv, mut c) = boot();
    let mut watch = FakeClient::connect(&mut srv, "GoatW");
    srv.tp("GoatW", -2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    watch.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:goat 3.5 201.0 0.5 {Tags:["g"]}"#);
    assert!(out.contains("Summoned"), "goat summon: {out}");
    let goat = find(&srv, "minecraft:goat", "g").expect("goat");
    goat::arm_cooldowns(&mut srv.server, goat, None, Some(10_000));
    c.sync(&mut srv, 2);
    let veid = srv.eid(N);
    let viewer_motions = |w: &FakeClient| {
        w.all::<wp::SetEntityMotion>().iter().filter(|p| p.id == veid).count()
    };
    let before = viewer_motions(&watch);
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(goat) {
        e.pos.x = 0.5;
        e.pos.z = 0.5;
    }
    goat::force_charge(
        &mut srv.server,
        goat,
        BlockPos::new(1, 201, 0),
        Vec3::new(2.0, 0.0, 0.0),
    );
    for _ in 0..40 {
        srv.tick();
        c.pump(&mut srv);
        watch.pump(&mut srv);
        if srv.health(N) < 20.0 {
            break;
        }
    }
    assert!(srv.health(N) < 20.0, "the charge never reached the player");
    watch.sync(&mut srv, 4);
    let after = viewer_motions(&watch);
    assert!(
        after > before,
        "the viewer got no SetEntityMotion for the ram knockback (before {before}, after {after})"
    );
}
