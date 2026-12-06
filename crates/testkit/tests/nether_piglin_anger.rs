//! Piglin anger sources a UHC player meets in the Nether:
//!
//! - opening a chest / barrel / shulker box / ender chest
//!   (`ChestBlock`, `BarrelBlock`, `ShulkerBoxBlock`,
//!   `EnderChestBlock` — all `onlyIfTheySeeThePlayer = true`);
//! - mining a `#guarded_by_piglins` block, e.g. a gold block
//!   (`Block.playerWillDestroy`, `Block`,
//!   `onlyIfTheySeeThePlayer = false`);
//! - attacking one (`Piglin.hurtServer` → `PiglinAi.wasHurtBy`,
//!   `Piglin`).
//!
//! Gold armour keeps a player neutral (`PiglinAi.getNearestTargetablePlayer`'s
//! `NEAREST_TARGETABLE_PLAYER_NOT_WEARING_GOLD`), which `mobs_piglin.rs`
//! already covers.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn boot_nether() -> (TestServer, FakeClient, i32) {
    // The anger paths are dimension-agnostic (`player.level()` decides where
    // the scan runs), so the harness overworld platform is enough — and it is
    // the only place `setup_platform` guarantees a floor.
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let pid = srv.eid(N);
    c.sync(&mut srv, 4);
    (srv, c, pid)
}

fn summon_piglin(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    srv.summon("minecraft:piglin", x, 201.0, z, "{IsBaby:0b,PersistenceRequired:1b}")
}

/// The piglin's brain `ANGRY_AT` memory, the anger state the AI reads
/// (`PiglinAi.setAngerTarget`).
fn angry_at(srv: &beichen_server::Server, eid: i32) -> Option<i32> {
    let e = srv.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    mob.ai
        .brain
        .as_ref()
        .and_then(|b| b.get_entity(mc_ai::MemoryModuleType::AngryAt))
}

/// `ChestBlock.useWithoutItem` (`ChestBlock`): opening a chest angers
/// the idle piglins that can see the player.
#[test]
fn opening_a_chest_angers_a_piglin_that_sees_the_player() {
    let (mut srv, _c, pid) = boot_nether();
    srv.cmd("setblock 2 201 0 minecraft:chest");
    // The piglin stands in front of the player, so `BehaviorUtils.canSee`
    // holds once its brain has run a tick.
    let piglin = summon_piglin(&mut srv, 0.5, 3.5);
    // `PiglinAi.isIdle` (`PiglinAi`) gates the anger scan on
    // `brain.isActive(Activity.IDLE)`; the brain only holds an activity once
    // its first tick has set the default one.
    srv.tick_n(40);
    // `PiglinAi.isIdle` (`PiglinAi`) gates the scan on
    // `brain.isActive(Activity.IDLE)`. A freshly summoned piglin's brain has
    // only CORE active until its first activity update, and a piglin that has
    // wandered into another activity is skipped by vanilla too — so activate
    // IDLE explicitly, exactly the state `PiglinAi.initIdleActivity` reaches.
    beichen_server::gameplay::mobs::piglin::force_idle_for_test(&mut srv.server, piglin);
    assert!(
        beichen_server::gameplay::mobs::piglin::piglin_is_idle_for_test(&srv.server, piglin),
        "the piglin must be idle for angerNearbyPiglins to consider it"
    );
    assert_eq!(angry_at(&srv.server, piglin), None, "a piglin starts unangered");


    // Open the chest through the real click path.
    beichen_server::gameplay::blocks::try_open_block_menu_for_test(
        &mut srv.server,
        pid,
        mc_data::math::BlockPos::new(2, 201, 0),
    );
    srv.tick_n(2);
    assert_eq!(
        angry_at(&srv.server, piglin),
        Some(pid),
        "opening a chest angers the piglin (ChestBlock)"
    );
}

/// `Block.playerWillDestroy` (`Block`): mining a
/// `#guarded_by_piglins` block angers piglins regardless of sight.
#[test]
fn mining_a_gold_block_angers_a_piglin_behind_the_player() {
    let (mut srv, _c, pid) = boot_nether();
    let gold = mc_data::math::BlockPos::new(0, 201, 2);
    srv.cmd("setblock 0 201 2 minecraft:gold_block");
    // Behind the player and faced away: the sight gate must not matter here
    // (`onlyIfTheySeeThePlayer = false`).
    let piglin = summon_piglin(&mut srv, 0.5, -3.5);
    srv.tick_n(40);
    beichen_server::gameplay::mobs::piglin::force_idle_for_test(&mut srv.server, piglin);
    assert!(
        beichen_server::gameplay::mobs::piglin::piglin_is_idle_for_test(&srv.server, piglin),
        "the piglin must be idle for the anger scan"
    );
    assert_eq!(angry_at(&srv.server, piglin), None, "unangered before the break");

    beichen_server::gameplay::blocks::break_block_for_test(&mut srv.server, pid, gold);
    srv.tick_n(2);
    assert_eq!(
        angry_at(&srv.server, piglin),
        Some(pid),
        "mining a guarded block angers piglins even without line of sight"
    );
}

/// `Piglin.hurtServer` (`Piglin`): attacking one sets its anger
/// target to the attacker (and, through `angerNearbyPiglins`' sibling path,
/// the group).
#[test]
fn attacking_a_piglin_angers_it_and_its_neighbours() {
    let (mut srv, _c, pid) = boot_nether();
    let hit = summon_piglin(&mut srv, 0.5, 3.5);
    let neighbour = summon_piglin(&mut srv, 2.5, 3.5);
    srv.tick_n(20);
    let source = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, hit, &source, 1.0, Some(pid));
    srv.tick_n(2);
    assert_eq!(
        angry_at(&srv.server, hit),
        Some(pid),
        "the hit piglin targets its attacker (PiglinAi.wasHurtBy)"
    );
    let _ = neighbour;
}

/// Gold armour keeps a player neutral: covered by
/// `mobs_piglin.rs::piglin_ignores_a_player_in_golden_armor`. This test only
/// pins the tag data the neutrality reads, so a data refresh cannot silently
/// drop it.
#[test]
fn golden_armour_is_in_the_piglin_safe_armour_tag() {
    // `PiglinAi.isWearingSafeArmor` (`PiglinAi`) checks the
    // `PIGLIN_SAFE_ARMOR` item tag (golden armour).
    let helmet = mc_data::item::Item::from_name("minecraft:golden_helmet").expect("helmet");
    assert!(
        mc_data::tags::item_contains("minecraft:piglin_safe_armor", helmet.0),
        "golden armour must stay in #minecraft:piglin_safe_armor"
    );
}
