//! Dispenser and dropper (`DispenserBlock`, `DropperBlock`, `DefaultDispenseItemBehavior`):
//! a redstone rising edge arms the 4-tick dispense (`DispenserBlock.neighborChanged`); the
//! dispenser drops one item from the front (`DefaultDispenseItemBehavior.execute`); the dropper inserts
//! into the container it faces (`DropperBlock.dispenseFrom`) and drops onto the ground when there is none.
//!
//! Layout: the platform floor is stone at y=200. The dispenser or dropper sits at `(4,201,5)`. A redstone
//! block at `(3,201,5)` powers it from the west.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::server::Server;

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const DEVICE: BlockPos = BlockPos::new(4, 201, 5);
const CHEST: BlockPos = BlockPos::new(5, 201, 5);

fn boot(device: &str) -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd(&format!("setblock 4 201 5 {device}"));
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:stone 3");
    srv.tick_n(2);
    srv
}

/// Stone item entities on the overworld.
fn ground_stones(s: &Server) -> usize {
    s.overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:stone"))
        .count()
}

fn slot0_count(s: &Server, pos: BlockPos) -> i32 {
    s.overworld()
        .world
        .block_entity(pos)
        .map(|be| beichen_world::items_nbt::items_from_be(be, 27)[0].count)
        .unwrap_or(0)
}

#[test]
fn a_dispenser_drops_one_item_from_its_front_on_a_redstone_rising_edge() {
    let mut srv = boot("minecraft:dispenser[facing=east,triggered=false]");
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_until("one stone is dropped", 20, |s| ground_stones(s) == 1);
    assert_eq!(
        ground_stones(&srv.server),
        1,
        "exactly one stone, DefaultDispenseItemBehavior.execute splits one"
    );
    assert_eq!(
        srv.server.overworld().world.block_entity(DEVICE).map(|be| {
            beichen_world::items_nbt::items_from_be(be, 9)
                .iter()
                .map(|i| i.count)
                .sum::<i32>()
        }),
        Some(2),
        "the slot keeps two of the three stones"
    );
    srv.tick_n(20);
    assert_eq!(
        ground_stones(&srv.server),
        1,
        "a held signal does not re-trigger the dispense (triggered stays set)"
    );
}

#[test]
fn a_dispenser_with_no_items_drops_nothing() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_n(12);
    assert_eq!(
        ground_stones(&srv.server),
        0,
        "getRandomSlot is -1 on an empty dispenser: levelEvent 1001 only"
    );
}

#[test]
fn a_dropper_inserts_into_the_chest_it_faces() {
    let mut srv = boot("minecraft:dropper[facing=east,triggered=false]");
    srv.cmd("setblock 5 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.tick_n(2);
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_until("the chest holds the stone", 20, |s| {
        slot0_count(s, CHEST) == 1
    });
    assert_eq!(
        ground_stones(&srv.server),
        0,
        "with a container in front nothing drops to the ground"
    );
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_entity(DEVICE)
            .map(|be| beichen_world::items_nbt::items_from_be(be, 9)[0].count),
        Some(2),
        "the dropper gave up one of its three stones"
    );
}

#[test]
fn a_dropper_with_no_container_in_front_drops_its_item() {
    let mut srv = boot("minecraft:dropper[facing=east,triggered=false]");
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_until("one stone is dropped", 20, |s| ground_stones(s) == 1);
    assert_eq!(
        ground_stones(&srv.server),
        1,
        "DropperBlock.dispenseFrom: no container → DISPENSE_BEHAVIOUR.dispense"
    );
}

fn set_slot0(srv: &mut TestServer, item: &str, count: i32) {
    srv.cmd(&format!(
        "item replace block 4 201 5 container.0 with {item} {count}"
    ));
    srv.tick_n(2);
}

fn slot0_of_dispenser(s: &beichen_server::server::Server) -> i32 {
    s.overworld()
        .world
        .block_entity(DEVICE)
        .map(|be| beichen_world::items_nbt::items_from_be(be, 9)[0].count)
        .unwrap_or(0)
}

#[test]
fn a_dispenser_bone_meal_is_consumed_on_a_crop_in_front_and_not_dropped() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.cmd("setblock 5 200 5 minecraft:farmland[moisture=7]");
    srv.cmd("setblock 5 201 5 minecraft:wheat[age=0]");
    srv.tick_n(2);
    set_slot0(&mut srv, "minecraft:bone_meal", 3);
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_until("the meal is used", 20, |s| slot0_of_dispenser(s) == 2);
    assert_eq!(ground_stones(&srv.server), 0);
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .block()
            .name(),
        "minecraft:wheat",
        "the crop stays a crop"
    );
}

#[test]
fn a_dispenser_bone_meal_with_nothing_to_grow_keeps_the_item() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.tick_n(2);
    set_slot0(&mut srv, "minecraft:bone_meal", 3);
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_n(12);
    assert_eq!(
        slot0_of_dispenser(&srv.server),
        3,
        "BoneMealItem fails on air: no shrink (OptionalDispenseItemBehavior.setSuccess(false))"
    );
    assert_eq!(ground_stones(&srv.server), 0);
}

fn tnt_count(s: &beichen_server::server::Server) -> usize {
    s.overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, beichen_player::entity::store::EntData::Tnt { .. }))
        .count()
}

#[test]
fn a_dispenser_primes_tnt_in_front_of_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.tick_n(2);
    set_slot0(&mut srv, "minecraft:tnt", 2);
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_until("a primed TNT appears", 20, |s| tnt_count(s) == 1);
    assert_eq!(
        slot0_of_dispenser(&srv.server),
        1,
        "one TNT consumed (DispenseItemBehavior)"
    );
}

