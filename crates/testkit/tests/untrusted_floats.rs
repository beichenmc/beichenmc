//! Round 6 "untrusted floats": a NaN or infinity from a WIT guest, a client packet, a command argument or a save file must
//! never reach persisted state or lock a player out. Vanilla funnels rotations through `Entity.setYRot` / `setXRot`
//! (`Entity`), ignores a non-finite `setDeltaMovement` (`Entity`) and refuses a non-finite
//! position on load (`Entity`); Paper's `Location.checkFinite` rejects a non-finite teleport target.

use beichen_plugin_types::host::{BorderSpec, ChatScope};
use beichen_server::plugins::api::{Api, SpawnReq};
use beichen_server::plugins::ctx::PluginState;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;
use uuid::Uuid;

const ME: &str = "UfMe";
const OW: &str = "minecraft:overworld";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ME);
    srv.tp(ME, 0.5, 201.0, 0.5);
    srv.player_mut(ME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn with_api(srv: &mut TestServer, f: impl FnOnce(&mut Api<'_>)) {
    let store = srv.server.core.config.world_dir.join("testkit");
    let seed = srv.server.core.config.rng_seed;
    let mut plugin = PluginState::load(store, seed);
    let mut api = Api::new(&mut srv.server, &mut plugin, "testkit");
    f(&mut api);
}

fn uuid(srv: &TestServer) -> Uuid {
    srv.player(ME).identity.uuid
}

const NON_FINITE: [f64; 3] = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];

// ---------------------------------------------------------------- R6-15 / R6-48 border

/// `move_world_border` with a NaN or infinite size or buffer leaves the border untouched: a NaN size makes every
/// `is_within` false (block break and use refused world-wide, and the NaN is saved).
#[test]
fn move_world_border_refuses_non_finite_values() {
    let (mut srv, _c) = boot();
    let before = srv.server.overworld().border.clone();
    for bad in NON_FINITE {
        with_api(&mut srv, |api| api.move_world_border(OW, bad, 0, 5.0));
        with_api(&mut srv, |api| api.move_world_border(OW, 100.0, 0, bad));
        with_api(&mut srv, |api| api.move_world_border(OW, bad, 30, 5.0));
        let b = &srv.server.overworld().border;
        assert_eq!(b.size, before.size, "size after {bad}");
        assert_eq!(b.safe_zone, before.safe_zone, "buffer after {bad}");
        assert!(b.is_within(BlockPos::new(0, 64, 0)), "the origin stays inside after {bad}");
    }
}

/// A finite size follows `/worldborder set`: `distance < 1` and `> 59999968` fail there; the plugin path clamps, so a
/// zero or negative size cannot leave an empty border (`min > max`: every `is_within` false).
#[test]
fn move_world_border_clamps_a_finite_size_to_the_command_range() {
    let (mut srv, _c) = boot();
    with_api(&mut srv, |api| api.move_world_border(OW, -50.0, 0, 5.0));
    assert_eq!(srv.server.overworld().border.size, 1.0);
    assert!(srv.server.overworld().border.is_within(BlockPos::new(0, 64, 0)));
    with_api(&mut srv, |api| api.move_world_border(OW, 1.0e12, 0, 5.0));
    assert_eq!(srv.server.overworld().border.size, 59_999_968.0);
    with_api(&mut srv, |api| api.move_world_border(OW, 200.0, 0, -3.0));
    assert_eq!(srv.server.overworld().border.safe_zone, 0.0, "the buffer is a `Float min 0` on the command");
}

/// `set_world_border` (the whole-spec setter) refuses a non-finite field the same way.
#[test]
fn set_world_border_refuses_non_finite_fields() {
    let (mut srv, _c) = boot();
    let before = srv.server.overworld().border.clone();
    let spec = |f: &dyn Fn(&mut BorderSpec)| {
        let mut b = BorderSpec {
            center_x: 0.0,
            center_z: 0.0,
            size: 200.0,
            damage_amount: 0.2,
            damage_buffer: 5.0,
            warning_distance: 5,
            warning_time_ticks: 300,
        };
        f(&mut b);
        b
    };
    for bad in NON_FINITE {
        for b in [
            spec(&|b| b.size = bad),
            spec(&|b| b.center_x = bad),
            spec(&|b| b.center_z = bad),
            spec(&|b| b.damage_amount = bad),
            spec(&|b| b.damage_buffer = bad),
        ] {
            with_api(&mut srv, |api| api.set_world_border(OW, &b));
            let now = &srv.server.overworld().border;
            assert_eq!(now.size, before.size, "{b:?}");
            assert_eq!((now.center_x, now.center_z), (before.center_x, before.center_z), "{b:?}");
            assert_eq!(now.damage_per_block, before.damage_per_block, "{b:?}");
            assert_eq!(now.safe_zone, before.safe_zone, "{b:?}");
        }
    }
}

// ---------------------------------------------------------------- R6-16 / R6-47 teleport

/// A plugin teleport to a non-finite location is refused (Paper `Location.checkFinite`): the player keeps position and
/// rotation, so the NaN is never sent to the client, never anchors the move check and never reaches the save file.
#[test]
fn plugin_teleport_refuses_a_non_finite_location() {
    let (mut srv, mut c) = boot();
    let id = uuid(&srv);
    let (pos, yaw, pitch) = {
        let p = srv.player(ME);
        (p.pos, p.y_rot, p.x_rot)
    };
    for bad in NON_FINITE {
        with_api(&mut srv, |api| api.teleport(id, Vec3 { x: bad, y: 64.0, z: 0.0 }));
        with_api(&mut srv, |api| api.teleport_facing(id, Vec3 { x: 1.0, y: bad, z: 1.0 }, 0.0, 0.0));
        with_api(&mut srv, |api| api.teleport_facing(id, Vec3 { x: 1.0, y: 64.0, z: bad }, 0.0, 0.0));
        with_api(&mut srv, |api| api.teleport_facing(id, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, bad as f32, 0.0));
        with_api(&mut srv, |api| api.teleport_facing(id, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, 0.0, bad as f32));
        c.sync(&mut srv, 2);
        let p = srv.player(ME);
        assert_eq!((p.pos, p.y_rot, p.x_rot), (pos, yaw, pitch), "after {bad}");
    }
    assert!(c.kicked.is_none());
}

/// `Entity.setYRot` / `setXRot` discard a non-finite value, and a finite pitch is clamped: `/tp @s … 0 1e39`
/// (the literal overflows `f32` to infinity, then `wrapDegrees` makes it NaN) must not store a NaN rotation, which
/// `save::write` persists and `contains_invalid` then kicks on.
#[test]
fn a_command_rotation_that_overflows_is_discarded_like_set_rot() {
    let (mut srv, mut c) = boot();
    let huge = "1".to_string() + &"0".repeat(39);
    let before = (srv.player(ME).y_rot, srv.player(ME).x_rot);
    srv.cmd(&format!("tp {ME} 0 201 0 {huge} {huge}"));
    c.sync(&mut srv, 2);
    let p = srv.player(ME);
    assert_eq!((p.y_rot, p.x_rot), before, "the overflowed rotation is discarded, the player keeps theirs");
    assert!(c.kicked.is_none());
}

/// `/setworldspawn` with an overflowing yaw stores a finite angle (vanilla stores the NaN but every later
/// `setYRot(NaN)` discards it, so new players start at 0).
#[test]
fn setworldspawn_never_stores_a_non_finite_angle() {
    let (mut srv, _c) = boot();
    let huge = "1".to_string() + &"0".repeat(39);
    srv.cmd(&format!("setworldspawn 4 80 4 {huge} {huge}"));
    let dat = &srv.server.overworld().world.level_dat;
    assert!(dat.spawn_yaw.is_finite() && dat.spawn_pitch.is_finite(), "{:?}", (dat.spawn_yaw, dat.spawn_pitch));
}

/// The chokepoint itself (`teleport_player` is called by commands, ender pearls, portals and the plugin API): a NaN
/// destination is refused and a non-finite rotation is discarded.
#[test]
fn teleport_player_discards_what_set_pos_and_set_rot_would_poison() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(ME);
    let lvl = srv.server.player_level(eid);
    let pos = srv.player(ME).pos;
    srv.server.teleport_player(eid, lvl, Vec3 { x: f64::NAN, y: 70.0, z: 0.0 }, 0.0, 0.0);
    assert_eq!(srv.player(ME).pos, pos, "a NaN destination is refused");
    let (yaw, pitch) = (srv.player(ME).y_rot, srv.player(ME).x_rot);
    srv.server.teleport_player(eid, lvl, Vec3 { x: 3.5, y: 201.0, z: 3.5 }, f32::NAN, f32::INFINITY);
    let p = srv.player(ME);
    assert_eq!((p.pos.x, p.pos.z), (3.5, 3.5), "a finite destination still lands");
    assert_eq!((p.y_rot, p.x_rot), (yaw, pitch), "a non-finite rotation is discarded, the player keeps theirs");
}

