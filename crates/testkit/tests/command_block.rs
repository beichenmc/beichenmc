//! `CommandBlockEntity` + `BaseCommandBlock`: execution, the auto (repeating)
//! path, chain walk, conditional gate, `trackOutput`/LastOutput,
//! `SuccessCount`, and `/gamerule command_blocks_work`.
//!
//! Redstone is out of scope in the port (there is no redstone power yet), so
//! these tests drive the AUTO path: a `repeating_command_block` with
//! `auto = 1` re-schedules its own tick every tick (`CommandBlock`).
//!
//! Vanilla anchors: `CommandBlock.tick` (`CommandBlock`),
//! `CommandBlock.execute`/`executeChain`,
//! `BaseCommandBlock.performCommand` (`BaseCommandBlock`),
//! `CommandBlockEntity.markConditionMet`, and
//! `GameRules.COMMAND_BLOCKS_WORK` (`GameRules`, default true) read by
//! `ServerLevel.isCommandBlockEnabled`.

use beichen_server::gameplay::command_block;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "CmdBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// A repeating command block at `pos` holding `command`, with `auto` set so it
/// ticks itself (the repeating block ships `automatic = true`,
/// `CommandBlock`).
fn place_auto(srv: &mut TestServer, pos: BlockPos, command: &str) {
    let p = format!("{} {} {}", pos.x, pos.y, pos.z);
    srv.cmd(&format!("setblock {p} minecraft:repeating_command_block[facing=north,conditional=false]"));
    let (lvl, world) = (LevelId::OVERWORLD, &mut srv.server.level_mut(LevelId::OVERWORLD).world);
    world.ensure_command_block(pos);
    if let Some(cb) = world.command_block_mut(pos) {
        cb.set_command(command.to_string());
    }
    let _ = lvl;
    // `setAutomatic(true)` on the false→true edge schedules the first tick
    // (`CommandBlockEntity`); that is how an auto block starts
    // without a redstone edge.
    command_block::set_auto(&mut srv.server, LevelId::OVERWORLD, pos, true);
}

fn last_output(srv: &TestServer, pos: BlockPos) -> Option<String> {
    srv.server
        .overworld()
        .world
        .command_block(pos)
        .and_then(|c| c.last_output.clone())
}

fn success(srv: &TestServer, pos: BlockPos) -> Option<i32> {
    srv.server.overworld().world.command_block(pos).map(|c| c.success_count)
}

#[test]
fn a_repeating_command_block_runs_its_command_every_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let pos = BlockPos::new(4, 201, 0);
    place_auto(&mut srv, pos, "time set 1000");
    srv.tick_n(3);
    assert_eq!(success(&srv, pos), Some(1), "a successful command counts one success");
    assert!(last_output(&srv, pos).is_some(), "trackOutput keeps the last line");

    // It keeps running: the auto path re-schedules itself each tick
    // (`CommandBlock`), so `lastExecution` advances with the
    // game time and the command runs again on a later tick.
    let first = srv.server.overworld().world.command_block(pos).unwrap().last_execution;
    srv.tick_n(3);
    let second = srv.server.overworld().world.command_block(pos).unwrap().last_execution;
    assert!(second > first, "the repeating block re-executes on later ticks");
}

/// `BaseCommandBlock.performCommand`: a second call in the same
/// game tick is deduped by `lastExecution` and returns false.
#[test]
fn perform_command_dedupes_within_one_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let pos = BlockPos::new(4, 201, 0);
    place_auto(&mut srv, pos, "time set 1000");
    assert!(command_block::perform_command(&mut srv.server, LevelId::OVERWORLD, pos), "first call runs");
    assert!(
        !command_block::perform_command(&mut srv.server, LevelId::OVERWORLD, pos),
        "the same game time is deduped"
    );
}

