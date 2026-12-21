//! Regression tests for the cross-server parity and security audit
//! fixes (Batches 1-3). Every test boots on an empty `vanilla` profile world so
//! the suite runs standalone without pre-baked region files.

use beichen_net::config::{OpEntry, OpsFile};
use beichen_player::entity::living::SLOT_SADDLE;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{mobs, passengers};
use beichen_server::level::LevelId;
use beichen_testkit::{repo_profiles_dir, FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponentPatch, ItemStack};
use mc_protocol::packets::play_clientbound_world as wp_world;
use mc_protocol::packets::play_serverbound as sp;
use mc_protocol::Encode;

struct RawBytes(&'static [u8]);
impl Encode for RawBytes {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.0);
    }
}

fn boot_empty() -> TestServer {
    TestServer::with_profile_empty_world("vanilla", repo_profiles_dir())
        .expect("boot empty vanilla server")
}

fn build_platform(srv: &mut TestServer, y: i32, radius: i32) {
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    for x in -radius..=radius {
        for z in -radius..=radius {
            srv.server
                .overworld_mut()
                .world
                .set_block(BlockPos::new(x, y, z), stone);
        }
    }
}

fn block_name(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn count_item_entities(srv: &TestServer, item_name: Option<&str>) -> i32 {
    srv.server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => {
                if item_name.is_none_or(|n| stack.item.name() == n) {
                    Some(stack.count)
                } else {
                    None
                }
            }
            _ => None,
        })
        .sum()
}

fn plain_stack(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).unwrap(),
        count,
        patch: DataComponentPatch::default(),
    }
}

#[test]
fn malformed_play_packet_disconnects_client() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "BadPkt");
    c.sync(&mut srv, 2);

    // Send a truncated serverbound SetCarriedItem payload (0 bytes instead of 2).
    c.send(sp::SetCarriedItem::ID, &RawBytes(&[]));
    srv.tick_n(5);

    assert!(
        !srv.server.players.players.values().any(|p| p.identity.name == "BadPkt"),
        "malformed play packet must disconnect the offending client"
    );
}

#[test]
fn max_players_disconnects_with_server_full_and_honors_op_bypass() {
    let mut srv = boot_empty();
    srv.server.core.config.max_players = 1;
    let mut c1 = FakeClient::connect(&mut srv, "FirstOne");
    c1.sync(&mut srv, 2);

    // Non-op second player is rejected with the vanilla translation key.
    let reason = FakeClient::connect_refused_at_join(&mut srv, "SecondGuest");
    assert!(
        reason.contains("multiplayer.disconnect.server_full"),
        "expected multiplayer.disconnect.server_full, got {reason:?}"
    );

    // Grant an op entry with bypasses_player_limit = true and verify bypass works.
    let admin_uuid = beichen_net::offline_uuid("AdminBypass");
    let ops_path = srv.server.overworld().world.dir.join("ops.toml");
    let ops = OpsFile {
        ops: vec![OpEntry {
            name: Some("AdminBypass".into()),
            uuid: Some(admin_uuid.to_string()),
            level: 4,
            bypasses_player_limit: true,
        }],
    };
    std::fs::write(&ops_path, ops.render().expect("render ops")).expect("write ops");
    srv.server.core.config.ops_file = ops_path;

    let mut admin = FakeClient::connect(&mut srv, "AdminBypass");
    admin.sync(&mut srv, 2);
    assert!(
        srv.server.players.players.values().any(|p| p.identity.name == "AdminBypass"),
        "op with bypasses_player_limit=true must bypass max_players"
    );
}

#[test]
fn difficulty_command_broadcasts_packet_and_hardcore_locks_hard() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "DiffWatch");
    c.sync(&mut srv, 2);
    c.clear_journal();

    srv.cmd("difficulty hard");
    c.sync(&mut srv, 2);
    let saw_hard = c.packets().iter().any(|(id, body)| {
        *id == wp_world::ChangeDifficulty::ID && !body.is_empty() && body[0] == 3
    });
    assert!(saw_hard, "/difficulty hard must broadcast ChangeDifficulty(3) to players");

    // Hardcore locks difficulty at Hard and refuses changes.
    srv.server.core.config.hardcore = true;
    srv.server.overworld_mut().world.level_dat.hardcore = true;
    let out = srv.cmd("difficulty easy");
    assert_eq!(
        srv.server.core.config.difficulty, "hard",
        "hardcore server must refuse /difficulty changes (reply: {out})"
    );
}