#[test]
fn a_dispenser_with_tnt_explosions_off_keeps_its_tnt() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule tnt_explodes false");
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.tick_n(2);
    set_slot0(&mut srv, "minecraft:tnt", 2);
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_n(12);
    assert_eq!(
        tnt_count(&srv.server),
        0,
        "no PrimedTnt while tnt_explodes is false"
    );
    assert_eq!(
        slot0_of_dispenser(&srv.server),
        2,
        "the TNT stays in the dispenser"
    );
}

/// `(item name, count)` of one dispenser slot.
fn slot_of(s: &Server, slot: usize) -> (String, i32) {
    s.overworld()
        .world
        .block_entity(DEVICE)
        .map(|be| {
            let v = beichen_world::items_nbt::items_from_be(be, 9);
            (v[slot].item.name().to_string(), v[slot].count)
        })
        .unwrap_or_default()
}

fn ground_named(s: &Server, name: &str) -> usize {
    s.overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

fn bucket_device(contents: &str) -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.tick_n(2);
    srv.cmd(contents);
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv
}

#[test]
fn a_dispenser_empties_a_water_bucket_and_keeps_the_empty_bucket_in_its_slot() {
    // A bucket stacks to 1 (`Items`), so `item replace ... 2` is overstacked; one bucket it is.
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:water_bucket 1");
    srv.tick_until("the water is placed", 20, |s| {
        s.overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .block()
            .name()
            == "minecraft:water"
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:bucket".to_string(), 1),
        "consumeWithRemainder: the emptied stack becomes the empty bucket"
    );
}

#[test]
fn a_dispenser_picks_up_a_water_source_with_an_empty_bucket() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:bucket 1");
    srv.cmd("setblock 5 201 5 minecraft:water");
    srv.tick_until("the source is picked up", 20, |s| {
        s.overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .block()
            .name()
            == "minecraft:air"
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:water_bucket".to_string(), 1),
        "the filled bucket replaces the empty one"
    );
}

#[test]
fn dispenser_collects_powder_snow_like_a_source_bucket() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east]");
    srv.cmd("fill 5 201 4 6 201 6 minecraft:stone");
    let target = BlockPos::new(5, 201, 5);
    for (block, filled, count) in [
        ("minecraft:water", "minecraft:water_bucket", 1),
        ("minecraft:lava", "minecraft:lava_bucket", 1),
        ("minecraft:powder_snow", "minecraft:powder_snow_bucket", 1),
        ("minecraft:powder_snow", "minecraft:powder_snow_bucket", 2),
    ] {
        srv.cmd(&format!("setblock 5 201 5 {block}"));
        set_slot0(&mut srv, "minecraft:bucket", count);
        assert_eq!(block_at(&srv.server, target), block);
        assert_eq!(slot_of(&srv.server, 0), ("minecraft:bucket".into(), count));
        srv.cmd("setblock 3 201 5 minecraft:redstone_block");
        srv.tick_n(5);
        assert_eq!(block_at(&srv.server, target), "minecraft:air", "pickup of {block}");
        assert_eq!(slot_of(&srv.server, (count - 1) as usize), (filled.into(), 1));
        if count == 2 {
            assert_eq!(slot_of(&srv.server, 0), ("minecraft:bucket".into(), 1));
        }
        assert_eq!(ground_named(&srv.server, "minecraft:bucket"), 0);
        srv.cmd("setblock 3 201 5 minecraft:air");
    }
}

#[test]
fn dispenser_bone_meal_grows_flower_beds_then_drops_one_at_capacity() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east]");
    srv.cmd("gamerule random_tick_speed 0");
    srv.cmd("setblock 5 200 5 minecraft:grass_block");
    let target = BlockPos::new(5, 201, 5);
    let pulse = |srv: &mut TestServer| {
        srv.cmd("setblock 3 201 5 minecraft:redstone_block");
        srv.tick_n(5);
        srv.cmd("setblock 3 201 5 minecraft:air");
    };
    set_slot0(&mut srv, "minecraft:bone_meal", 2);
    srv.cmd("setblock 5 201 5 minecraft:sweet_berry_bush[age=1]");
    pulse(&mut srv);
    assert_eq!(srv.server.overworld().world.block_state(target).property("age"), Some("2"));
    assert_eq!(slot0_of_dispenser(&srv.server), 1);
    srv.cmd("setblock 5 201 5 minecraft:leaf_litter[segment_amount=1]");
    pulse(&mut srv);
    assert_eq!(srv.server.overworld().world.block_state(target).property("segment_amount"), Some("1"));
    assert_eq!(slot0_of_dispenser(&srv.server), 1);

    for name in ["minecraft:pink_petals", "minecraft:wildflowers"] {
        srv.cmd(&format!("setblock 5 201 5 {name}[facing=west,flower_amount=1]"));
        set_slot0(&mut srv, "minecraft:bone_meal", 4);
        let start = srv.server.overworld().world.block_state(target);
        assert_eq!(start.block().name(), name);
        assert_eq!(start.property("flower_amount"), Some("1"));
        for (amount, left) in [("2", 3), ("3", 2), ("4", 1), ("4", 0)] {
            pulse(&mut srv);
            let state = srv.server.overworld().world.block_state(target);
            assert_eq!(state.property("flower_amount"), Some(amount), "{name}");
            assert_eq!(state.property("facing"), Some("west"));
            assert_eq!(slot0_of_dispenser(&srv.server), left);
            assert_eq!(ground_named(&srv.server, name), usize::from(left == 0));
        }
    }
}

