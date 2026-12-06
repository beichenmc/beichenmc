//! Regression tests for the Batch 4 cross-server parity fixes.
//! Every test boots on an empty `vanilla` profile world so the suite runs
//! standalone without pre-baked region files.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::{enchant_effects, mobs, passengers};
use beichen_server::level::LevelId;
use beichen_testkit::{repo_profiles_dir, FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, Slot};
use mc_protocol::packets::play_serverbound as sp;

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

fn plain_stack(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: Item::from_name(name).unwrap(),
        count,
        patch: DataComponentPatch::default(),
    }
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

#[test]
fn bell_ring_broadcasts_block_event_1() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "BellWatch");
    build_platform(&mut srv, 63, 6);
    let bell = Block::from_name("minecraft:bell").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 64, 0), bell);
    srv.tp("BellWatch", 0.5, 64.0, -2.0);
    c.sync(&mut srv, 2);
    c.clear_journal();

    mobs::villagers::ring_bell(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(0, 64, 0));
    c.sync(&mut srv, 2);

    let saw_bell_event = c
        .packets()
        .iter()
        .any(|(id, _)| *id == mc_data::packets::play::clientbound::BLOCK_EVENT);
    assert!(saw_bell_event, "ringing a bell must broadcast BlockEvent(1, dir) to clients");
}

#[test]
fn farmland_drying_pushes_standing_entities_up() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Farmer");
    build_platform(&mut srv, 63, 6);
    let farmland = Block::from_name("minecraft:farmland").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 63, 0), farmland);
    // Stand on top of the 15/16-tall farmland slab (y = 63 + 15/16 = 63.9375).
    srv.tp("Farmer", 0.5, 63.9375, 0.5);
    c.sync(&mut srv, 1);

    // Place a solid block above farmland and trigger its scheduled soil_tick -> turn_to_dirt.
    let dirt_path = Block::from_name("minecraft:dirt_path").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 63, 0), dirt_path);
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 64, 0), stone);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        beichen_world::blocks::grow::soil_tick(&mut ctx, BlockPos::new(0, 63, 0), dirt_path);
    }

    assert_eq!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 63, 0)).block().name(),
        "minecraft:dirt"
    );
    assert!(
        srv.player("Farmer").pos.y >= 64.0 - 1e-6,
        "entity standing on 15/16 soil must be lifted to y=64.0 when turning to dirt (got {})",
        srv.player("Farmer").pos.y
    );
}

#[test]
fn shears_consume_durability_on_tripwire() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Shearer");
    build_platform(&mut srv, 63, 6);
    let tripwire = Block::from_name("minecraft:tripwire").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 64, 0), tripwire);
    srv.tp("Shearer", 0.5, 64.0, -2.0);
    srv.cmd("gamemode survival Shearer");
    srv.give("Shearer", "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 2);

    c.start_dig_from_here(&mut srv, BlockPos::new(0, 64, 0), 2);
    c.sync(&mut srv, 2);

    let p = srv.player("Shearer");
    let held = p.inventory.slots[36 + p.inventory.selected as usize]
        .0
        .as_ref()
        .expect("shears still held");
    assert_eq!(
        beichen_menu::damage(held),
        1,
        "shearing zero-hardness tripwire must consume 1 durability"
    );
}

#[test]
fn block_drops_false_suppresses_pumpkin_carve_drops() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Carver");
    build_platform(&mut srv, 63, 6);
    let pumpkin = Block::from_name("minecraft:pumpkin").unwrap().default_state();
    srv.server
        .overworld_mut()
        .world
        .set_block(BlockPos::new(0, 64, 0), pumpkin);
    srv.tp("Carver", 0.5, 64.0, -2.0);
    srv.cmd("gamemode survival Carver");
    srv.cmd("gamerule block_drops false");
    srv.give("Carver", "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 2);

    c.place_from_here(&mut srv, BlockPos::new(0, 64, 0), 2);
    c.sync(&mut srv, 2);
    assert_eq!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 64, 0)).block().name(),
        "minecraft:carved_pumpkin"
    );
    assert_eq!(
        count_item_entities(&srv, Some("minecraft:pumpkin_seeds")),
        0,
        "gamerule block_drops false must suppress carved pumpkin seed drops"
    );
}