// ---------------------------------------------------------------- R6-17 explosion

/// Aborts the test binary if a test is still running after `secs`: an uncapped explosion marches every ray to the height
/// limit and would otherwise hang the suite instead of failing it.
struct Watchdog(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Watchdog {
    fn arm(secs: u64, what: &'static str) -> Self {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            if !flag.load(std::sync::atomic::Ordering::SeqCst) {
                eprintln!("WATCHDOG: {what} still running after {secs}s: the guard it tests is missing");
                std::process::abort();
            }
        });
        Watchdog(done)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn explode(srv: &mut TestServer, pos: Vec3, power: f32) {
    with_api(srv, |api| {
        api.spawn_at(
            beichen_server::level::LevelId::OVERWORLD,
            SpawnReq::Explosion { pos, power, set_fire: false, break_blocks: true },
        );
    });
}

/// A plugin explosion with an infinite power has no radius: every ray runs to the height limit. The WIT boundary refuses a
/// non-finite power, so the call returns at once and the world is untouched. Without the guard this call takes minutes, so
/// the watchdog turns a regression into a failed run.
#[test]
fn plugin_explosion_refuses_a_non_finite_power() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 190 0 minecraft:stone");
    let at = Vec3 { x: 0.5, y: 201.0, z: 0.5 };
    let _guard = Watchdog::arm(120, "an explosion with a non-finite power");
    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        explode(&mut srv, at, bad);
    }
    let w = &srv.server.overworld().world;
    assert!(!w.block_state(BlockPos::new(0, 200, 0)).is_air(), "the block under the blast survives a refused call");
    assert!(!w.block_state(BlockPos::new(0, 190, 0)).is_air());
}

