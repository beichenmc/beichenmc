//! Round 6 R6-14: a stack whose components this build cannot decode (`DataComponentPatch::opaque`) keeps them
//! through every holder the server loads, extracts and saves: mob and stand equipment, item entities, an arrow's
//! pickup stack, a trident's thrown stack and a frame's item.
//!
//! Vanilla anchors:
//! - `ItemStack.CODEC` (`ItemStack`): the codec every holder below stores its stack with.
//! - `AbstractArrow.tryPickup` / `getPickupItem` (`AbstractArrow`) and the expiry drop
//!   (`AbstractArrow`).
//! - `ThrownTrident.tick` loyalty return and pickup (`ThrownTrident`), `spawnAtLocation` of the
//!   pickup stack when the owner is gone.
//! - `ItemFrame.dropItem` (`ItemFrame`).

use beichen_player::entity::nbt::entity_to_nbt;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{entities, hanging};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

const N: &str = "OpaqueBot";
const FEET_Y: f64 = 201.0;
/// The component the build cannot decode: an id no registry has.
const KEY: &str = "mymod:fancy";
const SNBT: &str = "{\"mymod:fancy\":{charge:7},\"minecraft:damage\":\"nope\"}";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn expected_components() -> Compound {
    mc_nbt::snbt::parse_compound(SNBT).expect("snbt")
}

fn fancy() -> Tag {
    let mut c = Compound::new();
    c.put_int("charge", 7);
    Tag::Compound(c)
}

/// A stack carrying the opaque component.
fn opaque_stack(name: &str) -> ItemStack {
    let item = mc_data::item::Item::from_name(name).expect(name);
    let mut stack = ItemStack { item, count: 1, patch: Default::default() };
    stack.patch.push_opaque(KEY.to_string(), fancy());
    stack
}

fn carries(stack: &ItemStack) -> bool {
    stack.patch.opaque().iter().any(|(k, v)| k == KEY && *v == fancy())
}

fn components_of(tag: &Compound) -> Option<&Compound> {
    tag.get_compound("components")
}

fn inventory_stack(srv: &TestServer, item: &str) -> Option<ItemStack> {
    srv.player(N).inventory.slots.iter().filter_map(|s| s.0.clone()).find(|s| s.item.name() == item)
}

fn dropped_stack(srv: &TestServer, item: &str) -> Option<ItemStack> {
    srv.server.overworld().entities.iter().filter(|e| !e.removed).find_map(|e| match &e.data {
        EntData::Item { stack, .. } if stack.item.name() == item => Some(stack.clone()),
        _ => None,
    })
}

/// `LivingEntity.addAdditionalSaveData` / `Mob.readAdditionalSaveData`: a mob's `equipment` slots.
#[test]
fn mob_and_stand_equipment_keep_components_they_cannot_decode() {
    let (mut srv, _c) = boot();
    let nbt = format!("{{NoAI:1b,equipment:{{mainhand:{{id:\"minecraft:diamond_sword\",count:1,components:{SNBT}}}}}}}");
    let zombie = srv.summon("minecraft:zombie", 4.5, FEET_Y, 0.5, &nbt);
    let tag = entity_to_nbt(srv.server.entity_of(zombie).expect("zombie"));
    let sword = tag.get_compound("equipment").and_then(|e| e.get_compound("mainhand")).expect("mainhand is saved");
    assert_eq!(components_of(sword), Some(&expected_components()), "the zombie rewrote its mainhand components");

    let nbt = format!("{{equipment:{{head:{{id:\"minecraft:iron_helmet\",count:1,components:{SNBT}}}}}}}");
    let stand = srv.summon("minecraft:armor_stand", 6.5, FEET_Y, 0.5, &nbt);
    let tag = entity_to_nbt(srv.server.entity_of(stand).expect("stand"));
    let head = tag.get_compound("equipment").and_then(|e| e.get_compound("head")).expect("head is saved");
    assert_eq!(components_of(head), Some(&expected_components()), "the stand rewrote its head components");
}