#[test]
fn dig_overlay_cleared_on_dig_then_instabreak() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Miner");
    let mut watcher = FakeClient::connect(&mut srv, "Watcher");
    build_platform(&mut srv, 63, 6);
    let obsidian = Block::from_name("minecraft:obsidian").unwrap().default_state();
    let torch = Block::from_name("minecraft:torch").unwrap().default_state();
    srv.server.overworld_mut().world.set_block(BlockPos::new(0, 64, 0), obsidian);
    srv.server.overworld_mut().world.set_block(BlockPos::new(1, 64, 0), torch);
    srv.tp("Miner", 0.5, 64.0, -2.0);
    srv.tp("Watcher", 2.5, 64.0, -2.0);
    srv.cmd("gamemode survival Miner");
    c.sync(&mut srv, 2);
    watcher.sync(&mut srv, 2);

    // Start digging obsidian -> sets p.destroying = Some((0,64,0)).
    c.start_dig_from_here(&mut srv, BlockPos::new(0, 64, 0), 2);
    c.sync(&mut srv, 2);
    assert!(srv.player("Miner").destroying.is_some());
    watcher.clear_journal();

    // Immediately instant-break the adjacent torch -> must clear prior destroy state.
    c.start_dig_from_here(&mut srv, BlockPos::new(1, 64, 0), 2);
    c.sync(&mut srv, 2);
    assert!(srv.player("Miner").destroying.is_none());
    assert_eq!(srv.player("Miner").last_sent_destroy_state, -1);
}

#[test]
fn water_animals_suffocate_on_land_and_dolphin_syncs_metadata() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "AquaWatch");
    build_platform(&mut srv, 63, 8);
    srv.tp("AquaWatch", 0.5, 64.0, -4.0);
    c.sync(&mut srv, 2);

    // Cod on dry stone drains air_supply from 300 and takes drown damage past -20.
    let cod = mobs::summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:cod", Vec3::new(0.5, 64.0, 0.5))
        .expect("spawn cod");
    if let Some(e) = srv.server.entity_of_mut(cod) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.air_supply = 1;
        }
    }
    let hp0 = match &srv.server.entity_of(cod).unwrap().data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not mob"),
    };
    srv.tick_n(25);
    let alive_hp = srv.server.entity_of(cod).map(|e| match &e.data {
        EntData::Mob(m) => m.living.health,
        _ => 0.0,
    });
    assert!(
        alive_hp.is_none_or(|hp| hp < hp0),
        "cod stranded on land must suffocate and lose health (hp0={hp0}, now={alive_hp:?})"
    );

    // Dolphin on dry stone syncs moistness (meta 19) and set_dolphin_got_fish syncs meta 18.
    let dolphin = mobs::summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:dolphin", Vec3::new(3.5, 64.0, 0.5))
        .expect("spawn dolphin");
    c.sync(&mut srv, 2);
    mobs::set_dolphin_got_fish(&mut srv.server, dolphin, true);
    let dirty_ids: Vec<u8> = srv
        .server
        .entity_of(dolphin)
        .unwrap()
        .meta_dirty
        .iter()
        .map(|item| item.index)
        .collect();
    assert!(dirty_ids.contains(&18), "Dolphin GotFish change must push metadata index 18");
    srv.tick();
    // Moistness decrements on land and pushes meta 19 before tracker flushes it.
    let m_after = match &srv.server.entity_of(dolphin).unwrap().data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Dolphin { moistness, .. } => moistness,
            _ => panic!("not dolphin"),
        },
        _ => panic!("not mob"),
    };
    assert!(m_after < 2400, "Dolphin moistness must drain on land (got {m_after})");
}