/// `/gamerule command_blocks_work false` silences the block
/// (`ServerLevel.isCommandBlockEnabled` → `getGameRules().get(COMMAND_BLOCKS_WORK)`,
/// `ServerLevel`); `successCount` stays 0.
#[test]
fn the_gamerule_disables_execution_and_the_default_is_on() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let pos = BlockPos::new(4, 201, 0);
    place_auto(&mut srv, pos, "time set 1000");
    assert!(command_block::command_blocks_work(&srv.server), "the vanilla default is true");
    srv.cmd("gamerule command_blocks_work false");
    assert!(!command_block::command_blocks_work(&srv.server), "the rule reads back false");
    srv.tick_n(3);
    assert_eq!(success(&srv, pos), Some(0), "a disabled block counts no success");
    // A disabled block also drops its stored output (`lastOutput = null`
    // before the gate, `BaseCommandBlock`).
    assert_eq!(last_output(&srv, pos), None);
}

/// `CommandBlock.executeChain`: the block runs the chain blocks
/// facing away from it, in order, and stops at a non-chain block.
#[test]
fn a_chain_runs_the_chain_blocks_after_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    // North is -z: the chain is laid at z = -1 and z = -2, all facing north.
    let head = BlockPos::new(4, 201, 0);
    let link1 = BlockPos::new(4, 201, -1);
    let link2 = BlockPos::new(4, 201, -2);
    let stop = BlockPos::new(4, 201, -3);
    place_auto(&mut srv, head, "time set 1000");
    for (p, cmd) in [(link1, "time set 2000"), (link2, "time set 3000")] {
        srv.cmd(&format!(
            "setblock {} {} {} minecraft:chain_command_block[facing=north,conditional=false]",
            p.x, p.y, p.z
        ));
        let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
        world.ensure_command_block(p);
        if let Some(cb) = world.command_block_mut(p) {
            cb.set_command(cmd.to_string());
        }
        command_block::set_auto(&mut srv.server, LevelId::OVERWORLD, p, true);
    }
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", stop.x, stop.y, stop.z));
    srv.tick_n(2);
    assert_eq!(success(&srv, head), Some(1), "the head ran");
    assert_eq!(success(&srv, link1), Some(1), "the first chain link ran");
    assert_eq!(success(&srv, link2), Some(1), "the second chain link ran");
    assert!(!command_block::is_command_block(&srv.server, LevelId::OVERWORLD, stop), "the chain stops at stone");
}

/// `CommandBlockEntity.markConditionMet`: a conditional block
/// runs only when the block behind it (`facing.opposite`) succeeded.
#[test]
fn a_conditional_block_runs_only_when_the_block_behind_it_succeeded() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let behind = BlockPos::new(4, 201, 0);
    let cond = BlockPos::new(4, 201, -1);
    place_auto(&mut srv, behind, "time set 1000");
    srv.cmd("setblock 4 201 -1 minecraft:repeating_command_block[facing=north,conditional=true]");
    let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
    world.ensure_command_block(cond);
    if let Some(cb) = world.command_block_mut(cond) {
        cb.set_command("time set 2000".to_string());
    }
    command_block::set_auto(&mut srv.server, LevelId::OVERWORLD, cond, true);
    // Let the first block succeed.
    srv.tick_n(2);
    command_block::mark_condition_met(&mut srv.server, LevelId::OVERWORLD, cond);
    assert!(
        srv.server.overworld().world.command_block(cond).unwrap().condition_met,
        "the successful neighbour satisfies the condition"
    );

    // Now make the neighbour fail: an empty command zeroes its successCount,
    // so the conditional block must not run.
    if let Some(cb) = srv.server.level_mut(LevelId::OVERWORLD).world.command_block_mut(behind) {
        cb.set_command(String::new());
    }
    command_block::perform_command(&mut srv.server, LevelId::OVERWORLD, behind);
    assert_eq!(success(&srv, behind), Some(0), "the empty command counts no success");
    assert!(
        !command_block::mark_condition_met(&mut srv.server, LevelId::OVERWORLD, cond),
        "a failed neighbour leaves the condition unmet"
    );
}

