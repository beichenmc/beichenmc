//! Gameplay tests for the criterion-trigger call sites wired on the `wt/adv` branch: the
//! brushable loot-table roll (`GENERATE_LOOT`), the sculk-catalyst kill, the zombie-villager
//! cure, a summoned wither (`SUMMONED_ENTITY`), the item-pickup pair, item durability, the
//! using-item tick, the entity-interaction award, the bee-nest break, the honey slide and the
//! fall after a wind-charge blast.
//!
//! Vanilla: `BrushableBlockEntity.unpackLootTable` (`BrushableBlockEntity`),
//! `SculkCatalystBlockEntity.CatalystListener.handleGameEvent`,
//! `ZombieVillager.finishConversion`, `WitherSkullBlock.checkSpawn`
//! (`WitherSkullBlock`), `ItemEntity.playerTouch`,
//! `ItemStack.applyDamage`, `ServerPlayer.updateUsingItem`,
//! `ServerGamePacketListenerImpl.handleInteract`, `BeehiveBlock.playerDestroy`
//! `HoneyBlock.entityInside` and `ServerPlayer.onExplosionHit` /
//! `trackStartFallingPosition` (`ServerPlayer`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::advancements::{self, tree};
use beichen_server::gameplay::{health, mobs};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelAccess;
use mc_data::block::Block;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "AdvWired";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    // `handleMovePlayer` drops position claims until `markClientLoaded` (the `player_loaded`
    // packet after the first chunk batch, or the 60-tick timeout): a move sent before that is
    // silently ignored, which made the fall test depend on socket timing.
    srv.wait_client_loaded(N);
    (srv, c)
}

fn done(srv: &TestServer, eid: i32, id: &str) -> bool {
    let t = tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(&t, idx))
}

fn criterion_done(srv: &TestServer, eid: i32, id: &str, criterion: &str) -> bool {
    advancements::state_of(&srv.server, eid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done(criterion))
}

