//! `LivingEntity.updateInvisibilityStatus` / `updateGlowingStatus`
//! (`LivingEntity`) on the shared-flags byte.
//!
//! Vanilla sets `setInvisible(hasEffect(INVISIBILITY))` — shared-flag bit 5 —
//! and `setSharedFlag(6, isCurrentlyGlowing())`, where the server-side
//! `isCurrentlyGlowing` is `hasEffect(GLOWING)`. Both are
//! recomputed whenever the effect set changes (`updateDirtyEffects` →
//! `effectsDirty`, set by `updateEffectVisibility`), and the flag
//! clears when the effect expires or is removed (`/effect clear`, milk).
//!
//! The port pushes the same byte through `set_entity_data`: for a player the
//! `SHARED_FLAGS` entry of its metadata snapshot, for a mob the base
//! `DATA_SHARED_FLAGS_ID` (index 0) that `push_effect_meta` re-sends.

use beichen_player::shared_flags;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;

const N: &str = "InvisBob";

/// Boots the server with the subject and a second client that observes it:
/// an entity's metadata is broadcast to its TRACKERS, so the subject's own
/// connection never sees its own shared-flags byte.
fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let mut obs = FakeClient::connect(&mut srv, "InvisObserver");
    srv.tp("InvisObserver", 2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);
    (srv, c, obs)
}

/// The last `SHARED_FLAGS` byte this client saw for the player entity `eid`.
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

#[test]
fn invisibility_sets_the_shared_flag_and_clears_on_removal() {
    // `setInvisible(true)` via `hasEffect(INVISIBILITY)`.
    let (mut srv, _c, mut obs) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("effect give {N} minecraft:invisibility 300 0"));
    obs.sync(&mut srv, 4);
    let flags = last_flags(&obs, eid).expect("a shared-flags byte for the player");
    assert!(
        flags as u8 & shared_flags::INVISIBLE != 0,
        "bit 5 is set while the effect is active (flags={flags:#04x})"
    );

    // `removeEffect` (`/effect clear`) clears it again: `updateInvisibilityStatus`
    // with an empty effect map calls `setInvisible(false)`.
    let out = srv.cmd(&format!("effect clear {N}"));
    assert!(!out.contains("no effect"), "the clear found an effect: {out}");
    obs.sync(&mut srv, 10);
    let cleared = last_flags(&obs, eid).expect("an updated shared-flags byte");
    let all: Vec<i8> = obs
        .all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 0)
        .filter_map(|it| match it.value {
            EntityDataValue::Byte(b) => Some(b),
            _ => None,
        })
        .collect();
    assert!(
        cleared as u8 & shared_flags::INVISIBLE == 0,
        "bit 5 clears with no effects left (flags={cleared:#04x}, history={all:?})"
    );
}

#[test]
fn invisibility_clears_when_the_effect_expires() {
    // A one-second effect: the `tickEffects` expiry branch removes it and the
    // same `sync_effect_meta` pass writes the flag off.
    let (mut srv, _c, mut obs) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("effect give {N} minecraft:invisibility 1 0"));
    // Wait for the flag instead of sampling a fixed window: the flush now
    // carries only DIRTY entries (`SynchedEntityData.packDirty`), so there is no
    // later repeat of the same byte to mask a window that closed one tick early.
    obs.until(&mut srv, "invisibility flag set", 10, |c| {
        last_flags(c, eid).is_some_and(|f| (f as u8) & shared_flags::INVISIBLE != 0)
    });
    let on = last_flags(&obs, eid).expect("the flag while active");
    assert!(on as u8 & shared_flags::INVISIBLE != 0, "bit 5 set ({on:#04x})");
    obs.until(&mut srv, "invisibility flag cleared", 60, |c| {
        last_flags(c, eid).is_some_and(|f| (f as u8) & shared_flags::INVISIBLE == 0)
    });
    let off = last_flags(&obs, eid).expect("the flag after expiry");
    assert!(
        off as u8 & shared_flags::INVISIBLE == 0,
        "bit 5 clears once the effect expires (flags={off:#04x})"
    );
}

