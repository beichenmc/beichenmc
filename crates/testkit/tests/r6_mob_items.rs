//! Round-6 mob item-preservation fixes (R6-05, R6-11 and the mob rows that follow).
//!
//! `Allay.pickUpItem` is `InventoryCarrier.pickUpItem` (`InventoryCarrier`): the inventory takes the
//! item entity's stack as is (components included), merges only `isSameItemSameComponents` stacks and never above
//! `ItemStack.getMaxStackSize()` (`SimpleContainer.addItem`, `SimpleContainer`).

use beichen_player::entity::living::SLOT_MAINHAND;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};

const N: &str = "R6ItemsT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn stack(name: &str, count: i32, damage: Option<i32>, repair_cost: Option<i32>) -> ItemStack {
    let mut s = ItemStack {
        item: mc_data::item::Item::from_name(name).expect(name),
        count,
        patch: DataComponentPatch::default(),
    };
    if let Some(d) = damage {
        s.patch.set_named("damage", DataComponent::Int(d));
    }
    if let Some(r) = repair_cost {
        s.patch.set_named("repair_cost", DataComponent::Int(r));
    }
    s
}

fn drop_item(srv: &mut TestServer, stack: ItemStack, at: Vec3) -> i32 {
    beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId(0),
        EntData::Item { stack, pickup_delay: 0, age: 0, thrower: None, target: None, health: 5 },
        at,
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

fn allay_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:allay")
        .map(|e| e.eid)
        .expect("an allay")
}

fn set_mainhand(srv: &mut TestServer, eid: i32, s: ItemStack) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.equipment[SLOT_MAINHAND] = s;
        }
    }
}

fn damage_of(s: &ItemStack) -> Option<i32> {
    match s.patch.get_named("damage") {
        Some(DataComponent::Int(v)) => Some(*v),
        _ => None,
    }
}

fn summon_allay(srv: &mut TestServer) -> i32 {
    let out = srv.cmd(r#"summon minecraft:allay 0.5 201.0 2.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "allay summon: {out}");
    allay_eid(srv)
}

/// The allay's one-slot inventory content (`Allay.inventory`, `Allay`).
fn inventory_stack(srv: &TestServer, eid: i32) -> ItemStack {
    use beichen_server::world::list_container::ListBackedContainer as _;
    match &srv.server.entity_of(eid).expect("allay").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Allay { inventory, .. } => inventory.get_item(0).clone(),
            _ => panic!("an allay"),
        },
        _ => panic!("a mob"),
    }
}

fn set_inventory(srv: &mut TestServer, eid: i32, s: ItemStack) {
    use beichen_server::world::list_container::ListBackedContainer as _;
    if let Some(EntData::Mob(m)) = srv.server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Allay { inventory, .. } = &mut m.variant {
            inventory.set_item(0, s);
        }
    }
}

fn run_ticks(srv: &mut TestServer, n: u32) {
    for _ in 0..n {
        srv.tick();
    }
}

/// R6-05: the absorb kept only the item type and count, so a damaged tool came back repaired and its
/// components were deleted. `InventoryCarrier.pickUpItem` stores the item entity's stack as it is.
#[test]
fn allay_absorb_keeps_the_item_components() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = summon_allay(&mut srv);
    set_mainhand(&mut srv, allay, stack("minecraft:diamond_pickaxe", 1, None, None));
    let item = drop_item(&mut srv, stack("minecraft:diamond_pickaxe", 1, Some(777), Some(5)), Vec3::new(0.5, 201.3, 2.5));
    assert!(item > 0);
    for _ in 0..200 {
        srv.tick();
        if !inventory_stack(&srv, allay).is_empty() {
            break;
        }
    }
    let held = inventory_stack(&srv, allay);
    assert_eq!(held.item.name(), "minecraft:diamond_pickaxe", "the allay absorbed the pickaxe");
    assert_eq!(damage_of(&held), Some(777), "the damage survives the absorb");
    assert!(
        matches!(held.patch.get_named("repair_cost"), Some(DataComponent::Int(5))),
        "other components survive the absorb"
    );
    // The take-back throws the inventory out with the same components.
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, allay, 0);
    c.barrier(&mut srv);
    let thrown = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if !e.removed && stack.item.name() == "minecraft:diamond_pickaxe" => Some(stack.clone()),
            _ => None,
        })
        .next()
        .expect("the collected pickaxe was thrown out");
    assert_eq!(damage_of(&thrown), Some(777), "the damage survives the throw");
}

/// R6-11: the allay's one slot never exceeds `getMaxStackSize()` (1 for a pickaxe).
#[test]
fn allay_inventory_holds_one_non_stackable_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = summon_allay(&mut srv);
    set_mainhand(&mut srv, allay, stack("minecraft:diamond_pickaxe", 1, None, None));
    let a = drop_item(&mut srv, stack("minecraft:diamond_pickaxe", 1, Some(10), None), Vec3::new(0.5, 201.3, 2.5));
    let b = drop_item(&mut srv, stack("minecraft:diamond_pickaxe", 1, Some(10), None), Vec3::new(0.5, 201.3, 3.0));
    run_ticks(&mut srv, 80);
    assert_eq!(inventory_stack(&srv, allay).count, 1, "a non-stackable item never stacks in the allay");
    let left = [a, b].iter().filter(|i| srv.server.entity_of(**i).is_some_and(|e| !e.removed)).count();
    assert_eq!(left, 1, "exactly one of the two pickaxes stays on the ground");
}

