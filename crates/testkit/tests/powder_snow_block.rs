//! `PowderSnowBlock` (`PowderSnowBlock`)
//! — the powder snow block:
//! - `getCollisionShape` (`PowderSnowBlock`): empty for anything
//!   that is not `canEntityWalkOnPowderSnow` ( — leather boots /
//!   `powder_snow_walkable_mobs`) and above it, a 0.9-high shape for a
//!   `fallDistance > 2.5` fall (`FALLING_COLLISION_SHAPE`), the full
//!   shape for a walking entity (`context.isAbove && !isDescending`).
//! - `entityInside`: `makeStuckInBlock(0.9, 1.5, 0.9)`
//!   (`Entity` — resets the fall distance, scales the next
//!   move), a burning entity destroys the block, and the
//!   `FREEZE`/`EXTINGUISH` effects (`InsideBlockEffectType`) build
//!   `ticksFrozen` (`LivingEntity`: 1.0 `freeze` every 40
//!   ticks once `ticksFrozen >= 140`, thaw 2/tick outside).
//! - `BucketPickup.pickupBlock` + `SolidBucketItem`
//!   (`SolidBucketItem`, `Items`): the bucket
//!   roundtrip.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

const N: &str = "SnowBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn slot(name: &str) -> mc_protocol::item::Slot {
    mc_protocol::item::Slot(Some(mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name(name).expect(name),
        count: 1,
        patch: Default::default(),
    }))
}

#[test]
fn bucket_roundtrip_places_and_picks_up_powder_snow() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "powder_snow_bucket", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "powder_snow_bucket");

    // `SolidBucketItem.useOn` (`SolidBucketItem`) places the
    // `Blocks.POWDER_SNOW` block (`BlockItem.useOn`) and hands back
    // `BucketItem.getEmptySuccessItem` (`BucketItem`).
    let base = BlockPos::new(2, 200, 0);
    c.place(&mut srv, base, 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 201, 0)).block().name(),
        "minecraft:powder_snow",
        "the bucket places the block"
    );
    assert_eq!(srv.count_item(N, "bucket"), 1, "survival hands back an empty bucket");
    assert_eq!(srv.count_item(N, "powder_snow_bucket"), 0);

    // `BucketItem.use`'s `content == Fluids.EMPTY` fallback over
    // `BucketPickup.pickupBlock` (`BucketItem`) refills it.
    c.hold(&mut srv, "bucket");
    c.look_at(&mut srv, Vec3::new(2.5, 201.5, 0.5));
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 201, 0)).block().name(),
        "minecraft:air",
        "pickupBlock clears the cell"
    );
    assert_eq!(srv.count_item(N, "powder_snow_bucket"), 1, "the bucket refills");
    assert_eq!(srv.count_item(N, "bucket"), 0);
}

#[test]
fn leather_boots_walk_on_the_block_and_bare_feet_sink() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:powder_snow");
    srv.tick_n(2);

    // Bare feet: downward claims pass through (`move` packets run the
    // server's collision sim) and land on the stone floor at 201.0.
    srv.tp(N, 2.5, 204.0, 0.5);
    c.sync(&mut srv, 2);
    let mut y = 204.0;
    for _ in 0..12 {
        y -= 0.3;
        c.move_to(&mut srv, 2.5, y, 0.5, false);
    }
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).pos.y < 201.5,
        "bare feet sink through the snow, y = {}",
        srv.player(N).pos.y
    );

    // Leather boots (`PowderSnowBlock.canEntityWalkOnPowderSnow`,
    // wired through `Player.canWalkOnPowderSnow` into the move's
    // `EntityCollisionContext`): the same claims never enter the block.
    *srv.player_mut(N).inventory.armor_mut(3) = slot("minecraft:leather_boots");
    srv.tp(N, 2.5, 204.0, 0.5);
    c.sync(&mut srv, 2);
    let mut y = 204.0;
    for _ in 0..12 {
        y -= 0.3;
        c.move_to(&mut srv, 2.5, y, 0.5, false);
    }
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).pos.y >= 201.98,
        "leather boots stay on top, y = {}",
        srv.player(N).pos.y
    );
}

#[test]
fn freeze_builds_up_thaws_and_hurts_once_full() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:powder_snow");
    // Low food: natural regeneration would mask the freeze hits.
    srv.set_food(N, 6, 0.0);
    srv.tp(N, 2.5, 201.2, 0.5);
    c.sync(&mut srv, 2);

    // `InsideBlockEffectType.FREEZE` (`InsideBlockEffectType`):
    // +1 tick of `ticksFrozen` per tick inside.
    srv.tick_n(50);
    let frozen = srv.player(N).ticks_frozen;
    assert!((45..=52).contains(&frozen), "1/tick buildup inside, got {frozen}");

    // Thaw: 2 per tick outside (`LivingEntity`).
    srv.tp(N, 8.5, 203.0, 0.5);
    c.sync(&mut srv, 2);
    srv.tick_n(10);
    let thawed = srv.player(N).ticks_frozen;
    assert!(thawed <= frozen - 20, "thaws ~2/tick outside: {frozen} -> {thawed}");

    // Back inside: the buildup caps at `BASE_TICKS_REQUIRED_TO_FREEZE` = 140
    // (`Entity`) and every 40th tick while full costs 1.0 `freeze`
    // (`LivingEntity`).
    srv.tp(N, 2.5, 201.2, 0.5);
    c.sync(&mut srv, 2);
    let before = srv.health(N);
    srv.tick_n(200);
    assert_eq!(srv.player(N).ticks_frozen, 140, "the buildup caps at 140");
    assert!(srv.health(N) < before, "freeze damage lands once full ({before} -> {})", srv.health(N));
}