/// `ItemEntity.addAdditionalSaveData` / `playerTouch`: the stack is saved whole and handed to the player whole.
#[test]
fn an_item_entity_keeps_components_it_cannot_decode_through_save_and_pickup() {
    let (mut srv, _c) = boot();
    srv.tp(N, 20.5, FEET_Y, 20.5);
    let nbt = format!("{{Item:{{id:\"minecraft:diamond_sword\",count:1,components:{SNBT}}},PickupDelay:0s}}");
    let item = srv.summon("minecraft:item", 0.5, FEET_Y, 0.5, &nbt);
    let tag = entity_to_nbt(srv.server.entity_of(item).expect("item entity"));
    let saved = tag.get_compound("Item").expect("Item is saved");
    assert_eq!(components_of(saved), Some(&expected_components()), "the item entity rewrote its components");

    srv.tp(N, 0.5, FEET_Y, 0.5);
    srv.tick_until("the player picks the sword up", 40, |s| {
        s.players.players.values().any(|p| p.inventory.slots.iter().any(|slot| slot.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:diamond_sword")))
    });
    let held = inventory_stack(&srv, "minecraft:diamond_sword").expect("sword in inventory");
    assert!(carries(&held), "the pickup dropped the component: {:?}", held.patch);
}

/// `AbstractArrow.tryPickup` hands out `getPickupItem()`: the arrow's loaded `item`, opaque components included.
#[test]
fn a_stuck_arrow_hands_out_the_stack_it_was_loaded_with() {
    let (mut srv, _c) = boot();
    let nbt = format!("{{pickup:1b,item:{{id:\"minecraft:arrow\",count:1,components:{SNBT}}}}}");
    let arrow = srv.summon("minecraft:arrow", 0.5, FEET_Y, 0.5, &nbt);
    // The saved arrow keeps `item` whole.
    let tag = entity_to_nbt(srv.server.entity_of(arrow).expect("arrow"));
    let saved = tag.get_compound("item").expect("item is saved");
    assert_eq!(components_of(saved), Some(&expected_components()), "the arrow rewrote its item components");

    if let Some(e) = srv.server.entity_of_mut(arrow) {
        e.vel = Vec3::new(0.0, 0.0, 0.0);
        if let EntData::Arrow { in_ground, in_ground_time, .. } = &mut e.data {
            *in_ground = true;
            *in_ground_time = 7;
        }
    }
    srv.tick_until("the player collects the arrow", 40, |s| {
        s.entity_of(arrow).is_none_or(|e| e.removed)
    });
    let got = inventory_stack(&srv, "minecraft:arrow").expect("the arrow item is in the inventory");
    assert!(carries(&got), "the pickup stack lost the component: {:?}", got.patch);
}

/// `AbstractArrow.onHitEntity` deflect then `spawnAtLocation(getPickupItem())` once the arrow has stopped
/// (`AbstractArrow`): the dropped stack is the pickup stack, opaque components included.
#[test]
fn a_deflected_arrow_drops_the_stack_it_was_loaded_with() {
    let (mut srv, _c) = boot();
    let mut cv = FakeClient::connect(&mut srv, "OpaqueVictim");
    srv.tp("OpaqueVictim", 0.5, FEET_Y, 0.5);
    srv.tp(N, -6.5, FEET_Y, 0.5);
    cv.sync(&mut srv, 8);
    srv.cmd("gamemode creative OpaqueVictim");
    cv.sync(&mut srv, 4);
    let owner = srv.eid(N);
    let arrow = entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: Some(owner),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: Some(Box::new(opaque_stack("minecraft:arrow"))),
        },
        Vec3::new(0.199, FEET_Y + 0.9, 0.5),
        Vec3::new(0.002, 0.0, 0.0),
        0.0,
        0.0,
        Some(owner),
    );
    for _ in 0..4 {
        srv.tick();
        cv.pump(&mut srv);
    }
    assert!(srv.server.entity_of(arrow).is_none_or(|e| e.removed), "the stopped arrow is discarded");
    let drop = dropped_stack(&srv, "minecraft:arrow").expect("the arrow drops its pickup item");
    assert!(carries(&drop), "the expiry drop lost the component: {:?}", drop.patch);
}
fn spawn_trident(srv: &mut TestServer, owner: Option<i32>, no_physics: bool, in_ground: bool) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Trident {
            base_damage: 8.0,
            pickup: 1,
            life: 0,
            loyalty: 3,
            owner,
            dealt: true,
            in_ground,
            in_ground_time: 0,
            no_physics,
            return_ticks: 0,
            stack: opaque_stack("minecraft:trident"),
        },
        Vec3::new(0.5, FEET_Y + 0.5, 0.5),
        Vec3::new(0.0, 0.0, 0.0),
        0.0,
        0.0,
        owner,
    )
}

