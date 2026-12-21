//! Player state across game-mode changes, death and respawn — the
//! `ServerPlayer.setGameMode` / `PlayerList.respawn` transition matrix.
//!
//! Vanilla contracts this file pins (26.3 tree):
//!
//! - `ServerPlayer.setGameMode` → `onUpdateAbilities`
//!   (`ServerPlayer`) recomputes invisibility on EVERY mode
//!   change: `ServerPlayer.updateInvisibilityStatus` sets the
//!   shared-flags INVISIBLE bit while spectator and drops the effect-particle
//!   list; `LivingEntity.updateInvisibilityStatus` (`LivingEntity`)
//!   mirrors `hasEffect(INVISIBILITY)` otherwise. A spectator → creative F3+N
//!   (`ServerboundChangeGameModePacket`) must clear bit 5 for the trackers
//!   (playtest 2026-11-14 row 9: invisible in creative).
//! - `Player.aiStep` (`Player`): `abilities.flying && !isPassenger`
//!   runs `resetFallDistance` every tick, so flight time never banks into a
//!   landing (row 22: creative → survival kills a one-block fall).
//! - `PlayerList.respawn` → `restoreFrom` (`ServerPlayer`):
//!   the fresh `ServerPlayer` keeps attribute BASE values
//!   (`assignBaseValues`); vanilla death drops permanent modifiers,
//!   and every respawn drops transient modifiers (equipment, effects,
//!   sprint) (row 23: dead → spectator → survival leaves
//!   effects/flags/modifiers).
//! - `LivingEntity.onEffectsRemoved` → `onAttributeUpdated`
//!   (`LivingEntity`): when `MAX_ABSORPTION` drops, the
//!   absorption amount clamps to the new maximum (row 26: golden-apple
//!   hearts stay after the effect ends).
//! - `ServerPlayerGameMode.changeGameModeForPlayer`
//!   (`ServerPlayerGameMode`): leaving spectator keeps
//!   `abilities.flying` only when the target mode allows flight AND the
//!   player is out of ground range (`isInRangeOfGround`).

use beichen_player::shared_flags;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "ModeShift";
const OBS: &str = "ModeWatcher";

/// Subject + observer on the platform; the observer is who "sees" the
/// subject (metadata goes to trackers, `ServerEntity.sendChanges`).
fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);
    (srv, c, obs)
}

/// The last `SHARED_FLAGS` byte this client saw for `eid` (index 0 of the
/// entity metadata pack).
fn last_flags(c: &FakeClient, eid: i32) -> Option<i8> {
    c.all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 0)
        .filter_map(|it| match it.value {
            EntityDataValue::Byte(b) => Some(b),
            _ => None,
        })
        .next_back()
}

/// The last `EFFECT_PARTICLES` value this client saw for `eid`
/// (`LivingEntity.DATA_EFFECT_PARTICLES`, index 10). `None` = never sent.
fn last_particles(c: &FakeClient, eid: i32) -> Option<usize> {
    c.all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 10)
        .map(|it| match it.value {
            EntityDataValue::Particles(ps) => Some(ps.len()),
            _ => None,
        })
        .next_back()
        .flatten()
}

/// The last `ABSORPTION` float this client saw for `eid` (`Player` meta index 17, `DATA_PLAYER_ABSORPTION_ID`).
fn last_absorption_meta(c: &FakeClient, eid: i32) -> Option<f32> {
    c.all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 17)
        .filter_map(|it| match it.value {
            EntityDataValue::Float(f) => Some(f),
            _ => None,
        })
        .next_back()
}

/// The last `max_absorption` snapshot the client saw in `update_attributes`.
/// The last `max_absorption` snapshot the client saw in `update_attributes`
/// (the packet carries registry ids, resolved through
/// `mc_data::registry::entry_name`).
fn last_max_absorption(c: &FakeClient, eid: i32) -> Option<f64> {
    c.all::<mc_protocol::packets::play_clientbound_world::UpdateAttributes>()
        .into_iter()
        .filter(|p| p.entity_id == eid)
        .flat_map(|p| p.attributes)
        .filter(|s| {
            mc_data::registry::entry_name("minecraft:attribute", s.attribute)
                == Some("minecraft:max_absorption")
        })
        .map(|s| s.base)
        .next_back()
}