#[test]
fn solid_block_placement_blocked_by_mob_and_boat() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Builder");
    build_platform(&mut srv, 63, 8);
    srv.tp("Builder", 0.5, 64.0, -3.0);
    srv.cmd("gamemode survival Builder");
    srv.give("Builder", "stone", 16);
    c.hold(&mut srv, "stone");
    c.sync(&mut srv, 2);

    // Spawn a pig at (0.5, 64.0, 0.5) — occupying block (0, 64, 0).
    let _pig = mobs::summon_mob_raw(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:pig",
        Vec3::new(0.5, 64.0, 0.5),
    )
    .expect("spawn pig");
    srv.tick_n(1);

    c.place_from_here(&mut srv, BlockPos::new(0, 63, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        block_name(&srv, BlockPos::new(0, 64, 0)),
        "minecraft:air",
        "cannot place solid block inside a living mob"
    );

    // Spawn a boat at (2.5, 64.0, 0.5) — occupying block (2, 64, 0).
    srv.cmd("summon minecraft:oak_boat 2.5 64.0 0.5");
    srv.tick_n(1);
    c.place_from_here(&mut srv, BlockPos::new(2, 63, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        block_name(&srv, BlockPos::new(2, 64, 0)),
        "minecraft:air",
        "cannot place solid block inside a boat"
    );
}

#[test]
fn place_above_world_height_does_not_consume_item() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "SkyBuilder");
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 319, 0), stone);
    srv.tp("SkyBuilder", 0.5, 320.0, 0.5);
    srv.cmd("gamemode survival SkyBuilder");
    srv.give("SkyBuilder", "cobblestone", 5);
    c.hold(&mut srv, "cobblestone");
    c.sync(&mut srv, 2);

    let before = c.inv_count("cobblestone");
    // Attempt to place on top of y=319 (target y=320, above Overworld max Y 319).
    c.place_from_here(&mut srv, BlockPos::new(0, 319, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        c.inv_count("cobblestone"),
        before,
        "placing above world height limit must not consume survival items"
    );
}

#[test]
fn creative_upper_door_break_drops_no_items() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "DoorBreaker");
    build_platform(&mut srv, 63, 6);
    srv.tp("DoorBreaker", 0.5, 64.0, -2.0);
    srv.cmd("gamemode creative DoorBreaker");
    srv.give("DoorBreaker", "oak_door", 1);
    c.hold(&mut srv, "oak_door");
    c.sync(&mut srv, 2);

    c.place_from_here(&mut srv, BlockPos::new(0, 63, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(block_name(&srv, BlockPos::new(0, 64, 0)), "minecraft:oak_door");
    assert_eq!(block_name(&srv, BlockPos::new(0, 65, 0)), "minecraft:oak_door");

    // Break the upper half in Creative mode.
    c.start_dig_from_here(&mut srv, BlockPos::new(0, 65, 0), 2);
    c.sync(&mut srv, 3);
    assert_eq!(block_name(&srv, BlockPos::new(0, 64, 0)), "minecraft:air");
    assert_eq!(block_name(&srv, BlockPos::new(0, 65, 0)), "minecraft:air");
    assert_eq!(
        count_item_entities(&srv, Some("minecraft:oak_door")),
        0,
        "breaking the upper half of a door in Creative must drop 0 items"
    );
}

#[test]
fn concrete_powder_only_hardens_in_water_not_air_or_lava() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "PowderTest");
    build_platform(&mut srv, 63, 8);
    srv.tp("PowderTest", 0.5, 66.0, -4.0);
    srv.tick_n(2);

    let water = Block::from_name("minecraft:water").unwrap().default_state();
    let lava = Block::from_name("minecraft:lava").unwrap().default_state();

    {
        let w = &mut srv.server.overworld_mut().world;
        w.set_block(BlockPos::new(2, 64, 0), water);
        w.set_block(BlockPos::new(4, 64, 0), lava);
    }
    // Spawn falling white concrete powder entities above dry stone, water, and lava.
    srv.cmd("summon minecraft:falling_block 0.5 66.0 0.5 {BlockState:{Name:\"minecraft:white_concrete_powder\"}}");
    srv.cmd("summon minecraft:falling_block 2.5 66.0 0.5 {BlockState:{Name:\"minecraft:white_concrete_powder\"}}");
    srv.cmd("summon minecraft:falling_block 4.5 66.0 0.5 {BlockState:{Name:\"minecraft:white_concrete_powder\"}}");
    srv.tick_n(35);

    assert_eq!(
        block_name(&srv, BlockPos::new(0, 64, 0)),
        "minecraft:white_concrete_powder",
        "concrete powder landing on dry stone must stay powder"
    );
    assert_eq!(
        block_name(&srv, BlockPos::new(2, 64, 0)),
        "minecraft:white_concrete",
        "concrete powder landing in water must harden to concrete"
    );
    assert_eq!(
        block_name(&srv, BlockPos::new(4, 64, 0)),
        "minecraft:white_concrete_powder",
        "concrete powder landing in lava must stay powder"
    );
}