fn mob_eid(srv: &TestServer, kind: &str) -> Option<i32> {
    let kind = if kind.contains(':') { kind.to_string() } else { format!("minecraft:{kind}") };
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == kind && !e.removed)
        .map(|e| e.eid)
        .last()
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`: skeletons roll armour/enchantments there and a
    // zombie villager can be a baby (or a chicken jockey).
    srv.summon_plain(kind, x, y, z)
}

// ---------------------------------------------------------------------------
// GENERATE_LOOT — `BrushableBlockEntity.unpackLootTable` → `adventure/salvage_sherd`
// ---------------------------------------------------------------------------

const BRUSH_POS: BlockPos = BlockPos::new(2, 201, 0);
/// `minecraft:archaeology/desert_well` — one of the `salvage_sherd` criteria.
const TABLE: &str = "minecraft:archaeology/desert_well";

/// Step the server one tick at a time (pumping the client) until `done` holds.
fn run_until(
    srv: &mut TestServer,
    c: &mut FakeClient,
    limit: u32,
    done: impl Fn(&TestServer) -> bool,
) {
    for _ in 0..limit {
        if done(srv) {
            return;
        }
        c.sync(srv, 1);
    }
    assert!(done(srv), "the condition was not reached within {limit} ticks");
}

/// Look at the top face of the block and right-click it with the brush in hand
/// (`BrushItem.useOn`, `BrushItem`), as `brushable_block.rs` does.
fn start_brushing(srv: &mut TestServer, c: &mut FakeClient) {
    for _ in 0..200 {
        if srv.player(N).has_client_loaded() {
            break;
        }
        c.sync(srv, 1);
    }
    c.move_to(srv, 0.5, 201.0, 0.5, true);
    c.look_at(srv, Vec3::new(2.5, 202.0, 0.5));
    c.barrier(srv);
    c.place_at(srv, BRUSH_POS, beichen_world::blocks::dir::UP, Vec3::new(0.5, 1.0, 0.5));
}

#[test]
fn brushing_a_suspicious_block_completes_salvage_sherd() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let sand = Block::from_name("minecraft:suspicious_sand").expect("suspicious sand").default_state();
    srv.server.overworld_mut().world.set_block(BRUSH_POS, sand);
    srv.server
        .overworld_mut()
        .world
        .brushable_mut(BRUSH_POS)
        .expect("brushable block entity")
        .set_loot_table(TABLE, 7);
    srv.give(N, "brush", 1);
    start_brushing(&mut srv, &mut c);
    // Ten brush beats at `timeElapsed % 10 == 5` (`BrushItem`).
    run_until(&mut srv, &mut c, 400, |s| {
        s.block_name(BRUSH_POS) == "minecraft:sand"
    });
    // `unpackLootTable` fires `CriteriaTriggers.GENERATE_LOOT` with the block entity's table
    // (`BrushableBlockEntity`).
    assert!(
        criterion_done(&srv, pid, "minecraft:adventure/salvage_sherd", "desert_well"),
        "brushing with the desert_well table must complete its salvage_sherd criterion"
    );
}

// ---------------------------------------------------------------------------
// KILL_MOB_NEAR_SCULK_CATALYST — `CatalystListener.handleGameEvent`
// ---------------------------------------------------------------------------

const CATALYST: BlockPos = BlockPos::new(0, 201, 0);

#[test]
fn killing_a_mob_near_a_sculk_catalyst_completes_the_advancement() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, -6.5, 201.0, 0.5);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let catalyst = Block::from_name("minecraft:sculk_catalyst").expect("catalyst").default_state();
        ctx.set_block(CATALYST, catalyst, beichen_world::update::flags::UPDATE_ALL);
    }
    let skeleton = summon(&mut srv, "skeleton", 3.5, 201.0, 0.5);
    // `LivingEntity.die` resolves the killer's `KILL_MOB_NEAR_SCULK_CATALYST` criterion with
    // the catalyst in range (`SculkCatalystBlockEntity`).
    let src = health::mk_simple_source("minecraft:player_attack");
    assert!(
        mobs::hurt_mob(&mut srv.server, skeleton, &src, 100.0, Some(pid)),
        "the skeleton takes the killing blow"
    );
    assert!(
        done(&srv, pid, "minecraft:adventure/kill_mob_near_sculk_catalyst"),
        "a mob death beside a catalyst must award the advancement"
    );
}

// ---------------------------------------------------------------------------
// SUMMONED_ENTITY — `WitherSkullBlock.checkSpawn` → `nether/summon_wither`
// ---------------------------------------------------------------------------

#[test]
fn forming_a_wither_completes_summon_wither() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let y = 205;
    for x in 4..=6 {
        let out = srv.cmd(&format!("setblock {x} {y} 4 minecraft:soul_sand"));
        assert!(!out.contains("Failed"), "soul sand setblock: {out}");
    }
    srv.cmd(&format!("setblock 5 {} 4 minecraft:soul_sand", y - 1));
    for x in 4..=6 {
        let out = srv.cmd(&format!("setblock {x} {} 4 minecraft:wither_skeleton_skull", y + 1));
        assert!(!out.contains("Failed"), "skull setblock: {out}");
    }
    let spawned = mobs::wither::check_spawn(&mut srv.server, LevelId(0), BlockPos::new(6, y + 1, 4));
    assert!(spawned, "the pattern did not spawn a wither");
    // `WitherSkullBlock.checkSpawn` sweeps players within the wither's inflated box
    // (`WitherSkullBlock`) and raises `SUMMONED_ENTITY`.
    assert!(
        done(&srv, pid, "minecraft:nether/summon_wither"),
        "the summoning player must be awarded nether/summon_wither"
    );
}

// ---------------------------------------------------------------------------
// SUMMONED_ENTITY — `CarvedPumpkinBlock.trySpawnGolem` (`CarvedPumpkinBlock`)
// ---------------------------------------------------------------------------

/// Place a carved pumpkin on the top face of `below` through the real
/// `useItemOn` placement path (`BlockItem.place` → `CarvedPumpkinBlock.onPlace`).
fn place_pumpkin(srv: &mut TestServer, c: &mut FakeClient, below: BlockPos) {
    c.place_at(srv, below, beichen_world::blocks::dir::UP, Vec3::new(0.5, 1.0, 0.5));
    c.barrier(srv);
}

fn cleared(srv: &TestServer, pos: BlockPos) -> bool {
    srv.block_name(pos) == "minecraft:air"
}

#[test]
fn forming_each_golem_pattern_spawns_the_golem_and_summon_iron_golem_is_awarded() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.ensure_chunks(BlockPos::new(20, 201, 0), 2);
    srv.give(N, "carved_pumpkin", 3);
    c.hold(&mut srv, "carved_pumpkin");

    // --- snow pattern `^/##` (`getOrCreateSnowGolemFull`) -------
    srv.cmd("setblock 10 200 0 minecraft:snow_block");
    srv.cmd("setblock 10 199 0 minecraft:snow_block");
    srv.tp(N, 10.5, 201.0, 1.5);
    c.sync(&mut srv, 2);
    place_pumpkin(&mut srv, &mut c, BlockPos::new(10, 200, 0));
    let snow = mob_eid(&srv, "minecraft:snow_golem").expect("snow golem");
    srv.tick_until("the snow golem is spawned", 40, |s| {
        s.entity_of(snow).is_some_and(|e| e.pos.y < 200.0)
    });
    assert!(cleared(&srv, BlockPos::new(10, 200, 0)), "the snow body is cleared");
    assert!(cleared(&srv, BlockPos::new(10, 199, 0)), "the snow base is cleared");
    assert!(cleared(&srv, BlockPos::new(10, 201, 0)), "the pumpkin cell is cleared");

    // --- copper pattern `^/#` (`getOrCreateCopperGolemFull`) ---
    // A waxed weathered copper block exercises the `WAX_OFF_BY_BLOCK` branch of
    // `getWeatherStateFromPattern`; the copper cell becomes the
    // same-stage waxed copper chest (`replaceCopperBlockWithChest`).
    srv.cmd("setblock 20 200 0 minecraft:waxed_weathered_copper");
    srv.tp(N, 20.5, 201.0, 1.5);
    c.sync(&mut srv, 2);
    place_pumpkin(&mut srv, &mut c, BlockPos::new(20, 200, 0));
    let copper = mob_eid(&srv, "minecraft:copper_golem").expect("copper golem");
    srv.tick_until("the copper golem is spawned", 40, |s| {
        s.entity_of(copper).is_some()
    });
    let weather = match srv.server.entity_of(copper).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match &mob.variant {
            MobVariant::CopperGolem { weather_state, .. } => *weather_state,
            _ => panic!("copper golem variant"),
        },
        _ => panic!("copper golem entity"),
    };
    assert_eq!(weather, 2, "waxed weathered copper → WEATHERED (2)");
    assert!(cleared(&srv, BlockPos::new(20, 201, 0)), "the pumpkin cell is cleared");
    assert_eq!(
        srv.block_name(BlockPos::new(20, 200, 0)),
        "minecraft:waxed_weathered_copper_chest",
        "the copper cell becomes its copper chest"
    );

    // --- iron pattern `~^~/###/~#~` (`getOrCreateIronGolemFull`)
    srv.ensure_chunks(BlockPos::new(30, 201, 0), 2);
    for pos in [(29, 200, 0), (30, 200, 0), (31, 200, 0), (30, 199, 0)] {
        let out = srv.cmd(&format!("setblock {} {} {} minecraft:iron_block", pos.0, pos.1, pos.2));
        assert!(!out.contains("Failed"), "iron block setblock: {out}");
    }
    srv.tp(N, 28.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    place_pumpkin(&mut srv, &mut c, BlockPos::new(30, 200, 0));
    let iron = mob_eid(&srv, "minecraft:iron_golem").expect("iron golem");
    srv.tick_until("the iron golem is spawned", 40, |s| s.entity_of(iron).is_some());
    let player_created = match srv.server.entity_of(iron).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match &mob.variant {
            MobVariant::IronGolem { player_created, .. } => *player_created,
            _ => panic!("iron golem variant"),
        },
        _ => panic!("iron golem entity"),
    };
    assert!(player_created, "the pattern golem is player created");
    assert!(cleared(&srv, BlockPos::new(30, 201, 0)), "the pumpkin cell is cleared");
    assert!(
        done(&srv, pid, "minecraft:adventure/summon_iron_golem"),
        "placing the pumpkin must award adventure/summon_iron_golem"
    );
}