/// `SimpleContainer.canAddItem` merges only `isSameItemSameComponents` stacks, up to the max stack size.
#[test]
fn allay_inventory_merges_only_same_components_up_to_the_max() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = summon_allay(&mut srv);
    set_mainhand(&mut srv, allay, stack("minecraft:diamond", 1, None, None));
    set_inventory(&mut srv, allay, stack("minecraft:diamond", 63, None, Some(2)));
    let same = drop_item(&mut srv, stack("minecraft:diamond", 5, None, Some(2)), Vec3::new(0.5, 201.3, 2.5));
    let plain = drop_item(&mut srv, stack("minecraft:diamond", 1, None, None), Vec3::new(0.5, 201.3, 2.8));
    run_ticks(&mut srv, 80);
    let inv = inventory_stack(&srv, allay);
    assert_eq!(inv.count, 64, "the same-component stack fills to the max of 64");
    assert!(matches!(inv.patch.get_named("repair_cost"), Some(DataComponent::Int(2))));
    let left = match &srv.server.entity_of(same).expect("remainder").data {
        EntData::Item { stack, .. } => stack.count,
        _ => panic!("item"),
    };
    assert_eq!(left, 4, "the remainder stays on the ground");
    assert!(srv.server.entity_of(plain).is_some_and(|e| !e.removed), "a diamond with other components is not absorbed");
}

/// `Allay.allayConsidersItemEqual` (`Allay`) is `isSameItem` plus matching potion contents, so a
/// held stack with other components (a renamed or damaged sword) still attracts a plain one of the same item.
#[test]
fn allay_wants_a_plain_item_while_holding_a_component_stack_of_the_same_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = summon_allay(&mut srv);
    set_mainhand(&mut srv, allay, stack("minecraft:diamond_sword", 1, Some(30), Some(3)));
    let plain = drop_item(&mut srv, stack("minecraft:diamond_sword", 1, None, None), Vec3::new(0.5, 201.3, 2.5));
    run_ticks(&mut srv, 80);
    assert_eq!(inventory_stack(&srv, allay).item.name(), "minecraft:diamond_sword", "the plain sword is collected");
    assert!(srv.server.entity_of(plain).is_none_or(|e| e.removed), "the plain sword left the ground");
}

/// `Allay.canPickUpLoot` needs an item in the main hand (`Allay`, `wantsToPickUp`), and
/// `wantsToPickUp` needs `MOB_GRIEFING`.
#[test]
fn an_empty_handed_allay_and_a_no_griefing_allay_take_nothing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = summon_allay(&mut srv);
    let item = drop_item(&mut srv, stack("minecraft:diamond", 1, None, None), Vec3::new(0.5, 201.3, 2.5));
    run_ticks(&mut srv, 60);
    assert!(inventory_stack(&srv, allay).is_empty(), "an empty-handed allay absorbs nothing");
    assert!(srv.server.entity_of(item).is_some_and(|e| !e.removed), "the diamond stays on the ground");

    set_mainhand(&mut srv, allay, stack("minecraft:diamond", 1, None, None));
    srv.cmd("gamerule mob_griefing false");
    run_ticks(&mut srv, 60);
    assert!(inventory_stack(&srv, allay).is_empty(), "no pickup without mob griefing");
    srv.cmd("gamerule mob_griefing true");
    run_ticks(&mut srv, 60);
    assert!(!inventory_stack(&srv, allay).is_empty(), "the allay collects the diamond once griefing is on");
}

// ---------------------------------------------------------------------------------------------
// Shared helpers for the mob rows
// ---------------------------------------------------------------------------------------------

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY, SLOT_OFFHAND};

fn with_mob<R>(srv: &mut TestServer, eid: i32, f: impl FnOnce(&mut MobData) -> R) -> R {
    match &mut srv.server.entity_of_mut(eid).expect("entity").data {
        EntData::Mob(m) => f(m),
        _ => panic!("a mob"),
    }
}

fn find_kind(srv: &TestServer, kind: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {kind}"))
}

fn hold_item(srv: &mut TestServer, c: &mut FakeClient, item: &str) {
    srv.give(N, item, 1);
    c.sync(srv, 4);
    c.hold(srv, item);
    c.sync(srv, 2);
}

// ---------------------------------------------------------------------------------------------
// R6-23: `Piglin.holdInOffHand` = `setItemSlotAndDropWhenKilled(OFFHAND, ..)` (`Piglin`)
// ---------------------------------------------------------------------------------------------

#[test]
fn piglin_admired_offhand_item_is_a_guaranteed_drop() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:piglin 2.5 201.0 0.5 {IsBaby:0b,NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let piglin = find_kind(&srv, "minecraft:piglin");
    hold_item(&mut srv, &mut c, "gold_ingot");
    c.interact_entity(&mut srv, piglin, 0);
    srv.tick_n(2);
    let (off, chance) = with_mob(&mut srv, piglin, |m| (m.living.equipment[SLOT_OFFHAND].clone(), m.living.drop_chances[SLOT_OFFHAND]));
    assert_eq!(off.item.name(), "minecraft:gold_ingot", "the piglin admires the ingot");
    assert!(chance > 1.0, "the admired off-hand item is a guaranteed drop (chance {chance})");
}