#[test]
fn a_dispenser_drops_a_water_bucket_that_has_no_room_to_empty() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:water_bucket 1");
    srv.cmd("setblock 5 201 5 minecraft:stone");
    srv.tick_until("the bucket drops", 20, |s| {
        ground_named(s, "minecraft:water_bucket") == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "the slot is empty after the drop"
    );
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .block()
            .name(),
        "minecraft:stone",
        "the solid target is untouched"
    );
}

/// `DispenseItemBehavior` empties a bucket exactly as `BucketItem.emptyContents`
/// does, with a null user (`DispenserBlock`, `BucketItem`).
/// `EndPortalBlock.canBeReplaced(Fluid)` and `EndGatewayBlock.canBeReplaced(Fluid)`
/// answer false (`EndPortalBlock`, `EndGatewayBlock`), so
/// the dispenser must keep its bucket and leave the unbreakable block alone.
#[test]
fn a_dispenser_cannot_empty_a_fluid_bucket_into_an_end_portal_or_gateway() {
    for block in ["minecraft:end_portal", "minecraft:end_gateway"] {
        for bucket in ["minecraft:water_bucket", "minecraft:lava_bucket", "minecraft:cod_bucket"] {
            let mut srv = bucket_device(&format!(
                "item replace block 4 201 5 container.0 with {bucket} 1"
            ));
            srv.cmd(&format!("setblock 5 201 5 {block}"));
            srv.tick_until("the refused bucket drops", 20, |s| {
                ground_named(s, bucket) == 1
            });
            assert_eq!(block_at(&srv.server, CHEST), block, "{bucket} replaced {block}");
            assert_eq!(
                slot_of(&srv.server, 0).1,
                0,
                "the refused bucket left the dispenser slot"
            );
        }
    }
}

fn block_at(s: &Server, pos: BlockPos) -> String {
    s.overworld()
        .world
        .block_state(pos)
        .block()
        .name()
        .to_string()
}

#[test]
fn a_dispenser_with_flint_and_steel_lights_the_air_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:flint_and_steel 1");
    srv.tick_until("fire appears", 20, |s| {
        block_at(s, BlockPos::new(5, 201, 5)) == "minecraft:fire"
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:flint_and_steel".to_string(), 1),
        "one use hurts the tool, it does not break"
    );
}

#[test]
fn a_dispenser_with_flint_and_steel_lights_a_candle_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:flint_and_steel 1");
    srv.cmd("setblock 5 201 5 minecraft:candle[candles=1,lit=false,waterlogged=false]");
    srv.tick_until("the candle is lit", 20, |s| {
        s.overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .property("lit")
            == Some("true")
    });
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:candle",
        "the candle stays a candle (FlintAndSteelDispenseItemBehavior: LIT true)"
    );
}

#[test]
fn a_dispenser_with_flint_and_steel_primes_tnt_in_front_and_removes_it() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:flint_and_steel 1");
    srv.cmd("setblock 5 201 5 minecraft:tnt[unstable=false]");
    srv.tick_until("the TNT is primed", 20, |s| tnt_count(s) == 1);
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:air",
        "TntBlock.prime then removeBlock"
    );
}

fn flint_with_watcher() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 4 201 5 minecraft:dispenser[facing=east,triggered=false]");
    srv.tick_n(2);
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:flint_and_steel 1");
    srv.tick_n(2);
    let mut c = FakeClient::connect(&mut srv, "FlintWatcher");
    srv.tp("FlintWatcher", 4.5, 201.0, 8.5);
    c.sync(&mut srv, 3);
    c.clear_journal();
    (srv, c)
}

fn slot0_damage(s: &Server) -> i32 {
    let Some(be) = s.overworld().world.block_entity(DEVICE) else {
        return 0;
    };
    let stack = &beichen_world::items_nbt::items_from_be(be, 9)[0];
    match stack.patch.get_named("minecraft:damage") {
        Some(mc_protocol::item::DataComponent::Int(damage)) => *damage,
        _ => 0,
    }
}

fn device_event(event_type: i32, data: i32) -> wp::LevelEvent {
    wp::LevelEvent {
        event_type,
        pos: DEVICE,
        data,
        global_event: false,
    }
}

/// `FlintAndSteelDispenseItemBehavior`: success starts true and only a refused
/// TNT prime clears it. A solid, unignitable target matches none of those branches, so it remains a
/// successful use and hurts the tool. `OptionalDispenseItemBehavior` therefore sends 1000;
/// `DefaultDispenseItemBehavior` follows it with the 2000 facing animation (east = 5).
#[test]
fn a_dispenser_flint_and_steel_noop_is_still_success_like_vanilla() {
    let (mut srv, mut c) = flint_with_watcher();
    srv.cmd("setblock 5 201 5 minecraft:stone");
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    c.sync(&mut srv, 12);

    let got: Vec<_> = c
        .all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.pos == DEVICE)
        .collect();
    assert_eq!(got, vec![device_event(1000, 0), device_event(2000, 5)]);
    assert_eq!(
        slot0_damage(&srv.server),
        1,
        "the no-op branch still calls hurtAndBreak(1)"
    );
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:stone"
    );
}