/// A trident whose owner is gone drops its thrown stack (`spawnAtLocation(level, pickupItem, 0.1F)`).
#[test]
fn a_trident_with_no_owner_drops_its_thrown_stack_whole() {
    let (mut srv, _c) = boot();
    srv.tp(N, 30.5, FEET_Y, 30.5);
    spawn_trident(&mut srv, Some(-999), true, false);
    srv.tick();
    let drop = dropped_stack(&srv, "minecraft:trident").expect("the trident drops");
    assert!(carries(&drop), "the failed-owner drop lost the component: {:?}", drop.patch);
}

/// The loyalty return (`ThrownTrident.tick`) and the walk-over pickup both hand out the thrown stack.
#[test]
fn a_returning_and_a_stuck_trident_hand_back_the_thrown_stack_whole() {
    let (mut srv, _c) = boot();
    let owner = srv.eid(N);
    // Loyalty return: dealt, owned, noPhysics: it flies to the owner and is reclaimed.
    let returning = spawn_trident(&mut srv, Some(owner), true, false);
    srv.tick_until("the trident is reclaimed", 60, |s| s.entity_of(returning).is_none_or(|e| e.removed));
    let got = inventory_stack(&srv, "minecraft:trident").expect("the trident came back");
    assert!(carries(&got), "the loyalty return lost the component: {:?}", got.patch);

    // Walk-over pickup of a trident stuck in the platform.
    srv.cmd("clear");
    let stuck = spawn_trident(&mut srv, Some(owner), false, true);
    srv.tick_until("the stuck trident is picked up", 60, |s| s.entity_of(stuck).is_none_or(|e| e.removed));
    let got = inventory_stack(&srv, "minecraft:trident").expect("the stuck trident was picked up");
    assert!(carries(&got), "the walk-over pickup lost the component: {:?}", got.patch);
}

/// `ItemFrame.dropItem` drops the framed stack (`ItemFrame`); the stack keeps its components.
#[test]
fn a_broken_frame_drops_its_item_with_the_components_it_cannot_decode() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 4.5, FEET_Y, 8.5);
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);
    srv.give(N, "item_frame", 1);
    c.hold(&mut srv, "item_frame");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(4, 202, 5), 3);
    c.sync(&mut srv, 2);
    let frame = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::ItemFrame { .. }))
        .map(|e| e.eid)
        .expect("a frame");
    if let Some(e) = srv.server.entity_of_mut(frame) {
        if let EntData::ItemFrame { item, .. } = &mut e.data {
            *item = Some(opaque_stack("minecraft:diamond_sword"));
        }
    }
    // The saved frame keeps the stack.
    let tag = entity_to_nbt(srv.server.entity_of(frame).expect("frame"));
    let saved = tag.get_compound("Item").expect("Item is saved");
    assert!(saved.get_compound("components").is_some_and(|c| c.contains_key(KEY)), "the frame rewrote its item");

    let pid = srv.player(N).eid;
    hanging::frame_hurt(&mut srv.server, LevelId::OVERWORLD, frame, Some(pid), false);
    srv.tick_n(1);
    let drop = dropped_stack(&srv, "minecraft:diamond_sword").expect("the framed item drops");
    assert!(carries(&drop), "the frame break lost the component: {:?}", drop.patch);
}

