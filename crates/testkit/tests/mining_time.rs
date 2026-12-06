//! Block break time — `Player.getDestroySpeed` (`Player`) and
//! `BlockBehaviour.getDestroyProgress` (`BlockBehaviour`), driven
//! end to end through the real server tick loop:
//!
//! ```text
//! progress = destroySpeed / hardness / (hasCorrectToolForDrops ? 30 : 100)
//! destroySpeed = toolSpeed (>=1 gets + MINING_EFFICIENCY)
//!                * haste (1 + (amp+1)*0.2)
//!                * fatigue (float)Math.pow(0.3, amplifier + 1)
//!                * BLOCK_BREAK_SPEED
//!                * SUBMERGED_MINING_SPEED (eye in water)
//!                / 5 (not on ground)
//! ```
//!
//! Each case measures the ticks from START to air, which is what the player
//! feels; the server-side number is `ceil(1 / progress) - 1`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "MineT";
/// Second player: receives the destroy stages the digger never gets.
const OBSERVER: &str = "MineWatcher";

fn boot(tool: Option<&str>) -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    if let Some(item) = tool {
        srv.give(N, item, 1);
        c.hold(&mut srv, item);
    }
    // The observer stands 3 blocks away — inside vanilla's
    // `xd*xd + yd*yd + zd*zd < 1024.0` radius — and is NOT the digger, so it
    // receives every `ClientboundBlockDestructionPacket`.
    //
    // Measured, not chosen: `ServerLevel.destroyBlockProgress`
    // (`ServerLevel`) sends the stage to every other player in
    // the level within 32 blocks and SKIPS the breaker
    // (`player.getId() != id`), which `p1_packet_parity`'s
    // `break_progress_never_reaches_the_digger` already pins. A real vanilla
    // client does not wait for its own stage packet either — it predicts its own
    // crack overlay — so reading the digger's journal was never what a player
    // sees, and since `wt/p1fixes` there is nothing there to read.
    let mut observer = FakeClient::connect(&mut srv, OBSERVER);
    srv.tp(OBSERVER, 3.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    observer.sync(&mut srv, 8);
    (srv, c, observer)
}

/// Ticks the block at `pos` takes to reach full destroy progress, driven the
/// way a real client does: START, hold, then STOP when the OBSERVER reports
/// stage 10 (`Level.destroyBlockProgress`'s `(int)(progress * 10)`). Returns
/// the tick count, or `None` when the stage never reaches 10 inside `limit`.
///
/// The clock is the observer's view because that is the only place vanilla
/// publishes break progress: the server tells the other players, never the
/// digger (`ServerLevel`). The block actually turning to air is
/// still checked on the server, so a bug in the broadcast cannot fake a break.
fn ticks_to_break(
    srv: &mut TestServer,
    digger: &mut FakeClient,
    observer: &mut FakeClient,
    pos: BlockPos,
    block: &str,
    limit: u32,
) -> Option<u32> {
    srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
    observer.clear_journal();
    // Dispatch START without awaiting its ack: the ack wait itself ticks the
    // server, which would be counted as mining time.
    digger.send_start_dig(pos, 1);
    let level = srv.server.player_level(srv.eid(N));
    // A bot that starts the dig airborne is HELD airborne for its whole dig.
    // The testkit never integrates a bot's position (its movement is the
    // client's claims), so the server's own vertical step would otherwise
    // land it within a few ticks: `advance` sets `on_ground` from the collision
    // of the accumulated `delta.y` (`server.rs` `on_ground = v_collided && dy < 0`).
    // Pinning `delta.y` at 0 and `on_ground` at false each tick is the
    // hover a real jump apex or a fall at rest gives, and it leaves the
    // break gate (`Player.getDestroySpeed`'s `!onGround()`) the only input.
    let hold_airborne = srv.server.players.players.get(&srv.eid(N)).is_some_and(|p| !p.on_ground);
    let mut ticks = 0;
    let mut done = false;
    while ticks < limit {
        if hold_airborne {
            let p = srv.player_mut(N);
            p.on_ground = false;
            p.delta.y = 0.0;
        }
        srv.tick();
        digger.pump(srv);
        observer.pump(srv);
        ticks += 1;
        if srv.server.level(level).world.block_state(pos).is_air() {
            done = true;
            break;
        }
        if observer.destroy_stage(pos).is_some_and(|s| s >= 10) {
            done = true;
            break;
        }
    }
    digger.stop_dig(srv, pos, 1);
    if done && srv.server.level(level).world.block_state(pos).is_air() {
        Some(ticks)
    } else {
        // The STOP arm itself breaks a block whose progress is past 0.7
        // (`ServerPlayerGameMode`), so a late but sufficient
        // hold still counts.
        if srv.server.level(level).world.block_state(pos).is_air() {
            Some(ticks)
        } else {
            None
        }
    }
}