/// `FlintAndSteelDispenseItemBehavior`: a refused TNT prime is the one no-target
/// failure that clears success. The tool is not hurt, 1001 replaces 1000, and the 2000 animation still
/// follows (`OptionalDispenseItemBehavior`; `DefaultDispenseItemBehavior`).
#[test]
fn a_dispenser_flint_and_steel_refused_tnt_prime_is_failure_like_vanilla() {
    let (mut srv, mut c) = flint_with_watcher();
    srv.cmd("gamerule tnt_explodes false");
    srv.cmd("setblock 5 201 5 minecraft:tnt[unstable=false]");
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    c.sync(&mut srv, 12);

    let got: Vec<_> = c
        .all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.pos == DEVICE)
        .collect();
    assert_eq!(got, vec![device_event(1001, 0), device_event(2000, 5)]);
    assert_eq!(
        slot0_damage(&srv.server),
        0,
        "a failed prime does not hurt the flint and steel"
    );
    assert_eq!(tnt_count(&srv.server), 0);
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:tnt"
    );
}

#[test]
fn a_dispenser_charges_a_respawn_anchor_with_glowstone() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:glowstone 2");
    srv.cmd("setblock 5 201 5 minecraft:respawn_anchor[charges=0]");
    srv.tick_until("the anchor is charged", 20, |s| {
        s.overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .property("charges")
            == Some("1")
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:glowstone".to_string(), 1),
        "one glowstone spent (DispenseItemBehavior)"
    );
}

#[test]
fn a_dispenser_with_glowstone_leaves_a_full_respawn_anchor_alone() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:glowstone 1");
    srv.cmd("setblock 5 201 5 minecraft:respawn_anchor[charges=4]");
    srv.tick_n(12);
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:glowstone".to_string(), 1),
        "CHARGE 4 fails the dispense (setSuccess(false))"
    );
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:respawn_anchor"
    );
}

#[test]
fn a_dispenser_with_glowstone_drops_it_in_front_of_anything_else() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:glowstone 1");
    srv.tick_until("the glowstone drops", 20, |s| {
        ground_named(s, "minecraft:glowstone") == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "the single glowstone left the slot"
    );
}

fn count_entities(s: &Server, f: impl Fn(&EntData) -> bool) -> usize {
    s.overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && f(&e.data))
        .count()
}

#[test]
fn a_dispenser_shoots_an_arrow_from_its_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:arrow 2");
    srv.tick_until("an arrow flies", 20, |s| {
        count_entities(s, |d| matches!(d, EntData::Arrow { .. })) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:arrow".to_string(), 1),
        "one arrow shot (ProjectileDispenseBehavior: shrink 1)"
    );
}

#[test]
fn a_dispenser_throws_a_snowball_and_fires_a_fire_charge() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:snowball 1");
    srv.tick_until("a snowball flies", 20, |s| {
        count_entities(s, |d| {
            matches!(
                d,
                EntData::Throwable {
                    kind: ThrowableKind::Snowball,
                    ..
                }
            )
        }) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "the last snowball left the slot"
    );

    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:fire_charge 1");
    srv.tick_until("a fireball flies", 20, |s| {
        count_entities(s, |d| matches!(d, EntData::SmallFireball { .. })) == 1
    });
}

fn count_named(s: &Server, pred: impl Fn(&EntData) -> bool) -> usize {
    count_entities(s, pred)
}

#[test]
fn a_dispenser_places_a_minecart_on_the_rail_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:minecart 1");
    srv.cmd("setblock 5 201 5 minecraft:rail[shape=north_south,waterlogged=false]");
    srv.tick_until("the minecart is placed", 20, |s| {
        count_named(s, |d| matches!(d, EntData::Minecart(_))) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "MinecartDispenseItemBehavior: one cart, the stack is spent"
    );
}

#[test]
fn a_dispenser_puts_a_boat_on_the_water_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:oak_boat 1");
    srv.cmd("setblock 5 201 5 minecraft:water");
    srv.tick_until("the boat is placed", 20, |s| {
        count_named(s, |d| matches!(d, EntData::Boat(_))) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "BoatDispenseItemBehavior: one boat, the stack is spent"
    );
}

#[test]
fn a_dispenser_drops_a_minecart_with_no_rail_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:minecart 1");
    srv.tick_until("the minecart drops", 20, |s| {
        ground_named(s, "minecraft:minecart") == 1
    });
    assert_eq!(
        count_named(&srv.server, |d| matches!(d, EntData::Minecart(_))),
        0,
        "no cart without a rail (default drop)"
    );
}

#[test]
fn a_dispenser_waxes_a_copper_block_with_honeycomb() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:honeycomb 2");
    srv.cmd("setblock 5 201 5 minecraft:copper_block");
    srv.tick_until("the copper is waxed", 20, |s| {
        block_at(s, BlockPos::new(5, 201, 5)) == "minecraft:waxed_copper_block"
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:honeycomb".to_string(), 1),
        "one honeycomb spent"
    );
}

#[test]
fn a_dispenser_fills_a_glass_bottle_from_water_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:glass_bottle 1");
    srv.cmd("setblock 5 201 5 minecraft:water");
    srv.tick_until("the bottle is filled", 20, |s| {
        slot_of(s, 0).0 == "minecraft:potion"
    });
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:water",
        "the water stays (takeLiquid never picks it up)"
    );
}

#[test]
fn a_dispenser_places_a_shulker_box_in_the_air_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:shulker_box 1");
    srv.tick_until("the shulker box is placed", 20, |s| {
        block_at(s, BlockPos::new(5, 201, 5)) == "minecraft:shulker_box"
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "BlockItem.place consumes the one box"
    );
}

#[test]
fn a_dispenser_keeps_a_shulker_box_when_the_front_is_solid() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:shulker_box 1");
    srv.cmd("setblock 5 201 5 minecraft:stone");
    srv.tick_n(12);
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:shulker_box".to_string(), 1),
        "ShulkerBoxDispenseBehavior fails: nothing consumed, nothing dropped"
    );
    assert_eq!(ground_named(&srv.server, "minecraft:shulker_box"), 0);
}