// ---------------------------------------------------------------------------------------------
// R6-24 / R6-67: the sulfur cube BODY item
// ---------------------------------------------------------------------------------------------

fn body_chance(srv: &mut TestServer, eid: i32) -> f32 {
    with_mob(srv, eid, |m| m.living.drop_chances[SLOT_BODY])
}

/// Player feed (`SulfurCube.equipItem`, `SulfurCube`: `setItemSlotAndDropWhenKilled`).
#[test]
fn sulfur_cube_fed_body_item_is_a_guaranteed_drop() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sulfur_cube 1.5 201.0 0.5 {NoAI:1b}");
    let cube = find_kind(&srv, "minecraft:sulfur_cube");
    c.sync(&mut srv, 2);
    hold_item(&mut srv, &mut c, "magma_block");
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 4);
    assert_eq!(with_mob(&mut srv, cube, |m| m.living.equipment[SLOT_BODY].item.name()), "minecraft:magma_block");
    assert!(body_chance(&mut srv, cube) > 1.0, "a fed body item is a guaranteed drop");
}

/// Pickup (`SulfurCube.pickUpItem`, `SulfurCube`: `setGuaranteedDrop(BODY)`).
#[test]
fn sulfur_cube_picked_up_body_item_is_a_guaranteed_drop() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:sulfur_cube 6.5 201.0 0.5 {Tags:["t"]}"#);
    let cube = find_kind(&srv, "minecraft:sulfur_cube");
    drop_item(&mut srv, stack("minecraft:magma_block", 1, None, None), Vec3::new(6.5, 201.3, 0.5));
    for _ in 0..40 {
        srv.tick();
        if with_mob(&mut srv, cube, |m| !m.living.equipment[SLOT_BODY].is_empty()) {
            break;
        }
    }
    assert_eq!(with_mob(&mut srv, cube, |m| m.living.equipment[SLOT_BODY].item.name()), "minecraft:magma_block");
    assert!(body_chance(&mut srv, cube) > 1.0, "a picked-up body item is a guaranteed drop");
}

/// Bucket release (`SulfurCube.setSulfurCubeContent`, `SulfurCube`).
#[test]
fn sulfur_cube_bucket_release_body_item_is_a_guaranteed_drop() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:sulfur_cube 2.5 201.0 2.5 {NoAI:1b}");
    let cube = find_kind(&srv, "minecraft:sulfur_cube");
    with_mob(&mut srv, cube, |m| {
        m.living.equipment[SLOT_BODY] = stack("minecraft:magma_block", 1, None, None);
    });
    c.sync(&mut srv, 2);
    hold_item(&mut srv, &mut c, "water_bucket");
    c.interact_entity(&mut srv, cube, 0);
    c.sync(&mut srv, 2);
    assert!(srv.server.entity_of(cube).is_none_or(|e| e.removed), "the cube is bucketed away");
    c.look_at(&mut srv, Vec3::new(2.5, 201.0, 2.5));
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    let released = find_kind(&srv, "minecraft:sulfur_cube");
    assert_eq!(with_mob(&mut srv, released, |m| m.living.equipment[SLOT_BODY].item.name()), "minecraft:magma_block");
    assert!(body_chance(&mut srv, released) > 1.0, "a released body item is a guaranteed drop");
}

/// R6-67: `pickUpItem` needs `pickupTimer <= 0` (`SulfurCube`).
#[test]
fn sulfur_cube_pickup_path_honours_the_pickup_timer() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:sulfur_cube 6.5 201.0 0.5 {Tags:["t"]}"#);
    let cube = find_kind(&srv, "minecraft:sulfur_cube");
    with_mob(&mut srv, cube, |m| {
        if let MobVariant::SulfurCube { pickup_timer, .. } = &mut m.variant {
            *pickup_timer = 100;
        }
    });
    let item = drop_item(&mut srv, stack("minecraft:magma_block", 1, None, None), Vec3::new(6.5, 201.3, 0.5));
    for _ in 0..30 {
        srv.tick();
    }
    assert!(
        with_mob(&mut srv, cube, |m| m.living.equipment[SLOT_BODY].is_empty()),
        "a cube with a running pickup timer takes nothing"
    );
    assert!(srv.server.entity_of(item).is_some_and(|e| !e.removed), "the item stays on the ground");
}

// ---------------------------------------------------------------------------------------------
// R6-36 / R6-95 / R6-96: `Mob.convertTo` (`ConversionType.SINGLE`) and the drowning conversion
// ---------------------------------------------------------------------------------------------