#[test]
fn wind_charge_is_pickable_by_projectiles() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "WindTest");
    build_platform(&mut srv, 63, 6);
    srv.tp("WindTest", 0.5, 64.0, -3.0);
    srv.tick_n(2);

    let new_eid = srv.server.alloc_eid();
    let eid = beichen_server::gameplay::entities::spawn_entity_reserved(
        &mut srv.server,
        LevelId::OVERWORLD,
        new_eid,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge,
            owner: None,
            life: 0,
            stack: plain_stack("minecraft:wind_charge", 1),
            accel: 0.1,
        },
        Vec3::new(0.5, 65.0, 0.5),
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    );
    let e = srv.server.entity_of(eid).expect("wind charge entity");
    assert!(
        mobs::fireball::can_be_hit_by_projectile(e),
        "wind_charge must be pickable/deflectable by other projectiles"
    );
}

#[test]
fn falling_block_in_cobweb_falls_slowly() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "WebWatch");
    build_platform(&mut srv, 63, 6);
    let web = Block::from_name("minecraft:cobweb").unwrap().default_state();
    for y in 65..=68 {
        srv.server.overworld_mut().world.set_block(BlockPos::new(0, y, 0), web);
    }
    srv.tp("WebWatch", 0.5, 65.0, -3.0);
    srv.tick_n(2);

    srv.cmd("summon minecraft:falling_block 0.5 68.5 0.5 {BlockState:{Name:\"minecraft:sand\"}}");
    srv.tick_n(10);

    // Find the falling sand entity; in cobwebs at ~-0.002/t, after 10 ticks it should
    // have fallen far less than 0.25 blocks (pre-fix dropped ~0.42 blocks in 10 ticks).
    let sand = srv
        .server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .find(|e| matches!(&e.data, EntData::FallingBlock { .. }))
        .expect("falling sand still suspended in cobwebs");
    let drop = 68.5 - sand.feet_pos().y;
    assert!(
        drop < 0.15,
        "falling block in cobweb should drop ~0.002/t, dropped {drop} blocks in 10 ticks"
    );
}

#[test]
fn spawn_egg_offspring_inherits_parent_variant() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Breeder");
    build_platform(&mut srv, 63, 6);
    srv.tp("Breeder", 0.5, 64.0, -2.0);
    srv.cmd("gamemode creative Breeder");
    srv.give("Breeder", "sheep_spawn_egg", 1);
    c.hold(&mut srv, "sheep_spawn_egg");
    c.sync(&mut srv, 2);

    let parent = mobs::summon_mob_raw(&mut srv.server, LevelId::OVERWORLD, "minecraft:sheep", Vec3::new(0.5, 64.0, 0.5))
        .expect("spawn sheep");
    if let Some(e) = srv.server.entity_of_mut(parent) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Sheep { color, .. } = &mut m.variant {
                *color = 14; // red
            }
        }
    }
    c.interact_entity(&mut srv, parent, 0);
    c.sync(&mut srv, 2);

    let baby_color = srv
        .server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .find_map(|e| {
            if e.eid == parent {
                return None;
            }
            let EntData::Mob(m) = &e.data else { return None };
            match m.variant {
                MobVariant::Sheep { color, .. } if m.age < 0 => Some(color),
                _ => None,
            }
        });
    assert_eq!(baby_color, Some(14), "spawn-egg baby sheep must inherit parent's red wool color");
}