/// R6-61: `SetComponentsFunction` stores a component the JSON arms do not model through the persistent codec
/// (typed: the wire form can encode it), and keeps only what no codec can read as an opaque component. It used to
/// wrap every such value as `DataComponent::Nbt`, which the wire encodes as a network NBT under the component's
/// own id (`food` as an NBT tag), corrupting the client's decode.
#[test]
fn set_components_decodes_what_the_port_models_and_keeps_the_rest_raw() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let pack = srv.server.core.config.world_dir.join("datapacks").join("components");
    let function = pack.join("data/test/item_modifier");
    std::fs::create_dir_all(&function).expect("pack dirs");
    std::fs::write(
        pack.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"set components"}}"#,
    )
    .expect("pack.mcmeta");
    std::fs::write(
        function.join("mixed.json"),
        r#"{"function":"minecraft:set_components","components":{
            "minecraft:food":{"nutrition":4,"saturation":1.5},
            "minecraft:weapon":{"item_damage_per_attack":"bad"},
            "mymod:fancy":{"charge":7}}}"#,
    )
    .expect("modifier");
    srv.cmd("reload");
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:stone 1"));
    let out = srv.cmd(&format!("item modify entity {N} hotbar.0 test:mixed"));
    assert!(!out.contains("Can't find"), "{out}");

    let stack = inventory_stack(&srv, "minecraft:stone").expect("the stone");
    assert!(
        matches!(stack.patch.get_named("food"), Some(mc_protocol::item::DataComponent::Food { nutrition: 4, .. })),
        "food must be typed: {:?}",
        stack.patch
    );
    let mut raw: Vec<&str> = stack.patch.opaque().iter().map(|(k, _)| k.as_str()).collect();
    raw.sort_unstable();
    assert_eq!(raw, ["minecraft:weapon", "mymod:fancy"], "only what no codec reads stays raw");
    // Nothing raw reaches the wire.
    let mut wire = Vec::new();
    mc_protocol::Encode::encode(&stack, &mut wire);
    let mut plain = stack.clone();
    plain.patch = stack.patch.without_opaque();
    let mut expected = Vec::new();
    mc_protocol::Encode::encode(&plain, &mut expected);
    assert_eq!(wire, expected);
}

fn stone_items(srv: &TestServer) -> Vec<ItemStack> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:stone" => Some(stack.clone()),
            _ => None,
        })
        .collect()
}

/// Round 2 (P2): `ItemStack.isSameItemSameComponents` compares the whole component map, so an item entity
/// carrying an opaque component never merges with a plain one of the same item.
#[test]
fn an_opaque_item_entity_does_not_merge_with_a_plain_one() {
    let (mut srv, _c) = boot();
    srv.tp(N, 30.5, FEET_Y, 30.5);
    srv.summon("minecraft:item", 0.5, FEET_Y, 0.5, "{Item:{id:\"minecraft:stone\",count:1},PickupDelay:0s}");
    srv.summon(
        "minecraft:item",
        0.6,
        FEET_Y,
        0.5,
        &format!("{{Item:{{id:\"minecraft:stone\",count:1,components:{SNBT}}},PickupDelay:0s}}"),
    );
    srv.tick_n(40);
    let items = stone_items(&srv);
    assert_eq!(items.len(), 2, "the two stacks must stay apart: {items:?}");
    assert!(items.iter().any(carries) && items.iter().any(|s| !carries(s)));
}

/// Round 2 (P2): picking a plain stack up beside a stack carrying an opaque component fills a new slot.
#[test]
fn a_plain_pickup_does_not_join_an_opaque_stack() {
    let (mut srv, _c) = boot();
    let flat = 36;
    srv.player_mut(N).inventory.slots[flat] = mc_protocol::item::Slot(Some(opaque_stack("minecraft:stone")));
    srv.summon("minecraft:item", 0.5, FEET_Y, 0.5, "{Item:{id:\"minecraft:stone\",count:1},PickupDelay:0s}");
    srv.tick_until("the stone is picked up", 40, |s| stone_items_none(s));
    let slots: Vec<ItemStack> = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.clone())
        .filter(|s| s.item.name() == "minecraft:stone")
        .collect();
    assert_eq!(slots.len(), 2, "two stacks, not one merged: {slots:?}");
    assert!(slots.iter().all(|s| s.count == 1));
    assert!(slots.iter().any(carries) && slots.iter().any(|s| !carries(s)));
}