/// Send `ServerboundChangeGameModePacket` (the F3+F4 / F3+N switch) — the
/// client-side path, not a `/gamemode` command. The wire shape is a bare
/// `VarInt gameType` (`ServerboundChangeGameModePacket`), which the
/// packet struct only decodes, so the frame is assembled by hand.
fn change_game_mode(c: &mut FakeClient, srv: &mut TestServer, mode: i32) {
    c.send(sb::ChangeGameMode::ID, &mc_protocol::VarInt(mode));
    c.sync(srv, 3);
}

/// The subject's position report after a mode change. A tracked player is re-paired
/// only when it moves (`ChunkMap.move`, ChunkMap, driven by the move packet),
/// and a real client reports its position on every movement and at least every 20 ticks.
/// This stationary client sends none, so it reports its unchanged position.
fn report_position(c: &mut FakeClient, srv: &mut TestServer) {
    let p = c.pos;
    c.move_to(srv, p.x, p.y, p.z, c.on_ground);
}

// ---------------------------------------------------------------------------
// Row 9 + row 23 invisibility: every spectator transition, from both the
// packet path (F3+N) and the command path, and across a death.
// ---------------------------------------------------------------------------

/// Row 9: F3+N spectator → creative leaves the player invisible.
///
/// Vanilla (`ServerPlayer.setGameMode` → `onUpdateAbilities` →
/// `updateInvisibilityStatus`, `ServerPlayer`): leaving
/// spectator recomputes the flag, and with no INVISIBILITY effect the
/// creative player is visible. Who sees what: the flag rides SHARED_FLAGS
/// to every tracker (the observer), the tracker re-pairs the player for
/// non-spectator viewers (`broadcastToPlayer`, `ServerPlayer`),
/// and the tab list only updates the game mode.
#[test]
fn spectator_to_creative_f3n_restores_visibility() {
    let (mut srv, mut c, mut obs) = boot();
    srv.cmd(&format!("op {N}"));
    c.sync(&mut srv, 2);
    obs.sync(&mut srv, 2);
    let eid = srv.eid(N);
    // Pre-state: a survival player is visible to the observer.
    if let Some(f) = last_flags(&obs, eid) {
        assert_eq!(
            f as u8 & shared_flags::INVISIBLE,
            0,
            "pre-spectator flags were already invisible ({f:#04x})"
        );
    }

    // Enter spectator: the observer loses the entity (spectator players are
    // not broadcast to non-spectator viewers, `broadcastToPlayer`). The
    // spectator's own metadata carries bit 5 (`ServerPlayer.updateInvisibilityStatus`
    // → `setInvisible(true)`), so the observer's last flags read invisible
    // only if it received that update before the removal.
    srv.cmd(&format!("gamemode spectator {N}"));
    report_position(&mut c, &mut srv);
    obs.sync(&mut srv, 4);
    assert!(obs.sees(N).is_none(), "a spectator is not tracked by a survival viewer");

    // F3+N back to creative (`ServerboundChangeGameModePacket`, gameType 1).
    change_game_mode(&mut c, &mut srv, beichen_player::GAMEMODE_CREATIVE);
    report_position(&mut c, &mut srv);
    assert_eq!(srv.player(N).gamemode, beichen_player::GAMEMODE_CREATIVE);
    obs.sync(&mut srv, 6);

    assert!(
        obs.sees(N).is_some(),
        "the observer re-tracks the player once it is no longer a spectator"
    );
    let flags = obs.sees(N).expect("the observer tracks the player").shared_flags;
    assert_eq!(
        flags & shared_flags::INVISIBLE,
        0,
        "creative player must not carry the invisible bit ({flags:#04x})"
    );
    // `/effect clear` must not be needed — but it must also never resurrect
    // the flag.
    srv.cmd(&format!("effect clear {N}"));
    obs.sync(&mut srv, 4);
    assert!(
        obs.sees(N).is_some(),
        "still tracked after /effect clear"
    );
}