// ---------------------------------------------------------------------------
// CURED_ZOMBIE_VILLAGER — `ZombieVillager.finishConversion`
// ---------------------------------------------------------------------------

#[test]
fn curing_a_zombie_villager_completes_the_cure_advancement() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    let zv = summon(&mut srv, "minecraft:zombie_villager", 2.5, 201.0, 0.5);
    // The conversion timer normally starts from the golden-apple interaction with a weakened
    // zombie villager (`ZombieVillager`); the countdown itself is what completes
    // the cure, so the test starts it in place (the 3600-6000 tick wait is not test material).
    {
        let Some(e) = srv.server.entity_of_mut(zv) else { panic!("zombie villager") };
        let EntData::Mob(mob) = &mut e.data else { panic!("mob data") };
        let MobVariant::ZombieVillager { conversion_time, conversion_starter, .. } = &mut mob.variant
        else {
            panic!("zombie villager variant")
        };
        *conversion_time = 1;
        *conversion_starter = Some(uuid);
    }
    mobs::zombie::conversion_tick(&mut srv.server, zv);
    assert_eq!(
        srv.server.entity_of(zv).map(|e| e.kind.type_name()),
        Some("minecraft:villager"),
        "the finished conversion swaps the zombie for a villager"
    );
    assert!(
        done(&srv, pid, "minecraft:story/cure_zombie_villager"),
        "the converting player must be awarded story/cure_zombie_villager"
    );
}

