//! `BannerBlockEntity` (`BannerBlockEntity`, 26.3) and the item-to-block-entity copy that seeds it
//! (`BlockItem.updateBlockEntityComponents`, `BlockItem` → `BlockEntity.applyComponentsFromItemStack`):
//! - placing a banner whose stack carries `banner_patterns` and `custom_name` stores both in the new block entity
//!   (`patterns` and `CustomName`, `saveAdditional` `BannerBlockEntity`), and the block-entity data packet
//!   carries them to the viewers (`ChunkHolder.broadcastBlockEntity` → `getUpdatePacket`, `BannerBlockEntity`);
//! - the stored compound survives a shutdown save and a reboot (`loadAdditional`, `BannerBlockEntity`);
//! - breaking the banner drops it with the same components (`copy_components` with `source: block_entity`,
//!   `white_banner.json`: `banner_patterns`, `custom_name`);
//! - pick-block copies them too (`AbstractBannerBlock.getCloneItemStack` → `banner.getItem()`, `AbstractBannerBlock`).

use std::path::{Path, PathBuf};

use beichen_player::entity::store::EntData;
use beichen_player::{GAMEMODE_CREATIVE, GAMEMODE_SURVIVAL};
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir::UP;
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, ItemStack, Slot};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Text;

const N: &str = "BannerBot";
const SUPPORT: BlockPos = BlockPos::new(2, 201, 0);
const BANNER: BlockPos = BlockPos::new(2, 202, 0);
const NAME: &str = "Base";
/// `minecraft:stripe_top` (a `BannerPattern`) and `minecraft:red` (`DyeColor.RED`, ordinal 14).
const PATTERN: &str = "minecraft:stripe_top";
const RED: i32 = 14;

/// A dir under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-banner-be-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The protocol id of `PATTERN` in the synced `minecraft:banner_pattern` registry.
fn pattern_id() -> i32 {
    mc_data::synced::entry_id("minecraft:banner_pattern", PATTERN).map(i32::from).expect("banner pattern id")
}

fn boot_player() -> (TestServer, FakeClient) {
    join(TestServer::new().expect("boot"))
}

/// A survival player on the platform, in the world `srv` was booted over.
fn join(mut srv: TestServer) -> (TestServer, FakeClient) {
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Give `N` a `white_banner` stack carrying one red `stripe_top` pattern and the custom name `NAME`, the way
/// the loom and an anvil rename leave them (`BANNER_PATTERNS`, `CUSTOM_NAME`), and select it.
fn hold_patterned_banner(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "white_banner", 1);
    c.barrier(srv);
    let pattern = pattern_id();
    let p = srv.player_mut(N);
    let slot = p
        .inventory
        .slots
        .iter()
        .position(|s| s.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:white_banner"))
        .expect("the banner in the inventory");
    let st = p.inventory.slots[slot].0.as_mut().expect("the banner stack");
    st.patch.set_named("banner_patterns", DataComponent::BannerPatterns(vec![(pattern, RED)]));
    st.patch.set_named("custom_name", DataComponent::Component(Box::new(Text::literal(NAME))));
    p.inventory.dirty.insert(slot);
    c.sync(srv, 2);
    c.hold(srv, "white_banner");
}

/// Place the held banner on top of the support block: a standing banner at `BANNER`.
fn place_held_banner(srv: &mut TestServer, c: &mut FakeClient) {
    let stone = Block::from_name("minecraft:stone").expect("stone").default_state();
    srv.server.overworld_mut().world.set_block(SUPPORT, stone);
    c.place_at(srv, SUPPORT, UP, Vec3 { x: 0.5, y: 1.0, z: 0.5 });
    c.sync(srv, 2);
}

fn banner_name(srv: &TestServer) -> &'static str {
    srv.server.overworld().world.block_state(BANNER).block().name()
}

fn banner_be(srv: &TestServer) -> Option<&Compound> {
    srv.server.overworld().world.block_entity(BANNER)
}

/// The pattern layers of a block-entity compound, `(pattern, color)` per layer.
fn layers_of(be: &Compound) -> Vec<(String, String)> {
    let Some(Tag::List(list)) = be.get("patterns") else { return Vec::new() };
    list.iter()
        .filter_map(|t| t.as_compound())
        .map(|l| (l.get_str("pattern").unwrap_or_default().to_string(), l.get_str("color").unwrap_or_default().to_string()))
        .collect()
}

fn custom_name_of(be: &Compound) -> Option<Text> {
    Text::from_nbt(be.get("CustomName")?).ok()
}