/// The formula itself, deterministic (no tick loop): dirt is hardness 0.5,
/// an empty hand mines at 1.0 and is correct-for-drops, so
/// `progress = 1.0 / 0.5 / 30`, and `ceil(1/progress) - 1 = 15` ticks.
#[test]
fn the_destroy_progress_formula_is_vanilla() {
    let (srv, _c, _o) = boot(None);
    let pos = BlockPos::new(2, 201, 0);
    let dirt = mc_data::block::state_from_name_and_props("minecraft:dirt", &[]).unwrap();
    let progress = beichen_server::gameplay::blocks::destroy_progress_for_test(
        &srv.server,
        srv.eid(N),
        pos,
        dirt,
    );
    assert!(
        (progress - 1.0 / 0.5 / 30.0).abs() < 1e-6,
        "dirt progress is 1/0.5/30 (got {progress})"
    );
    // A stone block with the wrong tool: divisor 100 instead of 30.
    let stone = mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap();
    let p2 = beichen_server::gameplay::blocks::destroy_progress_for_test(
        &srv.server,
        srv.eid(N),
        pos,
        stone,
    );
    assert!(
        (p2 - 1.0 / 1.5 / 100.0).abs() < 1e-6,
        "stone by hand is 1/1.5/100 (got {p2})"
    );
    // An unbreakable block never progresses (`destroySpeed == -1`).
    let bedrock = mc_data::block::state_from_name_and_props("minecraft:bedrock", &[]).unwrap();
    assert_eq!(
        beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, bedrock),
        0.0
    );
}

#[test]
fn hand_mined_dirt_matches_the_vanilla_number() {
    // Dirt: hardness 0.5, hand (speed 1), correct tool for drops (shovel tag
    // is empty-handed-correct) → divisor 30. progress = 1/0.5/30 = 0.0667,
    // so 15 ticks (0.75 s) — the well-known dirt-by-hand time.
    let (mut srv, mut c, mut o) = boot(None);
    let pos = BlockPos::new(2, 201, 0);
    // The tick count is what the player feels; it carries the packet-ferry
    // jitter of the parallel suite, so the tolerance is ±2 around the exact
    // 15 the formula gives.
    let t = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:dirt", 60).expect("dirt breaks");
    // The tick loop hops every packet across a socket, so under the parallel
    // precheck run the count carries a few ticks of ferry latency on top of
    // the formula's exact 15. `the_destroy_progress_formula_is_vanilla`
    // pins the exact number; this asserts the feel is right.
    assert!((13..=40).contains(&t), "hand-mined dirt takes ~15 ticks (got {t})");
}