// ---------------------------------------------------------------------------
// PLAYER_INTERACTED_WITH_ENTITY — `ServerGamePacketListenerImpl.handleInteract`
// ---------------------------------------------------------------------------

#[test]
fn feeding_tnt_to_a_sulfur_cube_completes_uh_oh() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let cube = summon(&mut srv, "minecraft:sulfur_cube", 2.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.give(N, "tnt", 1);
    c.hold(&mut srv, "tnt");
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);
    // `SulfurCube.mobInteract` swallows the explosive (`SulfurCube`), and
    // `handleInteract` gives the interaction award the held stack; the `give_tnt_directly`
    // criterion matches the sulfur cube.
    assert!(
        criterion_done(&srv, pid, "minecraft:husbandry/uh_oh", "give_tnt_directly"),
        "handing TNT to a sulfur cube must complete give_tnt_directly"
    );
}

// ---------------------------------------------------------------------------
// ITEM_DURABILITY_CHANGED — `ItemStack.applyDamage` → `nether/ride_strider`
// ---------------------------------------------------------------------------

#[test]
fn using_a_warped_fungus_on_a_stick_while_riding_a_strider_completes_ride_strider() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // A 7x7 lava pool gives the strider a surface to stand on (`strider_stands_on_lava_…`).
    srv.cmd("fill 3 200 3 9 200 9 minecraft:lava");
    let out = srv.cmd("summon minecraft:strider 6.5 203.0 6.5 {Age:0}");
    assert!(out.contains("Summoned"), "strider summon: {out}");
    let strider = mob_eid(&srv, "minecraft:strider").expect("strider");
    srv.tick_until("the strider lands on the lava surface", 140, |s| {
        s.entity_of(strider).is_some_and(|e| e.on_ground && e.pos.y > 200.9)
    });
    // Saddle it (`Strider.mobInteract` → `interactLivingEntity`, `Strider`), then
    // mount with an empty hand (`try_mount`, the `isSaddled` path).
    srv.give(N, "saddle", 1);
    c.hold(&mut srv, "saddle");
    c.move_to(&mut srv, 6.5, 203.0, 6.5, false);
    c.interact_entity(&mut srv, strider, 0);
    c.sync(&mut srv, 3);
    c.interact_entity(&mut srv, strider, 0);
    srv.tick_until("the player rides the strider", 40, |s| {
        s.players.players.get(&pid).is_some_and(|p| p.vehicle == Some(strider))
    });
    // `WarpedFungusOnAStickItem.use` boosts and damages the stick by 1 while riding
    // (`ItemStack.hurtAndBreak(1)`) → `ITEM_DURABILITY_CHANGED` with the strider vehicle
    // predicate (`nether/ride_strider`).
    srv.give(N, "warped_fungus_on_a_stick", 1);
    c.hold(&mut srv, "warped_fungus_on_a_stick");
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert!(
        done(&srv, pid, "minecraft:nether/ride_strider"),
        "damaging the fungus stick on a strider must award nether/ride_strider"
    );
}

