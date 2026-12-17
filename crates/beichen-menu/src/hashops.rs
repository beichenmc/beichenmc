use mc_nbt::Tag;
use mc_protocol::item::{DataComponent, HashedStack, ItemStack};

// Castagnoli CRC-32C (reflected polynomial 0x82F63B78), software table.
static CRC_TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
    let mut t = [0u32; 256];
    for (i, e) in t.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F63B78 } else { c >> 1 };
        }
        *e = c;
    }
    t
});

fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

const TAG_EMPTY: u8 = 1;
const TAG_MAP_START: u8 = 2;
const TAG_MAP_END: u8 = 3;
const TAG_LIST_START: u8 = 4;
const TAG_LIST_END: u8 = 5;
const TAG_BYTE: u8 = 6;
const TAG_SHORT: u8 = 7;
const TAG_INT: u8 = 8;
const TAG_LONG: u8 = 9;
const TAG_FLOAT: u8 = 10;
const TAG_DOUBLE: u8 = 11;
const TAG_STRING: u8 = 12;
const TAG_BOOLEAN: u8 = 13;
const TAG_BYTE_ARRAY_START: u8 = 14;
const TAG_BYTE_ARRAY_END: u8 = 15;
const TAG_INT_ARRAY_START: u8 = 16;
const TAG_INT_ARRAY_END: u8 = 17;
const TAG_LONG_ARRAY_START: u8 = 18;
const TAG_LONG_ARRAY_END: u8 = 19;