#[test]
fn ender_pearl_with_owner_uuid_teleports_online_owner() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Pearler");
    build_platform(&mut srv, 63, 12);
    srv.tp("Pearler", 0.5, 64.0, 0.5);
    c.sync(&mut srv, 2);

    let owner_uuid = srv.player("Pearler").identity.uuid;
    // Simulate a chunk-loaded or /summon-ed pearl with `owner: None` and `owner_uuid: Some(uuid)`.
    let new_pearl_eid = srv.server.alloc_eid();
    let pearl_eid = beichen_server::gameplay::entities::spawn_entity_reserved(
        &mut srv.server,
        LevelId::OVERWORLD,
        new_pearl_eid,
        EntData::Throwable {
            kind: ThrowableKind::EnderPearl,
            owner: None,
            life: 0,
            stack: plain_stack("minecraft:ender_pearl", 1),
            accel: 0.0,
        },
        Vec3::new(8.5, 65.0, 0.5),
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    );
    srv.server.entity_of_mut(pearl_eid).unwrap().owner_uuid = Some(Box::new(owner_uuid));

    beichen_server::gameplay::entities::pearl_teleport(
        &mut srv.server,
        pearl_eid,
        Vec3::new(8.5, 64.0, 0.5),
    );
    c.sync(&mut srv, 2);
    assert!(
        (srv.player("Pearler").pos.x - 8.5).abs() < 0.2,
        "pearl with persisted Owner UUID must teleport online owner (pos={:?})",
        srv.player("Pearler").pos
    );
}

#[test]
fn glowing_tag_sets_entity_shared_flag() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "GlowWatch");
    build_platform(&mut srv, 63, 6);
    srv.tp("GlowWatch", 0.5, 64.0, -3.0);
    srv.tick_n(2);

    srv.cmd("summon minecraft:pig 0.5 64.0 0.5 {Glowing:1b}");
    srv.tick();
    let pig = srv
        .server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:pig")
        .expect("glowing pig spawned");
    assert!(pig.glowing, "Glowing:1b must set entity.glowing");
    let flags_item = pig
        .meta_value_at(0)
        .expect("entity shared flags metadata");
    let mc_protocol::metadata::EntityDataValue::Byte(bits) = flags_item else {
        panic!("expected Byte at meta 0");
    };
    assert_ne!(
        (bits as u8) & beichen_player::shared_flags::GLOWING,
        0,
        "Glowing:1b must set shared_flags bit 6 (0x40)"
    );
}

#[test]
fn creative_ctrl_pick_block_preserves_block_entity_data() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "CtrlPicker");
    build_platform(&mut srv, 63, 6);
    srv.tp("CtrlPicker", 0.5, 64.0, -2.0);
    srv.cmd("gamemode creative CtrlPicker");
    srv.cmd("setblock 0 64 0 minecraft:chest");
    // Attach a custom name to the chest block entity.
    let mut tag = mc_nbt::Compound::new();
    tag.put_str("id", "minecraft:chest");
    tag.put_int("x", 0);
    tag.put_int("y", 64);
    tag.put_int("z", 0);
    tag.put_str("CustomName", "\"Treasure\"");
    srv.server
        .overworld_mut()
        .world
        .set_block_entity(BlockPos::new(0, 64, 0), tag);
    c.sync(&mut srv, 2);

    c.send(
        sp::PickItemFromBlock::ID,
        &sp::PickItemFromBlock {
            pos: BlockPos::new(0, 64, 0),
            include_data: true,
        },
    );
    c.sync(&mut srv, 2);

    let p = srv.player("CtrlPicker");
    let picked = p.inventory.slots[36 + p.inventory.selected as usize]
        .0
        .as_ref()
        .expect("chest picked");
    assert_eq!(picked.item.name(), "minecraft:chest");
    match picked.patch.get_named("block_entity_data") {
        Some(DataComponent::BlockEntityData { tag, .. }) => {
            assert_eq!(tag.get_str("CustomName"), Some("\"Treasure\""));
            assert!(tag.get("x").is_none(), "x/y/z must be stripped from picked block_entity_data");
        }
        other => panic!("expected BlockEntityData component on Ctrl+Pick, got {other:?}"),
    }
}