// ---------------------------------------------------------------------------
// THROWN_ITEM_PICKED_UP_BY_ENTITY — `ItemEntity.playerTouch` → `husbandry/uh_oh`
// ---------------------------------------------------------------------------

#[test]
fn a_sulfur_cube_picking_up_a_thrown_stack_completes_uh_oh() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let cube = summon(&mut srv, "minecraft:sulfur_cube", 3.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.give(N, "tnt", 1);
    let flat = c.hold(&mut srv, "tnt");
    // Throw it at the cube: the toss uses the client's look direction
    // (`ServerboundPlayerActionPacket` drop, `Player.drop`).
    c.look_at(&mut srv, Vec3::new(3.5, 201.5, 0.5));
    c.toss_stack(&mut srv, flat);
    srv.tick_until("the cube swallows the thrown stack", 80, |s| {
        s.entity_of(cube).is_some_and(|e| match &e.data {
            EntData::Mob(mob) => !mob.living.equipment[beichen_player::entity::living::SLOT_BODY].is_empty(),
            _ => false,
        })
    });
    // `Mob.pickUpItem` runs `onItemPickup` before the shrink, and the item remembers its
    // thrower (`ItemEntity.getOwner`), so the thrower's criterion fires
    // (`ItemEntity`).
    assert!(
        criterion_done(&srv, pid, "minecraft:husbandry/uh_oh", "pick_up_dropped_tnt"),
        "a sulfur cube picking up the thrown stack must complete pick_up_dropped_tnt"
    );
}
// ---------------------------------------------------------------------------
// BEE_NEST_DESTROYED — `BeehiveBlock.playerDestroy` → husbandry/silk_touch_nest
// ---------------------------------------------------------------------------

const NEST: BlockPos = BlockPos::new(3, 201, 1);

/// Store `n` nectarless bees in the hive at `pos` (`BeehiveBlockEntity.addOccupant`), bypassing
/// the bee-entry path so the stored count is exactly what the test wants. The 100k-tick floor
/// keeps them inside for the whole test.
fn seed_bees(srv: &mut TestServer, pos: BlockPos, n: usize) {
    use beichen_world::beehive::Occupant;
    let level = srv.server.overworld_mut();
    level.world.ensure_beehive(pos);
    for _ in 0..n {
        let mut nbt = mc_nbt::Compound::new();
        nbt.insert("id", mc_nbt::Tag::String("minecraft:bee".into()));
        nbt.insert("HasNectar", mc_nbt::Tag::Byte(0));
        level.world.beehive_mut(pos).expect("hive").store_bee(Occupant {
            entity_nbt: nbt,
            ticks_in_hive: 0,
            min_ticks_in_hive: 100_000,
        });
    }
}

#[test]
fn breaking_a_bee_nest_with_three_bees_and_silk_touch_completes_silk_touch_nest() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 2.5, 201.0, 1.5);
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:bee_nest[honey_level=0,facing=north]",
        NEST.x, NEST.y, NEST.z
    ));
    assert!(!out.contains("Failed"), "bee nest setblock: {out}");
    seed_bees(&mut srv, NEST, 3);
    srv.cmd(&format!(
        "give {N} minecraft:diamond_pickaxe[enchantments={{\"minecraft:silk_touch\":1}}] 1"
    ));
    srv.player_mut(N).inventory.selected = 0;
    // `BeehiveBlock.playerDestroy`: silk touch keeps the bees in the item and the
    // trigger still runs with the pre-release occupant count.
    beichen_server::gameplay::blocks::break_block(&mut srv.server, pid, NEST);
    assert!(
        criterion_done(&srv, pid, "minecraft:husbandry/silk_touch_nest", "silk_touch_nest"),
        "a silk-touch break of a bee_nest holding three bees must complete silk_touch_nest"
    );
}

// ---------------------------------------------------------------------------
// SLIDE_DOWN_BLOCK — `HoneyBlock.entityInside` → adventure/honey_block_slide
// ---------------------------------------------------------------------------