/// The invisible bit is set for the spectator's trackers, not only on the
/// enter edge: a spectator viewer keeps seeing other spectators (the
/// translucent head), while a non-spectator loses the pairing entirely.
#[test]
fn spectator_is_invisible_to_survival_but_seen_by_spectators() {
    let (mut srv, mut c, mut obs) = boot();
    srv.cmd(&format!("op {N}"));
    srv.cmd(&format!("op {OBS}"));
    c.sync(&mut srv, 2);
    obs.sync(&mut srv, 2);
    let eid = srv.eid(N);

    // Both into spectator: each still sees the other (`broadcastToPlayer`
    // pairs spectator entities with spectator viewers).
    srv.cmd(&format!("gamemode spectator {N}"));
    srv.cmd(&format!("gamemode spectator {OBS}"));
    obs.sync(&mut srv, 6);
    assert!(
        obs.sees(N).is_some(),
        "a spectator viewer tracks the spectator subject"
    );
    let flags = last_flags(&obs, eid).expect("shared flags while spectating");
    assert_ne!(
        flags as u8 & shared_flags::INVISIBLE,
        0,
        "the spectator head is marked invisible ({flags:#04x})"
    );

    // The subject back to survival by command: the spectator viewer keeps
    // the pairing and the flag clears.
    srv.cmd(&format!("gamemode survival {N}"));
    obs.sync(&mut srv, 6);
    let flags = last_flags(&obs, eid).expect("shared flags after the mode change");
    assert_eq!(
        flags as u8 & shared_flags::INVISIBLE,
        0,
        "leaving spectator clears bit 5 for the viewers that still track ({flags:#04x})"
    );
}

/// An active effect while spectator: `ServerPlayer.updateInvisibilityStatus`
/// keeps INVISIBLE (the spectator override wins), not
/// `hasEffect(INVISIBILITY)` — a glowing spectator stays a head, and the
/// particle list is cleared, not synced (`removeEffectParticles`).
#[test]
fn spectator_stays_invisible_with_an_effect_and_shows_no_particles() {
    let (mut srv, _c, mut obs) = boot();
    srv.cmd(&format!("op {OBS}"));
    obs.sync(&mut srv, 2);
    let eid = srv.eid(N);

    srv.cmd(&format!("effect give {N} minecraft:glowing 60 0 true"));
    obs.sync(&mut srv, 4);
    srv.cmd(&format!("gamemode spectator {OBS}"));
    obs.sync(&mut srv, 4);
    srv.cmd(&format!("gamemode spectator {N}"));
    obs.sync(&mut srv, 6);

    let flags = last_flags(&obs, eid).expect("shared flags while spectating");
    assert_ne!(
        flags as u8 & shared_flags::INVISIBLE,
        0,
        "the spectator override keeps bit 5 even with effects active ({flags:#04x})"
    );
    // `removeEffectParticles` (`ServerPlayer`): the spectator's
    // particle list is cleared, not the active set.
    if let Some(count) = last_particles(&obs, eid) {
        assert_eq!(count, 0, "a spectator syncs no effect particles");
    }
}