fn mob_count(s: &Server, ty: &str) -> usize {
    count_entities(s, |d| matches!(d, EntData::Mob(m) if m.type_name() == ty))
}

#[test]
fn a_dispenser_releases_a_cod_from_a_cod_bucket() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:cod_bucket 1");
    srv.tick_until("the cod is released", 20, |s| {
        mob_count(s, "minecraft:cod") == 1
    });
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:water",
        "the water is placed (MobBucketItem.emptyContents)"
    );
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:bucket".to_string(), 1),
        "the empty bucket stays in the slot"
    );
}

#[test]
fn a_dispenser_places_powder_snow_from_a_powder_snow_bucket() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:powder_snow_bucket 1");
    srv.tick_until("the powder snow is placed", 20, |s| {
        block_at(s, BlockPos::new(5, 201, 5)) == "minecraft:powder_snow"
    });
    assert_eq!(slot_of(&srv.server, 0), ("minecraft:bucket".to_string(), 1));
}

#[test]
fn a_dispenser_drops_a_cod_bucket_when_the_front_is_solid() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:cod_bucket 1");
    srv.cmd("setblock 5 201 5 minecraft:stone");
    srv.tick_until("the bucket drops", 20, |s| {
        ground_named(s, "minecraft:cod_bucket") == 1
    });
    assert_eq!(
        mob_count(&srv.server, "minecraft:cod"),
        0,
        "no mob when the fill is refused"
    );
}

#[test]
fn a_dispenser_spawns_a_cow_from_a_cow_spawn_egg() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:cow_spawn_egg 1");
    srv.tick_until("the cow appears", 20, |s| {
        mob_count(s, "minecraft:cow") == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "SpawnEggItemBehavior shrinks the egg on a spawn"
    );
    assert_eq!(
        ground_named(&srv.server, "minecraft:cow_spawn_egg"),
        0,
        "the egg does not drop"
    );
}

#[test]
fn a_dispenser_places_an_armor_stand_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:armor_stand 1");
    srv.tick_until("the armor stand appears", 20, |s| {
        count_entities(s, |d| matches!(d, EntData::ArmorStand { .. })) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "the spawned stand shrinks the stack (DispenseItemBehavior)"
    );
}

#[test]
fn a_dispenser_does_not_equip_a_cow_that_cannot_pick_up_loot() {
    // `LivingEntity.canEquipWithDispenser` (`LivingEntity`) asks `canDispenserEquipIntoSlot`, which for a
    // plain `Mob` is `canPickUpLoot()` (`Mob`). That field defaults to false (`Mob`), and only
    // the `setCanPickUpLoot` callers (zombies, skeletons, piglins, villagers, the loot-pickup species) set it. A summoned
    // cow keeps no helmet, so the helmet falls to the fallback drop in front (`EquipmentDispenseItemBehavior`).
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:iron_helmet 1");
    srv.cmd("summon minecraft:cow 5.5 201.0 5.5 {}");
    srv.tick_until("the helmet drops", 20, |s| {
        ground_named(s, "minecraft:iron_helmet") == 1
    });
    assert_eq!(
        count_entities(
            &srv.server,
            |d| matches!(d, EntData::Mob(m) if m.type_name() == "minecraft:cow" && !m.living.equipment[beichen_player::entity::living::SLOT_HEAD].is_empty())
        ),
        0,
        "the cow wears nothing"
    );
}

#[test]
fn a_dispenser_drops_a_helmet_with_no_one_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:iron_helmet 1");
    srv.tick_until("the helmet drops", 20, |s| {
        ground_named(s, "minecraft:iron_helmet") == 1
    });
}

/// `EntityType.spawn` finalizes the mob and then loads the egg's `entity_data` (`EntityType`,
/// `TypedEntityData.loadInto`, `TypedEntityData`). `IsBabyb` therefore makes the zombie a baby every
/// time; the finalize's 5% baby roll (`Zombie`) would otherwise leave an adult.
#[test]
fn a_dispenser_zombie_egg_entity_data_is_loaded_after_finalize() {
    use beichen_world::items_nbt::{items_from_be, items_to_be};
    use mc_nbt::{Compound, Tag};
    use mc_protocol::item::DataComponent;
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:zombie_spawn_egg 1");
    // The command parser cannot set `entity_data` yet, so the egg's stack is stamped here: the component
    // (`TypedEntityData`: the zombie with `IsBabyb`) goes into container slot 0 before the redstone trigger fires.
    let mut be = srv
        .server
        .overworld()
        .world
        .block_entity(DEVICE)
        .expect("the dispenser block entity")
        .clone();
    let mut stack = items_from_be(&be, 9).swap_remove(0);
    let mut egg_tag = Compound::new();
    egg_tag.insert("IsBaby", Tag::Byte(1));
    let entity_type = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:zombie")
        .expect("zombie id");
    stack.patch.set_named(
        "entity_data",
        DataComponent::EntityData {
            entity_type,
            tag: egg_tag,
        },
    );
    be.insert("Items", Tag::List(items_to_be(&[stack])));
    srv.server
        .overworld_mut()
        .world
        .set_block_entity(DEVICE, be);
    srv.tick_until("the zombie appears", 20, |s| {
        mob_count(s, "minecraft:zombie") == 1
    });
    let babies = count_entities(
        &srv.server,
        |d| matches!(d, EntData::Mob(m) if m.type_name() == "minecraft:zombie" && m.variant.is_baby()),
    );
    assert_eq!(babies, 1, "the egg's IsBaby:1b wins over finalizeSpawn");
}