#[test]
fn glowing_sets_the_glowing_bit() {
    // `updateGlowingStatus` mirrors `hasEffect(GLOWING)` into
    // shared-flag bit 6.
    let (mut srv, _c, mut obs) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("effect give {N} minecraft:glowing 300 0"));
    obs.sync(&mut srv, 4);
    let flags = last_flags(&obs, eid).expect("a shared-flags byte");
    assert!(
        flags as u8 & shared_flags::GLOWING != 0,
        "bit 6 is set while glowing (flags={flags:#04x})"
    );
    assert!(
        flags as u8 & shared_flags::INVISIBLE == 0,
        "glowing alone never sets the invisibility bit (flags={flags:#04x})"
    );
}

#[test]
fn an_invisible_mob_carries_the_flag_on_its_base_metadata() {
    // Mobs publish the same byte at index 0 (`Entity.DATA_SHARED_FLAGS_ID`);
    // `apply_effect_mob` → `push_effect_meta` re-sends it with the effects.
    let (mut srv, mut c, _obs) = boot();
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5 {Tags:[\"inv\"]}");
    assert!(out.contains("Summoned"), "zombie summon: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:zombie" && e.tags.iter().any(|t| t == "inv"))
        .map(|e| e.eid)
        .expect("zombie live");
    c.sync(&mut srv, 4);
    // `EffectCommands.giveEffect` takes `EntityArgument.entities()`, so a
    // selector reaches a mob through the same path as a player name.
    let out = srv.cmd("effect give @e[tag=inv,limit=1] minecraft:invisibility 300 0");
    // `commands.effect.give.success.single` = "Applied effect %s to %s": the
    // old "Gave" wording was ours, vanilla says "Applied effect".
    assert_eq!(out, "Applied effect Invisibility to Zombie", "effect applied");
    // The metadata packet reaches the viewer a few ticks after the effect (the client-view ferry): wait on the flag itself.
    c.until(&mut srv, "the zombie's invisible flag", 400, |c| {
        last_flags(c, eid).is_some_and(|f| f as u8 & shared_flags::INVISIBLE != 0)
    });
    let flags = last_flags(&c, eid).unwrap_or_else(|| {
        let all: Vec<i8> = c
            .all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
            .into_iter()
            .filter(|m| m.id == eid)
            .flat_map(|m| m.items)
            .filter(|it| it.index == 0)
            .filter_map(|it| match it.value {
                EntityDataValue::Byte(b) => Some(b),
                _ => None,
            })
            .collect();
        panic!("no index-0 byte for the zombie; history={all:?}");
    });
    assert!(
        flags as u8 & shared_flags::INVISIBLE != 0,
        "the invisible zombie's bit 5 is set (flags={flags:#04x})"
    );
}

#[test]
fn see_friendly_invisibles_rides_the_team_packet() {
    // The option is a client-side rendering rule (`Entity.isInvisibleTo`,
    // `Entity`: a viewer on the same team sees the teammate
    // while `canSeeFriendlyInvisibles()`), so the server only has to ship it in
    // `SetPlayerTeam.Parameters.options` — `PlayerTeam.packOptions` bit 2
    // (`PlayerTeam`).
    let (mut srv, mut c, _obs) = boot();
    srv.cmd("team add hidden");
    srv.cmd(&format!("team join hidden {N}"));
    // `PlayerTeam.packOptions` bit 2 is only observable on a Change packet, and
    // a fresh team defaults to `true`, so turn it off first.
    srv.cmd("team modify hidden seeFriendlyInvisibles false");
    srv.cmd("team modify hidden seeFriendlyInvisibles true");
    c.sync(&mut srv, 3);
    let last = c
        .all::<mc_protocol::packets::play_clientbound_ui::SetPlayerTeam>()
        .into_iter()
        .rev()
        .find_map(|p| match p {
            mc_protocol::packets::play_clientbound_ui::SetPlayerTeam::Change { name, parameters }
                if name == "hidden" =>
            {
                Some(parameters)
            }
            _ => None,
        })
        .expect("a Change packet for the team");
    assert!(
        last.options.see_friendly_invisibles,
        "the option is on in the wire parameters"
    );
}

// ---- two-client movement state (test-method P3) ---------------------------
//
// Vanilla sends a mover's movement state to its TRACKERS, not to the mover:
// `ServerEntity.sendChanges` writes `entity_metadata`, and the entity's own
// `ServerPlayer` is not in its own tracking set. A one-client assertion about
// "what the player looks like" therefore proves nothing; these tests read the
// state off a second client that is watching.

/// The last `POSE` value this client saw for the player entity `eid`
/// (`SynchedEntityData.defineId(Player, DATA_POSE_ID)`, index 6).
fn last_pose(c: &FakeClient, eid: i32) -> Option<i32> {
    c.all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter_map(|it| match it.value {
            EntityDataValue::Pose(p) => Some(p),
            _ => None,
        })
        .next_back()
}

#[test]
fn sprint_flag_reaches_the_observer_and_the_mover() {
    let (mut srv, mut c, mut obs) = boot();
    let eid = srv.eid(N);

    // `LocalPlayer.setSprinting` → `ServerboundPlayerCommandPacket(ACTION_
    // START_SPRINTING)`: that packet is the ONLY thing that moves the SPRINTING
    // shared flag (`handlePlayerCommand`, `ServerGamePacketListenerImpl:
    // 1718-1722` → `LivingEntity.setSprinting`).
    //
    // The `player_input` sprint bit is NOT a sprint request: `handlePlayerInput`
    //  stores the whole `Input` record (`setLastClientInput`) and
    // mirrors ONLY `shift` into a flag (`setShiftKeyDown` → shared flag 1,
    // `Entity`). Driving this test from `player_input(sprint)`
    // asserted a flag vanilla never sets from that packet.
    c.input(&mut srv, false, false);
    c.player_command(&mut srv, 1, 0);
    obs.sync(&mut srv, 4);
    let flags = last_flags(&obs, eid).expect("the observer sees a shared-flags byte");
    assert!(
        flags as u8 & shared_flags::SPRINTING != 0,
        "the observer sees bit 3 (sprinting) set (flags={flags:#04x})"
    );

    // The mover DOES see its own metadata: `ServerEntity.sendChanges` uses
    // `sendToTrackingPlayersAndSelf` for the packed dirty values
    // (`ServerEntity`), unlike `broadcastChanges`' dirty-range and
    // equipment paths. Read it HERE, while the flag is still on — the
    // STOP below clears the very byte this asserts, and with dirty-only packing
    // (`SynchedEntityData.packDirty`) there is no later repeat of it.
    //
    // The observer assertion above is what makes this a two-client test: the
    // mover's copy proves nothing on its own, because `updatePlayer` skips
    // `player == this.entity` (`ChunkMap`).
    let own = last_flags(&c, eid).expect("the mover is sent its own shared-flags byte");
    assert!(
        (own as u8) & shared_flags::SPRINTING != 0,
        "the mover is sent its own flags too (flags={own:#04x})"
    );

    // STOP_SPRINTING clears it the same way.
    c.player_command(&mut srv, 2, 0);
    obs.sync(&mut srv, 4);
    let cleared = last_flags(&obs, eid).expect("an updated shared-flags byte");
    assert!(
        cleared as u8 & shared_flags::SPRINTING == 0,
        "sprinting clears on release (flags={cleared:#04x})"
    );

}

#[test]
fn sneaking_moves_the_pose_to_crouching_for_the_observer() {
    let (mut srv, mut c, mut obs) = boot();
    let eid = srv.eid(N);

    // `Player.updatePlayerPose` → `Pose.CROUCHING` while `isShiftKeyDown`
    // (`Player`); the shift flag arrives on `player_input`.
    c.input(&mut srv, false, true);
    obs.sync(&mut srv, 4);
    assert_eq!(
        last_pose(&obs, eid),
        Some(beichen_player::pose::CROUCHING),
        "the observer sees Pose.CROUCHING (5) while the player sneaks"
    );

    c.input(&mut srv, false, false);
    obs.sync(&mut srv, 4);
    assert_eq!(
        last_pose(&obs, eid),
        Some(beichen_player::pose::STANDING),
        "the pose returns to STANDING when the shift key is released"
    );
}
