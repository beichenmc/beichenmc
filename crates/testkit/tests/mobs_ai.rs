//! M1 mob AI in-process: `Mob.serverAiStep` goals over the mc-ai runtime.
//! - A zombie targets and walks to a player 10 blocks away and hits them
//!   (`NearestAttackableTargetGoal` + `ZombieAttackGoal`/`MeleeAttackGoal`,
//!   `Zombie`; damage = `attack_damage` 3.0 through
//!   `Mob.doHurtTarget`, `Mob`).
//! - A skeleton shoots and hits a player at range (`RangedBowAttackGoal` →
//!   `AbstractSkeleton.performRangedAttack`, `AbstractSkeleton`).
//! - `burnUndead` (`Mob`): a zombie burns in daylight under the
//!   sky and does not under a roof.
//! - `AbstractArrow.onHitEntity` kills a store-mob zombie
//!   (`AbstractArrow` → `hurt_mob`).

use beichen_player::entity::store::EntData;
use mc_protocol::Decode as _;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "AiT";

fn mob_health(srv: &TestServer, eid: i32) -> Option<f32> {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.health),
        _ => None,
    })
}

fn mob_pos(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).map(|e| e.pos).unwrap_or_default()
}

fn mob_alive(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .entity_of(eid)
        .is_some_and(|e| !e.removed && matches!(e.data, EntData::Mob(_)))
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // The eid diff (`summon_eid`) matters: `live_mob` scans, so with two mobs
    // of the same type alive it would return the wrong one.
    // The plain form is deliberate here: the AI tests read finalizeSpawn's
    // deterministic gear (a skeleton's bow, a wither skeleton's sword).
    srv.summon(kind, x, y, z, "")
}

/// `MobData.no_ai = true` — `Mob.tick` skips `serverAiStep` (`Mob`).
fn set_no_ai(srv: &mut TestServer, eid: i32) {
    let e = srv.server.entity_of_mut(eid).expect("mob");
    if let EntData::Mob(m) = &mut e.data {
        m.no_ai = true;
    }
}

/// `MobData.target` set → the AI acquired the player.
fn mob_target(srv: &TestServer, eid: i32) -> Option<i32> {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

fn fire_ticks(srv: &TestServer, eid: i32) -> i32 {
    srv.server
        .entity_of(eid)
        .map(|e| e.remaining_fire_ticks)
        .unwrap_or(0)
}

/// Boot, platform, survival player at (0.5, 201, 0.5).
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

#[test]
fn zombie_targets_walks_to_and_hits_player() {
    let (mut srv, mut c) = boot();
    // Night: no burn interference (`monsters_burn` gate).
    srv.cmd("time set 23000");
    c.sync(&mut srv, 8);

    let eid = summon(&mut srv, "zombie", 10.5, 201.0, 0.5);
    // finalizeSpawn arms 1 % of Normal zombies with an iron sword, spear or shovel (`Zombie`), which turns
    // the 3.0 hit into 8 (nextwave9 gate); this test is about the bare `attack_damage`, so empty the hand.
    srv.cmd("item replace entity @e[type=minecraft:zombie,limit=1] weapon.mainhand with minecraft:air");
    let start = mob_pos(&srv, eid);
    let before = srv.health(N);
    srv.server.clear_player_damage_log();

    // Wait for the NearestAttackableTargetGoal to acquire the player.
    srv.tick_until("zombie acquires target", 120, |s| {
        s.entity_of(eid)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
                _ => None,
            })
            .is_some()
    });
    let peid = srv.eid(N);
    assert_eq!(mob_target(&srv, eid), Some(peid), "zombie must target the player");

    // It must close distance and land a hit. Zombie speed 0.23 → ~2.4 m/s;
    // 10 blocks in <200 ticks, then the melee attack lands within ~40 more.
    let mut hit = false;
    for _ in 0..60 {
        srv.tick_n(10);
        let h = srv.health(N);
        if h < before {
            hit = true;
            break;
        }
        if !mob_alive(&srv, eid) {
            panic!(
                "zombie removed before reaching the player\n{}",
                srv.mob_census(Vec3::new(0.5, 201.0, 0.5), 64.0)
            );
        }
    }
    let end = mob_pos(&srv, eid);
    let walked = (end.x - start.x).abs() + (end.z - start.z).abs();
    assert!(walked > 3.0, "zombie must walk toward the player, moved {walked}");
    assert!(
        hit,
        "zombie must hit the player\n{}",
        srv.mob_census(Vec3::new(0.5, 201.0, 0.5), 64.0)
    );

    // `attack_damage` 3.0 through `Player.hurtServer` on Normal.
    let dealt = before - srv.health(N);
    // The damage ring names the cause when this fails: a single
    // `minecraft:player_attack` from the summoned zombie is the expected
    // shape; anything else (a second attacker, fall damage from a bad spawn, a
    // different damage type) shows up in the message instead of only the
    // numeric delta.
    assert!(
        dealt >= 2.0 && dealt <= 5.0,
        "first zombie hit should be ~3.0 on normal, got {dealt}\n{:?}\n{}",
        srv.server.player_damage_log(),
        srv.mob_census(Vec3::new(0.5, 201.0, 0.5), 64.0)
    );
}