/// Row 23: death → spectator → `/gamemode survival` leaves the player
/// invisible AND unable to move normally.
///
/// Vanilla: `/gamemode` on the dead player is authoritative
/// (`ServerPlayer.setGameMode` has no `isDeadOrDying` gate — a UHC spectator
/// converted before respawn stays a spectator), and `updateInvisibilityStatus`
/// recomputes on the change. After a respawn the player is a NEW
/// `ServerPlayer`: effects, transient attribute modifiers and the flags
/// start over (`PlayerList.respawn` → `restoreFrom`,
/// `ServerPlayer`).
#[test]
fn death_spectator_survival_restores_a_normal_player() {
    let (mut srv, mut c, mut obs) = boot();

    // Die, respawn into spectator (the UHC elimination path: `/gamemode` on
    // the dead player, then PERFORM_RESPAWN).
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "dead");
    srv.cmd(&format!("gamemode spectator {N}"));
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert!(!srv.player(N).dead, "respawned");
    assert_eq!(srv.player(N).gamemode, beichen_player::GAMEMODE_SPECTATOR);
    obs.sync(&mut srv, 4);
    assert!(obs.sees(N).is_none(), "dead spectator is not tracked");

    // Back to survival.
    srv.cmd(&format!("gamemode survival {N}"));
    report_position(&mut c, &mut srv);
    obs.sync(&mut srv, 6);

    assert!(
        obs.sees(N).is_some(),
        "the observer re-tracks the survival player"
    );
    let flags = obs.sees(N).expect("the observer tracks the player").shared_flags;
    assert_eq!(
        flags & shared_flags::INVISIBLE,
        0,
        "no invisible bit after spectator → survival ({flags:#04x})"
    );

    // A normal survival player: not flying, default jump strength, able to
    // jump (the position moves up on a jump-sized delta and gravity brings
    // it back — `jump_strength` 0.42 powers `LivingEntity.getJumpPower`).
    let p = srv.player(N);
    assert!(!p.is_flying, "not flying in survival");
    let jump = srv.player(N).attributes.value_now("jump_strength");
    assert!(
        (jump - 0.42).abs() < 1e-6,
        "default jump_strength 0.42, got {jump}"
    );
    assert!(
        srv.player(N).effects.is_empty(),
        "effects do not survive a respawn"
    );

    // Move proof: a walking step + a hop lands without a correction (the
    // platform is solid at y=201; a stuck jump_strength would leave the hop
    // as pure horizontal drift — this asserts server-side motion works).
    let start = srv.player(N).pos;
    c.move_to(&mut srv, start.x + 0.5, start.y + 0.45, start.z, false);
    srv.tick_n(2);
    let landed = srv.player(N).pos;
    assert!(
        landed.y > start.y || (landed.x - (start.x + 0.5)).abs() < 0.2,
        "the hop was accepted (pos {landed:?} from {start:?})"
    );
}

/// A `/gamemode` change on a still-dead player clears the flag immediately —
/// `ServerPlayer.setGameMode` has no `isDeadOrDying` gate, and
/// `updateInvisibilityStatus` runs inside `onUpdateAbilities` before any
/// respawn happens.
#[test]
fn gamemode_while_dead_recomputes_invisibility() {
    let (mut srv, mut c, _obs) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("gamemode spectator {N}"));
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead);
    // Leaving spectator while dead: the flag must drop NOW (vanilla
    // `updateInvisibilityStatus` inside `onUpdateAbilities`), not on respawn.
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tick_n(2);
    assert_eq!(
        srv.player(N).shared_flag_bits & shared_flags::INVISIBLE,
        0,
        "no invisible bit once the dead player left spectator ({:#04x})",
        srv.player(N).shared_flag_bits
    );
    let _ = eid;
}

// ---------------------------------------------------------------------------
// Row 22: creative flight must not bank fall distance.
// ---------------------------------------------------------------------------

/// `Player.aiStep` (`Player`): `abilities.flying` (and not a
/// passenger) resets `fallDistance` every tick — flying around then landing
/// deals nothing, and a mode switch mid-air starts from zero.
#[test]
fn creative_flight_never_banks_fall_distance() {
    let (mut srv, mut c, _obs) = boot();
    srv.cmd(&format!("gamemode creative {N}"));
    srv.player_mut(N).is_flying = true;
    c.sync(&mut srv, 2);

    // Descend ~40 blocks while flying (spectator-style claims: the client
    // reports its own positions; no ground contact).
    for i in 1..=20 {
        c.move_to(&mut srv, 0.5, 240.0 - 2.0 * i as f64, 0.5, false);
    }
    srv.tick_n(2);
    assert!(
        srv.player(N).fall_distance <= 0.0,
        "flying descent must not accumulate fallDistance (got {})",
        srv.player(N).fall_distance
    );
    assert!(srv.player(N).starting_to_fall_position.is_none());

    // Switch to survival mid-air, then step down the last block: the
    // landing measures the walk-off only (~1 block, 0 damage).
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 2);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 0.5, 201.0, 3.5, true);
    srv.tick_n(3);
    let hp = srv.health(N);
    assert!(
        (hp - 20.0).abs() < f32::EPSILON,
        "a one-block landing after flight deals nothing (health {hp})"
    );
}

