//! `LivingEntity.baseTick`'s `isInWall()` branch for players (`LivingEntity`):
//!
//! ```java
//! if (this.isInWall()) {
//!    this.hurtServer(level, this.damageSources().inWall(), 1.0F);
//! } else if (isPlayer && !level.getWorldBorder().isWithinBounds(this.getBoundingBox())) {
//! ```
//!
//! `LivingEntity.isInWall` (`LivingEntity`) is `Entity.isInWall` (`Entity`)
//! with the `!isSleeping()` gate. The eye box is a `width * 0.8` square, `1.0E-6` tall, at the eye
//! position, and it suffocates when it meets a suffocating block's collision shape. A spectator is
//! `noPhysics` (`Player`), so `Entity.isInWall` answers false for it.
//!
//! Only mobs took this branch before; a player inside a block took no damage at all.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Suffo";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 6);
    (srv, c)
}

/// The player's eye is at `201 + 1.62`; a block in the head cell `(0, 202, 0)` covers it.
const HEAD: &str = "setblock 0 202 0 minecraft:gravel";

/// Gravel landing in a 1x1 hole, with the player standing in it, sits in the player's head cell:
/// the next `baseTick` deals 1 `in_wall` damage.
#[test]
fn gravel_in_the_head_cell_suffocates_a_player() {
    let (mut srv, _c) = boot();
    let before = srv.health(N);
    srv.cmd(HEAD);
    srv.tick();
    let after = srv.health(N);
    assert!(
        (before - after - 1.0).abs() < 1e-6,
        "a player whose eye box is inside gravel takes exactly 1 in_wall damage: {before} -> {after}",
    );
}

/// One `in_wall` hit opens a hurt window (`hurt_player` refuses an equal hit while
/// `damageCooldownTime > 10`), so the next few ticks inside the block add no damage.
#[test]
fn suffocation_is_one_damage_per_hurt_window() {
    let (mut srv, _c) = boot();
    let before = srv.health(N);
    srv.cmd(HEAD);
    srv.tick_n(5);
    let after = srv.health(N);
    assert!(
        (before - after - 1.0).abs() < 1e-6,
        "five ticks inside the block stay inside one hurt window: {before} -> {after}",
    );
}

/// A `/tp` into stone is the same case: the eye box is inside the block from the first tick.
#[test]
fn a_player_teleported_into_stone_suffocates() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 10 202 0 minecraft:stone");
    let before = srv.health(N);
    srv.tp(N, 10.5, 201.0, 0.5);
    srv.tick_n(2);
    let after = srv.health(N);
    assert!(
        (before - after - 1.0).abs() < 1e-6,
        "a player teleported into stone takes in_wall damage: {before} -> {after}",
    );
}

/// Control: a player whose eye box is in open air takes no `in_wall` damage.
#[test]
fn a_player_in_open_air_takes_no_suffocation_damage() {
    let (mut srv, _c) = boot();
    let before = srv.health(N);
    srv.tick_n(5);
    assert_eq!(srv.health(N), before, "open air does not suffocate");
}

/// A spectator is `noPhysics` (`Player`), so `Entity.isInWall` is false and no `in_wall`
/// damage is dealt, even with a block in its head cell.
#[test]
fn a_spectator_inside_a_block_is_not_suffocated() {
    let (mut srv, _c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    srv.tick_n(2);
    let before = srv.health(N);
    srv.cmd(HEAD);
    srv.tick_n(5);
    assert_eq!(srv.health(N), before, "a spectator in stone is not suffocated");
}

/// A 1-wide shaft over the player: stone walls at x, z = ±1 for y 201..=206, air inside at (0, y, 0).
fn shaft(srv: &mut TestServer) {
    srv.cmd("fill -1 201 -1 1 206 1 minecraft:stone");
    srv.cmd("fill 0 201 0 0 206 0 minecraft:air");
}

/// Summon one falling gravel block over the shaft (`FallingBlockEntity`, a real entity).
fn drop_gravel(srv: &mut TestServer) {
    let out = srv.cmd("summon minecraft:falling_block 0.5 204.0 0.5 {BlockState:{Name:\"minecraft:gravel\"}}");
    assert!(out.contains("Summoned"), "summon failed: {out}");
}

/// Whether the cell `(0, y, 0)` holds gravel.
fn gravel_at(srv: &beichen_server::server::Server, y: i32) -> bool {
    srv.overworld().world.block_state(mc_data::math::BlockPos { x: 0, y, z: 0 }).block().name() == "minecraft:gravel"
}

/// The last `*server*` system-chat line, as `death_rules` reads it.
fn death_chat(c: &FakeClient) -> Option<String> {
    c.chat
        .iter()
        .filter(|(who, _)| who == "*server*")
        .map(|(_, text)| text.clone())
        .next_back()
}

/// Gravel falling onto a player in a 1x1 shaft. `FallingBlockEntity.tick` places the first block in the
/// player's feet cell (entities do not block a falling block: `Entity.canBeCollidedWith` is false), so
/// its eye box `(0.5 ± 0.3, 202.62, 0.5 ± 0.3)` is still clear. The second block lands on it in the head
/// cell `(0, 202, 0)`, which holds the eye box, so the player takes exactly one `in_wall` hit.
#[test]
fn falling_gravel_stacked_in_a_one_wide_shaft_suffocates_the_player() {
    let (mut srv, _c) = boot();
    shaft(&mut srv);
    drop_gravel(&mut srv);
    srv.tick_until("the first gravel lands in the feet cell", 200, |s| gravel_at(s, 201));
    let before = srv.health(N);
    srv.tick_n(3);
    assert_eq!(srv.health(N), before, "gravel in the feet cell does not reach the eye box");
    drop_gravel(&mut srv);
    srv.tick_until("the second gravel lands in the head cell", 200, |s| gravel_at(s, 202));
    srv.tick_n(2);
    let after = srv.health(N);
    assert!(
        (before - after - 1.0).abs() < 1e-6,
        "a player whose head cell is gravel takes exactly 1 in_wall damage: {before} -> {after}",
    );
}

/// The same suffocation at 1 health kills the player, and the broadcast is `death.attack.inWall`
/// (`DamageType` `in_wall`, message id `inWall`; `DamageSource.getLocalizedDeathMessage`).
#[test]
fn a_gravel_suffocation_death_broadcasts_the_in_wall_key() {
    let (mut srv, mut c) = boot();
    shaft(&mut srv);
    srv.player_mut(N).health = 1.0;
    drop_gravel(&mut srv);
    srv.tick_until("the first gravel lands in the feet cell", 200, |s| gravel_at(s, 201));
    drop_gravel(&mut srv);
    srv.tick_until("the second gravel lands in the head cell", 200, |s| gravel_at(s, 202));
    c.until(&mut srv, "the in_wall death message", 200, |c| {
        death_chat(c).is_some_and(|m| m.starts_with("death."))
    });
    assert!(srv.player(N).dead, "the suffocation is fatal at 1 health");
    let msg = death_chat(&c).expect("a death message");
    assert!(msg.starts_with("death.attack.inWall"), "the in_wall death key is death.attack.inWall, got {msg:?}");
}