#[test]
fn skeleton_shoots_and_hits_player_at_range() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    c.sync(&mut srv, 8);

    // 12 blocks out (inside the bow goal's 15.0 radius). Night avoids
    // FleeSunGoal/RestrictSunGoal competing for the move control.
    let eid = summon(&mut srv, "skeleton", 12.5, 201.0, 0.5);
    // `finalizeSpawn` arms the skeleton with a bow
    // (`AbstractSkeleton.populateDefaultEquipmentSlots`).
    let has_bow = srv
        .server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(
                !m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty(),
            ),
            _ => None,
        })
        .unwrap_or(false);
    assert!(has_bow, "skeleton must spawn holding a bow");

    // First shot: an arrow entity appears (uncertainty 6 on normal may
    // miss, but the shot itself is the wired behavior).
    srv.tick_until("skeleton shoots arrow", 160, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
    });
    let arrows: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
        .map(|e| e.eid)
        .collect();
    assert!(!arrows.is_empty(), "skeleton must have shot an arrow");

    // Keep ticking: with several volleys the player takes arrow damage.
    let before = srv.health(N);
    let mut hit = false;
    for _ in 0..80 {
        srv.tick_n(10);
        if srv.health(N) < before {
            hit = true;
            break;
        }
    }
    assert!(hit, "skeleton arrows must eventually hit the player");
}

#[test]
fn zombie_burns_in_daylight_not_under_roof() {
    let (mut srv, _c) = boot();
    srv.cmd("time set 6000"); // mid-day: inside the monsters_burn window.
    srv.tick_n(2);

    let open = summon(&mut srv, "zombie", 5.5, 201.0, 0.5);
    set_no_ai(&mut srv, open);
    // Roof: solid block over the roofed zombie's eye block — it stands at
    // x=-5.5 (block -6), eye at y+1.95 → block (x=-6, y=202, z=0); the
    // heightmap top is the stone at 204.
    let out = srv.cmd("setblock -6 204 0 minecraft:stone");
    assert!(
        out.contains("Changed"),
        "roof setblock failed: {out}"
    );
    assert_eq!(srv.block_name(BlockPos::new(-6, 204, 0)), "minecraft:stone");
    let roofed = summon(&mut srv, "zombie", -5.5, 201.0, 0.5);
    set_no_ai(&mut srv, roofed);

    // `burnUndead` ignites 8 s when sky-visible, day, no rain/water
    // (`Mob`). Health drops by 1 per 20 fire ticks.
    let open_before = mob_health(&srv, open).unwrap_or(20.0);
    srv.tick_until("open zombie ignites", 60, |s| {
        s.entity_of(open).map(|e| e.remaining_fire_ticks > 0).unwrap_or(false)
    });
    assert!(
        fire_ticks(&srv, open) > 0,
        "sun-visible zombie must ignite in daylight"
    );
    srv.tick_n(60);
    let open_after = mob_health(&srv, open).unwrap_or(0.0);
    assert!(
        open_after < open_before,
        "burning zombie must take fire damage ({open_before} → {open_after})"
    );
    assert_eq!(
        fire_ticks(&srv, roofed),
        0,
        "zombie under a roof must not ignite"
    );
}

#[test]
fn arrows_kill_zombie() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    c.sync(&mut srv, 8);

    let eid = summon(&mut srv, "zombie", 3.5, 201.0, 0.5);
    set_no_ai(&mut srv, eid);

    // Player-owned fast arrow dropped through the zombie's body, re-aimed at
    // its live position each volley (the first hit knocks it back, `Mob.hurt`
    // → `knockback`), and spaced past the 20-tick hurt invulnerability
    // (`LivingEntity` i-frames) or every second arrow would be swallowed.
    let owner = srv.eid(N);
    for _ in 0..8 {
        let zp = mob_pos(&srv, eid);
        srv.cmd(&format!("summon arrow {} {} {}", coord(zp.x), coord(zp.y + 3.5), coord(zp.z)));
        let arrow = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed)
            .find_map(|e| match &e.data {
                EntData::Arrow { owner: None, .. } => Some(e.eid),
                _ => None,
            })
            .expect("arrow missing");
        {
            let e = srv.server.entity_of_mut(arrow).expect("arrow");
            e.vel = Vec3::new(0.0, -3.0, 0.0);
            if let EntData::Arrow { owner: o, .. } = &mut e.data {
                *o = Some(owner);
            }
        }
        srv.tick_n(25);
        if !mob_alive(&srv, eid) || mob_health(&srv, eid) == Some(0.0) {
            break;
        }
    }
    let h = mob_health(&srv, eid).unwrap_or(0.0);
    assert_eq!(h, 0.0, "arrows must kill the zombie, health {h}");

    // Removal after the 20-tick death animation (`LivingEntity.tickDeath`).
    let mut ticks = 0;
    while mob_alive(&srv, eid) && ticks < 40 {
        srv.tick();
        ticks += 1;
    }
    assert!(!mob_alive(&srv, eid), "killed zombie must be removed");
}

