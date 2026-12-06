//! `ArmorStandItem.useOn` (`ArmorStandItem`) with `EntityType.createDefaultStackConfig`
//! (`EntityType`): the stack's `custom_name` goes onto the new stand, and its
//! `entity_data` overlay (`updateCustomEntityTag`) sets the armor stand fields the port
//! models (`ArmorStand.readAdditionalSaveData`, `ArmorStand`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::text::{Text, TextContent};

const N: &str = "ArmorStandBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// Gives an armor stand whose stack carries `custom_name` and the `entity_data` `overlay`, then places
/// it on the top of the stone at `ground`.
fn place_stand_with(srv: &mut TestServer, c: &mut FakeClient, ground: BlockPos, overlay: Compound) {
    srv.server.overworld_mut().world.set_block(ground, named("minecraft:stone"));
    srv.give(N, "armor_stand", 1);
    let eid = srv.eid(N);
    let stand_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:armor_stand").expect("armor stand id");
    let stand_item = Item::from_name("minecraft:armor_stand").expect("armor stand");
    let player = srv.server.players.players.get_mut(&eid).expect("player");
    for slot in player.inventory.slots.iter_mut() {
        if let Some(stack) = slot.0.as_mut() {
            if stack.item == stand_item {
                stack_with_components(stack, stand_id, &overlay);
            }
        }
    }
    c.place(srv, ground, 1);
    c.sync(srv, 2);
}

/// Places a stand overlaid with `Invisible` and `Marker` set.
fn place_decorated_stand(srv: &mut TestServer, c: &mut FakeClient, ground: BlockPos) {
    let mut overlay = Compound::new();
    overlay.insert("Invisible", Tag::Byte(1));
    overlay.insert("Marker", Tag::Byte(1));
    place_stand_with(srv, c, ground, overlay);
}

fn stack_with_components(stack: &mut ItemStack, stand_id: i32, overlay: &Compound) {
    stack.patch.set_named("custom_name", DataComponent::Component(Box::new(Text::literal("Bob"))));
    stack.patch.set_named("entity_data", DataComponent::EntityData { entity_type: stand_id, tag: overlay.clone() });
}

/// The placed armor stand's literal custom name and its `(invisible, marker)` flags.
fn placed_stand(srv: &TestServer) -> Option<(Option<String>, bool, bool)> {
    srv.server.overworld().entities.iter().find(|e| !e.removed && matches!(e.data, EntData::ArmorStand { .. })).map(|e| {
        let name = e.custom_name.as_ref().and_then(|t| match &t.content {
            TextContent::Text(s) => Some(s.clone()),
            _ => None,
        });
        match e.data {
            EntData::ArmorStand { invisible, marker, .. } => (name, invisible, marker),
            _ => unreachable!("the find above selects armor stands"),
        }
    })
}

/// The placed armor stand's `(small, show_arms, no_base_plate, disabled_slots)` fields.
fn placed_stand_model(srv: &TestServer) -> Option<(bool, bool, bool, i32)> {
    srv.server.overworld().entities.iter().find(|e| !e.removed && matches!(e.data, EntData::ArmorStand { .. })).map(|e| {
        match e.data {
            EntData::ArmorStand { small, show_arms, no_base_plate, disabled_slots, .. } => {
                (small, show_arms, no_base_plate, disabled_slots)
            }
            _ => unreachable!("the find above selects armor stands"),
        }
    })
}

#[test]
fn the_stack_name_and_entity_data_overlay_reach_the_new_stand() {
    let (mut srv, mut c) = boot();
    place_decorated_stand(&mut srv, &mut c, BlockPos::new(2, 201, 0));
    let (name, invisible, marker) = placed_stand(&srv).expect("an armor stand was placed");
    assert_eq!(name.as_deref(), Some("Bob"), "the stack's custom_name goes onto the stand");
    assert!(invisible, "entity_data Invisible:1b overlays the stand");
    assert!(marker, "entity_data Marker:1b overlays the stand");
}

#[test]
fn the_overlay_sets_small_show_arms_no_base_plate_and_disabled_slots() {
    let (mut srv, mut c) = boot();
    let mut overlay = Compound::new();
    overlay.insert("Small", Tag::Byte(1));
    overlay.insert("ShowArms", Tag::Byte(1));
    overlay.insert("NoBasePlate", Tag::Byte(1));
    overlay.insert("DisabledSlots", Tag::Int(0b10));
    place_stand_with(&mut srv, &mut c, BlockPos::new(2, 201, 0), overlay);
    // `ArmorStand.readAdditionalSaveData` (`ArmorStand`): each key sets its field.
    let (small, show_arms, no_base_plate, disabled_slots) = placed_stand_model(&srv).expect("an armor stand was placed");
    assert!(small, "entity_data Small:1b makes the stand small");
    assert!(show_arms, "entity_data ShowArms:1b shows the arms");
    assert!(no_base_plate, "entity_data NoBasePlate:1b removes the base plate");
    assert_eq!(disabled_slots, 0b10, "entity_data DisabledSlots sets the slot mask");
}