fn stone_items_none(server: &beichen_server::Server) -> bool {
    !server.overworld().entities.iter().any(|e| {
        !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:stone")
    })
}

/// Round 2 (P2): `ItemCost.CODEC` carries the `components` predicate (`ItemCost`): a saved and reloaded
/// trade still pins the exact potion instead of accepting any.
#[test]
fn a_trade_cost_keeps_its_component_predicate_through_save_and_load() {
    let (mut srv, _c) = boot();
    let nbt = concat!(
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
        "Offers:{Recipes:[{buy:{id:\"minecraft:potion\",count:1,components:{\"minecraft:potion_contents\":{potion:\"minecraft:water\"}}},",
        "sell:{id:\"minecraft:emerald\",count:1},maxUses:4,xp:1}]}}"
    );
    let villager = srv.summon("minecraft:villager", 6.5, FEET_Y, 6.5, nbt);
    let tag = entity_to_nbt(srv.server.entity_of(villager).expect("villager"));
    let buy = tag
        .get_compound("Offers")
        .and_then(|o| o.get_list("Recipes"))
        .and_then(|l| l.get_compound(0))
        .and_then(|r| r.get_compound("buy"))
        .expect("the trade is saved");
    let potion = buy
        .get_compound("components")
        .and_then(|c| c.get_compound("minecraft:potion_contents"))
        .expect("the cost's component predicate is saved");
    assert_eq!(potion.get_str("potion"), Some("minecraft:water"));
}

/// Round 3 (P3): stacks whose components were added in a different order are the same stack (vanilla compares the
/// component maps), so a hopper stacks them. Three items with the two orders alternating: whichever order the chest
/// reloads its stack with, one of them arrives in the other order.
#[test]
fn a_hopper_stacks_items_whose_components_were_added_in_a_different_order() {
    use mc_protocol::item::DataComponent;
    let (mut srv, _c) = boot();
    srv.tp(N, 30.5, FEET_Y, 30.5);
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv.cmd("setblock 4 201 5 minecraft:chest");
    srv.tick_n(2);
    let stone = mc_data::item::Item::from_name("minecraft:stone").expect("stone");
    let stack = |reverse: bool| {
        let mut s = ItemStack { item: stone, count: 1, patch: Default::default() };
        let (a, b) = (("repair_cost", DataComponent::Int(2)), ("enchantment_glint_override", DataComponent::Bool(true)));
        let pair = if reverse { [b, a] } else { [a, b] };
        for (name, value) in pair {
            s.patch.set_named(name, value);
        }
        s
    };
    assert_eq!(stack(false), stack(true), "the patches compare equal whatever the order");
    let chest = BlockPos::new(4, 201, 5);
    let in_chest = |srv: &TestServer| {
        let be = srv.server.overworld().world.block_entity(chest).expect("chest");
        beichen_world::items_nbt::items_from_be(be, 27).into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>()
    };
    for (n, reverse) in [(1usize, false), (2, true), (3, false)] {
        let level = srv.server.overworld().id;
        entities::spawn_item_entity_exact(&mut srv.server, level, Vec3::new(4.5, 203.0, 5.5), Vec3::ZERO, stack(reverse))
            .expect("item");
        srv.tick_until("the hopper moves the item into the chest", 120, |s| {
            let be = s.overworld().world.block_entity(chest).expect("chest");
            beichen_world::items_nbt::items_from_be(be, 27).iter().map(|s| s.count).sum::<i32>() >= n as i32
        });
    }
    let stacks = in_chest(&srv);
    assert_eq!(stacks.len(), 1, "one stack, not one per order: {stacks:?}");
    assert_eq!(stacks[0].count, 3);
}