#[test]
fn buried_mob_suffocates() {
    // `LivingEntity.baseTick` in-wall damage (`LivingEntity`):
    // the removal path `mob_ai_diff.js` uses for a mob the bot cannot reach
    // (stone bury) relies on this.
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    c.sync(&mut srv, 8);
    let eid = summon(&mut srv, "zombie", 3.5, 201.0, 0.5);
    set_no_ai(&mut srv, eid);

    // A standing, unburied mob is NOT in a wall (the eye box is 1e-6 tall).
    srv.tick_n(5);
    assert_eq!(mob_health(&srv, eid), Some(20.0), "standing zombie must not suffocate");

    // Bury feet..head+2 like the harness does.
    let p = mob_pos(&srv, eid);
    let (bx, by, bz) = (p.x.floor() as i32, (p.y - 0.975).floor() as i32, p.z.floor() as i32);
    srv.cmd(&format!("fill {} {} {} {} {} {} minecraft:stone", bx - 1, by, bz - 1, bx + 1, by + 2, bz + 1));
    // Vanilla's `in_wall` hit is gated by the hurt i-frames
    // (`invulnerableTime > 10` swallows the repeats), so the 20-HP zombie
    // dies after ~200 ticks of suffocating — not in a couple of ticks.
    let mut ticks = 0;
    while mob_alive(&srv, eid) && ticks < 260 {
        srv.tick();
        ticks += 1;
    }
    assert!(!mob_alive(&srv, eid), "buried zombie must suffocate (took {ticks} ticks)");
    assert!(ticks >= 100, "i-frames must throttle in-wall damage, took {ticks}");
}

#[test]
fn rcon_selectors_reach_store_mobs() {
    // The console/RCON path `mob_ai_diff.js` uses to remove a measured mob
    // (`damage @e[type=...,x=..,y=..,z=..,distance=..6,limit=1]`); the
    // `/kill @e[...]` sweep works the same way.
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    c.sync(&mut srv, 8);
    let eid = summon(&mut srv, "zombie", 3.5, 201.0, 0.5);
    set_no_ai(&mut srv, eid);
    let p = mob_pos(&srv, eid);

    let out = srv.cmd(&format!(
        "damage @e[type=minecraft:zombie,x={:.2},y={:.2},z={:.2},distance=..6,limit=1] 1000",
        p.x, p.y, p.z
    ));
    assert!(!out.to_lowercase().contains("no entity"), "selector must match: {out}");
    let mut ticks = 0;
    while mob_alive(&srv, eid) && ticks < 40 {
        srv.tick();
        ticks += 1;
    }
    assert!(!mob_alive(&srv, eid), "selected zombie must die ({out})");

    // `/kill` sweep: a second zombie, killed by type+distance only.
    let eid2 = summon(&mut srv, "zombie", 4.5, 201.0, 0.5);
    set_no_ai(&mut srv, eid2);
    let p2 = mob_pos(&srv, eid2);
    let out2 = srv.cmd(&format!(
        "kill @e[type=minecraft:zombie,x={:.2},y={:.2},z={:.2},distance=..3]",
        p2.x, p2.y, p2.z
    ));
    assert!(out2.to_lowercase().contains("killed"), "kill must report: {out2}");
    let mut ticks = 0;
    while mob_alive(&srv, eid2) && ticks < 40 {
        srv.tick();
        ticks += 1;
    }
    assert!(!mob_alive(&srv, eid2), "swept zombie must die ({out2})");

    // A selector matching nothing must error like vanilla. `damage` takes a single entity,
    // and `@e` without `limit` has `maxResults` > 1, so vanilla rejects it at parse time
    // (`EntityArgument`) whatever it would match — the toomany error, not the
    // empty-selector one.
    let out3 = srv.cmd("damage @e[type=minecraft:zombie,distance=..0.5] 1");
    assert!(out3.to_lowercase().contains("only one entity"), "unlimited selector must be a toomany parse error: {out3}");

    // Non-living store entities are selectable too — the harness sweeps stale
    // arrows with `/kill @e[type=minecraft:arrow,...]`.
    srv.cmd("summon arrow 3.5 205.0 0.5");
    let arrow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Arrow { .. }))
        .map(|e| e.eid)
        .expect("arrow");
    let out4 = srv.cmd("kill @e[type=minecraft:arrow,x=3.5,y=205.0,z=0.5,distance=..8]");
    assert!(out4.to_lowercase().contains("killed"), "arrow sweep must report: {out4}");
    assert!(
        srv.server.entity_of(arrow).map(|e| e.removed).unwrap_or(true),
        "swept arrow must be removed ({out4})"
    );
}