/// A NaN centre floors to block (0, 0, 0) (`NaN as i32` is 0), so without the guard a blast "at NaN" breaks the blocks next
/// to the origin. The control blast at a finite centre proves the stone is breakable with the same power.
#[test]
fn plugin_explosion_refuses_a_nan_centre() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:stone");
    assert!(!srv.server.overworld().world.block_state(BlockPos::new(0, 200, 0)).is_air());
    let nan = f64::NAN;
    explode(&mut srv, Vec3 { x: nan, y: 201.0, z: 0.5 }, 4.0);
    explode(&mut srv, Vec3 { x: 0.5, y: nan, z: 0.5 }, 4.0);
    explode(&mut srv, Vec3 { x: 0.5, y: 201.0, z: nan }, 4.0);
    assert!(!srv.server.overworld().world.block_state(BlockPos::new(0, 200, 0)).is_air(), "a NaN centre is refused");
    explode(&mut srv, Vec3 { x: 0.5, y: 201.0, z: 0.5 }, 4.0);
    assert!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 200, 0)).is_air(),
        "control: the same blast at a finite centre breaks the stone"
    );
}

// ---------------------------------------------------------------- R6-45 pitch

/// `Entity.absSnapRotationTo` stores `clamp(xRot, -90, 90)` (`Entity`) on every accepted client rotation.
#[test]
fn a_client_pitch_beyond_vertical_is_clamped() {
    let (mut srv, mut c) = boot();
    for (sent, want) in [(170.0f32, 90.0f32), (-170.0, -90.0), (45.0, 45.0)] {
        c.send(sb::MovePlayerRot::ID, &sb::MovePlayerRot { y_rot: 10.0, x_rot: sent, on_ground: true, horizontal_collision: false });
        c.barrier(&mut srv);
        assert_eq!(srv.player(ME).x_rot, want, "sent {sent}");
        assert!(c.kicked.is_none());
    }
    // A position + rotation packet, and the awaiting-teleport branch, clamp too.
    let at = srv.player(ME).pos;
    c.send(
        sb::MovePlayerPosRot::ID,
        &sb::MovePlayerPosRot { x: at.x, y: at.y, z: at.z, y_rot: 0.0, x_rot: 120.0, on_ground: true, horizontal_collision: false },
    );
    c.barrier(&mut srv);
    assert_eq!(srv.player(ME).x_rot, 90.0);
}

