//! Recipe-book display of the stick recipe with its planks ingredient (`Ingredient.display()`,
//! 26.3 `Ingredient`: a `TagSlotDisplay` over the ingredient's holder set;
//! `Ingredient.CONTENTS_STREAM_CODEC`, `Ingredient`). Guards the tag form: the planks
//! ingredient must stay a named `#minecraft:planks` holder set in both the display and the
//! crafting requirements, and the item tag it names must list every planks item the client
//! needs to resolve it.
//!
//! This does not decide the client's red outline (that is the client's own craftability check
//! over its inventory); it pins the server half of that check.

use beichen_menu::recipebook;
use mc_protocol::item::HolderSet;
use mc_protocol::packets::play_clientbound_ui as up;

fn is_planks_tag(set: &HolderSet) -> bool {
    matches!(set, HolderSet::NamedTag(id) if id.to_string() == "minecraft:planks")
}

#[test]
fn stick_display_names_the_planks_tag_in_every_cell() {
    let displays = recipebook::displays_for_recipe("minecraft:stick");
    let entry = displays.first().expect("the stick recipe has a display");
    match &entry.display.display {
        up::RecipeDisplay::ShapedCrafting { width, height, ingredients, .. } => {
            assert_eq!((*width, *height), (1, 2), "two stacked planks");
            assert_eq!(ingredients.len(), 2);
            for slot in ingredients {
                assert!(
                    matches!(slot, up::SlotDisplay::Tag(set) if is_planks_tag(set)),
                    "each cell is the #minecraft:planks holder set, got {slot:?}"
                );
            }
        }
        other => panic!("the stick is a shaped crafting display, got {other:?}"),
    }
    let requirements = entry
        .display
        .crafting_requirements
        .as_ref()
        .expect("a crafting recipe lists its requirements");
    assert_eq!(requirements.len(), 2);
    assert!(requirements.iter().all(is_planks_tag), "requirements: {requirements:?}");
}

#[test]
fn planks_tag_lists_every_planks_item_the_client_resolves() {
    let planks = mc_data::tags::get("minecraft:item", "minecraft:planks").expect("the planks item tag exists");
    for name in ["minecraft:oak_planks", "minecraft:spruce_planks", "minecraft:crimson_planks"] {
        let id = mc_data::item::Item::from_name(name).expect("vanilla item").0 as i32;
        assert!(planks.contains(&id), "{name} ({id}) is in #minecraft:planks");
    }
}