/// A zombie in a water pool one tick from drowning; `setup` prepares its state first.
fn drown_zombie(srv: &mut TestServer, setup: impl FnOnce(&mut MobData)) -> i32 {
    srv.cmd("fill 3 201 3 5 207 5 minecraft:water");
    let out = srv.cmd(r#"summon minecraft:zombie 4.5 203.0 4.5 {IsBaby:1b,Tags:["cv"]}"#);
    assert!(out.contains("Summoned"), "{out}");
    // Tagged: a naturally spawned zombie elsewhere in the level must not be picked up by `find_kind`.
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:zombie" && e.tags.iter().any(|t| t == "cv"))
        .map(|e| e.eid)
        .expect("the tagged zombie");
    srv.cmd("effect give @e[tag=cv] minecraft:speed 1000 1");
    with_mob(srv, eid, |m| {
        setup(m);
        m.converting = true;
        m.conversion_time = 0;
        if let MobVariant::Zombie { conversion, .. } = &mut m.variant {
            *conversion = 0;
        }
    });
    // Mob AI can nudge the zombie for a tick, which clears the tracker (`ConversionTracker.tick`'s `else` arm), so the
    // tracker state is set again before every tick until the conversion runs.
    for _ in 0..40 {
        let done = with_mob_opt(srv, eid, |m| {
            if m.type_name() == "minecraft:zombie" {
                m.converting = true;
                m.conversion_time = 0;
                if let MobVariant::Zombie { conversion, .. } = &mut m.variant {
                    *conversion = 0;
                }
            }
            m.type_name() == "minecraft:drowned"
        });
        if done {
            return eid;
        }
        srv.tick();
    }
    let pos = srv.server.entity_of(eid).map(|e| e.pos);
    let state = with_mob_opt(srv, eid, |m| {
        format!(
            "{} health {} converting {} conv {} afflict {} no_ai {} dead {}",
            m.type_name(),
            m.living.health,
            m.converting,
            m.conversion_time,
            m.affliction_time,
            m.no_ai,
            m.living.is_dead_or_dying()
        )
    });
    let state = format!("{state} at {pos:?}");
    panic!("the zombie never drowned: {state}");
}

fn with_mob_opt<R: Default>(srv: &mut TestServer, eid: i32, f: impl FnOnce(&mut MobData) -> R) -> R {
    match srv.server.entity_of_mut(eid).map(|e| &mut e.data) {
        Some(EntData::Mob(m)) => f(m),
        _ => R::default(),
    }
}

/// R6-36: `keepEquipment` copies the slot AND its drop chance; `preserveCanPickUpLoot` copies the flag
/// (`ConversionType`).
#[test]
fn drowning_conversion_keeps_drop_chances_and_pick_up_loot() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = drown_zombie(&mut srv, |m| {
        m.living.equipment[SLOT_MAINHAND] = stack("minecraft:diamond_sword", 1, None, None);
        m.living.drop_chances[SLOT_MAINHAND] = 2.0;
        m.can_pick_up_loot = true;
    });
    with_mob(&mut srv, eid, |m| {
        assert_eq!(m.living.equipment[SLOT_MAINHAND].item.name(), "minecraft:diamond_sword");
        assert_eq!(m.living.drop_chances[SLOT_MAINHAND], 2.0, "the guaranteed drop survives the conversion");
        assert!(m.can_pick_up_loot, "canPickUpLoot survives a preserving conversion");
    });
}

/// R6-95: `convertCommon` copies absorption, effects and the baby flag (`ConversionType`). The
/// fall distance is checked on the mooshroom shear below: water resets it every tick.
#[test]
fn drowning_conversion_keeps_effects_absorption_and_baby() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = drown_zombie(&mut srv, |m| {
        m.living.absorption = 3.0;
    });
    with_mob(&mut srv, eid, |m| {
        assert!(!m.living.effects.is_empty(), "active effects are copied");
        assert!(m.living.absorption >= 3.0, "absorption is copied (got {})", m.living.absorption);
        assert!(m.variant.is_baby(), "a baby zombie becomes a baby drowned");
    });
}

/// R6-96: the drowning conversion's post step is `handleAttributes(.., CONVERSION)` (`Zombie`,
/// ): the knockback-resistance bonus is rolled.
#[test]
fn drowning_conversion_rolls_the_zombie_attribute_bonuses() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = drown_zombie(&mut srv, |_| {});
    let kb = with_mob(&mut srv, eid, |m| m.living.attributes.value_now("knockback_resistance"));
    assert!(kb > 0.0, "handleAttributes adds the random knockback bonus (got {kb})");
}

// ---------------------------------------------------------------------------------------------
// R6-92: `MushroomCow.shear` converts in place (name and leash survive)
// ---------------------------------------------------------------------------------------------

#[test]
fn shearing_a_mooshroom_keeps_its_name_and_leash() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:mooshroom 1.5 201.0 0.5 {NoAI:1b,CustomName:"Bessie"}"#);
    let moo = find_kind(&srv, "minecraft:mooshroom");
    c.sync(&mut srv, 2);
    // Another mob holds the lead: the holding player's own click would only unleash (`Mob.interact`).
    srv.cmd("summon minecraft:pig 4.5 201.0 0.5 {NoAI:1b}");
    let pig = find_kind(&srv, "minecraft:pig");
    with_mob(&mut srv, moo, |m| {
        m.leash = Some(beichen_player::entity::leash::LeashData::to_entity(pig));
        m.living.fall_distance = 4.0;
    });
    c.sync(&mut srv, 2);
    assert!(with_mob(&mut srv, moo, |m| m.leash.is_some()), "the mooshroom is leashed");
    hold_item(&mut srv, &mut c, "shears");
    c.interact_entity(&mut srv, moo, 0);
    c.sync(&mut srv, 2);
    let cow = find_kind(&srv, "minecraft:cow");
    assert!(srv.server.entity_of(cow).is_some_and(|e| e.custom_name.is_some()), "the cow keeps the custom name");
    assert!(with_mob(&mut srv, cow, |m| m.leash.is_some()), "the cow keeps the leash");
    assert!(with_mob(&mut srv, cow, |m| m.living.fall_distance) >= 4.0, "the cow keeps the fall distance");
}