/// The vehicle path stores the client's rotation through `vehicle.absSnapTo(…, targetYRot, targetXRot)`
/// (`ServerGamePacketListenerImpl`), which clamps the pitch too.
#[test]
fn a_client_vehicle_pitch_beyond_vertical_is_clamped() {
    let (mut srv, mut c) = boot();
    srv.tp(ME, 0.5, 201.0, 5.5);
    // A walled water pool (the stone ring keeps the sources in), as `vehicles.rs` builds it: `AbstractBoat.canAddPassenger`
    // denies mounts while the eye is in water, so the boat must float clear of the surface first.
    srv.cmd("fill -4 201 -4 4 201 4 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:water");
    srv.cmd("fill -4 202 -4 4 202 4 minecraft:air");
    c.sync(&mut srv, 6);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 202.0, 0.5, "{}");
    c.sync(&mut srv, 40);
    c.interact_entity(&mut srv, boat, 0);
    assert_eq!(srv.player(ME).vehicle, Some(boat), "the player rides the boat");
    c.sync(&mut srv, 2);
    let at = srv.server.entity_of(boat).expect("boat").feet_pos();
    c.move_vehicle(&mut srv, at.x, at.y, at.z, 0.0, 170.0);
    let pitch = srv.server.entity_of(boat).expect("boat").x_rot;
    assert_eq!(pitch, 90.0, "the vehicle's stored pitch is the clamped claim");
    assert!(c.kicked.is_none());
}

// ---------------------------------------------------------------- R6-48 other WIT floats

#[test]
fn plugin_fall_distance_and_velocity_refuse_non_finite_values() {
    let (mut srv, _c) = boot();
    let id = uuid(&srv);
    srv.player_mut(ME).fall_distance = 2.0;
    srv.player_mut(ME).delta = Vec3 { x: 0.25, y: 0.0, z: 0.0 };
    srv.player_mut(ME).hurt_marked = false;
    for bad in NON_FINITE {
        with_api(&mut srv, |api| api.set_fall_distance(id, bad));
        with_api(&mut srv, |api| api.set_velocity(id, Vec3 { x: 0.0, y: bad, z: 0.0 }));
        let p = srv.player(ME);
        assert_eq!(p.fall_distance, 2.0, "fall distance after {bad}");
        assert_eq!(p.delta, Vec3 { x: 0.25, y: 0.0, z: 0.0 }, "delta after {bad}");
        assert!(!p.hurt_marked, "a refused velocity is not a hurt mark");
    }
    with_api(&mut srv, |api| api.set_fall_distance(id, 7.5));
    assert_eq!(srv.player(ME).fall_distance, 7.5);
}