#[test]
fn a_dispenser_puts_a_carved_pumpkin_on_a_snow_golem_base() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:carved_pumpkin 1");
    srv.cmd("setblock 5 200 5 minecraft:snow_block");
    srv.cmd("setblock 5 199 5 minecraft:snow_block");
    srv.tick_until("the snow golem spawns", 20, |s| {
        mob_count(s, "minecraft:snow_golem") == 1
    });
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:air",
        "the golem consumes its pattern (CarvedPumpkinBlock.trySpawnGolem)"
    );
}

#[test]
fn a_dispenser_keeps_a_carved_pumpkin_when_no_base_and_nobody_to_wear_it() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:carved_pumpkin 1");
    srv.tick_n(12);
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:carved_pumpkin".to_string(), 1),
        "the optional behaviour fails: no shrink"
    );
    assert_eq!(
        ground_named(&srv.server, "minecraft:carved_pumpkin"),
        0,
        "and nothing drops"
    );
}

#[test]
fn a_dispenser_places_a_wither_skull_on_a_wither_base() {
    // The dispenser sits north of the pattern's middle cell (5,201,5) so the outer skulls at x=4 and x=6 are free.
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 4 minecraft:dispenser[facing=south,triggered=false]");
    srv.tick_n(2);
    srv.cmd("item replace block 5 201 4 container.0 with minecraft:wither_skeleton_skull 1");
    srv.cmd("setblock 4 200 5 minecraft:soul_soil");
    srv.cmd("setblock 5 200 5 minecraft:soul_soil");
    srv.cmd("setblock 6 200 5 minecraft:soul_soil");
    srv.cmd("setblock 5 199 5 minecraft:soul_soil");
    srv.cmd("setblock 4 199 5 minecraft:air");
    srv.cmd("setblock 6 199 5 minecraft:air");
    // The wither pattern is `^^^ / ### / ~#~` (WitherSkullBlock): the two outer skulls are already placed,
    // so the dispensed one (the middle) completes it.
    srv.cmd("setblock 4 201 5 minecraft:wither_skeleton_skull[rotation=0]");
    srv.cmd("setblock 6 201 5 minecraft:wither_skeleton_skull[rotation=0]");
    srv.cmd("setblock 4 201 4 minecraft:redstone_block");
    srv.tick_until("the wither spawns", 40, |s| {
        mob_count(s, "minecraft:wither") == 1
    });
    assert_eq!(
        slot_of_at(&srv.server, BlockPos::new(5, 201, 4)).1,
        0,
        "the one skull is spent"
    );
}

fn slot_of_at(s: &Server, pos: BlockPos) -> (String, i32) {
    s.overworld()
        .world
        .block_entity(pos)
        .map(|be| {
            let v = beichen_world::items_nbt::items_from_be(be, 9);
            (v[0].item.name().to_string(), v[0].count)
        })
        .unwrap_or_default()
}

#[test]
fn a_dispenser_shears_a_sheep_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:shears 1");
    // `{}` skips `finalizeSpawn`: a plain sheep rolls its colour
    // (`Sheep.finalizeSpawn`), and the shears drop names that colour's wool.
    srv.cmd("summon minecraft:sheep 5.5 201.0 5.5 {}");
    srv.tick_n(2);
    srv.tick_until("the sheep is sheared", 20, |s| {
        count_entities(s, |d| matches!(d, EntData::Mob(m) if m.type_name() == "minecraft:sheep" && matches!(m.variant, beichen_player::entity::living::MobVariant::Sheep { sheared: true, .. }))) == 1
    });
    let wool = srv.server.overworld().entities.iter().filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name().ends_with("_wool"))).count();
    assert!(
        wool >= 1,
        "the shearing table gives one to three wool (sheep/sheared, Sheep)"
    );
}

#[test]
fn a_dispenser_shears_nothing_when_nothing_is_there() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:shears 1");
    srv.tick_n(12);
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:shears".to_string(), 1),
        "no target: the optional behaviour fails, nothing is spent"
    );
}

#[test]
fn a_dispenser_harvests_honeycomb_from_a_full_hive_with_shears() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:shears 1");
    srv.cmd("setblock 5 201 5 minecraft:bee_nest[honey_level=5,facing=north]");
    srv.tick_until("the hive is emptied", 20, |s| {
        s.overworld()
            .world
            .block_state(BlockPos::new(5, 201, 5))
            .property("honey_level")
            == Some("0")
    });
    assert!(
        ground_named(&srv.server, "minecraft:honeycomb") >= 1,
        "the harvest/beehive table gives honeycomb"
    );
}

#[test]
fn a_dispenser_brushes_an_armadillo_for_a_scute() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:brush 1");
    srv.cmd("summon minecraft:armadillo 5.5 201.0 5.5 {}");
    srv.tick_n(2);
    srv.tick_until("the scute drops", 20, |s| {
        ground_named(s, "minecraft:armadillo_scute") == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:brush".to_string(), 1),
        "the brush stays in the slot (hurtAndBreak 16, no shrink)"
    );
}

#[test]
fn a_dispenser_puts_a_chest_on_a_tamed_donkey_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:chest 1");
    srv.cmd("summon minecraft:donkey 5.5 201.0 5.5 {Tame:1b}");
    srv.tick_n(2);
    srv.tick_until("the donkey gets the chest", 20, |s| {
        count_entities(s, |d| matches!(d, EntData::Mob(m) if matches!(m.variant, beichen_player::entity::living::MobVariant::Donkey { chested: true, .. }))) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "AbstractChestedHorse getSlot(499) takes the one chest"
    );
}