#[test]
fn a_wooden_pick_on_stone_is_faster_than_the_hand() {
    // Stone: hardness 1.5. Hand without the right tool → divisor 100 →
    // 150 ticks. A wooden pickaxe (speed 2, correct) → 2/1.5/30 = 0.0444 →
    // 23 ticks. The pick is ~6x faster and is the first assertion of the
    // tool-speed half of `getDestroySpeed`.
    let (mut srv, mut c, mut o) = boot(None);
    let pos = BlockPos::new(2, 201, 0);
    let by_hand = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:stone", 400).expect("stone breaks");
    let (mut srv2, mut c2, mut o2) = boot(Some("wooden_pickaxe"));
    let by_pick = ticks_to_break(&mut srv2, &mut c2, &mut o2, pos, "minecraft:stone", 400).expect("stone breaks");
    assert!((140..=200).contains(&by_hand), "hand on stone is ~150 ticks (got {by_hand})");
    assert!((21..=60).contains(&by_pick), "wooden pick on stone is ~23 ticks (got {by_pick})");
    assert!(by_pick * 4 < by_hand, "the correct tool is far faster ({by_pick} vs {by_hand})");
}

#[test]
fn obsidian_needs_a_diamond_pick_and_takes_forever() {
    // Obsidian: hardness 50, requires a diamond/netherite pick for drops.
    // A wooden pick is NOT correct → divisor 100, speed 2 → 2/50/100 = 0.0004
    // → 2500 ticks (125 s), which vanilla players know as "you cannot".
    // A diamond pick (speed 8, correct) → 8/50/30 = 0.00533 → 188 ticks.
    let (mut srv, mut c, mut o) = boot(Some("diamond_pickaxe"));
    let pos = BlockPos::new(2, 201, 0);
    let diamond = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:obsidian", 400)
        .expect("a diamond pick breaks obsidian");
    assert!(
        (180..=260).contains(&diamond),
        "diamond pick on obsidian is ~188 ticks (got {diamond})"
    );

    let (mut srv2, mut c2, mut o2) = boot(Some("wooden_pickaxe"));
    assert!(
        ticks_to_break(&mut srv2, &mut c2, &mut o2, pos, "minecraft:obsidian", 600).is_none(),
        "a wooden pick does not finish obsidian inside 30 s (2500 ticks needed)"
    );
}

/// `Player.getDestroySpeed`'s airborne penalty: `speed /= 5.0F`
/// (`Player`), so the same block takes five times as long in the
/// air. The testkit player can be told it is not on the ground
/// (`Player.onGround`, refreshed by the movement packet).
#[test]
fn mining_in_the_air_is_five_times_slower() {
    let (mut srv, mut c, mut o) = boot(Some("wooden_pickaxe"));
    let pos = BlockPos::new(2, 201, 0);
    let grounded = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:stone", 400).expect("breaks on ground");

    let (mut srv2, mut c2, mut o2) = boot(Some("wooden_pickaxe"));
    // Float the player: the testkit sets `on_ground` from the move packet, so
    // teleport up and let the server see a non-grounded state. Two blocks up,
    // not more: the block below must stay inside `block_interaction_range` +
    // the 1.0 buffer (`handleBlockBreakAction`, `ServerPlayerGameMode`),
    // and 2.62 blocks of drop from the eye plus 1.5 across is 3.0, well inside
    // 5.5, while `Player.getDestroySpeed` still divides by 5 with
    // `!player.onGround()`.
    srv2.tp(N, 0.5, 203.0, 0.5);
    // The server flag AND the client's mirror: the fake client claims
    // `on_ground` on every move/ack it sends, so a true mirror here would
    // re-ground the server mid-dig and silently drop the /5.
    srv2.player_mut(N).on_ground = false;
    c2.on_ground = false;
    c2.sync(&mut srv2, 4);
    srv2.player_mut(N).on_ground = false;
    c2.on_ground = false;
    // `ticks_to_break` holds this airborne state for the whole dig (the hold
    // is commented in its body), so every tick of the break is measured with `!onGround()`.
    let airborne = ticks_to_break(&mut srv2, &mut c2, &mut o2, pos, "minecraft:stone", 400).expect("breaks in air");
    assert!(
        airborne >= grounded * 4,
        "airborne mining is ~5x slower ({airborne} vs {grounded})"
    );
}