#[test]
fn creative_fall_cleared_before_survival_switch() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "FallSwitch");
    build_platform(&mut srv, 63, 6);
    srv.cmd("gamemode creative FallSwitch");
    // Vanilla `Player.aiStep`: a flying player resets `fallDistance` every
    // tick, so a flight descent banks nothing (a creative player who is
    // merely falling DOES accumulate — `mayfly` only suppresses the landing
    // damage — and `setGameMode` does not clear the bank either).
    srv.player_mut("FallSwitch").is_flying = true;
    srv.tp("FallSwitch", 0.5, 80.0, 0.5);
    c.sync(&mut srv, 2);

    // Fly down through the air in Creative down to y=65.
    for step in 1..=15 {
        c.move_to(&mut srv, 0.5, 80.0 - step as f64, 0.5, false);
    }
    // Switch to Survival 1 block above the stone floor, then land.
    srv.cmd("gamemode survival FallSwitch");
    c.sync(&mut srv, 1);
    c.move_to(&mut srv, 0.5, 64.0, 0.5, true);
    c.sync(&mut srv, 3);

    assert_eq!(
        srv.health("FallSwitch"),
        20.0,
        "fall distance banked during Creative flight must be zeroed (Player.aiStep flying reset)"
    );
}

#[test]
fn spectator_does_not_keep_tripwire_powered() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "SpecTrip");
    build_platform(&mut srv, 63, 6);
    srv.tp("SpecTrip", 0.5, 64.0, 0.5);
    srv.cmd("gamemode spectator SpecTrip");
    c.sync(&mut srv, 2);

    let tripwire = Block::from_name("minecraft:tripwire").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 64, 0), tripwire);
    srv.tick_n(5);

    let powered = srv
        .server
        .overworld()
        .world
        .block_state(BlockPos::new(0, 64, 0))
        .property("powered");
    assert_eq!(
        powered,
        Some("false"),
        "spectator inside tripwire must not power it"
    );
}

#[test]
fn fill_command_reports_changed_count_to_execute_store() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "FillRunner");
    build_platform(&mut srv, 63, 6);
    srv.tp("FillRunner", 0.5, 65.0, 0.5);
    srv.tick_n(2);

    srv.cmd("scoreboard objectives add res dummy");
    srv.cmd("execute store result score count res run fill 0 64 0 1 65 1 minecraft:gold_block");
    let score = srv
        .server
        .players
        .scoreboard
        .score("count", "res")
        .map(|s| s.value)
        .unwrap_or(-1);
    assert_eq!(score, 8, "2x2x2 /fill must report 8 changed blocks to execute store");
}

#[test]
fn tick_freeze_pauses_scheduled_events() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "ClockWatch");
    srv.tick_n(2);

    let pack_root = srv.server.core.config.world_dir.join("datapacks/fns");
    std::fs::create_dir_all(pack_root.join("data/test/function")).unwrap();
    std::fs::write(
        pack_root.join("pack.mcmeta"),
        r#"{"pack":{"description":"test","min_format":1,"max_format":200}}"#,
    )
    .unwrap();
    std::fs::write(
        pack_root.join("data/test/function/ping.mcfunction"),
        "scoreboard players set marker fired 1\n",
    )
    .unwrap();
    srv.cmd("reload");
    srv.cmd("scoreboard objectives add fired dummy");

    srv.cmd("tick freeze");
    srv.cmd("schedule function test:ping 2t");
    srv.tick_n(10);
    assert_eq!(
        srv.server
            .players
            .scoreboard
            .score("marker", "fired")
            .map(|s| s.value),
        None,
        "scheduled function must not fire while /tick freeze is active"
    );

    srv.cmd("tick unfreeze");
    srv.tick_n(5);
    assert_eq!(
        srv.server
            .players
            .scoreboard
            .score("marker", "fired")
            .map(|s| s.value),
        Some(1),
        "scheduled function must fire once /tick unfreeze resumes normal ticking"
    );
}