#[test]
fn a_dispenser_drops_a_chest_with_no_tamed_horse_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:chest 1");
    srv.tick_until("the chest drops", 20, |s| {
        ground_named(s, "minecraft:chest") == 1
    });
}

#[test]
fn a_dispenser_launches_a_firework_rocket_that_is_shot_at_angle() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:firework_rocket 2");
    srv.tick_until("the rocket flies", 20, |s| {
        count_entities(s, |d| {
            matches!(
                d,
                EntData::Firework {
                    shot_at_angle: true,
                    attached: None,
                    ..
                }
            )
        }) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:firework_rocket".to_string(), 1),
        "one rocket shot (ProjectileDispenseBehavior: shrink 1)"
    );
}

#[test]
fn a_dispenser_feeds_tnt_to_a_sulfur_cube_in_front_instead_of_priming_it() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:tnt 1");
    srv.cmd("summon minecraft:sulfur_cube 5.5 201.0 5.5 {NoAI:1b}");
    srv.tick_until("the cube swallows the tnt", 20, |s| {
        count_entities(s, |d| {
            matches!(d, EntData::Mob(m) if m.type_name() == "minecraft:sulfur_cube"
                && m.living.equipment[beichen_player::entity::living::SLOT_BODY].item.name() == "minecraft:tnt")
        }) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "SulfurCubeBlockDispenseItemBehavior shrinks the one tnt it gave"
    );
}

#[test]
fn a_dispenser_equips_a_helmet_onto_an_armour_stand_in_front() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:iron_helmet 1");
    srv.cmd("summon minecraft:armor_stand 5.5 201.0 5.5");
    srv.tick_until("the stand wears the helmet", 20, |s| {
        count_entities(s, |d| matches!(d, EntData::ArmorStand { equipment, .. }
            if equipment[beichen_player::entity::living::SLOT_HEAD].item.name() == "minecraft:iron_helmet")) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "EquipmentDispenseItemBehavior shrinks the one helmet it equipped"
    );
}

/// `EquipmentDispenseItemBehavior` skips a stand whose head is disabled (`canUseSlot`, `ArmorStand`).
/// The mask bit is `EquipmentSlot.HEAD`'s filter id, 4 (`EquipmentSlot`), so `DisabledSlots:16`. A
/// stand whose head is disabled is not a candidate, so the helmet is dispensed as an item.
#[test]
fn a_dispenser_drops_the_helmet_when_the_stands_head_is_disabled() {
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:iron_helmet 1");
    srv.cmd("summon minecraft:armor_stand 5.5 201.0 5.5 {DisabledSlots:16}");
    srv.tick_n(20);
    assert_eq!(
        count_entities(
            &srv.server,
            |d| matches!(d, EntData::ArmorStand { equipment, .. }
            if !equipment[beichen_player::entity::living::SLOT_HEAD].is_empty())
        ),
        0,
        "a disabled head takes no helmet"
    );
    // No living entity takes the helmet, so `EquipmentDispenseItemBehavior.execute` falls through to the default
    // dispense (`super.execute`, `EquipmentDispenseItemBehavior`): the helmet is dropped in front.
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "the dispenser gave the helmet up"
    );
    let dropped = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:iron_helmet"))
        .count();
    assert_eq!(dropped, 1, "the default dispense drops the helmet in front");
}

/// The first sulfur cube in the world.
fn first_cube(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:sulfur_cube")
        .map(|e| e.eid)
        .expect("a sulfur cube")
}

fn cube_fuse(srv: &Server, eid: i32) -> i32 {
    match srv.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match &m.variant {
            beichen_player::entity::living::MobVariant::SulfurCube { fuse, .. } => *fuse,
            _ => panic!("not a sulfur cube"),
        },
        _ => panic!("cube is not a mob"),
    }
}

/// `#sulfur_cube_swallowable` (`DispenserBlock.getDefaultDispenseMethod`, `DispenserBlock`): a non-TNT
/// swallowable item (stone) goes into the body of the cube in front, one is shrunk off.
#[test]
fn a_dispenser_feeds_stone_to_a_sulfur_cube_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:stone 1");
    srv.cmd("summon minecraft:sulfur_cube 5.5 201.0 5.5 {NoAI:1b}");
    srv.tick_until("the cube swallows the stone", 20, |s| {
        count_entities(s, |d| {
            matches!(d, EntData::Mob(m) if m.type_name() == "minecraft:sulfur_cube"
                && m.living.equipment[beichen_player::entity::living::SLOT_BODY].item.name() == "minecraft:stone")
        }) == 1
    });
    assert_eq!(
        slot_of(&srv.server, 0).1,
        0,
        "the one stone it took is shrunk off"
    );
}