#[test]
fn sliding_down_the_side_of_a_honey_block_completes_honey_block_slide() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    let out = srv.cmd("setblock 2 205 0 minecraft:honey_block");
    assert!(!out.contains("Failed"), "honey setblock: {out}");
    // Hugging the honey block: its collision shape is the vanilla 14/16-wide, 15/16-tall column
    // (`HoneyBlock.SHAPE`), so a box at x 2.94..3.54 sits inside the (2, 205, 0) cell by 0.06
    // without colliding. `isSlidingDown` wants the center > 0.4375 + 0.3 = 0.7375 from the cell
    // middle (|2.5 - 3.24| = 0.74) and the feet under the 15/16 top (205.6 <= 205.9375).
    srv.tp(N, 3.24, 205.6, 0.5);
    c.sync(&mut srv, 2);
    let mut slid = false;
    for _ in 0..60 {
        {
            let p = srv.player_mut(N);
            p.on_ground = false;
            p.delta = Vec3::new(0.0, -0.5, 0.0);
        }
        srv.tick();
        if done(&srv, pid, "minecraft:adventure/honey_block_slide") {
            slid = true;
            break;
        }
    }
    assert!(
        slid,
        "sliding down the honey column must complete adventure/honey_block_slide"
    );
}

// ---------------------------------------------------------------------------
// FALL_AFTER_EXPLOSION — `ServerPlayer.onExplosionHit` +
// `trackStartFallingPosition` → adventure/who_needs_rockets
// ---------------------------------------------------------------------------

#[test]
fn a_wind_charge_launch_completes_who_needs_rockets() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    // A wind charge burst against the platform beside the player
    // (`AbstractWindCharge.explode` → `level().explode(this, …)`); the blast records the
    // impact position and the charge as the cause for every player it reaches.
    let item = mc_data::item::Item::from_name("minecraft:wind_charge").expect("wind charge");
    let charge = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge,
            owner: Some(pid),
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        Vec3::new(1.5, 201.6, 0.5),
        Vec3::new(0.0, -1.5, 0.0),
        0.0,
        90.0,
        Some(pid),
    );
    srv.tick_until("the wind charge bursts on the platform", 20, |s| {
        s.entity_of(charge).is_none()
    });
    let impact = srv
        .player(N)
        .current_explosion_impact_pos
        .expect("onExplosionHit records the blast position for the player it reaches");
    assert!(
        srv.player(N).current_explosion_cause.is_some(),
        "the wind charge is recorded as the explosion's cause"
    );
    // Wind-charge knockback carries the player away from the blast; the fall then starts above
    // the impact point, which `who_needs_rockets` wants by at least 7 blocks (`distance.y`).
    srv.tp(N, 0.5, impact.y + 9.0, 0.5);
    // The teleport ack must be applied before the move packet, or the move is ignored while
    // `updateAwaitingTeleport` gates position updates.
    c.barrier(&mut srv);
    c.move_to(&mut srv, 0.5, impact.y + 8.9, 0.5, false);
    // The client's socket ferry can take tens of ticks under load; wait for the move rather
    // than assuming it was dispatched in the same tick it was queued.
    let t = tree();
    let idx = t.index_of("minecraft:adventure/who_needs_rockets").expect("advancement");
    srv.tick_until("the fall starts above the blast", 200, |s| {
        advancements::state_of(s, pid).is_some_and(|st| st.is_done(&t, idx))
    });
    assert!(
        done(&srv, pid, "minecraft:adventure/who_needs_rockets"),
        "a fall starting above a wind-charge blast must complete adventure/who_needs_rockets"
    );
}

// ---------------------------------------------------------------------------
// RIDE_ENTITY_IN_LAVA — `ServerPlayer.trackEnteredOrExitedLavaOnVehicle`
// ---------------------------------------------------------------------------

