//! A player's own block break plays the break effect ONCE: the breaker's client
//! predicts it locally, so the server must not send the breaker the 2001 break
//! level event (or a break `sound`); a nearby player still gets exactly one 2001.
//!
//! Vanilla: `ServerPlayerGameMode.destroyBlock` (`ServerPlayerGameMode`)
//! calls `block.playerWillDestroy` → `spawnDestroyByEntityParticles(level,
//! player, pos, state)` (`Block`) → `level.levelEvent(player,
//! 2001, pos, id)`, and `ServerLevel.levelEvent` → `PlayerList.broadcast(source,
//! …)` leaves the source player out. `Level.destroyBlock` (`Level`)
//! is the path that emits 2001 for everyone, but the player's break does not go
//! through it. Our `destroy_block_with_drop_exp` emitted 2001 to every player,
//! the breaker included, so the break sounded twice at once.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const BREAKER: &str = "BreakOnce";
const WATCHER: &str = "BreakWatch";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, BREAKER);
    srv.tp(BREAKER, 0.5, 201.0, 0.5);
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(BREAKER, "iron_pickaxe", 1);
    c.hold(&mut srv, "iron_pickaxe");
    let mut o = FakeClient::connect(&mut srv, WATCHER);
    srv.tp(WATCHER, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    o.sync(&mut srv, 8);
    (srv, c, o)
}

fn sound_name(s: &wp::Sound) -> String {
    match &s.sound {
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1).unwrap_or("<unknown>").to_string()
        }
        mc_protocol::item::SoundEvent::Direct { name, .. } => name.to_string(),
    }
}

/// The break level events (2001) at `pos`, as the client received them.
fn break_events(c: &FakeClient, pos: BlockPos) -> usize {
    c.all::<wp::LevelEvent>()
        .iter()
        .filter(|e| e.event_type == 2001 && e.pos == pos)
        .count()
}

/// The break `sound` packets (`block.*.break`) the client received.
fn break_sounds(c: &FakeClient) -> Vec<String> {
    c.all::<wp::Sound>()
        .iter()
        .map(sound_name)
        .filter(|n| n.ends_with(".break"))
        .collect()
}

#[test]
fn a_player_break_is_not_played_back_to_the_breaker() {
    let (mut srv, mut c, mut o) = boot();
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    c.clear_journal();
    o.clear_journal();

    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    assert_eq!(
        srv.server.overworld().world.block_state(pos).is_air(),
        true,
        "the stone must be broken for the test to mean anything",
    );

    assert_eq!(
        break_events(&c, pos),
        0,
        "the breaker predicts its own break: no 2001 may come back to it",
    );
    assert!(
        break_sounds(&c).is_empty(),
        "the breaker must get no break sound, got {:?}",
        break_sounds(&c),
    );
    assert_eq!(
        break_events(&o, pos),
        1,
        "the nearby player hears the break exactly once",
    );
}

#[test]
fn creative_weapons_do_not_break_blocks() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, BREAKER);
    srv.tp(BREAKER, 0.5, 201.0, 0.5);
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 6);

    let denied = [
        ("diamond_sword", BlockPos::new(2, 201, -1)),
        ("wooden_sword", BlockPos::new(2, 201, 0)),
        ("trident", BlockPos::new(2, 201, 1)),
        ("mace", BlockPos::new(0, 201, 2)),
    ];
    for (item, pos) in denied {
        srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
        srv.give(BREAKER, item, 1);
        c.hold(&mut srv, item);
        c.sync(&mut srv, 2);
        c.dig(&mut srv, pos, 1);
        c.sync(&mut srv, 2);
        let state = srv.server.overworld().world.block_state(pos);
        assert_eq!(
            state.block().name(),
            "minecraft:stone",
            "creative player holding {item} must not break stone at {pos:?}"
        );
    }

    let allowed = [
        ("diamond_pickaxe", BlockPos::new(-2, 201, 0)),
        ("birch_planks", BlockPos::new(-2, 201, 1)),
    ];
    for (item, pos) in allowed {
        srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
        srv.give(BREAKER, item, 1);
        c.hold(&mut srv, item);
        c.sync(&mut srv, 2);
        c.dig(&mut srv, pos, 1);
        c.sync(&mut srv, 2);
        assert!(
            srv.server.overworld().world.block_state(pos).is_air(),
            "creative player holding {item} must still break stone at {pos:?}"
        );
    }
}