/// `FlintAndSteelDispenseItemBehavior.tryIgniteExplosiveEntities`: a dispensed flint and steel lights an
/// explosive cube in front (`primeTime(false)`) and skips the fire placement.
#[test]
fn flint_and_steel_lights_an_explosive_sulfur_cube_in_front() {
    let mut srv = bucket_device("item replace block 4 201 5 container.0 with minecraft:tnt 1");
    srv.cmd("summon minecraft:sulfur_cube 5.5 201.0 5.5 {NoAI:1b}");
    srv.tick_until("the cube swallows the tnt", 20, |s| {
        count_entities(s, |d| {
            matches!(d, EntData::Mob(m) if m.type_name() == "minecraft:sulfur_cube"
                && m.living.equipment[beichen_player::entity::living::SLOT_BODY].item.name() == "minecraft:tnt")
        }) == 1
    });
    let cube = first_cube(&srv);
    assert_eq!(
        cube_fuse(&srv.server, cube),
        -1,
        "unprimed fuse is -1 (SulfurCube.isPrimed is fuse >= 0)"
    );

    // Re-arm: the redstone must fall and rise again for a new rising edge.
    srv.cmd("setblock 3 201 5 minecraft:air");
    srv.tick_n(2);
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:flint_and_steel 1");
    srv.cmd("setblock 3 201 5 minecraft:redstone_block");
    srv.tick_until("the flint lights the cube", 20, |s| cube_fuse(s, cube) >= 0);
    assert!(
        srv.server.entity_of(cube).is_some_and(|e| !e.removed),
        "the cube is lit, not gone"
    );
}

#[test]
fn a_dispenser_releases_a_sulfur_cube_from_its_bucket_without_placing_fluid() {
    // `Items` (`MobBucketItem(SULFUR_CUBE, Fluids.EMPTY, ...)`): `emptyContents` only plays the sound,
    // `checkExtraContent` spawns the cube at the target, and the bucket becomes an empty one (`DispenseItemBehavior`).
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:sulfur_cube_bucket 1");
    srv.tick_until("the cube is released", 20, |s| {
        mob_count(s, "minecraft:sulfur_cube") == 1
    });
    assert_eq!(
        block_at(&srv.server, BlockPos::new(5, 201, 5)),
        "minecraft:air",
        "no fluid is placed"
    );
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:bucket".to_string(), 1),
        "the empty bucket stays in the slot"
    );
}

#[test]
fn a_dispenser_turns_dirt_to_mud_with_a_water_bottle() {
    // `DispenseItemBehavior`: a water potion in front of a `CONVERTIBLE_TO_MUD` block becomes mud, and a
    // glass bottle is left in the slot.
    let mut srv = bucket_device(
        "item replace block 4 201 5 container.0 with minecraft:potion[potion_contents={potion:\"minecraft:water\"}] 1",
    );
    srv.cmd("setblock 5 201 5 minecraft:dirt");
    srv.tick_until("the dirt becomes mud", 20, |s| {
        block_at(s, BlockPos::new(5, 201, 5)) == "minecraft:mud"
    });
    assert_eq!(
        slot_of(&srv.server, 0),
        ("minecraft:glass_bottle".to_string(), 1),
        "consumeWithRemainder: the bottle is left"
    );
}

#[test]
fn a_dispenser_stands_a_spawn_egg_mob_on_a_solid_target() {
    // `SpawnEggItemBehavior` passes `tryMoveDown` for a non-UP facing, and `EntityType`
    // lifts the box onto the top of a solid target cell: the stone top is y = 202.
    let mut srv =
        bucket_device("item replace block 4 201 5 container.0 with minecraft:cow_spawn_egg 1");
    srv.cmd("setblock 5 201 5 minecraft:stone");
    srv.tick_until("the cow is released", 20, |s| {
        mob_count(s, "minecraft:cow") == 1
    });
    let y = srv
        .server
        .overworld()
        .entities
        .iter()
        .find_map(|e| {
            matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:cow")
                .then_some(e.pos.y)
        })
        .expect("the cow exists");
    // The stored mob position is the box centre (`spawn_mob_inner`: `pos.y = feet.y + half_y`); a cow is 1.4 tall (half 0.7),
    // so its feet are at 202.0, the top of the stone.
    assert!(
        (y - 202.7).abs() < 1e-3,
        "the cow stands on the stone (feet y = {})",
        y - 0.7
    );
}

/// `FlintAndSteelDispenseItemBehavior` ends in `hurtAndBreak(1)` (`FlintAndSteelDispenseItemBehavior`),
/// which skips a stack that is not `isDamageableItem` (`ItemStack`): a dispensed unbreakable flint and
/// steel lights the fire and keeps damage 0, while the plain one beside it wears by 1.
#[test]
fn a_dispenser_never_wears_an_unbreakable_flint_and_steel() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    for (z, item) in [(5, "minecraft:flint_and_steel[unbreakable={}]"), (8, "minecraft:flint_and_steel")] {
        srv.cmd(&format!("setblock 4 201 {z} minecraft:dispenser[facing=east,triggered=false]"));
        srv.cmd(&format!("item replace block 4 201 {z} container.0 with {item}"));
    }
    srv.tick_n(2);
    for z in [5, 8] {
        srv.cmd(&format!("setblock 3 201 {z} minecraft:redstone_block"));
    }
    srv.tick_n(10);
    let flint_damage = |srv: &TestServer, z: i32| {
        let be = srv.server.overworld().world.block_entity(BlockPos::new(4, 201, z)).expect("dispenser");
        let stack = beichen_world::items_nbt::items_from_be(be, 9)[0].clone();
        assert_eq!(stack.item.name(), "minecraft:flint_and_steel", "the flint and steel is still there (z {z})");
        beichen_menu::damage(&stack)
    };
    for z in [5, 8] {
        let lit = srv.server.overworld().world.block_state(BlockPos::new(5, 201, z)).block().name();
        assert_eq!(lit, "minecraft:fire", "the dispenser lit its target (z {z})");
    }
    assert_eq!(flint_damage(&srv, 8), 1, "control: the plain flint and steel wears by 1");
    assert_eq!(flint_damage(&srv, 5), 0, "the unbreakable flint and steel takes no wear");
}