// ---------------------------------------------------------------------------------------------
// R6-93: bucketed axolotl / tropical fish / salmon keep their variant
// ---------------------------------------------------------------------------------------------

fn bucket_round_trip(kind: &str, set: impl FnOnce(&mut MobData)) -> (TestServer, i32) {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(&format!("summon minecraft:{kind} 2.5 201.0 2.5 {{NoAI:1b}}"));
    let eid = find_kind(&srv, &format!("minecraft:{kind}"));
    with_mob(&mut srv, eid, set);
    c.sync(&mut srv, 2);
    hold_item(&mut srv, &mut c, "water_bucket");
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3::new(2.5, 201.0, 2.5));
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    let released = find_kind(&srv, &format!("minecraft:{kind}"));
    (srv, released)
}

#[test]
fn a_bucketed_axolotl_keeps_its_variant() {
    let (mut srv, eid) = bucket_round_trip("axolotl", |m| {
        if let MobVariant::Axolotl { variant, .. } = &mut m.variant {
            *variant = 3;
        }
    });
    let v = with_mob(&mut srv, eid, |m| match &m.variant {
        MobVariant::Axolotl { variant, .. } => *variant,
        _ => panic!("axolotl"),
    });
    assert_eq!(v, 3, "AXOLOTL_VARIANT round-trips through the bucket (Axolotl)");
}

#[test]
fn a_bucketed_tropical_fish_keeps_its_pattern_and_colors() {
    let packed = 257 | (5 << 16) | (11 << 24);
    let (mut srv, eid) = bucket_round_trip("tropical_fish", |m| {
        if let MobVariant::TropicalFish { variant, .. } = &mut m.variant {
            *variant = packed;
        }
    });
    let v = with_mob(&mut srv, eid, |m| match &m.variant {
        MobVariant::TropicalFish { variant, .. } => *variant,
        _ => panic!("tropical fish"),
    });
    assert_eq!(v, packed, "the pattern and both colors round-trip (TropicalFish)");
}

#[test]
fn a_bucketed_salmon_keeps_its_size() {
    let (mut srv, eid) = bucket_round_trip("salmon", |m| {
        if let MobVariant::Salmon { size, .. } = &mut m.variant {
            *size = 2;
        }
    });
    let v = with_mob(&mut srv, eid, |m| match &m.variant {
        MobVariant::Salmon { size, .. } => *size,
        _ => panic!("salmon"),
    });
    assert_eq!(v, 2, "SALMON_SIZE round-trips through the bucket (Salmon)");
}

// ---------------------------------------------------------------------------------------------
// R6-94: `ItemStack.consume` skips creative (`IronGolem`)
// R6-86: `hurtAndConvertOnBreak` skips creative (`ItemStack`)
// ---------------------------------------------------------------------------------------------

#[test]
fn a_creative_player_keeps_the_iron_ingot_when_healing_a_golem() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:iron_golem 2.5 201.0 0.5 {NoAI:1b,Health:50.0f}"#);
    let golem = find_kind(&srv, "minecraft:iron_golem");
    with_mob(&mut srv, golem, |m| m.living.health = 40.0);
    hold_item(&mut srv, &mut c, "iron_ingot");
    c.interact_entity(&mut srv, golem, 0);
    assert_eq!(with_mob(&mut srv, golem, |m| m.living.health), 65.0, "the golem healed");
    assert_eq!(srv.count_item(N, "iron_ingot"), 1, "a creative player keeps the ingot");
}

#[test]
fn a_creative_rider_takes_no_rod_wear_from_a_boost() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 6);
    let out = srv.cmd(
        r#"summon minecraft:pig 0.5 201.0 0.5 {NoAI:1b,equipment:{saddle:{id:"minecraft:saddle",count:1}}}"#,
    );
    assert!(out.contains("Summoned"), "{out}");
    let pig = find_kind(&srv, "minecraft:pig");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, pig, 0);
    assert_eq!(srv.player(N).vehicle, Some(pig), "the player rides the pig");
    hold_item(&mut srv, &mut c, "carrot_on_a_stick");
    c.use_item(&mut srv, 0);
    let (_, _, boosting) = beichen_server::gameplay::mobs::steer::boost_state(&srv.server, pig).expect("steering state");
    assert!(boosting, "the rod boosts the pig");
    let p = srv.player(N);
    let s = p.inventory.slots[36 + p.inventory.selected as usize].0.clone().expect("rod");
    assert_eq!(s.item.name(), "minecraft:carrot_on_a_stick");
    assert_eq!(damage_of(&s), None, "creative mode takes no durability damage");
}