/// Under Paper knobs with `allow_permanent_block_break_exploits = false`,
/// Survival breaks and TNT explosions keep all permanent blocks intact;
/// non-OP Creative can still break `barrier` and `bedrock` while operator
/// (game-master) blocks stay protected; OP Creative (`op_level >= 2`) breaks
/// all operator blocks as well.
#[test]
fn creative_player_breaks_permanent_blocks_under_paper_guard_while_survival_and_tnt_cannot() {
    let mut srv = TestServer::with_profile("paper").expect("boot paper");
    srv.setup_platform();
    srv.server.core.knobs.paper_global.allow_permanent_block_break_exploits = false;
    let mut c = FakeClient::connect(&mut srv, BREAKER);
    srv.tp(BREAKER, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    let non_op_permanent = [
        (BlockPos::new(2, 201, 0), "minecraft:barrier"),
        (BlockPos::new(2, 201, 1), "minecraft:bedrock"),
    ];
    let op_blocks = [
        (BlockPos::new(2, 201, -1), "minecraft:command_block"),
        (BlockPos::new(3, 201, 0), "minecraft:repeating_command_block"),
        (BlockPos::new(3, 201, 1), "minecraft:chain_command_block"),
        (BlockPos::new(3, 201, -1), "minecraft:structure_block"),
        (BlockPos::new(2, 202, 0), "minecraft:jigsaw"),
    ];
    let all_blocks: Vec<_> = non_op_permanent.into_iter().chain(op_blocks).collect();
    for &(pos, name) in &all_blocks {
        let st = mc_data::block::Block::from_name(name).expect(name).default_state();
        srv.server.overworld_mut().world.set_block(pos, st);
    }

    // Survival player cannot break any of the 7 blocks.
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(BREAKER).op_level = 0;
    c.sync(&mut srv, 2);
    for &(pos, name) in &all_blocks {
        c.dig(&mut srv, pos, 1);
        assert_eq!(
            srv.server.overworld().world.block_state(pos).block().name(),
            name,
            "survival must not break {name}"
        );
    }

    // Explosions cannot break any of the 7 blocks.
    beichen_server::gameplay::entities::explode_at(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        mc_data::math::Vec3::new(2.5, 201.5, 0.5),
        4.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Destroy,
    );
    for &(pos, name) in &all_blocks {
        assert_eq!(
            srv.server.overworld().world.block_state(pos).block().name(),
            name,
            "explosion must not break {name}"
        );
    }

    // Non-OP Creative CAN break barrier/bedrock, but MUST keep all 5 operator blocks.
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.player_mut(BREAKER).op_level = 0;
    c.sync(&mut srv, 2);
    for (pos, name) in non_op_permanent {
        c.start_dig(&mut srv, pos, 1);
        assert!(
            srv.server.overworld().world.block_state(pos).is_air(),
            "non-OP creative player must break {name} under allow_permanent_block_break_exploits = false"
        );
    }
    for (pos, name) in op_blocks {
        c.start_dig(&mut srv, pos, 1);
        assert_eq!(
            srv.server.overworld().world.block_state(pos).block().name(),
            name,
            "non-OP creative player must not break operator block {name}"
        );
    }

    // OP Creative (op_level >= 2) CAN break all 5 operator blocks.
    srv.player_mut(BREAKER).op_level = 2;
    c.sync(&mut srv, 2);
    for (pos, name) in op_blocks {
        c.start_dig(&mut srv, pos, 1);
        assert!(
            srv.server.overworld().world.block_state(pos).is_air(),
            "OP creative player must break operator block {name}"
        );
    }
}