#[test]
fn plugin_damage_refuses_a_non_finite_amount() {
    let (mut srv, _c) = boot();
    let id = uuid(&srv);
    let health = srv.player(ME).health;
    for bad in [f32::NAN, f32::INFINITY] {
        with_api(&mut srv, |api| api.damage(id, bad));
        assert_eq!(srv.player(ME).health, health, "health after {bad}");
    }
}

#[test]
fn plugin_sound_floats_are_finite_on_the_wire() {
    let (mut srv, mut c) = boot();
    for (volume, pitch) in [(f32::NAN, f32::NAN), (f32::INFINITY, f32::NEG_INFINITY)] {
        with_api(&mut srv, |api| {
            api.play_sound(ChatScope::All, "minecraft:entity.experience_orb.pickup", volume, pitch);
            api.play_sound_at(Vec3 { x: 0.0, y: 201.0, z: 0.0 }, "minecraft:entity.experience_orb.pickup", volume, pitch);
        });
    }
    c.sync(&mut srv, 2);
    let sounds = c.all::<wp::Sound>();
    assert!(!sounds.is_empty(), "the finite-clamped sounds are still sent");
    for s in sounds {
        assert!(s.volume.is_finite() && s.pitch.is_finite(), "volume {} pitch {}", s.volume, s.pitch);
    }
}

// ---------------------------------------------------------------- round-2 coverage

/// `teleport_in` (the cross-world `Player.teleport`) refuses a non-finite location like `teleport`, within the player's own
/// level; the cross-level queue is covered by `plugin_teleport_in_refuses_a_non_finite_location_across_levels`.
#[test]
fn plugin_teleport_in_refuses_a_non_finite_location() {
    let (mut srv, mut c) = boot();
    let id = uuid(&srv);
    let (pos, yaw, pitch) = {
        let p = srv.player(ME);
        (p.pos, p.y_rot, p.x_rot)
    };
    let lvl = beichen_server::level::LevelId::OVERWORLD;
    for bad in NON_FINITE {
        let mut refused = true;
        with_api(&mut srv, |api| {
            refused &= !api.teleport_in(id, lvl, Vec3 { x: bad, y: 64.0, z: 0.0 }, 0.0, 0.0);
            refused &= !api.teleport_in(id, lvl, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, bad as f32, 0.0);
            refused &= !api.teleport_in(id, lvl, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, 0.0, bad as f32);
        });
        assert!(refused, "teleport_in returns false for {bad}");
        c.sync(&mut srv, 2);
        let p = srv.player(ME);
        assert_eq!((p.pos, p.y_rot, p.x_rot), (pos, yaw, pitch), "after {bad}");
    }
    let mut ok = false;
    with_api(&mut srv, |api| ok = api.teleport_in(id, lvl, Vec3 { x: 6.5, y: 201.0, z: 6.5 }, 30.0, 400.0));
    assert!(ok, "a finite location is accepted");
    c.sync(&mut srv, 2);
    let p = srv.player(ME);
    assert_eq!((p.pos.x, p.pos.z, p.x_rot), (6.5, 6.5, 90.0), "the pitch clamps");
    assert!(c.kicked.is_none());
}