// ---------------------------------------------------------------------------------------------
// Round 2: `Hoglin.finishConversion` keeps equipment but NOT canPickUpLoot, `Zoglin.setBaby` sets the attack
// damage, and an axolotl created for BUCKET rolls nothing (`Axolotl.finalizeSpawn`)
// ---------------------------------------------------------------------------------------------

fn convert_hoglin(srv: &mut TestServer, nbt: &str) -> i32 {
    let out = srv.cmd(&format!(r#"summon minecraft:hoglin 6.5 201.0 6.5 {nbt}"#));
    assert!(out.contains("Summoned"), "{out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:hoglin" && e.tags.iter().any(|t| t == "hg"))
        .map(|e| e.eid)
        .expect("the tagged hoglin");
    with_mob(srv, eid, |m| {
        m.can_pick_up_loot = true;
        m.living.equipment[SLOT_MAINHAND] = stack("minecraft:golden_sword", 1, None, None);
        if let MobVariant::Hoglin { time_in_overworld, .. } = &mut m.variant {
            *time_in_overworld = 300;
        }
    });
    for _ in 0..6 {
        srv.tick();
        if with_mob_opt(srv, eid, |m| m.type_name() == "minecraft:zoglin") {
            return eid;
        }
    }
    panic!("the hoglin never converted");
}

/// `Hoglin.finishConversion`: `ConversionParams.single(this, true, false)` (`Hoglin`).
#[test]
fn hoglin_conversion_keeps_equipment_but_not_can_pick_up_loot() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = convert_hoglin(&mut srv, r#"{Tags:["hg"]}"#);
    with_mob(&mut srv, eid, |m| {
        assert_eq!(m.living.equipment[SLOT_MAINHAND].item.name(), "minecraft:golden_sword", "keepEquipment");
        assert!(!m.can_pick_up_loot, "preserveCanPickUpLoot is false for the hoglin");
    });
}

/// `Zoglin.setBaby` (`Zoglin`): a baby takes ATTACK_DAMAGE base 0.5 — converted from a baby hoglin.
#[test]
fn a_converted_baby_hoglin_becomes_a_baby_zoglin_with_half_attack_damage() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = convert_hoglin(&mut srv, r#"{Tags:["hg"],Age:-24000}"#);
    with_mob(&mut srv, eid, |m| {
        assert!(matches!(m.variant, MobVariant::Zoglin { baby: true }), "the zoglin is a baby");
        assert_eq!(m.living.attributes.value_now("attack_damage"), 0.5);
    });
}

/// The same rule on the `finalizeSpawn` path (`Zoglin.finalizeSpawn` rolls 20 % babies).
#[test]
fn a_spawned_baby_zoglin_has_half_attack_damage() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let (mut babies, mut adults) = (0, 0);
    for i in 0..80 {
        let eid = srv.summon("minecraft:zoglin", 3.5 + (i % 5) as f64, 201.0, 3.5, "{NoAI:1b}");
        let difficulty = beichen_server::gameplay::spawning::difficulty_instance(
            &srv.server,
            beichen_world::LevelId::OVERWORLD,
            mc_data::math::BlockPos::new(3, 201, 3),
        );
        beichen_server::gameplay::spawning::finalize_spawn_for_reason(&mut srv.server, eid, &difficulty, None, "natural");
        with_mob(&mut srv, eid, |m| {
            let damage = m.living.attributes.value_now("attack_damage");
            if matches!(m.variant, MobVariant::Zoglin { baby: true }) {
                babies += 1;
                assert_eq!(damage, 0.5, "a baby zoglin hits for 0.5");
            } else {
                adults += 1;
                assert!(damage > 0.5, "an adult zoglin keeps its full base damage (got {damage})");
            }
        });
    }
    assert!(babies > 0 && adults > 0, "the 20% roll gave {babies} babies and {adults} adults");
}

fn rng_probe(srv: &TestServer) -> i32 {
    let mut r = srv.server.level(beichen_world::LevelId::OVERWORLD).world_ticks.random;
    r.next_int_bound(1 << 30)
}

/// `Axolotl.finalizeSpawn` returns the group data at once for BUCKET (`Axolotl`): no variant or
/// baby roll, no `Mob.finalizeSpawn`, and no draw from the level random.
#[test]
fn an_axolotl_created_for_a_bucket_rolls_nothing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    for i in 0..30 {
        let eid = srv.summon("minecraft:axolotl", 3.5 + (i % 5) as f64, 201.0, 3.5, "{NoAI:1b}");
        let before = with_mob(&mut srv, eid, |m| match &m.variant {
            MobVariant::Axolotl { variant, .. } => (*variant, m.age),
            _ => panic!("axolotl"),
        });
        let probe = rng_probe(&srv);
        let difficulty = beichen_server::gameplay::spawning::difficulty_instance(
            &srv.server,
            beichen_world::LevelId::OVERWORLD,
            mc_data::math::BlockPos::new(3, 201, 3),
        );
        beichen_server::gameplay::spawning::finalize_spawn_for_reason(&mut srv.server, eid, &difficulty, None, "bucket");
        assert_eq!(rng_probe(&srv), probe, "BUCKET finalizeSpawn draws no random");
        let after = with_mob(&mut srv, eid, |m| match &m.variant {
            MobVariant::Axolotl { variant, .. } => (*variant, m.age),
            _ => panic!("axolotl"),
        });
        assert_eq!(after, before, "the variant and age are untouched");
    }
}

