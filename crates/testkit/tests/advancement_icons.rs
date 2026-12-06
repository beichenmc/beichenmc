//! Advancement icon components reach the wire
//! (`DisplayInfo.serializeToNetwork`; `ItemStackTemplate` `STREAM_CODEC` =
//! `id + count + DataComponentPatch`).
//!
//! Three shipped advancements carry icon components:
//! `adventure/hero_of_the_village` and `adventure/voluntary_exile` an ominous
//! banner (eight `banner_patterns` layers, `item_name`, `rarity: uncommon`,
//! and a `tooltip_display` that hides the patterns), and
//! `adventure/craft_decorated_pot_using_only_sherds` a `pot_decorations`
//! pot. The packet used to send `patch: Default::default()`, so the client
//! drew a plain white banner and an undecorated pot. 26.3 re-serialized
//! `pot_decorations` from a `list(4)` to four optional `ItemStackTemplate`s
//! (`.vanilla-26.3/src/PotDecorations`).

use beichen_server::gameplay::advancements;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "IconBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.until(&mut srv, "the advancement tree", 200, |c| {
        c.last::<up::UpdateAdvancements>().is_some()
    });
    (srv, c)
}

/// Grant every criterion of `id` and pump until its `UpdateAdvancements`
/// entry arrives (`PlayerAdvancements.award` + the tick flush).
fn awards(srv: &mut TestServer, c: &mut FakeClient, id: &str) {
    let eid = srv.eid(N);
    // The `UpdateAdvancements` delta is built by the per-tick flush
    // (`ServerPlayer.doTick` → `flushDirty`), and every criterion of a tree
    // entry is granted so the entry itself is in the delta.
    // `PlayerAdvancements.award` per criterion of the entry: the first
    // criterion name is read from the tree so this works for every id.
    let tree = advancements::tree();
    let Some(idx) = tree.index_of(id) else { panic!("{id} is a tree entry") };
    for crit in tree.node(idx).advancement.requirements.groups.iter().flatten() {
        let _ = advancements::award(&mut srv.server, eid, id, crit);
    }
    let want = id.to_string();
    c.until(srv, "the advancement entry", 200, |c| {
        c.all::<up::UpdateAdvancements>().iter().any(|p| {
            p.added
                .iter()
                .any(|e| format!("{}:{}", e.holder.id.namespace, e.holder.id.path) == want)
        })
    });
}

/// The `UpdateAdvancements` entry for `id`, or a panic naming the packet.
///
/// The join packet only carries the entries that changed on the first tick
/// (the recipe advancements a fresh player unlocks), so a tree entry reaches
/// the client when it is granted. Every caller therefore awards the
/// advancement first (`PlayerAdvancements.award` → the tick flush).
fn entry(c: &FakeClient, id: &str) -> up::AdvancementHolderEntry {
    let want = id.to_string();
    c.all::<up::UpdateAdvancements>()
        .into_iter()
        .find_map(|p| {
            p.added
                .into_iter()
                .map(|e| e.holder)
                .find(|e| format!("{}:{}", e.id.namespace, e.id.path) == want)
        })
        .unwrap_or_else(|| panic!("{id} was sent in an UpdateAdvancements"))
}

/// Every icon component the tree carries is on the wire, with the values the
/// advancement JSON asks for.
#[test]
fn icon_components_are_encoded_on_the_wire() {
    let (mut srv, mut c) = boot();
    for id in [
        "minecraft:adventure/hero_of_the_village",
        "minecraft:adventure/voluntary_exile",
        "minecraft:adventure/craft_decorated_pot_using_only_sherds",
    ] {
        awards(&mut srv, &mut c, id);
    }

    // Ominous banner: eight pattern layers, an `item_name`, rarity 1 and a
    // tooltip that hides the patterns.
    for id in [
        "minecraft:adventure/hero_of_the_village",
        "minecraft:adventure/voluntary_exile",
    ] {
        let e = entry(&c, id);
        let icon = e.value.display.as_ref().expect("the advancement has a display").icon.clone();
        assert_eq!(icon.count, 1);
        assert!(
            !icon.patch.added().is_empty(),
            "{id}: the icon carries components, got {:?}",
            icon.patch
        );
        // The banner pattern list (`BannerPatternLayers` `STREAM_CODEC`).
        assert!(
            icon.patch
                .added()
                .iter()
                .any(|(_, v)| matches!(v, mc_protocol::item::DataComponent::BannerPatterns(l) if l.len() == 8)),
            "{id}: eight banner patterns are encoded, got {:?}",
            icon.patch.added()
        );
        // `rarity: uncommon` = the `Rarity` idMapper id 1.
        assert!(
            icon.patch
                .added()
                .iter()
                .any(|(_, v)| matches!(v, mc_protocol::item::DataComponent::Rarity(1))),
            "{id}: rarity uncommon, got {:?}",
            icon.patch.added()
        );
        // The tooltip hides `banner_patterns`.
        let hidden = icon.patch.added().iter().find_map(|(_, v)| match v {
            mc_protocol::item::DataComponent::TooltipDisplay { hidden_components, .. } => {
                Some(hidden_components.clone())
            }
            _ => None,
        });
        assert!(
            hidden.is_some_and(|h| h.contains(
                &mc_protocol::item::component_id("minecraft:banner_patterns").expect("component id")
            )),
            "{id}: tooltip_display hides banner_patterns, got {:?}",
            icon.patch.added()
        );
        // And the item name is the banner's own translatable key.
        assert!(
            icon.patch
                .added()
                .iter()
                .any(|(_, v)| matches!(v, mc_protocol::item::DataComponent::Component(_))),
            "{id}: item_name is encoded, got {:?}",
            icon.patch.added()
        );
    }

    // Decorated pot: four sherd sides.
    let e = entry(&c, "minecraft:adventure/craft_decorated_pot_using_only_sherds");
    let icon = e.value.display.as_ref().expect("display").icon.clone();
    let sides = icon.patch.added().iter().find_map(|(_, v)| match v {
        mc_protocol::item::DataComponent::PotDecorations(s) => Some(s.each_ref().map(|side| side.as_ref().map(|t| t.item))),
        _ => None,
    });
    let sides = sides.unwrap_or_else(|| {
        panic!("pot_decorations is encoded, got {:?}", icon.patch.added())
    });
    // 26.3 `PotDecorations.CODEC` is a compound of four OPTIONAL sides
    // (`.vanilla-26.3/src/PotDecorations`);
    // the advancement JSON names only `front` and `left`, so `back` and
    // `right` stay absent (26.2's list form defaulted them to brick, which is
    // why the old expectation carried bricks).
    assert_eq!(
        sides,
        [
            None,
            Some(
                mc_data::registry::protocol_id("minecraft:item", "minecraft:heart_pottery_sherd")
                    .expect("heart")
            ),
            None,
            Some(
                mc_data::registry::protocol_id(
                    "minecraft:item",
                    "minecraft:explorer_pottery_sherd"
                )
                .expect("explorer")
            ),
        ],
        "back/left/right/front match the advancement JSON's left+front"
    );
}

/// A plain icon (no `components`) still encodes as an empty patch — the fix
/// must not start attaching components to every icon.
#[test]
fn a_plain_icon_keeps_an_empty_patch() {
    let (mut srv, mut c) = boot();
    awards(&mut srv, &mut c, "minecraft:story/root");
    let e = entry(&c, "minecraft:story/root");
    let icon = e.value.display.as_ref().expect("display").icon.clone();
    assert!(
        icon.patch.added().is_empty() && icon.patch.removed().is_empty(),
        "a bare icon has no components, got {:?}",
        icon.patch
    );
}