/// WIT `entity.teleport` (`Api::teleport_entity`): a non-finite location is refused and the mob stays; a finite one is
/// bounded (position to the world, pitch to ±90).
#[test]
fn plugin_entity_teleport_refuses_non_finite_and_bounds_finite() {
    let (mut srv, _c) = boot();
    let cow = srv.summon("minecraft:cow", 5.5, 201.0, 5.5, "{NoAI:1b}");
    let at = srv.server.entity_of(cow).expect("cow").feet_pos();
    for bad in NON_FINITE {
        let mut moved = true;
        with_api(&mut srv, |api| {
            moved &= api.teleport_entity(cow, OW, Vec3 { x: bad, y: 64.0, z: 0.0 }, 0.0, 0.0);
            moved &= api.teleport_entity(cow, OW, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, bad as f32, 0.0);
            moved &= api.teleport_entity(cow, OW, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, 0.0, bad as f32);
        });
        assert!(!moved, "refused for {bad}");
        assert_eq!(srv.server.entity_of(cow).expect("cow").feet_pos(), at, "the cow stays after {bad}");
    }
    let mut ok = false;
    with_api(&mut srv, |api| ok = api.teleport_entity(cow, OW, Vec3 { x: 1.0e12, y: 201.0, z: 2.5 }, 10.0, 170.0));
    assert!(ok);
    let e = srv.server.entity_of(cow).expect("cow");
    assert_eq!(e.feet_pos().x, 3.0e7, "a finite position past the world edge is clamped");
    assert_eq!(e.x_rot, 90.0, "the pitch clamps");
}

/// `/tp` on a mob goes through `teleport_mob`: an overflowing rotation is discarded, never stored.
#[test]
fn a_command_teleported_mob_never_stores_a_non_finite_rotation() {
    let (mut srv, _c) = boot();
    let cow = srv.summon("minecraft:cow", 5.5, 201.0, 5.5, "{NoAI:1b}");
    let huge = "1".to_string() + &"0".repeat(39);
    srv.cmd(&format!("tp @e[type=minecraft:cow,limit=1] 7 201 7 {huge} {huge}"));
    let e = srv.server.entity_of(cow).expect("cow");
    assert_eq!(e.feet_pos().x, 7.5, "the teleport itself landed (an integer coordinate is block-centred)");
    assert!(e.y_rot.is_finite() && e.x_rot.is_finite(), "stored rotation {:?}", (e.y_rot, e.x_rot));
    assert!((-90.0..=90.0).contains(&e.x_rot));
}

/// The part of `teleport_mob` a command cannot reach with a finite coordinate (`/spreadplayers` with a centre past `f32`
/// range hands it infinity): the destination clamps to the world, NaN is refused, the rotation goes through the setters.
#[test]
fn mob_teleport_target_clamps_the_destination_and_settles_the_rotation() {
    use beichen_server::server::mob_teleport_target;
    let v = |x, y, z| Vec3 { x, y, z };
    let (at, rot) = mob_teleport_target((10.0, 20.0), v(f64::INFINITY, f64::NEG_INFINITY, 1.0e300), Some((f32::NAN, 170.0)))
        .expect("infinities clamp");
    assert_eq!((at.x, at.y, at.z), (3.0e7, -2.0e7, 3.0e7));
    assert_eq!(rot, Some((10.0, 90.0)), "NaN yaw discarded, pitch clamped");
    assert!(mob_teleport_target((0.0, 0.0), v(f64::NAN, 0.0, 0.0), None).is_none(), "NaN is refused");
    assert_eq!(mob_teleport_target((0.0, 0.0), v(1.0, 2.0, 3.0), None), Some((v(1.0, 2.0, 3.0), None)));
}

/// WIT entity `set-velocity` (`Api::set_entity_velocity`): a non-finite vector changes nothing.
#[test]
fn plugin_entity_velocity_refuses_non_finite_vectors() {
    let (mut srv, _c) = boot();
    let cow = srv.summon("minecraft:cow", 5.5, 201.0, 5.5, "{NoAI:1b}");
    let want = Vec3 { x: 0.0, y: 0.5, z: 0.0 };
    let mut ok = false;
    with_api(&mut srv, |api| ok = api.set_entity_velocity(cow, want));
    assert!(ok);
    for bad in NON_FINITE {
        let mut applied = true;
        with_api(&mut srv, |api| applied = api.set_entity_velocity(cow, Vec3 { x: bad, y: 0.0, z: 0.0 }));
        assert!(!applied, "{bad}");
        assert_eq!(srv.server.entity_of(cow).expect("cow").vel, want, "velocity after {bad}");
    }
}