#[test]
fn chest_boat_open_inventory_key_opens_menu() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Boater");
    build_platform(&mut srv, 63, 6);
    srv.tp("Boater", 0.5, 64.0, 0.5);
    c.sync(&mut srv, 2);

    srv.cmd("summon minecraft:oak_chest_boat 0.5 64.0 0.5");
    srv.tick();
    let boat_eid = srv
        .server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .find(|e| matches!(&e.data, EntData::Boat(b) if b.is_chest()))
        .expect("chest boat spawned")
        .eid;
    let rider_eid = srv.player("Boater").eid;
    assert!(passengers::mount(&mut srv.server, rider_eid, boat_eid));
    c.sync(&mut srv, 2);
    c.clear_journal();

    // Send PlayerCommand action 5 (OPEN_INVENTORY) while riding the chest boat.
    c.send(
        sp::PlayerCommand::ID,
        &sp::PlayerCommand {
            id: rider_eid,
            action: 5,
            data: 0,
        },
    );
    c.sync(&mut srv, 2);

    assert!(
        srv.player("Boater").open_menu.is_some(),
        "pressing E (OPEN_INVENTORY) in a chest boat must open its chest menu"
    );
}

#[test]
fn spectator_ungenerated_loot_chest_sends_spectator_cant_open() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "SpecLoot");
    build_platform(&mut srv, 63, 6);
    srv.cmd("setblock 0 64 0 minecraft:chest");
    let mut tag = mc_nbt::Compound::new();
    tag.put_str("id", "minecraft:chest");
    tag.put_int("x", 0);
    tag.put_int("y", 64);
    tag.put_int("z", 0);
    tag.put_str("LootTable", "minecraft:chests/simple_dungeon");
    srv.server
        .overworld_mut()
        .world
        .set_block_entity(BlockPos::new(0, 64, 0), tag);
    srv.tp("SpecLoot", 0.5, 64.0, -2.0);
    srv.cmd("gamemode spectator SpecLoot");
    c.sync(&mut srv, 2);
    c.clear_journal();

    c.place_from_here(&mut srv, BlockPos::new(0, 64, 0), 2);
    c.sync(&mut srv, 2);

    let saw_overlay = c
        .packets()
        .iter()
        .any(|(id, _)| *id == mc_data::packets::play::clientbound::SET_ACTION_BAR_TEXT);
    assert!(
        saw_overlay,
        "spectator clicking an ungenerated loot chest must receive container.spectatorCantOpen action bar text"
    );
    assert!(srv.player("SpecLoot").open_menu.is_none());
}

#[test]
fn creative_pickup_voids_excess_when_inventory_full() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "FullCreative");
    build_platform(&mut srv, 63, 6);
    srv.tp("FullCreative", 0.5, 64.0, 0.5);
    srv.cmd("gamemode creative FullCreative");
    c.sync(&mut srv, 2);

    // Fill all 36 main + hotbar slots with non-stacking diamond swords.
    {
        let p = srv.player_mut("FullCreative");
        for slot in 9..45 {
            p.inventory.slots[slot] = Slot(Some(plain_stack("minecraft:diamond_sword", 1)));
        }
    }
    // Spawn a cobble item entity right on the player with 0 pickup delay.
    srv.cmd("summon minecraft:item 0.5 64.0 0.5 {PickupDelay:0s,Item:{id:\"minecraft:cobblestone\",count:16}}");
    srv.tick_n(5);

    assert_eq!(
        count_item_entities(&srv, Some("minecraft:cobblestone")),
        0,
        "creative pickup with full inventory must void excess dropped item entity"
    );
}

#[test]
fn dead_player_sets_dying_pose() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Fallen");
    build_platform(&mut srv, 63, 6);
    srv.tp("Fallen", 0.5, 64.0, 0.5);
    srv.cmd("gamemode survival Fallen");
    c.sync(&mut srv, 2);

    srv.cmd("kill Fallen");
    c.sync(&mut srv, 2);
    assert!(srv.player("Fallen").dead);
    assert_eq!(
        srv.player("Fallen").pose,
        beichen_player::pose::DYING,
        "dead player must transition to Pose::DYING"
    );
}

#[test]
fn normal_fall_landing_emits_block_particles() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Jumper");
    build_platform(&mut srv, 63, 6);
    srv.cmd("gamemode survival Jumper");
    srv.tp("Jumper", 0.5, 70.0, 0.5);
    c.sync(&mut srv, 2);
    c.clear_journal();

    // Fall 6 blocks onto stone and land.
    for step in 1..=6 {
        c.move_to(&mut srv, 0.5, 70.0 - step as f64, 0.5, step == 6);
    }
    c.sync(&mut srv, 2);

    let saw_particles = c
        .packets()
        .iter()
        .any(|(id, _)| *id == mc_data::packets::play::clientbound::LEVEL_PARTICLES);
    assert!(
        saw_particles,
        "normal player fall landing on stone must emit minecraft:block landing particles"
    );
}