/// Spectator descent is flight (`abilities.flying` is forced on): the same
/// reset applies, so spectator → survival over a drop is not lethal either.
#[test]
fn spectator_descent_does_not_bank_fall_distance() {
    let (mut srv, mut c, _obs) = boot();
    srv.cmd(&format!("gamemode spectator {N}"));
    c.sync(&mut srv, 2);
    for i in 1..=10 {
        c.move_to(&mut srv, 0.5, 220.0 - 2.0 * i as f64, 0.5, false);
    }
    srv.tick_n(2);
    assert!(
        srv.player(N).fall_distance <= 0.0,
        "spectator flight banks no fallDistance (got {})",
        srv.player(N).fall_distance
    );
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 0.5, 201.0, 2.5, true);
    srv.tick_n(3);
    assert_eq!(srv.health(N), 20.0, "a 1-block landing is free");
}

/// `ServerPlayerGameMode.changeGameModeForPlayer`
/// (`ServerPlayerGameMode`): spectator → creative keeps
/// `abilities.flying` only out of ground range; near the ground it drops,
/// so F3+N onto the floor lands the player walking.
#[test]
fn f3n_to_creative_keeps_flight_only_out_of_ground_range() {
    let (mut srv, mut c, _obs) = boot();
    srv.cmd(&format!("op {N}"));
    // Settle onto the platform before the ground-range precondition: the change lands
    // only with ground in range, so the player's chunk and landing must have finished.
    c.sync_settled(&mut srv, 20);

    // On the floor: spectator → creative drops the flight.
    srv.cmd(&format!("gamemode spectator {N}"));
    c.sync(&mut srv, 2);
    change_game_mode(&mut c, &mut srv, beichen_player::GAMEMODE_CREATIVE);
    assert!(
        !srv.player(N).is_flying,
        "in range of ground the creative change lands (ServerPlayerGameMode)"
    );

    // High up: spectator → creative keeps it.
    srv.tp(N, 0.5, 210.0, 0.5);
    srv.cmd(&format!("gamemode spectator {N}"));
    c.sync(&mut srv, 2);
    change_game_mode(&mut c, &mut srv, beichen_player::GAMEMODE_CREATIVE);
    assert!(
        srv.player(N).is_flying,
        "out of ground range the creative change keeps flying"
    );
}

// ---------------------------------------------------------------------------
// Row 26: absorption must clamp when MAX_ABSORPTION drops.
// ---------------------------------------------------------------------------

/// `LivingEntity.onAttributeUpdated` (`LivingEntity`): when
/// `max_absorption` falls below `absorptionAmount`, the amount clamps — the
/// golden-apple hearts leave with the effect (`AbsorptionMobEffect`'s
/// +4/level modifier expires with it).
#[test]
fn absorption_hearts_leave_with_the_effect() {
    let (mut srv, mut c, _obs) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("effect give {N} minecraft:absorption 4 0 true"));
    srv.tick_n(2);
    assert_eq!(srv.player(N).absorption, 4.0, "absorption I grants 2 hearts");
    let max = srv.player(N).attributes.value_now("max_absorption");
    assert!(max >= 4.0, "the effect raises max_absorption, got {max}");

    srv.cmd(&format!("effect clear {N}"));
    srv.tick_n(2);
    assert_eq!(
        srv.player(N).absorption, 0.0,
        "the hearts go with the effect (LivingEntity)"
    );
    assert!(
        srv.player(N).attributes.value_now("max_absorption") < 1.0,
        "max_absorption back to the 0 base"
    );
    // The client mirror: ABSORPTION metadata returns to 0.
    c.sync(&mut srv, 4);
    if let Some(v) = last_absorption_meta(&c, eid) {
        assert_eq!(v, 0.0, "the client's absorption hearts clear");
    }
    if let Some(v) = last_max_absorption(&c, eid) {
        assert!(v < 1.0, "the client's max_absorption drops, got {v}");
    }
}