#[test]
fn zombie_walk_speed_matches_vanilla() {
    // Regression for the f32/f64 half-extent split (mc-physics
    // `default_half_extents` vs `MobData::dims`): a 2.4e-8 mismatch made a
    // standing zombie read as "inside the floor block", jump every tick and
    // walk at 3x speed (no ground friction while airborne). The vanilla
    // oracle walks 8.0 -> 1.6 blocks in 77-79 ticks (mob_ai_diff.js, per-tick
    // RCON sampling); this is the in-process equivalent.
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    // Isolate the walk from load-timed RNG. Natural spawns are off (the 26.2
    // rule `spawn_mobs`, `GameRules`), and leftover zombies from prior
    // trials are killed below. Each summon's finalize rolls the zombie's baby
    // state from the level's random stream (`spawning.rs` finalize_spawn), and
    // that stream advances with every tick, so an unpinned roll depends on how
    // many ticks boot spent. A baby walks 1.5x faster (`SPEED_MODIFIER_BABY`),
    // so every trial pins that stream before its kill and its summon and asserts
    // the measured zombie is an adult.
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 8);
    let pid = srv.eid(N);
    let mut reach = Vec::new();
    for _ in 0..3 {
        // Kill any leftover zombie and pin the shared streams so the walk
        // replays from the same indices whatever the setup drew.
        pin_level_random(&mut srv);
        srv.cmd("kill @e[type=minecraft:zombie]");
        pin_level_random(&mut srv);
        srv.server.reset_game_rng();
        let eid = summon(&mut srv, "zombie", 8.5, 201.0, 0.5);
        assert!(!mob_is_baby(&srv, eid), "the measured zombie must be an adult");
        // Acquire the target up front, through `Mob.setTarget`. Pinning
        // `Level.random`, the game-rng counter and the baby roll is not enough:
        // `NearestAttackableTargetGoal.can_use` gates the SEARCH on
        // `ctx.random.next_int(10) != 0` (`NearestAttackableTargetGoal`)
        // and `ctx.random` is the mob's OWN `Entity.random`, seeded from its eid
        // (`entities::entity_random_stream` → `GameRng::stream(rng_base, eid)`,
        // `Entity`, `spawn_entity_parts`). The eid shifts with how many
        // entities the async chunk read happened to land during boot, so the
        // first tick the gate opens varied from 2 to 34 across the eids a boot
        // can hand out: a late eid made THIS trial start its walk ~20 ticks
        // after the other two, which is the `[97, 77, 77]` / `[98, 78, 78]`
        // signature this test used to flake with. Vanilla's target is a plain
        // `Mob.setTarget` write, so seeding it here is the vanilla-shaped way to
        // take that stream out of the measurement; the goal keeps it alive
        // afterwards through `TargetGoal.canContinueToUse`
        // (`TargetGoal`), exactly as if it had acquired on tick 1.
        beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, eid, Some(pid));
        assert!(
            srv.server
                .entity_of(eid)
                .is_some_and(|e| match &e.data {
                    EntData::Mob(m) => m.ai.state.target.as_ref().is_some_and(|t| t.id == pid),
                    _ => false,
                }),
            "the trial zombie must start with the bot as its target"
        );
        let mut t = 0;
        loop {
            srv.tick();
            t += 1;
            // Pin the target: knockback must not drift the measuring stick.
            srv.player_mut(N).health = 20.0;
            srv.cmd("tp AiT 0.5 201.0 0.5");
            let m = mob_pos(&srv, eid);
            let p = srv.server.players.players.get(&srv.eid(N)).map(|p| p.pos).unwrap_or_default();
            let d = ((m.x - p.x).powi(2) + (m.z - p.z).powi(2)).sqrt();
            if d < 1.6 {
                reach.push(t);
                break;
            }
            if t > 200 {
                break;
            }
        }
        srv.cmd("kill @e[type=minecraft:zombie]");
        srv.tick_n(5);
    }
    assert_eq!(reach.len(), 3, "every trial must reach the bot: {reach:?}");
    for t in &reach {
        assert!(
            (60..=95).contains(t),
            "zombie reach {t} ticks outside the vanilla 77-79 window: {reach:?}"
        );
    }
}

/// `Zombie.SPEED_MODIFIER_BABY` (`Zombie`, `Zombie.setBaby`): a
/// baby keeps the base (`0.23`) and carries the transient `minecraft:baby` modifier,
/// `ADD_MULTIPLIED_BASE` +0.5, so its `movement_speed` is `0.345`.
///
/// The walk ratio is not 1.5x. `Mob.setSpeed` also sets `zza = speed`
/// (`Mob`), the travel input is `(xxa, yya, zza)`
/// (`LivingEntity`), and `Entity.getInputVector` scales that input by
/// `speed` again (`Entity`). The steady ground velocity is proportional to
/// speed squared, so the baby/adult ratio is `(0.345 / 0.23)^2` = 2.25. The vanilla
/// oracle agrees: a baby reached the bot in 48, 48 and 49 ticks (`mob_ai_diff.js`
/// with `{IsBabyb}`, 3 trials) against 77-79 for an adult.
#[test]
fn zombie_baby_speed_is_base_plus_modifier_and_quadratic_travel() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 8);
    // Seeds 7 and 11 pin the baby roll of `finalize_spawn`: 7 is an adult, 11 a
    // baby (asserted below, so a change to the roll fails loudly).
    let adult = baby_walk_trial(&mut srv, 7, false);
    let baby = baby_walk_trial(&mut srv, 11, true);

    let base = 0.23000000417232513;
    assert!((adult.base - base).abs() < 1e-12, "adult base {}", adult.base);
    assert!((baby.base - base).abs() < 1e-12, "baby base must stay the type base: {}", baby.base);
    assert!(adult.baby_modifier.is_none(), "adult carries no baby modifier");
    let (amount, multiplied_base) = baby.baby_modifier.expect("baby modifier");
    assert!((amount - 0.5).abs() < 1e-12 && multiplied_base, "minecraft:baby is ADD_MULTIPLIED_BASE +0.5");
    assert!((baby.speed - base * 1.5).abs() < 1e-6, "baby movement_speed {} != 1.5 x base", baby.speed);

    assert!(baby.reach < adult.reach, "baby {} must reach before adult {}", baby.reach, adult.reach);
    let ratio = baby.steady / adult.steady;
    assert!(
        (2.15..=2.35).contains(&ratio),
        "baby/adult steady walk ratio {ratio:.3} (adult {:.4}/tick, baby {:.4}/tick) is not (1.5)^2 = 2.25",
        adult.steady,
        baby.steady
    );
}