/// A hashable value — `HashCode`-producing node of a component's persistent
/// codec form (strings, numbers, maps, lists, byte/int/long arrays).
#[derive(Debug)]
enum H {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Str(String),
    Bool(bool),
    List(Vec<H>),
    Map(Vec<(String, H)>),
    ByteArray(Vec<i8>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
    /// `HashOps.empty()` — the `TAG_EMPTY` payload (unit codec result).
    Empty,
}

fn hash(v: &H) -> u32 {
    let mut buf = Vec::with_capacity(16);
    write_hashed(v, &mut buf);
    crc32c(&buf)
}

/// Serialize `v` in HashOps framing into `out` (used inside maps/lists —
/// Guava primitive writes and 32-bit `HashCode.asBytes()` child hashes are
/// both little-endian).
fn write_hashed(v: &H, out: &mut Vec<u8>) {
    match v {
        H::Byte(x) => {
            out.push(TAG_BYTE);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Short(x) => {
            out.push(TAG_SHORT);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Int(x) => {
            out.push(TAG_INT);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Long(x) => {
            out.push(TAG_LONG);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Float(x) => {
            out.push(TAG_FLOAT);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Double(x) => {
            out.push(TAG_DOUBLE);
            out.extend_from_slice(&x.to_le_bytes());
        }
        H::Str(s) => {
            out.push(TAG_STRING);
            // Java `String.length()` counts UTF-16 code units, matching the
            // little-endian UTF-16 payload below (`HashOps.putString`).
            let utf16_len = s.encode_utf16().count() as i32;
            out.extend_from_slice(&utf16_len.to_le_bytes());
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
        }
        H::Bool(b) => {
            // `HashOps.createBoolean` hashes `{TAG_BOOLEAN, 0|1}` as one
            // value: `hash`/`hash_value` (or a parent list/map through
            // `hash`) runs the single CRC-32C pass. Hashing here too would
            // double-hash every boolean component.
            out.push(TAG_BOOLEAN);
            out.push(u8::from(*b));
        }
        H::List(items) => {
            out.push(TAG_LIST_START);
            for i in items {
                out.extend_from_slice(&hash(i).to_le_bytes());
            }
            out.push(TAG_LIST_END);
        }
        H::Map(entries) => {
            out.push(TAG_MAP_START);
            // Sort by (key-hash padToLong, value-hash padToLong).
            let mut hashed: Vec<(u32, u32)> = entries
                .iter()
                .map(|(k, v)| (hash(&H::Str(k.clone())), hash(v)))
                .collect();
            hashed.sort_by(|a, b| (a.0 as u64).cmp(&(b.0 as u64)).then((a.1 as u64).cmp(&(b.1 as u64))));
            for (k, v) in hashed {
                out.extend_from_slice(&k.to_le_bytes());
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.push(TAG_MAP_END);
        }
        H::ByteArray(a) => {
            out.push(TAG_BYTE_ARRAY_START);
            out.extend(a.iter().map(|b| *b as u8));
            out.push(TAG_BYTE_ARRAY_END);
        }
        H::IntArray(a) => {
            out.push(TAG_INT_ARRAY_START);
            for i in a {
                out.extend_from_slice(&i.to_le_bytes());
            }
            out.push(TAG_INT_ARRAY_END);
        }
        H::LongArray(a) => {
            out.push(TAG_LONG_ARRAY_START);
            for i in a {
                out.extend_from_slice(&i.to_le_bytes());
            }
            out.push(TAG_LONG_ARRAY_END);
        }
        H::Empty => out.push(TAG_EMPTY),
    }
}

/// Top-level hash of an H value.
fn hash_value(v: &H) -> i32 {
    crc32c(&{
        let mut b = Vec::with_capacity(16);
        write_hashed(v, &mut b);
        b
    }) as i32
}

/// Map a `mc_nbt::Tag` to its HashOps value (persistent-codec form —
/// `NbtOps` and `HashOps` share the same tree shape).
fn tag_to_h(tag: &Tag) -> H {
    match tag {
        Tag::End => H::Empty,
        Tag::Byte(v) => H::Byte(*v),
        Tag::Short(v) => H::Short(*v),
        Tag::Int(v) => H::Int(*v),
        Tag::Long(v) => H::Long(*v),
        Tag::Float(v) => H::Float(*v),
        Tag::Double(v) => H::Double(*v),
        Tag::ByteArray(v) => H::ByteArray(v.clone()),
        Tag::String(s) => H::Str(s.clone()),
        Tag::List(l) => H::List(l.iter().map(tag_to_h).collect()),
        Tag::Compound(c) => H::Map(c.iter().map(|(k, v)| (k.to_string(), tag_to_h(v))).collect()),
        Tag::IntArray(v) => H::IntArray(v.clone()),
        Tag::LongArray(v) => H::LongArray(v.clone()),
    }
}
/// Keys the persistent codecs write with `Codec.BOOL`. `NbtOps.createBoolean` stores a Byte where
/// `HashOps.createBoolean` hashes `TAG_BOOLEAN` (`HashOps`), so the generic NBT-to-hash route
/// must turn a Byte under one of these keys back into a boolean.
const BOOL_KEYS: &[&str] = &[
    "ambient",
    "can_always_eat",
    "can_be_sheared",
    "can_destroy_blocks_in_creative",
    "can_sprint",
    "correct_for_drops",
    "damage_on_hurt",
    "deals_knockback",
    "decal",
    "directional_particles",
    "dismounts",
    "dispensable",
    "equip_on_interact",
    "flags",
    "has_consume_particles",
    "has_glowing_text",
    "has_trail",
    "has_twinkle",
    "hide_tooltip",
    "interact_vibrations",
    "resolved",
    "show_icon",
    "show_particles",
    "swappable",
    "tracked",
];

/// Components whose value is raw NBT (their codec is `CompoundTag.CODEC`): a key inside is user data, never a
/// `Codec.BOOL` field, even when it is spelled like one.
const RAW_NBT_COMPONENTS: &[&str] = &[
    "minecraft:custom_data",
    "minecraft:bucket_entity_data",
    "minecraft:entity_data",
    "minecraft:block_entity_data",
];

/// [`tag_to_h`] for a persistent component value, with a Byte under a [`BOOL_KEYS`] key (or inside its list)
/// hashed as a boolean, except under a raw-NBT component.
fn persistent_tag_to_h(tag: &Tag, bool_key: bool) -> H {
    match tag {
        Tag::Byte(v) if bool_key => H::Bool(*v != 0),
        Tag::List(l) => H::List(l.iter().map(|t| persistent_tag_to_h(t, bool_key)).collect()),
        Tag::Compound(c) => H::Map(
            c.iter()
                .map(|(k, v)| {
                    let h = if RAW_NBT_COMPONENTS.contains(&k) {
                        tag_to_h(v)
                    } else {
                        persistent_tag_to_h(v, BOOL_KEYS.contains(&k))
                    };
                    (k.to_string(), h)
                })
                .collect(),
        ),
        other => tag_to_h(other),
    }
}

/// The HashOps tree of a persistent component with no bespoke arm: `component_to_nbt` (the persistent codec)
/// then [`persistent_tag_to_h`]. `None` when the component has no persistent codec.
fn persistent_to_h(name: &str, value: &DataComponent) -> Option<H> {
    let tag = beichen_world::item_components::component_to_nbt(name, value)?;
    Some(persistent_tag_to_h(&tag, false))
}

/// `TypedDataComponent.encodeValue(HashOps.CRC32C_INSTANCE)` — the component's
/// *persistent* codec applied to HashOps. Returns `None` for components we
/// can't encode persistently (they hash as "always mismatched" → the remote
/// slot falls back to a forced resend — correct, just one extra packet).
///
/// Known mappings (`DataComponents` codecs):
/// - int-coded `VarInt`s → Int (`damage`, `repair_cost`, `max_stack_size`,
///   `max_damage`, `ominous_bottle_amplifier`, `additional_trade_cost` …)
/// - `unbreakable`/`glider`/`creative_slot_lock`/`intangible_projectile` →
///   `EMPTY_MAP` (`Codec.unit(…)` serializes to an empty map)
/// - `enchantment_glint_override` → Bool
/// - `rarity` → String name (`StringRepresentable`)
/// - `item_model`/`tooltip_style`/`note_block_sound` → Identifier string
/// - `map_id`/`map_color`/`dyed_color` → Int
/// - `custom_name`/`item_name`/`lore` → `ComponentSerialization.FLAT_CODEC`
///   (Text→NBT tree) / list of those
/// - `enchantments`/`stored_enchantments` → `{identifier: level}` map
///   (`ItemEnchantments.CODEC` = unboundedMap(Enchantment identifier))
/// - `Nbt(tag)` components (`custom_data`, …) → the NBT tree itself
pub fn hash_component(component_id: i32, value: &DataComponent) -> Option<i32> {
    let name = mc_data::registry::entry_name("minecraft:data_component_type", component_id)?;
    let name = name.strip_prefix("minecraft:").unwrap_or(&name);
    // The client hashes the value it was sent: no opaque component, no component the wire leaves out, in any
    // nested stack either.
    let wire = value.wire_view();
    let h = component_to_h(name, wire.as_ref().unwrap_or(value))?;
    Some(hash_value(&h))
}

/// `DyeColor` idMapper id → serialized name (`DyeColor.CODEC`).
fn dye_color_name(id: i32) -> Option<&'static str> {
    Some(match id {
        0 => "white",
        1 => "orange",
        2 => "magenta",
        3 => "light_blue",
        4 => "yellow",
        5 => "lime",
        6 => "pink",
        7 => "gray",
        8 => "light_gray",
        9 => "cyan",
        10 => "purple",
        11 => "blue",
        12 => "brown",
        13 => "green",
        14 => "red",
        15 => "black",
        _ => return None,
    })
}

fn component_to_h(name: &str, value: &DataComponent) -> Option<H> {
    Some(match (name, value) {
        (_, DataComponent::Int(v)) => H::Int(*v),
        (_, DataComponent::Float(v)) => H::Float(*v),
        (_, DataComponent::Bool(v)) => H::Bool(*v),
        (_, DataComponent::Unit) => H::Map(Vec::new()),
        (_, DataComponent::Identifier(id)) => H::Str(id.to_string()),
        (_, DataComponent::Component(t)) => tag_to_h(&t.to_nbt()),
        ("lore", DataComponent::Lore(list)) => {
            H::List(list.iter().map(|t| tag_to_h(&t.to_nbt())).collect())
        }
        ("rarity", DataComponent::Rarity(v)) => {
            H::Str(match *v { 1 => "uncommon", 2 => "rare", 3 => "epic", _ => "common" }.to_string())
        }
        ("map_color", DataComponent::MapColor(v)) => H::Int(*v),
        ("map_id", DataComponent::MapId(v)) => H::Int(*v),
        // `DyeColor.CODEC` — the serialized color name.
        ("dye", DataComponent::Dye(v)) => H::Str(dye_color_name(*v)?.to_string()),
        // `DataComponents.BASE_COLOR` is `DyeColor.CODEC` too.
        ("base_color", DataComponent::BaseColor(v)) => H::Str(dye_color_name(*v)?.to_string()),
        // `BannerPatternLayers.CODEC` — `[{pattern: <holder>, color: <name>}]`.
        ("banner_patterns", DataComponent::BannerPatterns(layers)) => {
            let mut list = Vec::with_capacity(layers.len());
            for (pattern, color) in layers {
                let name = mc_data::registry::entry_name("minecraft:banner_pattern", *pattern)?;
                let mut m = Vec::with_capacity(2);
                m.push(("pattern".to_string(), H::Str(name.to_string())));
                m.push(("color".to_string(), H::Str(dye_color_name(*color)?.to_string())));
                list.push(H::Map(m));
            }
            H::List(list)
        }
        // `DyedItemColor.CODEC` = `ExtraCodecs.RGB_COLOR_CODEC.xmap(..)` (`DyedItemColor`), written as the
        // bare int (`Codec.INT` is the first alternative). It is not a `{rgb}` record.
        ("dyed_color", DataComponent::DyedColor(v)) => H::Int(*v),
        ("enchantments" | "stored_enchantments", DataComponent::Enchantments(l)) => {
            // Enchantment ids on the wire are plain `minecraft:enchantment`
            // synced-registry indices (`Enchantment.STREAM_CODEC` =
            // `holderRegistry`, which writes the raw id). The persistent
            // codec encodes the identifier string.
            let reg = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:enchantment")?;
            let mut entries = Vec::with_capacity(l.len());
            for (id, lvl) in l {
                if *id < 0 {
                    return None;
                }
                let ench = reg.entries.get(*id as usize)?.to_string();
                entries.push((ench, H::Int(*lvl)));
            }
            H::Map(entries)
        }
        (_, DataComponent::Nbt(tag)) => tag_to_h(tag),
        // Every other persistent component: its persistent codec's NBT form is the HashOps tree, once the
        // `Codec.BOOL` fields (a Byte in NBT, `TAG_BOOLEAN` in HashOps) are told apart.
        _ => persistent_to_h(name, value)?,
    })
}

/// `HashedStack.matches(stack, hasher)` — the remote-stack comparison used
/// by `RemoteSlot`. Hash mismatches on components we can't encode return
/// false (→ resend), never a false positive.
pub fn hashed_matches(hashed: &HashedStack, stack: &ItemStack) -> bool {
    hashed.matches(stack, &|id, value| hash_component(id, value).unwrap_or(i32::MIN))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::item::{ActualHashedStack, HashedPatchMap};

    /// An opaque component (R6-14) never reaches the wire, so the hash the client sends for the stack it was given
    /// must still match the server's stack, top level and nested in a `container` component.
    #[test]
    fn opaque_components_do_not_break_the_container_click_match() {
        let item = mc_data::item::Item::from_name("minecraft:shulker_box").expect("shulker box");
        let inner = mc_data::item::Item::from_name("minecraft:diamond_sword").expect("sword");
        let mut nested = mc_protocol::item::DataComponentPatch::default();
        nested.set_named("repair_cost", DataComponent::Int(3));
        let template = |patch| mc_protocol::item::ItemStackTemplate { item: inner.0 as i32, count: 1, patch };

        // What the client was sent (no opaque components) and what the server holds.
        let mut client = ItemStack { item, count: 1, patch: Default::default() };
        client.patch.set_named("repair_cost", DataComponent::Int(2));
        client.patch.set_named("container", DataComponent::ContainerContents(vec![Some(template(nested.clone()))]));
        let mut server = client.clone();
        server.patch.push_opaque("mymod:fancy".into(), Tag::Int(1));
        let mut nested_server = nested;
        nested_server.push_opaque("mymod:nested".into(), Tag::Int(2));
        server.patch.set_named("container", DataComponent::ContainerContents(vec![Some(template(nested_server))]));

        let added = client
            .patch
            .added()
            .iter()
            .map(|(id, value)| (*id, hash_component(*id, value).expect("hashable")))
            .collect();
        let hashed = HashedStack::Item(ActualHashedStack {
            item: item.0 as i32,
            count: 1,
            patch: HashedPatchMap { added, removed: Vec::new() },
        });
        assert!(hashed_matches(&hashed, &client), "the client's own stack matches its hash");
        assert!(hashed_matches(&hashed, &server), "opaque components must not change the hash");
    }

    fn id(name: &str) -> i32 {
        mc_protocol::item::component_id(name).expect(name)
    }

    /// `DyedItemColor.CODEC` is the bare RGB int, so the hash is the int's, not a `{rgb}` map's.
    #[test]
    fn dyed_color_hashes_as_its_int() {
        let got = hash_component(id("dyed_color"), &DataComponent::DyedColor(0x123456));
        assert_eq!(got, Some(hash_value(&H::Int(0x123456))));
    }

    /// A persistent component with no bespoke arm hashes through its persistent codec instead of
    /// resending the stack on every click.
    #[test]
    fn a_persistent_component_without_an_arm_hashes_through_its_codec() {
        let got = hash_component(id("enchantable"), &DataComponent::Enchantable(15));
        assert_eq!(got, Some(hash_value(&H::Map(vec![("value".to_string(), H::Int(15))]))));

        // A `Codec.BOOL` field is a boolean in HashOps, not the Byte NbtOps writes.
        let food = DataComponent::Food { nutrition: 4, saturation: 1.0, can_always_eat: true };
        let got = hash_component(id("food"), &food).expect("food hashes");
        let nbt = beichen_world::item_components::component_to_nbt("food", &food).expect("food persists");
        assert_ne!(got, hash_value(&tag_to_h(&nbt)), "the can_always_eat Byte must hash as a boolean");
        let mut entries = Vec::new();
        for (k, v) in nbt.as_compound().expect("compound").iter() {
            entries.push((k.to_string(), if k == "can_always_eat" { H::Bool(true) } else { tag_to_h(v) }));
        }
        assert_eq!(got, hash_value(&H::Map(entries)));
    }

    /// R6-56: the enchanting table reads the `Enchantable` patch value, not a bare `Int`.
    #[test]
    fn a_patched_enchantable_is_read() {
        let item = mc_data::item::Item::from_name("minecraft:stick").expect("stick");
        let mut stack = ItemStack { item, count: 1, patch: Default::default() };
        assert_eq!(crate::enchantable(&stack), None, "a stick has no default");
        stack.patch.set_named("enchantable", DataComponent::Enchantable(15));
        assert_eq!(crate::enchantable(&stack), Some(15));
        assert!(crate::is_enchantable(&stack));
    }

    /// Round 2: a bundle (and the other nested-stack components) hashes without the opaque and non-synced data
    /// of the stacks inside it, which the client never received.
    #[test]
    fn nested_opaque_and_non_synced_data_stays_out_of_the_hash() {
        let sword = mc_data::item::Item::from_name("minecraft:diamond_sword").expect("sword");
        let template = |patch| mc_protocol::item::ItemStackTemplate { item: sword.0 as i32, count: 1, patch };
        let mut sent = mc_protocol::item::DataComponentPatch::default();
        sent.set_named("repair_cost", DataComponent::Int(2));
        let mut held = sent.clone();
        held.push_opaque("mymod:fancy".into(), Tag::Int(1));
        // A non-synced nested component: an adventure predicate with component matchers never reaches the client.
        held.set_named(
            "can_break",
            DataComponent::AdventureModePredicate(mc_nbt::snbt::parse("{blocks:\"minecraft:stone\",components:{}}").expect("snbt")),
        );
        for (name, mk) in [
            ("bundle_contents", (|t| DataComponent::ItemStackTemplates(vec![t])) as fn(mc_protocol::item::ItemStackTemplate) -> DataComponent),
            ("use_remainder", |t| DataComponent::UseRemainder(Box::new(t))),
        ] {
            let client = hash_component(id(name), &mk(template(sent.clone()))).expect("hashable");
            let server = hash_component(id(name), &mk(template(held.clone()))).expect("hashable");
            assert_eq!(client, server, "{name}: opaque or non-synced nested data changed the hash");
        }
    }

    /// Round 2 (P2): a stack carrying an opaque component never merges with a plain stack of the same item.
    #[test]
    fn an_opaque_component_blocks_merging() {
        let item = mc_data::item::Item::from_name("minecraft:stone").expect("stone");
        let plain = ItemStack { item, count: 1, patch: Default::default() };
        let mut fancy = plain.clone();
        fancy.patch.push_opaque("mymod:fancy".into(), Tag::Int(1));
        assert!(!crate::same_item_same_components(&plain, &fancy));
        assert!(!crate::same_item_same_components(&fancy, &plain));
        assert!(crate::same_item_same_components(&fancy, &fancy.clone()));
        let mut a = plain.clone();
        a.patch.push_opaque("a:x".into(), Tag::Int(1));
        a.patch.push_opaque("b:y".into(), Tag::Int(2));
        let mut b = plain.clone();
        b.patch.push_opaque("b:y".into(), Tag::Int(2));
        b.patch.push_opaque("a:x".into(), Tag::Int(1));
        assert!(crate::same_item_same_components(&a, &b), "the opaque set is compared in any order");
    }

    fn stone_template(count: i32, patch: mc_protocol::item::DataComponentPatch) -> mc_protocol::item::ItemStackTemplate {
        let stone = mc_data::item::Item::from_name("minecraft:stone").expect("stone");
        mc_protocol::item::ItemStackTemplate { item: stone.0 as i32, count, patch }
    }

    /// Round 3: `ItemContainerContents.CODEC` hashes as `[{slot: Int, item: {id, count?, components?}}]`
    /// (`ItemContainerContents`: `slot` is `Codec.intRange(0, 255)`; `ItemStackTemplate`: `count`
    /// is left out at 1, `components` when empty). The tree is spelled out here, not derived from the code under test.
    #[test]
    fn a_container_hashes_with_the_vanilla_slot_and_item_shape() {
        let map = |entries: Vec<(&str, H)>| H::Map(entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
        let container = DataComponent::ContainerContents(vec![
            None,
            Some(stone_template(1, Default::default())),
            Some(stone_template(3, Default::default())),
        ]);
        let expected = H::List(vec![
            map(vec![("slot", H::Int(1)), ("item", map(vec![("id", H::Str("minecraft:stone".into()))]))]),
            map(vec![
                ("slot", H::Int(2)),
                ("item", map(vec![("id", H::Str("minecraft:stone".into())), ("count", H::Int(3))])),
            ]),
        ]);
        assert_eq!(hash_component(id("container"), &container), Some(hash_value(&expected)));
    }

    /// `PotionContents.CODEC` hashes the persistent `{potion, custom_color?,
    /// custom_effects?, custom_name?}` tree, so distinct potions never share
    /// a component hash (a false match would hide a slot resync after a swap).
    #[test]
    fn potion_contents_hash_matches_the_vanilla_codec_and_distinguishes_potions() {
        use mc_protocol::item::{MobEffectInstance, PotionContents};
        let pc = |potion: &str| {
            DataComponent::PotionContents(PotionContents {
                potion: mc_data::registry::protocol_id("minecraft:potion", potion),
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            })
        };
        let swiftness = hash_component(id("potion_contents"), &pc("minecraft:swiftness")).expect("hashable");
        let expected = H::Map(vec![("potion".to_string(), H::Str("minecraft:swiftness".to_string()))]);
        assert_eq!(Some(swiftness), Some(hash_value(&expected)));
        let mut seen = std::collections::HashMap::new();
        for potion in [
            "minecraft:water",
            "minecraft:awkward",
            "minecraft:swiftness",
            "minecraft:long_swiftness",
            "minecraft:strong_swiftness",
            "minecraft:strength",
            "minecraft:healing",
            "minecraft:strong_healing",
            "minecraft:harming",
            "minecraft:poison",
            "minecraft:regeneration",
            "minecraft:leaping",
            "minecraft:slowness",
        ] {
            let h = hash_component(id("potion_contents"), &pc(potion)).expect("hashable");
            if let Some(prev) = seen.insert(h, potion) {
                panic!("potion_contents hash collision between {potion} and {prev}");
            }
        }
        // `custom_color`, `custom_effects` and `custom_name` are part of the codec tree.
        let tinted = DataComponent::PotionContents(PotionContents {
            potion: mc_data::registry::protocol_id("minecraft:potion", "minecraft:swiftness"),
            custom_color: Some(0x112233),
            custom_effects: vec![MobEffectInstance {
                effect: mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:speed").unwrap_or(1),
                amplifier: 1,
                duration: 200,
                ambient: false,
                show_particles: true,
                show_icon: true,
                hidden_effect: None,
            }],
            custom_name: Some("Rush".to_string()),
        });
        let tinted_hash = hash_component(id("potion_contents"), &tinted).expect("hashable");
        assert_ne!(tinted_hash, swiftness, "custom_color/effects/name must not collide with the plain potion");

        // Distinct potions must never be treated as the same stack: a swap
        // collapsing into a no-op merge leaves the old potion in the slot.
        let item = mc_data::item::Item::from_name("minecraft:potion").expect("potion");
        let mut a = ItemStack { item, count: 1, patch: Default::default() };
        a.patch.set(id("potion_contents"), pc("minecraft:swiftness"));
        let mut b = ItemStack { item, count: 1, patch: Default::default() };
        b.patch.set(id("potion_contents"), pc("minecraft:strength"));
        assert!(!crate::same_item_same_components(&a, &b), "swiftness == strength?");
        assert!(!crate::stacks_match(&a, &b), "swiftness matches strength?");
        assert!(crate::same_item_same_components(&a, &a.clone()));
    }

    /// `HashOps.createBoolean` emits `crc32c([TAG_BOOLEAN, 0|1])` directly
    /// (one CRC-32C pass). A second pass over the 4-byte value would desync
    /// every slot swap of a stack carrying a boolean component (potions,
    /// food, ...). The expected values are the Castagnoli CRC-32C constants.
    #[test]
    fn boolean_hashes_are_single_pass_crc32c_constants() {
        assert_eq!(hash(&H::Bool(false)), 0x315d_4dc1);
        assert_eq!(hash(&H::Bool(true)), 0xc336_cec2);
        assert_eq!(hash_value(&H::Bool(false)), 0x315d_4dc1_u32 as i32);
        assert_eq!(hash_value(&H::Bool(true)), 0xc336_cec2_u32 as i32);
        assert_eq!(hash(&H::Bool(false)), crc32c(&[TAG_BOOLEAN, 0]));
        assert_eq!(hash(&H::Bool(true)), crc32c(&[TAG_BOOLEAN, 1]));

        // Guava little-endian primitive/string golden vectors (shared with beichen-via).
        assert_eq!(hash_value(&H::Int(42)), 0x1E13_2948u32 as i32);
        assert_eq!(hash_value(&H::Map(Vec::new())), 0xC574_B4C8u32 as i32);
        assert_eq!(
            hash_value(&H::Str("minecraft:swiftness".to_string())),
            0xBCA8_2B14u32 as i32
        );

        // Inside a list each element is the same single-pass hash (4 bytes LE).
        let mut want = vec![TAG_LIST_START];
        want.extend_from_slice(&0xc336_cec2_u32.to_le_bytes());
        want.extend_from_slice(&0x315d_4dc1_u32.to_le_bytes());
        want.push(TAG_LIST_END);
        assert_eq!(
            hash_value(&H::List(vec![H::Bool(true), H::Bool(false)])),
            crc32c(&want) as i32
        );
    }

    /// Golden potion with `custom_effects` carrying `ambient`,
    /// `show_particles` and `show_icon`: each boolean leaf is the single-pass
    /// CRC-32C above and child hashes are little-endian, matching vanilla Guava
    /// `HashOps.CRC32C_INSTANCE` and `beichen-via`.
    #[test]
    fn potion_with_custom_effects_hashes_its_boolean_fields_single_pass() {
        use mc_protocol::item::{MobEffectInstance, PotionContents};
        let pc = |ambient: bool| {
            DataComponent::PotionContents(PotionContents {
                potion: mc_data::registry::protocol_id("minecraft:potion", "minecraft:swiftness"),
                custom_color: None,
                custom_effects: vec![MobEffectInstance {
                    effect: mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:speed").unwrap(),
                    amplifier: 1,
                    duration: 200,
                    ambient,
                    show_particles: false,
                    show_icon: true,
                    hidden_effect: None,
                }],
                custom_name: None,
            })
        };
        let expected_true = H::Map(vec![
            ("potion".to_string(), H::Str("minecraft:swiftness".to_string())),
            (
                "custom_effects".to_string(),
                H::List(vec![H::Map(vec![
                    ("id".to_string(), H::Str("minecraft:speed".to_string())),
                    ("amplifier".to_string(), H::Int(1)),
                    ("duration".to_string(), H::Int(200)),
                    ("ambient".to_string(), H::Bool(true)),
                    ("show_particles".to_string(), H::Bool(false)),
                    ("show_icon".to_string(), H::Bool(true)),
                ])]),
            ),
        ]);
        let h_true = hash_value(&expected_true);
        assert_eq!(hash_component(id("potion_contents"), &pc(true)), Some(h_true));
        assert_ne!(
            hash_component(id("potion_contents"), &pc(false)),
            Some(h_true),
            "the ambient boolean must change the component hash"
        );
    }

    /// Round 3: a `Codec.BOOL`-looking key inside a raw-NBT component (`custom_data`) is user data and stays a byte.
    #[test]
    fn bool_keys_are_not_applied_under_raw_nbt_components() {
        let mut custom = mc_nbt::Compound::new();
        custom.put_bool("tracked", true);
        let mut patch = mc_protocol::item::DataComponentPatch::default();
        patch.set_named("custom_data", DataComponent::Nbt(Tag::Compound(custom)));
        patch.set_named("repair_cost", DataComponent::Int(2));
        let container = DataComponent::ContainerContents(vec![Some(stone_template(1, patch))]);
        let expected = H::List(vec![H::Map(vec![
            ("slot".to_string(), H::Int(0)),
            (
                "item".to_string(),
                H::Map(vec![
                    ("id".to_string(), H::Str("minecraft:stone".into())),
                    (
                        "components".to_string(),
                        H::Map(vec![
                            ("minecraft:custom_data".to_string(), H::Map(vec![("tracked".to_string(), H::Byte(1))])),
                            ("minecraft:repair_cost".to_string(), H::Int(2)),
                        ]),
                    ),
                ]),
            ),
        ])]);
        assert_eq!(hash_component(id("container"), &container), Some(hash_value(&expected)));
    }
}