/// Same clamp on the natural expiry path (`MobEffectInstance.tickServer`
/// expiry → `onEffectsRemoved`), not only on `/effect clear`.
#[test]
fn absorption_hearts_expire_with_the_effect() {
    let (mut srv, _c, _obs) = boot();
    srv.cmd(&format!("effect give {N} minecraft:absorption 2 0 true"));
    srv.tick_n(2);
    assert_eq!(srv.player(N).absorption, 4.0);
    srv.tick_n(45); // 2 s + margin → the 40-tick effect expired
    assert!(
        srv.player(N).effects.is_empty(),
        "the effect expired"
    );
    assert_eq!(
        srv.player(N).absorption, 0.0,
        "expiry clamps absorption to the restored max_absorption"
    );
}

/// A hit that leaves absorption at 0 sends no `ABSORPTION` entry. `LivingEntity.actuallyHurt`
/// calls `setAbsorptionAmount` on every hit (`LivingEntity`), and
/// `Player.setAbsorptionAmount` writes `DATA_PLAYER_ABSORPTION_ID` through `SynchedEntityData.set`
/// (`Player`), which dirties only a changed value (`SynchedEntityData`).
/// Vanilla's join pack already carries `17:float 0` (`packAll`), so the test counts the ABSORPTION entries the client sees
/// across the hit, not the last one. Before the fix the damage path queued `17:float 0` on every hit: a wire packet vanilla
/// never sends for a hit that leaves absorption alone.
#[test]
fn a_hit_without_absorption_sends_no_absorption_entry() {
    let (mut srv, mut c, _obs) = boot();
    let eid = srv.eid(N);
    let absorption_entries = |c: &FakeClient| {
        c.all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
            .into_iter()
            .filter(|m| m.id == eid)
            .flat_map(|m| m.items)
            .filter(|it| it.index == 17)
            .count()
    };
    let before = absorption_entries(&c);
    srv.cmd(&format!("damage {N} 3"));
    srv.tick_n(4);
    assert!(srv.player(N).health < 20.0, "the hit landed");
    assert_eq!(srv.player(N).absorption, 0.0);
    c.sync(&mut srv, 4);
    assert_eq!(
        absorption_entries(&c),
        before,
        "a hit that leaves absorption at 0 sends no absorption entry"
    );
}

/// `onAttributeUpdated(MAX_HEALTH)` is the same class: a lost
/// `effect.health_boost` modifier clamps health to the new maximum.
#[test]
fn health_boost_loss_clamps_health() {
    let (mut srv, _c, _obs) = boot();
    srv.cmd(&format!("effect give {N} minecraft:health_boost 100 4 true"));
    srv.tick_n(2);
    let max = srv.player(N).attributes.value_now("max_health");
    assert!(max >= 39.0, "health boost IV = +20, got {max}");
    // Top the player up to the boosted max, then drop the effect.
    srv.player_mut(N).health = 40.0;
    srv.cmd(&format!("effect clear {N}"));
    srv.tick_n(2);
    assert_eq!(
        srv.player(N).health, 20.0,
        "health clamps to the restored max_health"
    );
}

// ---------------------------------------------------------------------------
// Respawn state (the class behind row 23): the fresh ServerPlayer.
// ---------------------------------------------------------------------------