#[test]
fn riding_a_strider_50_blocks_through_overworld_lava_completes_ride_strider_in_overworld_lava() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    // A 70-block lava channel (stone floor so the source blocks stay put) is long enough for
    // `ride_entity_in_lava`'s 50-block horizontal distance predicate.
    srv.ensure_chunks(BlockPos::new(70, 201, 0), 4);
    let out = srv.cmd("fill 38 199 -2 108 199 2 minecraft:stone");
    assert!(!out.contains("Failed"), "floor fill: {out}");
    let out = srv.cmd("fill 38 200 -2 108 200 2 minecraft:lava");
    assert!(!out.contains("Failed"), "lava fill: {out}");
    srv.tp(N, 41.5, 203.0, 0.5);
    c.sync(&mut srv, 2);
    // The NBT form skips `finalizeSpawn` (`SummonCommand`). The plain form rolls a jockey on the level stream
    // (`Strider.finalizeSpawn`, `Strider`): a zombified piglin rider or a baby strider mounts it and changes
    // the run, and which one depends on the RNG state that chunk loading timing reaches. This test is about the lava ride.
    let out = srv.cmd("summon minecraft:strider 41.5 203.0 0.5 {}");
    assert!(out.contains("Summoned"), "summon strider: {out}");
    let strider = mob_eid(&srv, "minecraft:strider").expect("the summoned strider");
    srv.tick_until("the strider lands on the lava surface", 160, |s| {
        s.entity_of(strider).is_some_and(|e| e.on_ground && e.pos.y > 200.9)
    });
    srv.give(N, "saddle", 1);
    c.hold(&mut srv, "saddle");
    c.move_to(&mut srv, 41.5, 203.0, 0.5, false);
    c.interact_entity(&mut srv, strider, 0);
    c.sync(&mut srv, 3);
    c.interact_entity(&mut srv, strider, 0);
    srv.tick_until("the player rides the strider", 40, |s| {
        s.players.players.get(&pid).is_some_and(|p| p.vehicle == Some(strider))
    });
    // `Strider.getControllingPassenger` requires both a saddle and holding a
    // `warped_fungus_on_a_stick` (`steer::controlling_player_rider`, #23).
    srv.give(N, "warped_fungus_on_a_stick", 1);
    c.hold(&mut srv, "warped_fungus_on_a_stick");
    assert!(
        !done(&srv, pid, "minecraft:nether/ride_strider_in_overworld_lava"),
        "the trigger needs 50 blocks of lava travel"
    );
    // Drive the strider one block per claim down the channel: `handleMoveVehicle` anchors each
    // claim on the server's current vehicle position, and `trackEnteredOrExitedLavaOnVehicle`
    // re-fires with the lava-entry position every in-lava tick.
    let mut x = srv.server.entity_of(strider).map(|e| e.feet_pos().x).unwrap_or(41.5);
    for _ in 0..56 {
        x += 1.0;
        let feet = srv.server.entity_of(strider).map(|e| e.feet_pos()).unwrap_or(Vec3 {
            x,
            y: 200.5,
            z: 0.5,
        });
        c.move_vehicle(&mut srv, x, feet.y, feet.z, 0.0, 0.0);
    }
    assert!(
        done(&srv, pid, "minecraft:nether/ride_strider_in_overworld_lava"),
        "riding 50 blocks through overworld lava must complete nether/ride_strider_in_overworld_lava"
    );
}

// ---------------------------------------------------------------------------
// AVOID_VIBRATION — `VibrationSystem.User.isValidVibration` sneak branch
// ---------------------------------------------------------------------------

#[test]
fn sneaking_past_a_sculk_sensor_completes_avoid_vibration() {
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // A fresh sensor on the stone platform, two blocks from the player: the sneak STEP is
    // suppressed and the sensor's `canTriggerAvoidVibration` branch queues the player.
    let out = srv.cmd("setblock 2 201 0 minecraft:sculk_sensor");
    assert!(!out.contains("Failed"), "sensor setblock: {out}");
    c.sync(&mut srv, 2);
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 1);
    for z in 1..=3 {
        c.move_to(&mut srv, 0.5, 201.0, z as f64 + 0.5, true);
        c.sync(&mut srv, 1);
    }
    let t = tree();
    let idx = t.index_of("minecraft:adventure/avoid_vibration").expect("advancement");
    srv.tick_until("avoid_vibration fires", 60, |s| {
        advancements::state_of(s, pid).is_some_and(|st| st.is_done(&t, idx))
    });
    assert!(
        done(&srv, pid, "minecraft:adventure/avoid_vibration"),
        "sneaking within a sculk sensor's range must complete adventure/avoid_vibration"
    );
}
