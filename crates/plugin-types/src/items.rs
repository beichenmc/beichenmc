//! PDC-equivalent item ids (`custom_data` NBT strings), moved verbatim from
//! shared plugin libraries so the host can recognise plugin items without
//! linking the game crates.

use mc_protocol::item::ItemStack;

/// PDC-equivalent read — `custom_data` NBT string `key` (`ClassItems.ITEM_ID_KEY`
/// parity: custom namespaced item IDs like `myplugin:item_id`).
pub fn custom_item_id<'a>(stack: &'a ItemStack, key: &str) -> Option<&'a str> {
    match stack.patch.get(mc_data::components::CUSTOM_DATA) {
        Some(mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(c))) => {
            c.get(key).and_then(|t| t.as_str())
        }
        _ => None,
    }
}

/// Convenience — set the PDC-equivalent `custom_data[key] = id`.
pub fn set_custom_id(stack: &mut ItemStack, key: &str, id: &str) {
    let mut c = match stack.patch.get(mc_data::components::CUSTOM_DATA).cloned() {
        Some(mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(c))) => c,
        _ => mc_nbt::Compound::new(),
    };
    c.insert(key.to_string(), mc_nbt::Tag::String(id.to_string()));
    stack.patch.set(mc_data::components::CUSTOM_DATA,
        mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(c)),
    );
}