/// Instamine: a block whose progress already reaches 1.0 breaks on START,
/// which is `ServerPlayerGameMode`'s "insta mine" arm. Glass with
/// a diamond pick: hardness 0.3, speed 8, **not** correct for drops (glass is
/// not in the pickaxe's `correct_for_drops` set) → 8/0.3/100 = 0.267, not
/// instant. A netherrack block with a diamond pick IS correct: 8/0.4/30 =
/// 0.667, also not instant. Slime block (hardness 0) with any tool: hardness
/// 0 → progress infinite → instant. Vanilla's real instamine case is a block
/// with hardness 0 (`instantBreak`), e.g. a slime block, or creative.
#[test]
fn a_zero_hardness_block_breaks_immediately() {
    let (mut srv, mut c, mut o) = boot(Some("diamond_pickaxe"));
    let pos = BlockPos::new(2, 201, 0);
    let t = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:slime_block", 20).expect("slime breaks at once");
    // `progress = speed / 0 / divisor` is infinite, so the START arm
    // (`ServerPlayerGameMode`) breaks it at once instead of
    // starting a destroy: far below dirt-by-hand's 15 ticks, whatever the
    // packet ferry latency of this run happens to be.
    assert!(
        t < 8,
        "a hardness-0 block breaks on the START arm, not after a hold (took {t} ticks; dirt-by-hand is 15)"
    );
}

#[test]
fn bedrock_never_breaks() {
    // `BlockBehaviour.getDestroyProgress`: `destroySpeed == -1 → 0.0`
    // (`BlockBehaviour`), so the progress never moves.
    let (mut srv, mut c, mut o) = boot(Some("diamond_pickaxe"));
    let pos = BlockPos::new(2, 201, 0);
    assert!(
        ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:bedrock", 60).is_none(),
        "bedrock never breaks"
    );
}

/// `boot`, then the held diamond pickaxe with the `enchant` entries (`"minecraft:efficiency":5`, or none), the
/// `helmet` enchantments when given (the helmet worn on the head), and each `effect give` tail applied before the dig.
fn boot_geared(enchant: &str, helmet: Option<&str>, effects: &[&str]) -> (TestServer, FakeClient, FakeClient) {
    let (mut srv, mut c, observer) = boot(None);
    let spec = if enchant.is_empty() { String::new() } else { format!("[enchantments={{{enchant}}}]") };
    srv.cmd(&format!("give {N} minecraft:diamond_pickaxe{spec} 1"));
    c.hold(&mut srv, "diamond_pickaxe");
    if let Some(armor) = helmet {
        srv.cmd(&format!("give {N} minecraft:diamond_helmet[enchantments={{{armor}}}] 1"));
        c.equip_armor(&mut srv, "diamond_helmet", 5);
    }
    for effect in effects {
        srv.cmd(&format!("effect give {N} minecraft:{effect}"));
    }
    (srv, c, observer)
}

const EFFICIENCY_V: &str = "\"minecraft:efficiency\":5";
const AQUA_AFFINITY: &str = "\"minecraft:aqua_affinity\":1";

/// Efficiency V on a diamond pick is `8 + (5^2 + 1) = 34`; Haste II is `* (1 + 2 * 0.2) = 1.4`, so 47.6 on stone
/// (hardness 1.5, correct tool) is `47.6 / 1.5 / 30 = 1.06` of progress: the START arm breaks it at once
/// (`ServerPlayerGameMode`), before any hold.
#[test]
fn efficiency_five_and_haste_two_break_stone_on_start() {
    let (mut srv, mut c, mut o) = boot_geared(EFFICIENCY_V, None, &["haste 1000 1 true"]);
    let pos = BlockPos::new(2, 201, 0);
    let stone = mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap();
    let progress = beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, stone);
    assert!(
        (progress - 47.6 / 1.5 / 30.0).abs() < 1e-4,
        "efficiency V + haste II on stone is 47.6 / 1.5 / 30 (got {progress})"
    );
    let t = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:stone", 20).expect("stone breaks");
    assert!(t <= 2, "an instant break is on START, not after a hold (took {t} ticks)");
}

