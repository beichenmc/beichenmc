//! World-border rules a UHC game leans on beyond the command surface: the
//! lerp shrink, the damage beyond the buffer, and the wall that stops
//! entities at its edge.
//!
//! Vanilla anchors: `WorldBorder.tick` (the lerp), `LivingEntity.baseTick`'s
//! border branch (`LivingEntity`), and
//! `Entity.collectCollidersIgnoringWorldBorder` (`Entity`) adding
//! `WorldBorder.getCollisionShape` (`WorldBorder`) to every move, so
//! a move stops at the wall like against a block. There is no clamp after the move.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "Border";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn border(srv: &TestServer) -> &beichen_world::border::WorldBorderState {
    &srv.server.overworld().border
}

/// `WorldBorder.tick`'s lerp: a `set <size> <seconds>` shrink reaches the
/// target exactly when the time runs out, monotonically in between, and the
/// per-tick step is `(target - start) / ticks`.
#[test]
fn a_lerp_shrink_walks_to_the_target() {
    let (mut srv, _c) = boot();
    // A real shrink: set to 100 instantly, then shrink to 20 over 4 s
    // (80 ticks). `set <size> <seconds>` lerps FROM the current size
    // (`WorldBorder.lerpSizeBetween`), so the instant set must land first.
    srv.cmd("worldborder set 100 0");
    assert_eq!(border(&srv).size, 100.0, "the instant set took");
    assert_eq!(border(&srv).lerp_ticks_left, 0, "no lerp in flight");
    srv.cmd("worldborder set 20 4s"); // 4 s = 80 ticks
    let total = border(&srv).lerp_ticks_total;
    // A bare number is TICKS in vanilla's `TimeArgument`
    // (`time_at`: no unit → factor 1); the `s` suffix multiplies by 20.
    assert_eq!(total, 80, "4 s is 80 ticks (a bare `4` would be 4 ticks)");
    let mut last = border(&srv).size;
    let mut ticks = 0;
    while border(&srv).size > 20.0 + 1.0e-9 {
        srv.tick();
        ticks += 1;
        let now = border(&srv).size;
        assert!(
            now <= last + 1.0e-9,
            "the lerp shrinks monotonically ({last} -> {now})"
        );
        assert!(now >= 20.0, "never past the target (got {now})");
        last = now;
        assert!(ticks <= total + 1, "the lerp finishes within its duration");
    }
    // `WorldBorder.tick` snaps `size` to `lerpTarget` on the final tick
    // (`border.rs` mirrors `WorldBorder`), and the server's border tick
    // runs before the caller observes it, so the exact tick is
    // `lerp_ticks_total` or one less.
    assert!(
        ticks == total || ticks + 1 == total,
        "the target is reached on the last lerp tick (took {ticks} of {total})"
    );
    let _ = total;
    assert_eq!(border(&srv).size, 20.0, "the target size is exact");
}

/// `safeZone` shields the first blocks inside the wall: the damage distance is
/// `getDistanceToBorder + getSafeZone` (`LivingEntity`), so a
/// player just outside the wall takes nothing while `safe_zone` covers them.
#[test]
fn the_safe_zone_shields_the_first_blocks() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder center 0.5 0.5");
    srv.cmd("worldborder set 20 0"); // half = 10
    srv.cmd("worldborder damage amount 1");
    // A safe zone wide enough to swallow a 2-block overshoot.
    srv.cmd("worldborder damage buffer 5");
    // 2 blocks outside the wall (x = 12.5), inside the 5-block safe zone.
    srv.tp(N, 12.5, 201.0, 0.5);
    srv.player_mut(N).health = 20.0;
    srv.tick_n(3);
    assert_eq!(
        srv.player(N).health,
        20.0,
        "the safe zone covers a 2-block overshoot"
    );

    // Beyond the buffer the wall bites: 20 blocks out.
    srv.tp(N, 30.5, 201.0, 0.5);
    srv.player_mut(N).health = 20.0;
    srv.tick_n(3);
    assert!(
        srv.player(N).health < 20.0,
        "past the buffer the player is hurt (health {})",
        srv.player(N).health
    );
}