#[test]
fn water_bucket_on_seagrass_preserves_seagrass() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "BucketTest");
    build_platform(&mut srv, 63, 6);
    let seagrass = Block::from_name("minecraft:seagrass").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 64, 0), seagrass);
    srv.tp("BucketTest", 0.5, 64.0, -2.0);
    srv.cmd("gamemode survival BucketTest");
    srv.give("BucketTest", "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    c.look_at(&mut srv, Vec3::new(0.5, 64.5, 0.5));
    c.sync(&mut srv, 2);

    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert_eq!(
        block_name(&srv, BlockPos::new(0, 64, 0)),
        "minecraft:seagrass",
        "water bucket on already-waterlogged seagrass must not destroy the seagrass"
    );
}

#[test]
fn block_drops_false_suppresses_rooted_dirt_hoe_drop() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "HoeUser");
    build_platform(&mut srv, 63, 6);
    let rooted = Block::from_name("minecraft:rooted_dirt").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 63, 0), rooted);
    srv.tp("HoeUser", 0.5, 64.0, -2.0);
    srv.cmd("gamemode survival HoeUser");
    srv.cmd("gamerule block_drops false");
    srv.give("HoeUser", "diamond_hoe", 1);
    c.hold(&mut srv, "diamond_hoe");
    c.sync(&mut srv, 2);

    c.place_from_here(&mut srv, BlockPos::new(0, 63, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(block_name(&srv, BlockPos::new(0, 63, 0)), "minecraft:dirt");
    assert_eq!(
        count_item_entities(&srv, Some("minecraft:hanging_roots")),
        0,
        "gamerule block_drops false must suppress hanging_roots drop"
    );
}

#[test]
fn pick_item_prefers_empty_hotbar_slot() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Picker");
    build_platform(&mut srv, 63, 6);
    srv.tp("Picker", 0.5, 64.0, -2.0);
    srv.cmd("gamemode creative Picker");
    srv.give("Picker", "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 2);

    let sword_slot = srv.player("Picker").inventory.selected;
    c.send(
        sp::PickItemFromBlock::ID,
        &sp::PickItemFromBlock {
            pos: BlockPos::new(0, 63, 0),
            include_data: false,
        },
    );
    c.sync(&mut srv, 2);

    let p = srv.player("Picker");
    assert_eq!(
        p.inventory.slots[36 + sword_slot as usize]
            .0
            .as_ref()
            .map(|s| s.item.name()),
        Some("minecraft:diamond_sword"),
        "pick block must keep the existing sword in its hotbar slot when an empty slot exists"
    );
    assert_ne!(
        p.inventory.selected, sword_slot,
        "pick block must select the newly populated empty hotbar slot"
    );
    assert_eq!(
        p.inventory.slots[36 + p.inventory.selected as usize]
            .0
            .as_ref()
            .map(|s| s.item.name()),
        Some("minecraft:stone")
    );
}

#[test]
fn timed_saturation_effect_persists_multiple_ticks() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Hungry");
    build_platform(&mut srv, 63, 4);
    srv.tp("Hungry", 0.5, 64.0, 0.5);
    srv.cmd("gamemode survival Hungry");
    c.sync(&mut srv, 2);
    {
        let p = srv.player_mut("Hungry");
        p.food_data.food_level = 0;
        p.food_data.saturation_level = 0.0;
    }

    // Give 5 ticks of Saturation I (amplifier 0 -> +1 food per tick).
    srv.cmd("effect give Hungry minecraft:saturation 5 0 true");
    srv.tick();
    let sat_id = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:saturation")
        .expect("saturation id") as u16;
    assert_eq!(
        srv.player("Hungry").food_data.food_level,
        1,
        "after 1 tick, saturation I adds 1 food"
    );
    assert!(
        srv.player("Hungry").effects.contains_key(&sat_id),
        "timed saturation must remain active for its remaining 4 ticks"
    );

    srv.tick_n(4);
    assert_eq!(
        srv.player("Hungry").food_data.food_level,
        5,
        "after 5 ticks total, saturation I must have applied all 5 ticks"
    );
    assert!(
        !srv.player("Hungry").effects.contains_key(&sat_id),
        "saturation expires after 5 ticks"
    );
}