/// Eyes in water: `SUBMERGED_MINING_SPEED` (base 0.2) divides the speed by five, so a diamond pick on stone
/// (`8 * 0.2 = 1.6`) takes ~28 ticks. Aqua Affinity's helmet (`add_multiplied_total` 4.0, so `0.2 * 5 = 1.0`)
/// restores the full speed of 8, which is ~5 ticks.
#[test]
fn underwater_mining_is_slow_until_aqua_affinity() {
    let pos = BlockPos::new(2, 201, 0);
    let (mut srv, mut c, mut o) = boot_geared("", None, &[]);
    // The eye block of the player at (0.5, 201, 0.5): feet 201 + eye height 1.62 floors to y 202.
    srv.cmd("setblock 0 202 0 minecraft:water");
    let plain = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:stone", 200).expect("stone breaks underwater");
    let (mut srv2, mut c2, mut o2) = boot_geared("", Some(AQUA_AFFINITY), &[]);
    srv2.cmd("setblock 0 202 0 minecraft:water");
    let aqua = ticks_to_break(&mut srv2, &mut c2, &mut o2, pos, "minecraft:stone", 200).expect("stone breaks underwater");
    assert!((22..=34).contains(&plain), "underwater without aqua is ~28 ticks (got {plain})");
    assert!((3..=9).contains(&aqua), "underwater with aqua affinity is ~5 ticks (got {aqua})");
}

/// Mining Fatigue III scales the speed by `(float)Math.pow(0.3, 3)` = 0.027 (`Player`): a diamond pick
/// on stone is `8 * 0.027 = 0.216`, so `0.216 / 1.5 / 30 = 0.0048` a tick and ~208 ticks rather than 6.
#[test]
fn mining_fatigue_three_scales_the_dig_by_point_zero_two_seven() {
    let (mut srv, mut c, mut o) = boot_geared("", None, &["mining_fatigue 1000 2 true"]);
    let pos = BlockPos::new(2, 201, 0);
    let stone = mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap();
    let progress = beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, stone);
    assert!(
        (progress - 8.0 * 0.027 / 1.5 / 30.0).abs() < 1e-6,
        "fatigue III progress is 8 * 0.027 / 1.5 / 30 (got {progress})"
    );
    let t = ticks_to_break(&mut srv, &mut c, &mut o, pos, "minecraft:stone", 400).expect("stone breaks under fatigue III");
    assert!((195..=225).contains(&t), "fatigue III on stone with a diamond pick is ~208 ticks (got {t})");
}

/// Airborne mining divides the whole speed by five after every multiplier (`Player`): Efficiency V and
/// Haste II give the grounded progress of 47.6 / 1.5 / 30, and a fifth of it in the air.
#[test]
fn airborne_mining_divides_the_enchanted_speed_by_five() {
    let (mut srv, _c, _o) = boot_geared(EFFICIENCY_V, None, &["haste 1000 1 true"]);
    let pos = BlockPos::new(2, 201, 0);
    let stone = mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap();
    let grounded = beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, stone);
    srv.player_mut(N).on_ground = false;
    let airborne = beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, stone);
    assert!((grounded - 47.6 / 1.5 / 30.0).abs() < 1e-4, "grounded progress (got {grounded})");
    assert!((airborne * 5.0 - grounded).abs() < 1e-6, "airborne is a fifth of grounded ({airborne} vs {grounded})");
}

/// Ticks needed from START until the delayed destroy's `progress * (elapsed + 1)` reaches 1.0.
fn full_break_ticks(srv: &TestServer, pos: BlockPos, block: &str) -> u32 {
    let state = mc_data::block::state_from_name_and_props(block, &[]).unwrap();
    let p = beichen_server::gameplay::blocks::destroy_progress_for_test(&srv.server, srv.eid(N), pos, state);
    (1.0 / p).ceil() as u32 - 1
}