// ---------------------------------------------------------------------------------------------
// Round 3
// ---------------------------------------------------------------------------------------------

use mc_protocol::packets::play_clientbound_world as wp;

/// `Zombie.convertVillagerToZombieVillager` is `convertTo(ZOMBIE_VILLAGER, single(villager, true, true), ..)`
/// (`Zombie`): `convertCommon` copies the baby flag, effects, absorption, `canPickUpLoot` and the drop
/// chances, and `finalizeSpawn(CONVERSION)` rolls none of them again.
#[test]
fn a_zombie_killed_baby_villager_becomes_a_baby_zombie_villager_with_the_common_carry() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("difficulty hard");
    let villager = srv.summon_eid("minecraft:villager", 2.0, 201.0, 2.0, r#"{Age:-24000,CanPickUpLoot:1b,Tags:["vv"]}"#);
    let zombie = srv.summon_eid("minecraft:zombie", 3.0, 201.0, 3.0, "{}");
    srv.cmd("effect give @e[tag=vv] minecraft:speed 1000 1");
    with_mob(&mut srv, villager, |m| {
        assert!(m.can_pick_up_loot, "the source villager has pickup enabled");
        m.living.equipment[SLOT_MAINHAND] = stack("minecraft:bread", 1, None, None);
        m.living.drop_chances[SLOT_MAINHAND] = 2.0;
    });
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, villager, &src, 100.0, Some(zombie));
    with_mob(&mut srv, villager, |m| {
        assert_eq!(m.type_name(), "minecraft:zombie_villager", "converted in place");
        assert!(m.variant.is_baby(), "a baby villager becomes a baby zombie villager");
        assert!(m.can_pick_up_loot, "`preserveCanPickUpLoot` copies the flag");
        assert!(!m.living.effects.is_empty(), "the active effects are copied");
        assert_eq!(m.living.equipment[SLOT_MAINHAND].item.name(), "minecraft:bread");
        assert_eq!(m.living.drop_chances[SLOT_MAINHAND], 2.0, "the drop chance travels with the slot");
    });
}

/// `Zoglin.readAdditionalSaveData` calls `setBaby` (`Zoglin`), which sets the 0.5 attack damage.
#[test]
fn a_zoglin_loaded_from_nbt_with_is_baby_has_half_attack_damage() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let baby = srv.summon_eid("minecraft:zoglin", 3.5, 201.0, 3.5, "{NoAI:1b,IsBaby:1b}");
    let adult = srv.summon_eid("minecraft:zoglin", 4.5, 201.0, 3.5, "{NoAI:1b}");
    assert_eq!(with_mob(&mut srv, baby, |m| m.living.attributes.value_now("attack_damage")), 0.5);
    assert!(with_mob(&mut srv, adult, |m| m.living.attributes.value_now("attack_damage")) > 0.5);
}

fn allay_with(hand: Option<ItemStack>, inventory: Option<ItemStack>) -> MobData {
    use beichen_server::world::list_container::ListBackedContainer as _;
    let mut m = MobData::new("minecraft:allay").expect("allay");
    if let Some(h) = hand {
        m.living.equipment[SLOT_MAINHAND] = h;
    }
    if let (Some(i), MobVariant::Allay { inventory, .. }) = (inventory, &mut m.variant) {
        inventory.set_item(0, i);
    }
    m
}

fn allay_inventory_of(m: &MobData) -> ItemStack {
    use beichen_server::world::list_container::ListBackedContainer as _;
    match &m.variant {
        MobVariant::Allay { inventory, .. } => inventory.get_item(0).clone(),
        _ => panic!("an allay"),
    }
}

/// `Allay.addAdditionalSaveData` / `readAdditionalSaveData` (`Allay`) with `InventoryCarrier`'s
/// `Inventory` list.
#[test]
fn an_allay_inventory_round_trips_through_nbt() {
    use beichen_player::entity::living::{mob_from_nbt, mob_to_nbt};
    let m = allay_with(
        Some(stack("minecraft:diamond", 1, None, None)),
        Some(stack("minecraft:diamond_pickaxe", 1, Some(777), Some(5))),
    );
    let mut tag = mc_nbt::Compound::new();
    mob_to_nbt(&m, &mut tag);
    assert_eq!(tag.get_list("Inventory").map(|l| l.len()), Some(1), "one stack in the Inventory list");
    let back = mob_from_nbt("minecraft:allay", &tag).expect("allay");
    let inv = allay_inventory_of(&back);
    assert_eq!(inv.item.name(), "minecraft:diamond_pickaxe");
    assert_eq!(damage_of(&inv), Some(777), "components round-trip");
    assert_eq!(back.living.equipment[SLOT_MAINHAND].item.name(), "minecraft:diamond", "the hand item is kept");
}