#[test]
fn freezing_effect_builds_one_per_tick_then_thaws_on_expiry() {
    let (mut srv, _client) = boot();
    srv.cmd(&format!("effect give {N} minecraft:freezing 3 2 true"));
    srv.tick_n(59);
    assert_eq!(srv.player(N).ticks_frozen, 59);
    srv.tick_n(1);
    assert_eq!(srv.player(N).ticks_frozen, 58);
    srv.tick_n(1);
    assert_eq!(srv.player(N).ticks_frozen, 56);
}

#[test]
fn freeze_immune_wearables_never_freeze() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:powder_snow");
    // `LivingEntity.canFreeze` (`LivingEntity`): leather is
    // `freeze_immune_wearables` — no buildup at all.
    *srv.player_mut(N).inventory.armor_mut(1) = slot("minecraft:leather_chestplate");
    srv.tp(N, 2.5, 201.2, 0.5);
    c.sync(&mut srv, 2);
    srv.tick_n(60);
    assert_eq!(srv.player(N).ticks_frozen, 0, "leather armour blocks the freeze");
}

#[test]
fn burning_entity_is_extinguished_and_eats_the_block() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:powder_snow");
    srv.tp(N, 2.5, 201.2, 0.5);
    srv.player_mut(N).fire_ticks = 60;
    srv.player_mut(N).fall_distance = 5.0;
    c.sync(&mut srv, 1);
    srv.tick_n(1);
    // `runBefore(EXTINGUISH, …)` (`PowderSnowBlock`): the burning
    // player destroys the block (the `instanceof Player` arm skips the
    // `MOB_GRIEFING` gate).
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 201, 0)).block().name(),
        "minecraft:air",
        "the burning entity destroys the powder snow"
    );
    // `InsideBlockEffectType.EXTINGUISH` = `clearFire`, and
    // `makeStuckInBlock` resets the fall distance (`Entity`).
    assert_eq!(srv.player(N).fire_ticks, 0, "EXTINGUISH clears the fire");
    assert_eq!(srv.player(N).fall_distance, 0.0, "makeStuckInBlock resets the fall");
}

#[test]
fn leather_horse_armor_prevents_powder_snow_freezing() {
    use beichen_player::entity::living::SLOT_BODY;
    use beichen_player::entity::store::EntData;

    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    srv.setup_platform();
    srv.ensure_chunks(BlockPos::new(10, 200, 0), 2);
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 205.0, 0.5);
    srv.tick_n(2);
    // Three isolated 3x3x3 powder snow chambers at y=201..=203 over solid stone at y=200.
    for cx in [0_i32, 10, 20] {
        srv.cmd(&format!("fill {} 200 -1 {} 200 1 minecraft:stone", cx - 1, cx + 1));
        srv.cmd(&format!("fill {} 201 -1 {} 203 1 minecraft:powder_snow", cx - 1, cx + 1));
    }

    let bare = srv.summon_eid("minecraft:horse", 0.5, 201.0, 0.5, "{NoAI:1b,Health:30f,attributes:[{id:\"minecraft:max_health\",base:30.0}]}");
    let iron = srv.summon_eid(
        "minecraft:horse",
        10.5,
        201.0,
        0.5,
        "{NoAI:1b,Health:30f,attributes:[{id:\"minecraft:max_health\",base:30.0}],equipment:{body:{id:\"minecraft:iron_horse_armor\",count:1}}}",
    );
    let leather = srv.summon_eid(
        "minecraft:horse",
        20.5,
        201.0,
        0.5,
        "{NoAI:1b,Health:30f,attributes:[{id:\"minecraft:max_health\",base:30.0}],equipment:{body:{id:\"minecraft:leather_horse_armor\",count:1}}}",
    );

    let horse_state = |srv: &TestServer, eid: i32| {
        let e = srv.server.entity_of(eid).expect("horse");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        (e.ticks_frozen, m.living.health, m.living.equipment[SLOT_BODY].item.name().to_string())
    };
    assert_eq!(horse_state(&srv, iron).2, "minecraft:iron_horse_armor");
    assert_eq!(horse_state(&srv, leather).2, "minecraft:leather_horse_armor");

    srv.tick_n(185);

    let (bare_frozen, bare_hp, _) = horse_state(&srv, bare);
    let (iron_frozen, iron_hp, _) = horse_state(&srv, iron);
    let (leather_frozen, leather_hp, _) = horse_state(&srv, leather);

    assert!(bare_frozen > 0 && bare_hp < 30.0, "bare horse should freeze: ticks={bare_frozen} hp={bare_hp}");
    assert!(iron_frozen > 0 && iron_hp < 30.0, "iron-armored horse should freeze: ticks={iron_frozen} hp={iron_hp}");
    assert_eq!(leather_frozen, 0, "leather horse armor must prevent freezing buildup");
    assert_eq!(leather_hp, 30.0, "leather horse armor must prevent freeze damage");
}