#[test]
fn rejoin_resyncs_mob_effect_packet_and_attributes() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Speedster");
    build_platform(&mut srv, 63, 4);
    srv.tp("Speedster", 0.5, 64.0, 0.5);
    srv.cmd("effect give Speedster minecraft:speed 60 1");
    c.sync(&mut srv, 2);
    let speed_before = srv.player("Speedster").attributes.value_now("movement_speed");
    assert!(speed_before > 0.12, "Speed II must boost movement_speed (got {speed_before})");

    c.quit(&mut srv);
    srv.tick_n(2);

    let mut c2 = FakeClient::connect(&mut srv, "Speedster");
    c2.sync(&mut srv, 2);
    let saw_effect_pkt = c2
        .packets()
        .iter()
        .any(|(id, _)| *id == mc_data::packets::play::clientbound::UPDATE_MOB_EFFECT);
    assert!(
        saw_effect_pkt,
        "rejoining player with persisted mob effects must receive UpdateMobEffect"
    );
    let speed_after = srv.player("Speedster").attributes.value_now("movement_speed");
    assert!(
        (speed_after - speed_before).abs() < 1e-6,
        "rejoined player's movement_speed attribute must reflect persisted Speed II ({speed_after} vs {speed_before})"
    );
}

#[test]
fn ridden_horse_takes_fall_damage_and_preserves_knockback() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Rider");
    build_platform(&mut srv, 63, 10);
    srv.tp("Rider", 0.5, 64.0, 0.5);
    c.sync(&mut srv, 2);

    let horse = mobs::summon_mob_raw(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:horse",
        Vec3::new(0.5, 64.0, 0.5),
    )
    .expect("spawn horse");
    if let Some(e) = srv.server.entity_of_mut(horse) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.equipment[SLOT_SADDLE] = plain_stack("minecraft:saddle", 1);
        }
    }
    let rider_eid = srv.player("Rider").eid;
    assert!(
        passengers::mount(&mut srv.server, rider_eid, horse),
        "player mounts saddled horse"
    );
    c.sync(&mut srv, 2);

    // 1. Hit the ridden horse via a second player's melee attack and confirm
    // the rider receives a non-zero SetEntityMotion packet for the horse (i.e.
    // travel_rodden preserved knockback until the tracker broadcasted it).
    let mut attacker = FakeClient::connect(&mut srv, "Hitter");
    srv.tp("Hitter", 2.0, 64.0, 0.5);
    attacker.sync(&mut srv, 2);
    c.clear_journal();
    attacker.attack(&mut srv, horse);
    c.sync(&mut srv, 3);
    let saw_horse_motion = c.packets().iter().any(|(id, body)| {
        if *id != mc_data::packets::play::clientbound::SET_ENTITY_MOTION {
            return false;
        }
        let mut r = &body[..];
        let Ok(mc_protocol::VarInt(eid)) = mc_protocol::Decode::decode(&mut r) else {
            return false;
        };
        // Non-zero velocity follows the entity id.
        eid == horse && r.iter().any(|&b| b != 0)
    });
    assert!(
        saw_horse_motion,
        "melee knockback on a ridden horse must survive travel_rodden and reach the rider via SetEntityMotion"
    );
    attacker.quit(&mut srv);

    // 2. Drop the ridden horse from y=76 onto the stone platform at y=64 via MoveVehicle packets.
    let hp_before = match &srv.server.entity_of(horse).unwrap().data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not mob"),
    };
    if let Some(e) = srv.server.entity_of_mut(horse) {
        let (_, h) = match &e.data {
            EntData::Mob(m) => m.dims(),
            _ => unreachable!(),
        };
        e.pos = Vec3::new(0.5, 76.0 + h as f64 / 2.0, 0.5);
        e.on_ground = false;
        e.fall_distance = 0.0;
    }
    for step in 1..=12 {
        let y = 76.0 - step as f64;
        let on_ground = step == 12;
        c.send(
            sp::MoveVehicle::ID,
            &sp::MoveVehicle {
                position: Vec3::new(0.5, y, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground,
            },
        );
        srv.tick();
    }
    let hp_after = match &srv.server.entity_of(horse).unwrap().data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not mob"),
    };
    assert!(
        hp_after < hp_before,
        "ridden horse falling 12 blocks via MoveVehicle must take fall damage ({hp_before} -> {hp_after})"
    );
}