/// The B6.1 shape: a saved allay has the hand item and no `Inventory` tag (`readInventoryFromTag` ignores a
/// missing list).
#[test]
fn an_allay_saved_without_an_inventory_tag_loads_with_an_empty_inventory() {
    use beichen_player::entity::living::{mob_from_nbt, mob_to_nbt};
    let m = allay_with(Some(stack("minecraft:diamond", 1, None, None)), None);
    let mut tag = mc_nbt::Compound::new();
    mob_to_nbt(&m, &mut tag);
    tag.remove("Inventory");
    let back = mob_from_nbt("minecraft:allay", &tag).expect("allay");
    assert!(allay_inventory_of(&back).is_empty(), "no Inventory tag, no items");
    assert_eq!(back.living.equipment[SLOT_MAINHAND].item.name(), "minecraft:diamond", "the hand item is kept");
}

fn ground_items(srv: &TestServer, name: &str) -> Vec<(i32, ItemStack)> {
    let mut v: Vec<(i32, ItemStack)> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if !e.removed && stack.item.name() == name => Some((e.eid, stack.clone())),
            _ => None,
        })
        .collect();
    v.sort_by_key(|(eid, _)| *eid);
    v
}

/// `Allay.dropEquipment` (`Allay`): `super.dropEquipment`, then the inventory's items, then the
/// main-hand stack.
#[test]
fn an_allays_death_drops_the_inventory_before_the_hand_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = srv.summon_eid("minecraft:allay", 3.5, 201.0, 3.5, "{NoAI:1b}");
    set_mainhand(&mut srv, eid, stack("minecraft:diamond", 1, None, None));
    set_inventory(&mut srv, eid, stack("minecraft:gold_ingot", 1, None, None));
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:generic");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 1000.0, None);
    let gold = ground_items(&srv, "minecraft:gold_ingot");
    let diamond = ground_items(&srv, "minecraft:diamond");
    assert_eq!((gold.len(), diamond.len()), (1, 1), "both stacks drop once");
    assert!(gold[0].0 < diamond[0].0, "the inventory item is spawned before the hand item");
}

/// `Allay.mobInteract` take-back throws the inventory with the 3-argument `BehaviorUtils.throwItem`
/// (`Allay`, `BehaviorUtils`): hand offset 0.3 below the eye and `setDefaultPickUpDelay`
/// (10, `ItemEntity`).
#[test]
fn the_take_back_throw_leaves_at_hand_offset_three_tenths_with_a_ten_tick_delay() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = srv.summon_eid("minecraft:allay", 1.5, 201.0, 2.5, "{NoAI:1b}");
    set_mainhand(&mut srv, allay, stack("minecraft:diamond", 1, None, None));
    set_inventory(&mut srv, allay, stack("minecraft:gold_ingot", 1, None, None));
    c.sync(&mut srv, 2);
    let (feet_y, eye) = {
        let e = srv.server.entity_of(allay).expect("allay");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        (e.feet_pos().y, m.eye_height() as f64)
    };
    // Called directly: ticking first would let the thrown item fall to the floor.
    let player_eid = srv.eid(N);
    beichen_server::gameplay::mobs::allay::mob_interact(&mut srv.server, player_eid, allay, 0);
    let thrown = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Item { stack, .. } if !e.removed && stack.item.name() == "minecraft:gold_ingot"))
        .map(|e| (e.pos.y - mc_physics::Kinematics::default_half_extents("minecraft:item").y, match &e.data { EntData::Item { pickup_delay, .. } => *pickup_delay, _ => 0 }))
        .expect("the inventory item was thrown");
    // The store holds the item's centre (`pos.y - half height` is vanilla's feet `y = eyeY - 0.3`).
    let expected = feet_y + eye - 0.3;
    assert!((thrown.0 - expected).abs() < 1e-6, "item y {} vs {}", thrown.0, expected);
    assert!(thrown.1 <= 10 && thrown.1 > 0, "the default pickup delay is 10 (got {})", thrown.1);
}

/// `InventoryCarrier.pickUpItem` (`InventoryCarrier`): `take` sends the take-item packet for the taken
/// count and the remainder stays with its metadata updated.
#[test]
fn an_allay_pickup_sends_the_take_packet_and_shrinks_the_ground_stack() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let allay = summon_allay(&mut srv);
    set_mainhand(&mut srv, allay, stack("minecraft:diamond", 1, None, None));
    let item = drop_item(&mut srv, stack("minecraft:diamond", 70, None, None), Vec3::new(0.5, 201.3, 2.5));
    c.clear_journal();
    run_ticks(&mut srv, 60);
    c.sync(&mut srv, 2);
    assert_eq!(inventory_stack(&srv, allay).count, 64, "the inventory fills to 64");
    let left = match &srv.server.entity_of(item).expect("remainder").data {
        EntData::Item { stack, .. } => stack.count,
        _ => panic!("item"),
    };
    assert_eq!(left, 6, "the remainder stays");
    let takes: Vec<wp::TakeItemEntity> =
        c.all::<wp::TakeItemEntity>().into_iter().filter(|t| t.item_id == item && t.player_id == allay).collect();
    assert_eq!(takes.len(), 1, "one take-item packet");
    assert_eq!(takes[0].amount, 64, "for the taken count");
}