/// The patterns and custom name carried by a stack's patch.
fn stack_components(stack: &ItemStack) -> (Option<Vec<(i32, i32)>>, Option<Text>) {
    let patterns = match stack.patch.get_named("banner_patterns") {
        Some(DataComponent::BannerPatterns(layers)) => Some(layers.clone()),
        _ => None,
    };
    let name = match stack.patch.get_named("custom_name") {
        Some(DataComponent::Component(t)) => Some((**t).clone()),
        _ => None,
    };
    (patterns, name)
}

fn assert_banner_carries_the_design(be: &Compound) {
    assert_eq!(
        layers_of(be),
        vec![(PATTERN.to_string(), "red".to_string())],
        "the placed banner keeps its pattern layer (BannerBlockEntity.saveAdditional)"
    );
    assert_eq!(custom_name_of(be), Some(Text::literal(NAME)), "the placed banner keeps its custom name");
}

#[test]
fn a_placed_banner_keeps_its_patterns_and_name_in_its_block_entity() {
    let (mut srv, mut c) = boot_player();
    hold_patterned_banner(&mut srv, &mut c);
    place_held_banner(&mut srv, &mut c);
    assert_eq!(banner_name(&srv), "minecraft:white_banner", "the standing banner is placed");
    let be = banner_be(&srv).expect("a banner has its block entity");
    assert_banner_carries_the_design(be);
}

#[test]
fn the_block_entity_packet_carries_the_patterns_to_viewers() {
    let (mut srv, mut c) = boot_player();
    hold_patterned_banner(&mut srv, &mut c);
    place_held_banner(&mut srv, &mut c);
    c.barrier(&mut srv);
    let packet = c
        .all::<wp::BlockEntityData>()
        .into_iter()
        .rev()
        .find(|p| p.pos == BANNER)
        .expect("a block-entity data packet for the banner");
    assert_eq!(layers_of(&packet.tag), vec![(PATTERN.to_string(), "red".to_string())], "clients render the patterns");
    assert_eq!(custom_name_of(&packet.tag), Some(Text::literal(NAME)), "clients render the custom name");
}

#[test]
fn a_patterned_banner_survives_a_shutdown_save_and_a_reboot() {
    let dir = TempDir::new("shutdown");
    {
        let (mut srv, mut c) = join(TestServer::over_world(dir.path()).expect("boot"));
        hold_patterned_banner(&mut srv, &mut c);
        place_held_banner(&mut srv, &mut c);
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(BANNER, 0);
    assert_eq!(banner_name(&srv), "minecraft:white_banner", "the banner block survives the reboot");
    let be = banner_be(&srv).expect("the banner block entity survives the reboot");
    assert_banner_carries_the_design(be);
}

#[test]
fn breaking_a_patterned_banner_drops_it_with_its_patterns_and_name() {
    let (mut srv, mut c) = boot_player();
    hold_patterned_banner(&mut srv, &mut c);
    place_held_banner(&mut srv, &mut c);
    c.dig(&mut srv, BANNER, UP);
    c.sync(&mut srv, 4);
    assert_eq!(banner_name(&srv), "minecraft:air", "the banner breaks");
    let dropped = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .find_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:white_banner" => Some(stack.clone()),
            _ => None,
        })
        .expect("the broken banner drops a white banner");
    let (patterns, name) = stack_components(&dropped);
    assert_eq!(patterns, Some(vec![(pattern_id(), RED)]));
    assert_eq!(name, Some(Text::literal(NAME)), "the drop keeps the custom name");
}

#[test]
fn pick_block_on_a_patterned_banner_gives_the_banner_with_its_patterns() {
    let (mut srv, mut c) = boot_player();
    hold_patterned_banner(&mut srv, &mut c);
    place_held_banner(&mut srv, &mut c);
    // Empty the inventory of banners so the pick cannot match the stack it came from.
    let p = srv.player_mut(N);
    p.gamemode = GAMEMODE_CREATIVE;
    for slot in 0..p.inventory.slots.len() {
        if p.inventory.slots[slot].0.as_ref().is_some_and(|st| st.item.name() == "minecraft:white_banner") {
            p.inventory.slots[slot] = Slot(None);
            p.inventory.dirty.insert(slot);
        }
    }
    c.sync(&mut srv, 2);
    c.pick_block(&mut srv, BANNER);
    c.sync(&mut srv, 2);
    let picked = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .find(|st| st.item == Item::from_name("minecraft:white_banner").expect("banner"))
        .cloned()
        .expect("the pick gives a white banner");
    let (patterns, name) = stack_components(&picked);
    assert_eq!(patterns.map(|l| l.len()), Some(1), "the picked banner carries its pattern layer");
    assert_eq!(name, Some(Text::literal(NAME)), "the picked banner carries its custom name");
}