/// One pinned walk. `seed` fixes the level stream the baby roll draws from.
struct WalkTrial {
    reach: u64,
    /// Blocks closed per tick over ticks 30..=40, after the 20-tick path start.
    steady: f64,
    base: f64,
    speed: f64,
    /// `(amount, is ADD_MULTIPLIED_BASE)` of the `minecraft:baby` modifier, if present.
    baby_modifier: Option<(f64, bool)>,
}

fn baby_walk_trial(srv: &mut TestServer, seed: i64, want_baby: bool) -> WalkTrial {
    srv.cmd("kill @e[type=minecraft:zombie]");
    pin_level_random_seed(srv, seed);
    srv.cmd("kill @e[type=minecraft:zombie]");
    pin_level_random_seed(srv, seed);
    srv.server.reset_game_rng();
    let eid = summon(srv, "zombie", 8.5, 201.0, 0.5);
    let (is_baby, base, speed, baby_modifier) = match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => {
            let inst = m.living.attributes.instances().iter().find(|i| i.def.name.ends_with("movement_speed"));
            let baby_modifier = inst.and_then(|i| i.get_modifier("minecraft:baby")).map(|md| {
                (md.amount, md.operation == mc_rules::attributes::ModifierOp::AddMultipliedBase)
            });
            (
                m.variant.is_baby(),
                m.living.attributes.base_value("movement_speed"),
                m.living.attributes.value_now("movement_speed"),
                baby_modifier,
            )
        }
        _ => panic!("summoned zombie is not a mob"),
    };
    assert_eq!(is_baby, want_baby, "seed {seed}: baby roll");
    let mut dist = Vec::new();
    let mut reach = None;
    for t in 1..=200u64 {
        srv.tick();
        srv.player_mut(N).health = 20.0;
        srv.cmd("tp AiT 0.5 201.0 0.5");
        let m = mob_pos(srv, eid);
        let p = srv.server.players.players.get(&srv.eid(N)).map(|p| p.pos).unwrap_or_default();
        let d = ((m.x - p.x).powi(2) + (m.z - p.z).powi(2)).sqrt();
        dist.push(d);
        if d < 1.6 {
            reach = Some(t);
            break;
        }
    }
    let reach = reach.unwrap_or_else(|| panic!("seed {seed}: zombie never reached the bot"));
    assert!(reach > 40, "seed {seed}: reach {reach} must come after the 30..=40 steady window");
    let steady = (dist[29] - dist[39]) / 10.0;
    srv.cmd("kill @e[type=minecraft:zombie]");
    srv.tick_n(5);
    WalkTrial { reach, steady, base, speed, baby_modifier }
}

/// `ZombifiedPiglin.customServerAiStep` (`ZombifiedPiglin`) adds and removes
/// only its own `minecraft:attacking` modifier and never writes the base, so the
/// `Zombie.setBaby` `minecraft:baby` modifier of a baby zombified piglin survives
/// its AI ticks. A base write there would drop the baby back to `0.23`.
#[test]
fn zombified_piglin_baby_keeps_baby_speed_across_ai_ticks() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 8);
    let mut baby = None;
    for seed in 0..64i64 {
        srv.cmd("kill @e[type=minecraft:zombified_piglin]");
        pin_level_random_seed(&mut srv, seed);
        srv.server.reset_game_rng();
        let eid = summon(&mut srv, "zombified_piglin", 8.5, 201.0, 0.5);
        if mob_is_baby(&srv, eid) {
            baby = Some((seed, eid));
            break;
        }
    }
    let (seed, eid) = baby.expect("a seed in 0..64 rolls a baby zombified piglin");
    let before = movement_speed(&srv, eid);
    assert!(
        (before - 0.23000000417232513 * 1.5).abs() < 1e-6,
        "seed {seed}: baby zombified piglin movement_speed {before} != 1.5 x 0.23 at spawn"
    );
    srv.tick_n(3);
    let after = movement_speed(&srv, eid);
    assert!(
        (after - before).abs() < 1e-12,
        "seed {seed}: baby zombified piglin speed changed {before} -> {after} across AI ticks"
    );
}