/// `BaseCommandBlock`: the `Searge` easter egg and `trackOutput`
/// off dropping the stored output.
#[test]
fn searge_and_track_output_follow_the_vanilla_rules() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let pos = BlockPos::new(4, 201, 0);
    place_auto(&mut srv, pos, "Searge");
    srv.tick_n(2);
    assert_eq!(last_output(&srv, pos).as_deref(), Some("#itzlipofutzli"), "the easter egg line");
    assert_eq!(success(&srv, pos), Some(1), "Searge counts one success");

    // TrackOutput off: the saved BE drops LastOutput
    // (`BaseCommandBlock.save`).
    {
        let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
        let cb = world.command_block_mut(pos).unwrap();
        cb.track_output = false;
        cb.last_output = Some("stale".into());
        let saved = cb.to_nbt();
        assert!(saved.get_str("LastOutput").is_none(), "an untracked block stores no LastOutput");
    }
}

/// The set-command packet is OP-gated: a non-op changes nothing and is told
/// `advMode.notAllowed` (`ServerGamePacketListenerImpl`).
#[test]
fn the_set_command_packet_is_op_gated() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let pos = BlockPos::new(4, 201, 0);
    srv.cmd("setblock 4 201 0 minecraft:repeating_command_block[facing=north,conditional=false]");
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).unwrap().op_level = 0;
    let pkt = mc_protocol::packets::play_serverbound::SetCommandBlock {
        pos,
        command: "time set 1".into(),
        mode: 1,
        track_output: true,
        conditional: false,
        automatic: true,
    };
    command_block::handle_set_command(&mut srv.server, eid, &pkt);
    assert_eq!(success(&srv, pos), Some(0), "a non-op cannot set the command");
    assert_eq!(
        srv.server.overworld().world.command_block(pos).map(|c| c.command.clone()).as_deref(),
        Some(""),
        "the command stays empty"
    );

    // An op sets it.
    srv.server.players.players.get_mut(&eid).unwrap().op_level = 2;
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    command_block::handle_set_command(&mut srv.server, eid, &pkt);
    assert_eq!(
        srv.server.overworld().world.command_block(pos).map(|c| c.command.clone()).as_deref(),
        Some("time set 1"),
        "an op sets the command"
    );
    assert!(
        srv.server.overworld().world.command_block(pos).unwrap().auto,
        "the automatic flag lands"
    );
}

/// The set-command packet also needs creative: `Player.canUseGameMasterBlocks()` is
/// `abilities.instabuild` AND the gamemaster permission (`Player`), and
/// `handleSetCommandBlock` refuses the packet otherwise (`ServerGamePacketListenerImpl`).
/// An OP in survival is refused like a non-op; the same OP in creative sets the command.
#[test]
fn the_set_command_packet_needs_creative_as_well_as_op() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let pos = BlockPos::new(4, 201, 0);
    srv.cmd("setblock 4 201 0 minecraft:repeating_command_block[facing=north,conditional=false]");
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).unwrap().op_level = 2;
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let pkt = mc_protocol::packets::play_serverbound::SetCommandBlock {
        pos,
        command: "time set 1".into(),
        mode: 1,
        track_output: true,
        conditional: false,
        automatic: true,
    };
    command_block::handle_set_command(&mut srv.server, eid, &pkt);
    assert_eq!(
        srv.server.overworld().world.command_block(pos).map(|c| c.command.clone()).as_deref(),
        Some(""),
        "an OP in survival cannot set the command"
    );

    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    command_block::handle_set_command(&mut srv.server, eid, &pkt);
    assert_eq!(
        srv.server.overworld().world.command_block(pos).map(|c| c.command.clone()).as_deref(),
        Some("time set 1"),
        "an OP in creative sets the command"
    );
}