/// The Biden fireball API: non-finite direction, speed, position or yield refuse the spawn (they would become the fireball's
/// velocity, so its position, or an unbounded blast); a finite yield is capped; a refused redirect changes nothing.
#[test]
fn plugin_fireballs_refuse_non_finite_values_and_cap_the_yield() {
    use beichen_player::entity::store::EntData;
    use beichen_server::plugins::api::entity::{redirect_fireball_on, spawn_fireball_on, MAX_PLUGIN_EXPLOSION_POWER};
    let (mut srv, _c) = boot();
    let shooter = srv.eid(ME);
    let pos = Vec3 { x: 0.5, y: 203.0, z: 0.5 };
    let dir = Vec3 { x: 0.0, y: 0.0, z: 1.0 };
    let nan3 = Vec3 { x: f64::NAN, ..dir };
    assert!(spawn_fireball_on(&mut srv.server, shooter, pos, nan3, 1.0, 1.0, false).is_none(), "NaN direction");
    assert!(spawn_fireball_on(&mut srv.server, shooter, Vec3 { y: f64::INFINITY, ..pos }, dir, 1.0, 1.0, false).is_none());
    assert!(spawn_fireball_on(&mut srv.server, shooter, pos, dir, f64::NAN, 1.0, false).is_none(), "NaN speed");
    for bad in [f32::NAN, f32::INFINITY] {
        assert!(spawn_fireball_on(&mut srv.server, shooter, pos, dir, 1.0, bad, false).is_none(), "yield {bad}");
    }
    let fb = spawn_fireball_on(&mut srv.server, shooter, pos, dir, 1.0, 1.0e9, true).expect("a finite yield spawns");
    let power = match &srv.server.entity_of(fb).expect("fireball").data {
        EntData::LargeFireball { explosion_power, .. } => *explosion_power,
        _ => panic!("not a fireball"),
    };
    assert_eq!(power, MAX_PLUGIN_EXPLOSION_POWER as i32, "the yield is capped");
    let vel = srv.server.entity_of(fb).expect("fireball").vel;
    assert!(!redirect_fireball_on(&mut srv.server, fb, shooter, nan3, 1.0));
    assert!(!redirect_fireball_on(&mut srv.server, fb, shooter, dir, f64::INFINITY));
    assert_eq!(srv.server.entity_of(fb).expect("fireball").vel, vel, "a refused redirect changes nothing");
}

/// A guest border duration of `i64::MAX` seconds saturates; the lerp time is capped at an int (`/worldborder`'s
/// `TimeArgument`) so the wire cast cannot wrap it negative and the saved `lerp_time` is not negative.
#[test]
fn move_world_border_caps_a_huge_duration() {
    let (mut srv, _c) = boot();
    with_api(&mut srv, |api| api.move_world_border(OW, 100.0, i64::MAX, 5.0));
    let b = &srv.server.overworld().border;
    assert!(b.lerp_time() >= 0, "lerp time {}", b.lerp_time());
    assert_eq!(b.lerp_time(), i64::from(i32::MAX));
}

/// `level.dat` is untrusted: a NaN spawn yaw (an older build's `/setworldspawn ~ ~ ~ 1e39`, or a hand edit) must not become
/// every joining player's rotation, which `contains_invalid` kicks on at the first rotation-less move. The disk side is
/// `beichen-world`'s `a_non_finite_spawn_angle_loads_as_zero`; this is the join side, with the NaN already in memory.
#[test]
fn a_player_joins_and_stays_with_a_non_finite_spawn_angle_in_level_dat() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    {
        let dat = &mut srv.server.overworld_mut().world.level_dat;
        dat.spawn_yaw = f32::NAN;
        dat.spawn_pitch = f32::INFINITY;
    }
    let mut c = FakeClient::connect(&mut srv, "UfJoiner");
    srv.tp("UfJoiner", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    let p = srv.player("UfJoiner");
    assert!(p.y_rot.is_finite() && p.x_rot.is_finite(), "join rotation {:?}", (p.y_rot, p.x_rot));
    // A status-only packet carries no rotation, so the server reads the stored one: a NaN there is the kick.
    c.send(
        sb::MovePlayerStatusOnly::ID,
        &sb::MovePlayerStatusOnly { on_ground: true, horizontal_collision: false },
    );
    c.barrier(&mut srv);
    assert!(c.kicked.is_none(), "kicked: {:?}", c.kicked);
}