#[test]
fn fire_aspect_one_shot_drops_cooked_porkchop_and_skeleton_creeper_drops_disc() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Hunter");
    build_platform(&mut srv, 63, 8);
    srv.tp("Hunter", 0.5, 64.0, 0.5);
    c.sync(&mut srv, 2);

    // Give Hunter a Fire Aspect II + Sharpness V diamond sword so a single hit kills a pig.
    srv.give("Hunter", "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 2);
    srv.cmd("enchant Hunter minecraft:fire_aspect 2");
    srv.cmd("enchant Hunter minecraft:sharpness 5");
    c.sync(&mut srv, 2);

    // 1-hit kill a pig via Hunter melee attack.
    let pig = mobs::summon_mob_raw(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:pig",
        Vec3::new(2.0, 64.0, 0.5),
    )
    .expect("spawn pig");
    srv.tick_n(20); // full attack cooldown
    c.attack(&mut srv, pig);
    srv.tick_n(2);
    assert!(
        count_item_entities(&srv, Some("minecraft:cooked_porkchop")) > 0,
        "1-hit Fire Aspect kill on a pig must drop cooked_porkchop"
    );

    // Kill a creeper with a skeleton attacker -> music disc drop.
    let _skel = mobs::summon_mob_raw(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:skeleton",
        Vec3::new(-4.5, 64.0, 0.5),
    )
    .expect("spawn skeleton");
    let _creeper = mobs::summon_mob_raw(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:creeper",
        Vec3::new(-2.5, 64.0, 0.5),
    )
    .expect("spawn creeper");
    srv.cmd("damage @e[type=minecraft:creeper,limit=1] 100 minecraft:arrow by @e[type=minecraft:skeleton,limit=1]");
    srv.tick_n(2);
    let dropped_disc = srv
        .server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .any(|e| match &e.data {
            EntData::Item { stack, .. } => stack.item.name().starts_with("minecraft:music_disc_"),
            _ => false,
        });
    assert!(dropped_disc, "creeper killed by a skeleton must drop a music disc");
}

#[test]
fn cancelled_sign_break_resends_block_entity_data() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "SignWatch");
    build_platform(&mut srv, 63, 6);
    srv.tp("SignWatch", 0.5, 64.0, -2.0);
    srv.cmd("gamemode creative SignWatch");
    srv.give("SignWatch", "oak_sign", 1);
    c.hold(&mut srv, "oak_sign");
    c.sync(&mut srv, 2);

    c.place_from_here(&mut srv, BlockPos::new(0, 63, 0), 1);
    c.sync(&mut srv, 2);
    assert!(
        block_name(&srv, BlockPos::new(0, 64, 0)).contains("oak_sign"),
        "oak sign placed"
    );

    // Switch to Adventure mode so breaking the sign is rejected and re-synced.
    srv.cmd("gamemode adventure SignWatch");
    c.sync(&mut srv, 2);
    c.clear_journal();

    c.start_dig_from_here(&mut srv, BlockPos::new(0, 64, 0), 2);
    c.sync(&mut srv, 2);
    let saw_be_data = c
        .packets()
        .iter()
        .any(|(id, _)| *id == mc_data::packets::play::clientbound::BLOCK_ENTITY_DATA);
    assert!(
        saw_be_data,
        "cancelled break of a block entity (sign) must re-send BlockEntityData after BlockUpdate"
    );
}

mod hotpath_regressions {
    use beichen_player::entity::living::mob_to_nbt;
    use beichen_player::entity::store::EntData;
    use beichen_testkit::{FakeClient, TestServer};
    use mc_protocol::packets::play_serverbound as sp;

    fn fall_to(c: &mut FakeClient, srv: &mut TestServer, floor_y: f64) {
        let mut vy = 0.0f64;
        let mut y = c.pos.y;
        let mut guard = 0;
        while y > floor_y {
            vy = (vy - 0.08) * 0.98;
            let next = y + vy;
            let (y_next, ground) = if next <= floor_y { (floor_y, true) } else { (next, false) };
            c.send(
                sp::MovePlayerPos::ID,
                &sp::MovePlayerPos {
                    x: c.pos.x,
                    y: y_next,
                    z: c.pos.z,
                    on_ground: ground,
                    horizontal_collision: false,
                },
            );
            y = y_next;
            c.send(sp::ClientTickEnd::ID, &sp::ClientTickEnd);
            srv.tick();
            c.pump(srv);
            guard += 1;
            assert!(guard < 600, "fall from {} never reached {}", c.pos.y, floor_y);
        }
        c.pos.y = floor_y;
        c.on_ground = true;
        c.sync(srv, 10);
    }