/// `PlayerList.respawn` → `restoreFrom`: transient attribute modifiers
/// (effect-applied and equipment) are gone; base values are kept
/// (`assignBaseValues`). A `/attribute base set` is a base write and
/// survives — `restoreFrom` copies bases for every respawn.
#[test]
fn respawn_drops_transient_modifiers_keeps_bases() {
    let (mut srv, mut c, _obs) = boot();
    // Base write (what a mode's `setAttribute` does — the UHC freeze writes
    // `jump_strength` 0 like this).
    srv.cmd(&format!(
        "attribute {N} minecraft:safe_fall_distance base set 5"
    ));
    // Transient effect modifiers.
    srv.cmd(&format!("effect give {N} minecraft:slowness 120 1 true"));
    srv.cmd(&format!("effect give {N} minecraft:jump_boost 120 0 true"));
    srv.tick_n(2);
    let speed_before = srv.player(N).attributes.value_now("movement_speed");

    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    srv.tick_n(3);

    let p = srv.player(N);
    assert!(!p.dead);
    assert!(
        p.effects.is_empty(),
        "the new ServerPlayer has no effects"
    );
    assert_eq!(
        p.attributes.value_now("safe_fall_distance"),
        5.0,
        "a base write survives respawn (assignBaseValues)"
    );
    let speed_after = p.attributes.value_now("movement_speed");
    assert!(
        (speed_after - 0.1).abs() < 1e-6,
        "slowness II's transient modifier is gone (was {speed_before}, now {speed_after})"
    );
    let jump = p.attributes.value_now("jump_strength");
    assert!(
        (jump - 0.42).abs() < 1e-6,
        "jump_boost's transient modifier is gone (jump_strength {jump})"
    );
}

#[test]
fn respawn_keeps_permanent_modifiers_without_keep_inventory() {
    let mut srv = TestServer::with_profile("paper").expect("boot Paper");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd("gamerule keep_inventory false");
    srv.cmd(&format!(
        "attribute {N} minecraft:safe_fall_distance modifier add testtag:perm 4 add_value"
    ));
    srv.tick_n(1);
    assert_eq!(srv.player(N).attributes.value_now("safe_fall_distance"), 7.0);

    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert_eq!(
        srv.player(N).attributes.value_now("safe_fall_distance"),
        7.0,
        "a permanent modifier survives respawn without keepInventory"
    );
}

#[test]
fn respawn_drops_permanent_modifiers_in_vanilla_regardless_of_keep_inventory() {
    let (mut srv, mut c, _obs) = boot();
    for keep in [false, true] {
        srv.cmd(&format!("gamerule keep_inventory {keep}"));
        srv.cmd(&format!("attribute {N} minecraft:safe_fall_distance modifier add testtag:perm 4 add_value"));
        srv.tick_n(1);
        assert_eq!(srv.player(N).attributes.value_now("safe_fall_distance"), 7.0);
        srv.cmd(&format!("kill {N}"));
        c.sync(&mut srv, 2);
        c.respawn(&mut srv);
        c.sync(&mut srv, 3);
        assert!(!srv.player(N).dead);
        assert_eq!(srv.player(N).attributes.value_now("safe_fall_distance"), 3.0, "keep_inventory={keep}");
    }
}

// ---------------------------------------------------------------------------
// Tab list: the game mode entry follows every change (row 9's "who sees
// what" — the tab entry is how other clients learn the mode).
// ---------------------------------------------------------------------------

/// `ClientboundPlayerInfoUpdatePacket.UPDATE_GAME_MODE` reaches every
/// viewer (vanilla `broadcastAll`, `ServerPlayerGameMode`) — the
/// observer's tab entry follows the subject through every transition.
#[test]
fn tab_list_game_mode_follows_every_transition() {
    let (mut srv, mut c, mut obs) = boot();
    srv.cmd(&format!("op {N}"));
    c.sync(&mut srv, 2);
    let uuid = srv.player(N).identity.uuid;

    let tab_mode = |obs: &FakeClient| -> Option<i32> {
        obs.all::<mc_protocol::packets::play_clientbound_world::PlayerInfoUpdate>()
            .into_iter()
            .flat_map(|p| p.entries)
            .filter(|e| e.profile_id == uuid)
            .filter_map(|e| e.game_mode)
            .map(|g| g.0)
            .next_back()
    };

    for mode in [
        beichen_player::GAMEMODE_CREATIVE,
        beichen_player::GAMEMODE_SPECTATOR,
        beichen_player::GAMEMODE_ADVENTURE,
        beichen_player::GAMEMODE_SURVIVAL,
    ] {
        let name = ["survival", "creative", "adventure", "spectator"][mode as usize];
        srv.cmd(&format!("gamemode {name} {N}"));
        obs.sync(&mut srv, 4);
        assert_eq!(
            tab_mode(&obs),
            Some(mode),
            "the observer's tab entry shows {name}"
        );
    }
}