/// The border is a wall only for an entity INSIDE and close to it:
/// `Entity.collectAllColliders` adds the border shape only when
/// `worldBorder.isInsideCloseToBorder(source, box)` (`Entity`,
/// `WorldBorder`). A mob summoned outside is not pulled back to the
/// boundary; it stays where it was put (and can walk around out there). This
/// test used to assert the pull-back, which vanilla never does.
#[test]
fn an_entity_outside_the_border_stays_outside() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder center 0.5 0.5");
    srv.cmd("worldborder set 20 0"); // x in [-9.5, 10.5]
    let out = srv.cmd("summon minecraft:cow 60.5 201 0.5 {}");
    assert!(out.contains("Summoned"), "cow summoned: {out}");
    let cow = *srv.eids_of("minecraft:cow").last().expect("the cow");
    srv.tick_n(3);
    let pos = srv.server.entity_of(cow).expect("the cow").pos;
    let half = border(&srv).size / 2.0;
    assert!(
        pos.x > 0.5 + half + 40.0,
        "the cow is not pulled back to the border (x {} should stay near 60.5, border edge {})",
        pos.x,
        0.5 + half
    );
}

/// A `/tp` outside the border is NOT undone — vanilla's border is a COLLISION
/// shape (`WorldBorder.getCollisionShape`), so it stops `Entity.move` and
/// nothing else: a teleported player stays where the teleport put them and the
/// border hurts them there (`LivingEntity`). This test used to
/// assert the opposite ("pulled back on the next border tick"), which is what the
/// port's post-move clamp did — and that made a UHC border unable to end a game,
/// because nobody could ever be outside long enough to be damaged. The `border`
/// packet_diff scenario measured the consequence (no `damage_event`).
#[test]
fn a_teleported_player_stays_outside_and_is_hurt_there() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder center 0.5 0.5");
    srv.cmd("worldborder set 20 0");
    srv.cmd("worldborder damage amount 0.2");
    srv.cmd("worldborder damage buffer 0");
    srv.player_mut(N).health = 20.0;
    srv.tp(N, 200.5, 201.0, 0.5);
    srv.tick_n(5);
    let pos = srv.player(N).pos;
    let half = border(&srv).size / 2.0;
    assert!(
        pos.x > 0.5 + half,
        "a teleport outside the border must not be undone (x {} > {})",
        pos.x,
        0.5 + half
    );
    assert!(
        srv.player(N).health < 20.0,
        "and the border must hurt them there (health {})",
        srv.player(N).health
    );
}

/// `WorldBorder.clampVec3ToBound` (`WorldBorder`) is what a portal
/// uses when it computes a destination: the result is always inside the
/// border, with `CLAMP_EPSILON` of room at the far edge.
#[test]
fn clamp_to_bounds_stays_inside_the_border() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder center 0.5 0.5");
    srv.cmd("worldborder set 20 0");
    let b = border(&srv).clone();
    let far = b.clamp_to_bounds(1.0e6, 201.0, 1.0e6);
    assert!(b.is_within(far), "a far clamp lands inside the border");
    // `clampVec3ToBound` (WorldBorder) clamps the Vec3 into the walls. `clampToBounds` then floors it
    // (`BlockPos.containing`), so the west wall at -9.5 floors to block -10, which `isWithinBounds(BlockPos)`
    // (WorldBorder) rejects. The contract is on the Vec3.
    let (x, z) = b.clamp_xz_to_bounds(-1.0e6, -1.0e6);
    assert!(b.is_within_xz(x, z), "the other side clamp lands inside too");
    let inside = b.clamp_to_bounds(0.5, 201.0, 0.5);
    assert_eq!(inside, BlockPos::new(0, 201, 0), "an inside point is unchanged");
}

/// `Entity.collide` (`Entity`) sweeps a player's move against the border's collision shape
/// (`Entity.collectCollidersIgnoringWorldBorder`, `Entity`). A claim of x = 12 from x = 8 is stopped at
/// the wall's footprint (solid from x = 11, `WorldBorder`), so the simulated position falls short of the
/// claim by more than the moved-wrongly tolerance. The pre-move box is clear, so vanilla refuses the move and puts the
/// player back where it was (`ServerGamePacketListenerImpl`).
#[test]
fn a_move_cannot_cross_the_wall() {
    let (mut srv, mut c) = boot();
    srv.cmd("worldborder center 0.5 0.5");
    srv.cmd("worldborder set 20 0"); // x in [-9.5, 10.5]
    srv.tp(N, 8.0, 201.0, 0.5);
    srv.settle_teleport(N);
    c.move_to(&mut srv, 12.0, 201.0, 0.5, true);
    srv.tick_n(3);
    let pos = srv.player(N).pos;
    assert!((pos.x - 8.0).abs() < 1e-6, "the refused move puts the player back at x 8 (x {})", pos.x);
}