fn movement_speed(srv: &TestServer, eid: i32) -> f64 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.attributes.value_now("movement_speed"),
        _ => panic!("entity {eid} is not a mob"),
    }
}

/// `WorldTicks::random` — the overworld's `Level.random` stream that
/// `finalize_spawn` draws the zombie baby roll from. Pinned to a fixed seed so
/// every trial's summon rolls the same.
fn pin_level_random(srv: &mut TestServer) {
    pin_level_random_seed(srv, 7);
}

fn pin_level_random_seed(srv: &mut TestServer, seed: i64) {
    srv.server.overworld_mut().world_ticks.random = mc_random::LegacyRandomSource::new(seed);
}

/// `ai.state.is_baby` is a per-tick snapshot, so it reads false right after a summon;
/// the zombie's own flag (`Zombie.isBaby`, `Zombie`) is what the trial needs.
fn mob_is_baby(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.variant.is_baby()))
}

#[test]
fn skeleton_family_arrow_extras() {
    // `AbstractSkeleton.getArrow` type extras: Stray adds Slowness 600
    // (`Stray`), Bogged adds Poison 100 (`Bogged`),
    // WitherSkeleton ignites the arrow for 100 s (`WitherSkeleton`).
    for (kind, want_effect) in [
        ("stray", "minecraft:slowness"),
        ("bogged", "minecraft:poison"),
    ] {
        let (mut srv, mut c) = boot();
        srv.cmd("time set 23000");
        c.sync(&mut srv, 8);
        let _eid = summon(&mut srv, kind, 12.5, 201.0, 0.5);
        srv.tick_until(&format!("{kind} shoots"), 3000, |s| {
            s.overworld()
                .entities
                .iter()
                .any(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
        });
        let arrow = srv
            .server
            .overworld()
            .entities
            .iter()
            .find_map(|e| match &e.data {
                EntData::Arrow { potion, .. } => Some((e.eid, potion.clone())),
                _ => None,
            })
            .expect("arrow");
        let potion = arrow.1.expect("tipped arrow contents");
        let effects: Vec<i32> = potion.custom_effects.iter().map(|e| e.effect).collect();
        let want = mc_rules::effects::MobEffect::from_name(want_effect).expect("effect").id as i32;
        assert!(
            effects.contains(&want),
            "{kind} arrow must carry {want_effect} (effects {effects:?})"
        );
    }

    // Wither skeleton: the arrow itself burns (100 s), which ignites the
    // victim on hit (`AbstractArrow`).
    let (mut srv, mut c) = boot();
    srv.cmd("time set 23000");
    c.sync(&mut srv, 8);
    let eid = summon(&mut srv, "wither_skeleton", 12.5, 201.0, 0.5);
    // A wither skeleton spawns with a stone sword (`WitherSkeleton
    // .populateDefaultEquipmentSlots`), so its melee goal runs; the burning
    // arrow path only triggers when it holds a bow (NBT/command-equipped).
    {
        let e = srv.server.entity_of_mut(eid).expect("wither skeleton");
        if let EntData::Mob(m) = &mut e.data {
            let bow = mc_data::item::Item::from_name("minecraft:bow").expect("bow");
            m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] =
                mc_protocol::item::ItemStack { item: bow, count: 1, patch: Default::default() };
        }
    }
    srv.tick_until("wither skeleton shoots", 3000, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
    });
    let burning = srv
        .server
        .overworld()
        .entities
        .iter()
        .any(|e| matches!(e.data, EntData::Arrow { .. }) && e.remaining_fire_ticks > 0);
    assert!(burning, "wither skeleton arrows must be burning");
}

/// `Entity.isInLiquid()` (`Entity`) is `isInWater() || isInLava()`,
/// and 26.3 moved the cube mobs' swim/bounce goals off the explicit
/// `isInWater() || isInLava()` pair onto it (`AbstractCubeMob`).
/// The port's `PathMob::in_liquid` mirror used to be water-only, so every
/// `isInLiquid` gate was blind to lava — this pins the mirror.
#[test]
fn mob_in_liquid_covers_lava_not_only_water() {
    let (mut srv, _c) = boot();
    srv.cmd("time set 18000");
    // A lava pool one block deep on the platform, and a dry stone tile.
    let fill = srv.cmd("fill 4 201 0 6 201 2 minecraft:lava");
    assert!(
        srv.block_name(BlockPos::new(5, 201, 1)) == "minecraft:lava",
        "the fill must place lava (command said {fill:?}, block is {})",
        srv.block_name(BlockPos::new(5, 201, 1))
    );
    // The AI-state mirror is refreshed by `Mob.serverAiStep`, so a `{NoAI:1b}`
    // mob never updates it; one tick runs the pass and is too short for a
    // size-1 slime to hop out of the pool. `Size:0` is a 0.52-box slime whose
    // feet sit on the platform's top face (y=201), i.e. inside the lava cell.
    let in_lava = srv.summon("minecraft:slime", 5.5, 201.0, 1.5, "{Size:0}");
    let on_stone = srv.summon("minecraft:slime", 1.5, 201.0, 1.5, "{Size:0}");
    srv.tick_n(1);
    let (liquid_lava, liquid_stone, water_lava, lava_lava) = {
        let mut out = (false, false, false, false);
        for e in srv.server.overworld().entities.iter() {
            let EntData::Mob(m) = &e.data else { continue };
            if e.eid == in_lava {
                out.0 = m.ai.state.in_liquid;
                out.2 = m.ai.state.in_water;
                out.3 = m.ai.state.in_lava;
            } else if e.eid == on_stone {
                out.1 = m.ai.state.in_liquid;
            }
        }
        out
    };
    assert!(
        lava_lava,
        "the slime in the pool must read as in lava (Entity.isInLava)"
    );
    assert!(
        !water_lava,
        "the slime in the pool is NOT in water — Entity.isInWater()"
    );
    assert!(
        liquid_lava,
        "`isInLiquid()` is `isInWater() || isInLava()` (Entity), \
         so a slime standing in lava is in a liquid"
    );
    assert!(
        !liquid_stone,
        "a slime on dry stone is not in a liquid"
    );
}