    #[test]
    fn lava_landing_does_not_halve_without_prior_lava_tick() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, "LavaLanding");
        assert!(c.joined, "{:?}", c.kicked);
        srv.tp("LavaLanding", 8.5, 201.0, 8.5);
        c.sync(&mut srv, 8);
        srv.cmd("setblock 8 201 8 minecraft:lava");
        srv.cmd("effect give LavaLanding minecraft:fire_resistance 1000 0 true");
        srv.tick_n(2);
        srv.tp("LavaLanding", 8.5, 221.0, 8.5);
        c.sync(&mut srv, 8);

        fall_to(&mut c, &mut srv, 201.0);

        let hp = srv.health("LavaLanding");
        assert!(
            (hp - 3.0).abs() < 0.01,
            "a 20-block fall onto one-block-deep lava with no prior lava tick must deal full fall damage (health 3, not 13), got {hp}"
        );
    }

    fn live_affliction_and_saved_in_water_time(srv: &TestServer, eid: i32) -> (i32, Option<i32>) {
        let e = srv.server.entity_of(eid).expect("summoned mob");
        let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        let mut tag = mc_nbt::Compound::new();
        mob_to_nbt(mob, &mut tag);
        (mob.affliction_time, tag.get_int("InWaterTime"))
    }

    #[test]
    fn zombie_villager_and_husk_reset_in_water_time_on_dry_land() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        srv.cmd("gamerule spawn_mobs false");
        srv.tick_n(2);

        let zombie_villager = srv.summon_eid(
            "minecraft:zombie_villager",
            0.5,
            201.0,
            0.5,
            "{InWaterTime:600}",
        );
        let baby_zombie = srv.summon_eid(
            "minecraft:zombie",
            2.5,
            201.0,
            0.5,
            "{IsBaby:1b,InWaterTime:600}",
        );
        let baby_husk = srv.summon_eid(
            "minecraft:husk",
            4.5,
            201.0,
            0.5,
            "{IsBaby:1b,InWaterTime:600}",
        );
        let adult_husk = srv.summon_eid(
            "minecraft:husk",
            6.5,
            201.0,
            0.5,
            "{InWaterTime:1}",
        );

        srv.tick_n(3);

        for (label, eid) in [
            ("zombie_villager", zombie_villager),
            ("baby zombie", baby_zombie),
            ("baby husk", baby_husk),
            ("adult husk", adult_husk),
        ] {
            let (live, saved) = live_affliction_and_saved_in_water_time(&srv, eid);
            assert_eq!(live, -1, "{label}: dry-land ticks must reset live affliction_time");
            assert_eq!(saved, Some(-1), "{label}: mob_to_nbt must persist the reset InWaterTime");
        }
    }

    #[test]
    fn respawn_keeps_permanent_max_health_modifier() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
        let mut srv = TestServer::with_profile_dir("test-purpur-overrides", fixtures).expect("boot Purpur");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, "RespawnHealth");
        assert!(c.joined, "{:?}", c.kicked);
        srv.tp("RespawnHealth", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 4);

        srv.cmd("gamerule keep_inventory false");
        srv.cmd("attribute RespawnHealth minecraft:max_health base set 30");
        srv.cmd("attribute RespawnHealth minecraft:max_health modifier add hotpath:health_bonus 6 add_value");
        srv.tick_n(1);
        assert!(
            (srv.player("RespawnHealth").attributes.value_now("max_health") - 36.0).abs() < 1e-6,
            "max_health base 30 with permanent +6 must be 36 before the death"
        );

        srv.cmd("kill RespawnHealth");
        c.sync(&mut srv, 2);
        c.respawn(&mut srv);
        srv.tick_n(3);

        let p = srv.player("RespawnHealth");
        assert!(!p.dead, "the player must respawn");
        assert!(
            (p.attributes.value_now("max_health") - 36.0).abs() < 1e-6,
            "the permanent +6 max_health modifier must survive respawn without keepInventory, got {}",
            p.attributes.value_now("max_health")
        );
        assert!(
            (p.health - 36.0).abs() < 0.01,
            "health must restore to the permanent max_health 36, got {}",
            p.health
        );
    }
}