/// `ServerPlayerGameMode.handleBlockBreakAction` (`ServerPlayerGameMode`): a dig start is refused by
/// `ServerLevel.mayInteract` (`ServerLevel`) before anything else, creative insta-break included. The block
/// stays and the client is sent its block back. The control break runs first, inside the border, so the refused one is
/// the only change of its kind.
#[test]
fn a_creative_break_outside_the_border_is_refused() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BorderBreak");
    srv.tp("BorderBreak", 3.5, 201.0, 0.5);
    srv.cmd("gamemode creative BorderBreak");
    c.sync(&mut srv, 4);
    let block = BlockPos::new(6, 201, 0);
    srv.cmd("setblock 6 201 0 minecraft:stone");
    c.dig(&mut srv, block, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(block), "minecraft:air", "control: inside the default border a creative break goes through");
    srv.cmd("setblock 6 201 0 minecraft:stone");
    // The border spans x -5..5, so the block at x 6 is outside it.
    srv.cmd("worldborder set 10");
    c.dig(&mut srv, block, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(block), "minecraft:stone", "a break outside the border is refused");
}

/// `ServerGamePacketListenerImpl.handleUseItemOn`: `level.mayInteract(player, pos)` refuses a placement whose
/// clicked block is outside the border, so nothing is placed; the clicked cell and the cell beside it are re-sent
/// . The control click on a block inside the border runs first.
#[test]
fn a_placement_clicked_outside_the_border_is_refused() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BorderPlace");
    srv.tp("BorderPlace", 3.5, 201.0, 0.5);
    srv.give("BorderPlace", "cobblestone", 8);
    c.until(&mut srv, "cobblestone in the mirror", 3000, |c| c.inv_count("cobblestone") == 8);
    c.hold(&mut srv, "cobblestone");
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 6 200 0 minecraft:stone");
    c.place(&mut srv, BlockPos::new(4, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(BlockPos::new(4, 201, 0)), "minecraft:cobblestone", "control: a click inside the border places");
    srv.cmd("setblock 4 201 0 minecraft:air");
    srv.cmd("worldborder set 10");
    c.place(&mut srv, BlockPos::new(6, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(BlockPos::new(6, 201, 0)), "minecraft:air", "a click outside the border places nothing");
}

/// Clicking the inner face of a block inside the border whose target cell lies outside (`x = 5` on `size = 10`,
/// covering `-5..5`) is also refused and does not consume the held item (`#30`).
#[test]
fn a_placement_target_outside_the_border_from_inside_click_is_refused() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BorderEdgePlace");
    srv.tp("BorderEdgePlace", 3.5, 201.0, 0.5);
    srv.give("BorderEdgePlace", "cobblestone", 8);
    c.until(&mut srv, "cobblestone in the mirror", 3000, |c| c.inv_count("cobblestone") == 8);
    c.hold(&mut srv, "cobblestone");
    srv.cmd("setblock 4 201 0 minecraft:stone");
    srv.cmd("worldborder set 10");
    // Click EAST face (dir 5) of (4, 201, 0) inside [-5, 5): destination (5, 201, 0) is outside.
    c.place(&mut srv, BlockPos::new(4, 201, 0), 5);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(BlockPos::new(5, 201, 0)), "minecraft:air", "target outside border must remain air");
    assert_eq!(c.inv_count("cobblestone"), 8, "refused outside-border placement must not consume item");
}