#[test]
fn enchantment_change_item_damage_hurts_target_slot_not_mainhand() {
    let mut srv = boot_empty();
    let mut c = FakeClient::connect(&mut srv, "Wearer");
    build_platform(&mut srv, 63, 4);
    srv.tp("Wearer", 0.5, 64.0, 0.5);
    srv.cmd("gamemode survival Wearer");
    c.sync(&mut srv, 2);

    let eid = srv.player("Wearer").eid;
    {
        let p = srv.player_mut("Wearer");
        let sel = 36 + p.inventory.selected as usize;
        p.inventory.slots[sel] = Slot(Some(plain_stack("minecraft:diamond_sword", 1)));
        p.inventory.slots[8] = Slot(Some(plain_stack("minecraft:diamond_boots", 1)));
    }

    enchant_effects::apply_for_slot(
        &mut srv.server,
        eid,
        Some(eid),
        &mc_rules::enchant::AppliedEffect::ChangeItemDamage { amount: 2.0 },
        Vec3::new(0.5, 64.0, 0.5),
        Some(mc_rules::attributes::EquipmentSlot::Feet),
    );

    let p = srv.player("Wearer");
    let sword = p.inventory.slots[36 + p.inventory.selected as usize].0.as_ref().unwrap();
    let boots = p.inventory.slots[8].0.as_ref().unwrap();
    assert_eq!(beichen_menu::damage(sword), 0, "mainhand sword must NOT take boots durability wear");
    assert_eq!(beichen_menu::damage(boots), 2, "feet slot boots must take the 2 durability wear");
}

#[test]
fn setblock_carved_pumpkin_spawns_snow_golem() {
    let mut srv = boot_empty();
    let _c = FakeClient::connect(&mut srv, "GolemMaker");
    build_platform(&mut srv, 63, 6);
    srv.tp("GolemMaker", 0.5, 64.0, -4.0);
    srv.tick_n(2);

    srv.cmd("setblock 0 64 0 minecraft:snow_block");
    srv.cmd("setblock 0 65 0 minecraft:snow_block");
    srv.cmd("setblock 0 66 0 minecraft:carved_pumpkin");
    srv.tick_n(2);

    let has_golem = srv
        .server
        .entities_of(LevelId::OVERWORLD)
        .iter()
        .any(|e| e.kind.type_name() == "minecraft:snow_golem");
    assert!(has_golem, "/setblock placing carved_pumpkin atop two snow blocks must spawn a snow golem");
}

#[test]
fn say_command_returns_output_to_console_and_reconnect_preserves_rotation() {
    let mut srv = boot_empty();
    let reply = srv.cmd("say hello world");
    assert!(
        reply.contains("hello world"),
        "console /say must emit the announcement to console output (got {reply:?})"
    );

    let mut c = FakeClient::connect(&mut srv, "LookKeep");
    build_platform(&mut srv, 63, 6);
    srv.tp("LookKeep", 0.5, 64.0, 0.5);
    c.move_look_to(&mut srv, 0.5, 64.0, 0.5, 135.0, -25.0, true);
    c.sync(&mut srv, 2);
    c.quit(&mut srv);
    srv.tick_n(2);

    let mut c2 = FakeClient::connect(&mut srv, "LookKeep");
    c2.sync(&mut srv, 2);
    let p = srv.player("LookKeep");
    assert!(
        (p.y_rot - 135.0).abs() < 1.0 && (p.x_rot - (-25.0)).abs() < 1.0,
        "reconnecting player must keep saved yaw/pitch (got yaw={}, pitch={})",
        p.y_rot,
        p.x_rot
    );
}