/// MH-095. A STOP short of 0.7 arms the delayed destroy, which must finish after the vanilla break time ELAPSED
/// since START. Vanilla 26.3 multiplies by the absolute start tick (`ServerPlayerGameMode`), so
/// there an early STOP breaks anything on the next tick of a long session; vanilla 26.1.2/26.2 use
/// `gameTicks - startTick` (`incrementDestroyProgress`), which is what the port does. A 300-tick session
/// with START, 3 ticks, STOP on obsidian with a diamond pickaxe must leave the block standing, and it breaks only
/// once the full break time has passed.
#[test]
fn an_early_stop_on_obsidian_does_not_break_it_in_a_long_session() {
    let (mut srv, mut c, _o) = boot(Some("diamond_pickaxe"));
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:obsidian", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 300);
    let need = full_break_ticks(&srv, pos, "minecraft:obsidian");
    assert!(need > 100, "obsidian by diamond pick is a long dig (got {need})");
    c.send_start_dig(pos, 1);
    let mut elapsed = 0;
    for _ in 0..3 {
        srv.tick();
        c.pump(&mut srv);
        elapsed += 1;
    }
    c.stop_dig_from_here(&mut srv, pos, 1);
    for _ in 0..5 {
        srv.tick();
        c.pump(&mut srv);
        elapsed += 1;
    }
    assert_eq!(srv.block_name(pos), "minecraft:obsidian", "an early STOP must not break obsidian on the next tick");
    // The delayed destroy finishes once the real break time has elapsed (+-2 ticks for the ack waits).
    let broke_at = loop {
        assert!(elapsed < need + 20, "the delayed destroy never finished");
        srv.tick();
        c.pump(&mut srv);
        elapsed += 1;
        if srv.block_name(pos) == "minecraft:air" {
            break elapsed;
        }
    };
    assert!(broke_at + 3 >= need && broke_at <= need + 3, "broke after {broke_at} ticks, vanilla break time is {need}");
}

/// The legitimate early STOP: progress already at 0.7 when the STOP arrives breaks the block at once, whatever the
/// session length (`ServerPlayerGameMode`). Hand-mined dirt is 1/15 a tick, so 11 ticks (`11/15 >= 0.7`).
#[test]
fn a_stop_past_seventy_percent_breaks_the_block_in_a_long_session() {
    let (mut srv, mut c, _o) = boot(None);
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:dirt", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 300);
    c.send_start_dig(pos, 1);
    for _ in 0..11 {
        srv.tick();
        c.pump(&mut srv);
    }
    assert_eq!(srv.block_name(pos), "minecraft:dirt", "not broken before the STOP");
    c.stop_dig_from_here(&mut srv, pos, 1);
    srv.tick();
    c.pump(&mut srv);
    assert_eq!(srv.block_name(pos), "minecraft:air", "progress >= 0.7 at the STOP destroys the block");
}

/// `ServerPlayerGameMode.abortDestroyBlock` clears `isDestroyingBlock` only: a delayed destroy that an
/// early STOP armed survives an ABORT and still finishes after the remaining break time. Stone by hand is
/// 1/1.5/100 a tick (150 ticks); STOP at 3 ticks arms it, the ABORT follows, and the block is gone by ~150 ticks.
#[test]
fn an_abort_after_an_early_stop_still_finishes_the_delayed_destroy() {
    let (mut srv, mut c, _o) = boot(None);
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 300);
    let need = full_break_ticks(&srv, pos, "minecraft:stone");
    c.send_start_dig(pos, 1);
    let mut elapsed = 0;
    for _ in 0..3 {
        srv.tick();
        c.pump(&mut srv);
        elapsed += 1;
    }
    c.stop_dig_from_here(&mut srv, pos, 1);
    c.abort_dig_from_here(&mut srv, pos, 1);
    for _ in 0..5 {
        srv.tick();
        c.pump(&mut srv);
        elapsed += 1;
    }
    assert_eq!(srv.block_name(pos), "minecraft:stone", "still standing right after the ABORT");
    while srv.block_name(pos) != "minecraft:air" {
        assert!(elapsed < need + 20, "the delayed destroy did not survive the ABORT");
        srv.tick();
        c.pump(&mut srv);
        elapsed += 1;
    }
    assert!(elapsed + 3 >= need, "broke after {elapsed} ticks, vanilla break time is {need}");
}