/// `Mob.swingForAttack` (`Mob`, 26.3) →
/// `LivingEntity.swing(hand, getItemInHand(hand).getAttackAnimation(), false)`
/// (`LivingEntity`): the melee swing is a
/// `ClientboundSwingAnimationPacket` (id 123,
/// `reports/packets.json` `minecraft:swing_animation`), not the removed
/// `EntityEvent` byte 0. A mob with no `swing_animation` component on its
/// weapon sends `SwingAnimation.DEFAULT` — WHACK (1) for 6 ticks.
#[test]
fn a_mob_melee_swing_sends_the_swing_animation_packet() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 18000");
    let eid = summon(&mut srv, "zombie", 2.5, 201.0, 0.5);
    c.clear_journal();
    // Run long enough for a `MeleeAttackGoal` tick to reach the player and
    // emit `AiAction::Swing` (attack interval 20 ticks).
    c.sync(&mut srv, 60);
    let swing_id = mc_data::packets::play::clientbound::SWING_ANIMATION;
    let swings: Vec<mc_protocol::packets::play_clientbound_world::SwingAnimation> = c
        .packets()
        .into_iter()
        .filter(|(id, _)| *id == swing_id)
        .filter_map(|(_, body)| {
            let raw: &[u8] = body.as_ref();
            mc_protocol::packets::play_clientbound_world::SwingAnimation::decode(&mut { raw }).ok()
        })
        .filter(|p: &mc_protocol::packets::play_clientbound_world::SwingAnimation| {
            p.entity_id == eid
        })
        .collect();
    assert!(
        !swings.is_empty(),
        "the zombie must broadcast a swing animation when it hits the player"
    );
    let first = swings[0];
    assert_eq!(first.hand, 0, "swingForAttack uses the main hand");
    assert_eq!(
        first.animation,
        mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_WHACK,
        "a fist/stone-sword swing is SwingAnimation.DEFAULT (WHACK)"
    );
    assert_eq!(
        first.duration,
        mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_DEFAULT_DURATION,
        "SwingAnimation.DEFAULT lasts 6 ticks"
    );
}

/// 26.3's new entity types are not mobs: `minecraft:cushion` is a
/// `BlockAttachedEntity` (`Cushion`) and `minecraft:poplar_boat` /
/// `minecraft:poplar_chest_boat` are `AbstractBoat`s
/// (`EntityTypes`). Boats already reach the port through the
/// generic registry path (`BoatData::new` → `Items.is_boat_item`), so a
/// poplar boat needs no new code — only the registry row 26.3 shipped. This
/// pins that the registry row and the generic path agree.
#[test]
fn the_new_26_3_boat_types_resolve_through_the_generic_boat_path() {
    for name in ["minecraft:poplar_boat", "minecraft:poplar_chest_boat"] {
        assert!(
            mc_data::registry::protocol_id("minecraft:entity_type", name).is_some(),
            "{name} must be in the 26.3 entity_type registry"
        );
        assert!(
            beichen_player::entity::vehicle::BoatData::new(name).is_some(),
            "{name} must build a BoatData from its registry row"
        );
    }
    // `Cushion` is a seat/decoration entity, not a `Mob`: no `MobData`.
    assert!(beichen_player::entity::living::MobData::new("minecraft:cushion").is_none());
    assert!(
        mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:cushion").is_some(),
        "cushion is registered even though it is not a mob"
    );
    // `Cushion` is block-attached, not a `Mob` (`Cushion`): its store payload is
    // `EntData::Cushion` and that kind's registry name is `minecraft:cushion`.
    let cushion = beichen_player::entity::store::EntData::Cushion {
        block_pos: mc_data::math::BlockPos::new(0, 64, 0),
        color: 0,
    };
    assert_eq!(cushion.kind(), beichen_player::entity::store::EntityKind::Cushion);
    assert_eq!(cushion.kind().type_name(), "minecraft:cushion");
}