/// The cross-level branch of `teleport_in` (`Player.teleport` into another world) queues `CrossLevelOp::MovePlayer`; a
/// non-finite location must be refused before it reaches that queue, which `change_level` would send to the client and store.
#[test]
fn plugin_teleport_in_refuses_a_non_finite_location_across_levels() {
    use beichen_server::level::{CrossLevelOp, LevelId};
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures).expect("boot the 3-dimension fixture");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ME);
    srv.tp(ME, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    let id = uuid(&srv);
    let nether = LevelId(1);
    assert_ne!(srv.server.player_level(srv.eid(ME)), nether);
    for bad in NON_FINITE {
        let mut refused = true;
        with_api(&mut srv, |api| {
            refused &= !api.teleport_in(id, nether, Vec3 { x: bad, y: 64.0, z: 0.0 }, 0.0, 0.0);
            refused &= !api.teleport_in(id, nether, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, bad as f32, 0.0);
            refused &= !api.teleport_in(id, nether, Vec3 { x: 1.0, y: 64.0, z: 1.0 }, 0.0, bad as f32);
        });
        assert!(refused, "refused for {bad}");
        assert!(srv.server.effects.cross_level.is_empty(), "nothing is queued for {bad}: {:?}", srv.server.effects.cross_level.len());
    }
    let mut ok = false;
    with_api(&mut srv, |api| ok = api.teleport_in(id, nether, Vec3 { x: 1.5, y: 64.0, z: 1.5 }, 10.0, 20.0));
    assert!(ok, "control: a finite cross-level teleport is accepted");
    assert!(
        matches!(srv.server.effects.cross_level.as_slice(), [CrossLevelOp::MovePlayer { to, .. }] if *to == nether),
        "and queued"
    );
}

/// Every writer of the world spawn keeps what `RespawnData.CODEC` decodes (`yaw` in [-180, 180], `pitch` in [-90, 90]): the
/// next load resets the WHOLE spawn to the default for anything else (`PrimaryLevelData`). `Server::set_world_spawn`
/// is the one writer of the angles (`/setworldspawn`, the initial spawn search writes 0, 0) and stores
/// `RespawnData.of`'s wrap and clamp (`LevelData`).
#[test]
fn the_world_spawn_writer_stays_within_the_codec_range() {
    let (mut srv, _c) = boot();
    for (yaw, pitch, want) in [
        (270.0f32, 120.0f32, (-90.0f32, 90.0f32)),
        (-190.0, -200.0, (170.0, -90.0)),
        (180.0, 45.0, (-180.0, 45.0)),
        (f32::NAN, f32::INFINITY, (0.0, 0.0)),
        (-135.0, 12.5, (-135.0, 12.5)),
    ] {
        srv.server.set_world_spawn(BlockPos::new(4, 201, 4), yaw, pitch);
        let dat = &srv.server.overworld().world.level_dat;
        assert_eq!((dat.spawn_yaw, dat.spawn_pitch), want, "set ({yaw}, {pitch})");
        assert!((-180.0..=180.0).contains(&dat.spawn_yaw) && (-90.0..=90.0).contains(&dat.spawn_pitch));
        assert_eq!(dat.spawn, BlockPos::new(4, 201, 4), "the position is kept");
    }
}