/// `WorldBorder.setSize` always fires `onSetSize` (`WorldBorder`), which `PlayerList` forwards as
/// `ClientboundSetBorderSizePacket` (`PlayerList`) and which ends the client's lerp. A plugin's
/// `set_world_border` in the middle of a lerp replaces the border with a static one, so the size must reach the client
/// even when the size itself is unchanged.
#[test]
fn a_plugin_border_set_mid_lerp_resends_the_size() {
    use beichen_plugin_types::host::BorderSpec;
    use beichen_server::plugins::{api::Api, ctx::PluginState};
    use mc_protocol::packets::play_clientbound_ui as up;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BorderApi");
    srv.tp("BorderApi", 0.5, 201.0, 0.5);
    srv.cmd("worldborder set 100 60");
    c.until(&mut srv, "SetBorderLerpSize", 60, |c| c.seen_ids().contains(&up::SetBorderLerpSize::ID));
    let spec = {
        let b = &srv.server.overworld().border;
        assert!(b.moving, "the lerp is running");
        BorderSpec {
            center_x: b.center_x,
            center_z: b.center_z,
            size: b.size,
            damage_amount: b.damage_per_block,
            damage_buffer: b.safe_zone,
            warning_distance: b.warn_blocks,
            warning_time_ticks: b.warn_ticks,
        }
    };
    let mut state = PluginState::load(srv.server.overworld().world.dir.join("border-plugin"), Some(1));
    Api::new(&mut srv.server, &mut state, "border").set_world_border("minecraft:overworld", &spec);
    assert!(!srv.server.overworld().border.moving, "the plugin border is static");
    c.until(&mut srv, "SetBorderSize", 60, |c| c.seen_ids().contains(&up::SetBorderSize::ID));
}

/// `PistonBaseBlock.isPushable` (`PistonBaseBlock`): a cell outside the world border is never pushable, so a
/// push line that reaches a block outside the wall is not resolved and the piston does not extend. (A line that ends in
/// an AIR cell beyond the wall is fine: `PistonStructureResolver.addBlockLine` returns on air before `isPushable`.) The
/// control row shows the same setup pushing under the default (huge) border.
#[test]
fn a_piston_cannot_push_a_block_that_stands_outside_the_border() {
    let (mut srv, mut c) = boot();
    // Control: default border, the piston at (3,201,3) pushes gold (4) and stone (5) east to (5) and (6).
    srv.cmd("setblock 3 201 3 minecraft:piston[facing=east]");
    srv.cmd("setblock 4 201 3 minecraft:gold_block");
    srv.cmd("setblock 5 201 3 minecraft:stone");
    srv.cmd("setblock 3 202 3 minecraft:redstone_block");
    c.sync(&mut srv, 12);
    assert_eq!(srv.block_name(BlockPos::new(6, 201, 3)), "minecraft:stone", "control: the push goes through");

    // The border spans -5..5 on both axes (centre 0, size 10): x 4 is inside it, the stone at x 5 is outside.
    srv.cmd("worldborder set 10");
    srv.cmd("setblock 3 201 -3 minecraft:piston[facing=east]");
    srv.cmd("setblock 4 201 -3 minecraft:gold_block");
    srv.cmd("setblock 5 201 -3 minecraft:stone");
    srv.cmd("setblock 3 202 -3 minecraft:redstone_block");
    c.sync(&mut srv, 12);
    assert_eq!(srv.block_name(BlockPos::new(6, 201, -3)), "minecraft:air", "a block outside the border is not pushed");
    assert_eq!(srv.block_name(BlockPos::new(5, 201, -3)), "minecraft:stone", "the outside block stays");
    assert_eq!(srv.block_name(BlockPos::new(4, 201, -3)), "minecraft:gold_block", "the inside block stays");
}

#[test]
fn respawn_clamps_world_spawn_inside_active_worldborder() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 1);
    srv.ensure_chunks(BlockPos::new(200, 200, 0), 2);
    srv.cmd("setworldspawn 0 201 0");
    srv.cmd("worldborder center 200 0");
    srv.cmd("worldborder set 10 0");
    for x in 195..=205 {
        for z in -5..=5 {
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:stone"));
        }
    }
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 200.5, 201.0, 0.5);
    c.sync(&mut srv, 2);

    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "player must be dead before respawn");

    c.respawn(&mut srv);
    c.sync(&mut srv, 4);

    let pos = srv.player(N).pos;
    let b = border(&srv);
    assert!(
        b.is_within_xz(pos.x, pos.z),
        "respawn must clamp world spawn (0, 0) inside active worldborder [195..205, -5..5], got {pos:?}"
    );

    // Both walls fall between a block corner and its center. Rounding the
    // clamped X/Z down and then adding 0.5 would put both axes outside.
    srv.cmd("worldborder center 200.75 -4.75");
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    c.sync(&mut srv, 4);
    let pos = srv.player(N).pos;
    assert!(!srv.player(N).dead);
    assert!(border(&srv).is_within_xz(pos.x, pos.z), "fractional border: {pos:?}");
    assert_eq!((pos.x, pos.z), (196.5, -0.5));
}