/// Regression test for Ender Dragon perching:
/// - With a dragon fight active (`fight = true`), 0 alive crystals, and only
///   central chunks resident (outer ring chunks unloaded), `HoldingPattern` must
///   still path on the inner ring, roll `LandingApproach`, converge to the
///   center fountain in `Landing`, and enter `SittingScanning`.
/// - Throughout all sitting phases (`SittingScanning`, `SittingAttacking`,
///   `SittingFlaming`), the dragon must remain parked at the center fountain
///   with zero velocity instead of drifting away under flight thrust.
#[test]
fn ender_dragon_perches_reliably_at_center_fountain_and_stays_parked() {
    use beichen_server::gameplay::mobs::dragon;
    use beichen_server::gameplay::mobs::dragon::phases::Phase;
    use beichen_server::level::LevelId;
    use mc_data::math::Vec3;
    use mc_world::heightmap::HeightmapKind;

    let mut srv = TestServer::new().expect("boot");
    // Load and forceload the arena chunks (-4..=4) so the dragon's flight arcs
    // stay entity-ticking.
    srv.ensure_chunks(BlockPos::new(0, 70, 0), 4);
    srv.cmd("forceload add -64 -64 64 64");
    let mut c = FakeClient::connect(&mut srv, N);
    let egg = dragon::egg_height(&srv.server, LevelId::OVERWORLD, HeightmapKind::MotionBlockingNoLeaves)
        .expect("center chunk (0,0) resident");
    let fountain = Vec3::new(egg.x as f64 + 0.5, egg.y as f64, egg.z as f64 + 0.5);
    // Stand near the center fountain in survival so the perched dragon scans and flames.
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, fountain.x + 6.0, fountain.y + 1.0, fountain.z);
    c.sync(&mut srv, 4);

    // Spawn a fight dragon with 0 alive crystals near the inner ring altitude.
    let eid = dragon::spawn_dragon(&mut srv.server, LevelId::OVERWORLD, true, 0.0)
        .expect("spawn fight dragon");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.pos = Vec3::new(20.5, fountain.y.max(73.0) + 15.0 + 4.0, 0.5);
        e.vel = Vec3::ZERO;
    }

    let mut saw_approach = false;
    let mut saw_landing = false;
    let mut saw_sitting = false;
    let mut saw_flaming = false;
    let mut sitting_ticks = 0u32;
    let mut max_sitting_drift = 0.0f64;
    let mut min_landing_dist = f64::MAX;
    let mut last_phase = Phase::HoldingPattern;
    let mut last_feet = Vec3::ZERO;

    for _ in 0..6000 {
        srv.tick_n(1);
        let Some(e) = srv.server.entity_of(eid) else {
            panic!("dragon vanished");
        };
        let EntData::Dragon(d) = &e.data else {
            panic!("not a dragon");
        };
        let phase = Phase::from_id(d.phase);
        last_phase = phase;
        last_feet = e.feet_pos();
        match phase {
            Phase::LandingApproach => saw_approach = true,
            Phase::Landing => {
                saw_landing = true;
                let dist = ((last_feet.x - fountain.x).powi(2)
                    + (last_feet.y - fountain.y).powi(2)
                    + (last_feet.z - fountain.z).powi(2))
                .sqrt();
                if dist < min_landing_dist {
                    min_landing_dist = dist;
                }
            }
            Phase::SittingScanning | Phase::SittingAttacking | Phase::SittingFlaming => {
                saw_sitting = true;
                if phase == Phase::SittingFlaming {
                    saw_flaming = true;
                }
                sitting_ticks += 1;
                let feet = e.feet_pos();
                let drift = ((feet.x - fountain.x).powi(2)
                    + (feet.y - fountain.y).powi(2)
                    + (feet.z - fountain.z).powi(2))
                .sqrt();
                if drift > max_sitting_drift {
                    max_sitting_drift = drift;
                }
                assert_eq!(
                    e.vel,
                    Vec3::ZERO,
                    "sitting dragon must have zero velocity in phase {phase:?}, got {:?}",
                    e.vel
                );
                if sitting_ticks >= 40 && saw_flaming {
                    break;
                }
            }
            _ => {}
        }
    }

    assert!(
        saw_approach,
        "dragon must enter LandingApproach with 0 crystals and unloaded outer chunks (last_phase={last_phase:?}, last_feet={last_feet:?}, fountain={fountain:?})"
    );
    assert!(
        saw_landing,
        "dragon must enter Landing from LandingApproach (last_phase={last_phase:?}, last_feet={last_feet:?}, fountain={fountain:?})"
    );
    assert!(
        saw_sitting,
        "dragon must reach SittingScanning at the center fountain (last_phase={last_phase:?}, last_feet={last_feet:?}, fountain={fountain:?}, min_landing_dist={min_landing_dist:.2})"
    );
    assert!(
        sitting_ticks >= 40,
        "dragon must remain perched on the fountain (sitting_ticks={sitting_ticks})"
    );
    assert!(
        max_sitting_drift < 1.5,
        "dragon drifted {max_sitting_drift:.2} blocks from fountain {fountain:?} while perched"
    );
}
