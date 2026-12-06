//! Item components survive a relog and a chunk reload. A player's head (profile, lore, custom data and an attribute
//! modifier) stays in the player file (`Player.addAdditionalSaveData`, `Inventory.save`), and the same kind of item in a
//! chest stays in the chunk (`BaseContainerBlockEntity.saveAdditional`, `ContainerHelper.saveAllItems`) across a save,
//! a shutdown and a reboot that unloads and reloads the chunk (`chunk_rider_persistence.rs` uses the same restart).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::items_nbt::{empty_stack, items_from_be, items_to_be};
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{
    AttributeDisplay, AttributeModifierEntry, DataComponent, DataComponentPatch, EquipmentSlotGroup, ItemStack,
    ResolvableProfile, Slot,
};
use mc_protocol::text::Text;

const NAME: &str = "ItemRelog";
const CHEST: BlockPos = BlockPos { x: 2, y: 201, z: 0 };
const CHEST_SIZE: usize = 27;

/// A golden head as the UHC plugin hands it out: a named player profile, a lore line, the plugin's item identity in
/// `custom_data`, and an attribute modifier.
fn golden_head() -> ItemStack {
    let mut custom = Compound::new();
    custom.put_str("beichen:item_id", "golden_head");
    let mut patch = DataComponentPatch::default();
    patch.set_named("profile", DataComponent::Profile(ResolvableProfile::named("Notch")));
    patch.set_named("lore", DataComponent::Lore(vec![Text::literal("Cabeza dorada")]));
    patch.set_named("custom_data", DataComponent::Nbt(Tag::Compound(custom)));
    patch.set_named(
        "attribute_modifiers",
        DataComponent::AttributeModifiers(vec![AttributeModifierEntry {
            attribute: mc_data::registry::protocol_id("minecraft:attribute", "minecraft:max_health")
                .expect("max_health attribute"),
            modifier_id: "beichen:golden_head".parse().expect("modifier id"),
            amount: 4.0,
            operation: 0,
            slot: EquipmentSlotGroup::Any,
            display: AttributeDisplay::Default,
        }]),
    );
    ItemStack { item: Item::from_name("minecraft:player_head").expect("player head"), count: 1, patch }
}

/// The chest's contents: the head in slot 0 and a plain stack in slot 4, the rest empty.
fn chest_items() -> Vec<ItemStack> {
    let mut items = vec![empty_stack(); CHEST_SIZE];
    items[0] = golden_head();
    items[4] = ItemStack { item: Item::from_name("minecraft:stone").expect("stone"), count: 12, patch: Default::default() };
    items
}

#[test]
fn a_held_golden_head_is_unchanged_after_a_relog() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut first = FakeClient::connect(&mut srv, NAME);
    assert!(first.joined, "{NAME} did not reach play: {:?}", first.kicked);
    srv.player_mut(NAME).inventory.slots[9] = Slot(Some(golden_head()));
    first.quit(&mut srv);
    srv.tick_n(2);

    let _again = FakeClient::connect(&mut srv, NAME);
    assert_eq!(
        srv.player(NAME).inventory.slots[9],
        Slot(Some(golden_head())),
        "the golden head is unchanged after the relog"
    );
}

#[test]
fn chest_items_survive_a_chunk_unload_and_reload() {
    let dir = std::env::temp_dir().join(format!("beichen-item-persist-chest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let items = chest_items();
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        srv.cmd(&format!("setblock {} {} {} minecraft:chest", CHEST.x, CHEST.y, CHEST.z));
        let mut be = Compound::new();
        be.put_str("id", "minecraft:chest");
        be.put_int("x", CHEST.x);
        be.put_int("y", CHEST.y);
        be.put_int("z", CHEST.z);
        be.insert("Items", Tag::List(items_to_be(&items)));
        srv.server.overworld_mut().world.set_block_entity(CHEST, be);
        // The flush writes the chunk; dropping the server unloads it, and the next boot loads it back.
        srv.cmd("save-all flush");
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        // Only the chunk: `setup_platform` fills y 201..=215 with air (harness.rs `fill -15 201 -15 15 215 15`), which would
        // remove the chest's block entity before it is read.
        srv.ensure_chunks(CHEST, 0);
        let be = srv
            .server
            .overworld()
            .world
            .block_entity(CHEST)
            .expect("the chest's block entity is back after the reload");
        assert_eq!(items_from_be(be, CHEST_SIZE), items, "the chest contents are unchanged after the reload");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
