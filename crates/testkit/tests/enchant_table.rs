//! Enchanting table end to end (row 25 of `docs/playtest-2026-11-14.md`):
//! `EnchantmentMenu.clickMenuButton` may not be run twice on the same item,
//! and its closing `enchantmentSeed.set(player.getEnchantmentSeed());
//! this.slotsChanged(this.enchantSlots)` must reach the client as a
//! `ClientboundContainerSetDataPacket` carrying the NEW seed and the recomputed
//! costs.
//!
//! Vanilla anchors:
//! - `EnchantmentMenu.slotsChanged` (`EnchantmentMenu`):
//!   the offers exist only for `itemStack.isEnchantable()`; everything else
//!   zeroes the three costs and clears the clues.
//! - `EnchantmentMenu.clickMenuButton`
//!   (`EnchantmentMenu`): the guard
//!   chain, `player.onEnchantmentPerformed` (XP + `resetEnchantmentSeed`),
//!   `enchantmentSeed.set(player.getEnchantmentSeed())` and the final
//!   `slotsChanged`.
//! - `ItemStack.isEnchantable` (`ItemStack`):
//!   the `enchantable` component is present AND the `enchantments` map is empty.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound::ContainerButtonClick;

const N: &str = "EnchT";
const TABLE: BlockPos = BlockPos::new(1, 201, 0);
/// The player's starting `enchantmentSeed` (`Player.resetEnchantmentSeed`,
/// `Player`); the menu copies it into
/// data slot 3 when it opens (`EnchantmentMenu`).
const SEED: i32 = 4242;

/// Every `(x, y, z)` `EnchantingTableBlock.isValidBookShelf` accepts:
/// `betweenClosedStream(-2, 0, -2, 2, 1, 2).filter(|x| == 2 || |z| == 2)`.
fn vanilla_bookshelf_offsets() -> Vec<(i32, i32, i32)> {
    let mut out = Vec::new();
    for x in -2i32..=2 {
        for y in 0..=1 {
            for z in -2i32..=2 {
                if x.abs() == 2 || z.abs() == 2 {
                    out.push((x, y, z));
                }
            }
        }
    }
    out
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 1.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(N).enchantment_seed = SEED;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn place_bookshelves(srv: &mut TestServer, count: usize) {
    for (ox, oy, oz) in vanilla_bookshelf_offsets().into_iter().take(count) {
        srv.cmd(&format!(
            "setblock {} {} {} minecraft:bookshelf",
            TABLE.x + ox,
            TABLE.y + oy,
            TABLE.z + oz
        ));
    }
}

/// `addStandardInventorySlots`: the player rows start after the menu's two
/// local slots, so flat inventory slot `f` is menu slot `f - 9 + locals`.
fn player_slot_idx(flat: i16, locals: i16) -> i16 {
    flat - 9 + locals
}

/// The server's `menu.data` (costs 0..3, clues 4..9).
fn server_data(srv: &TestServer) -> Vec<i32> {
    let pid = srv.eid(N);
    srv.server
        .players.players
        .get(&pid)
        .and_then(|p| p.open_menu.as_ref())
        .map(|m| m.data.clone())
        .unwrap_or_default()
}

/// The stack in the menu's enchant slot, server side.
fn server_slot0(srv: &TestServer) -> mc_protocol::item::Slot {
    let pid = srv.eid(N);
    srv.server
        .players.players
        .get(&pid)
        .and_then(|p| p.open_menu.as_ref())
        .map(|m| m.locals.first().cloned().unwrap_or_default())
        .unwrap_or_default()
}

fn enchantments(stack: &Option<mc_protocol::item::ItemStack>) -> Vec<(i32, i32)> {
    match stack.as_ref().and_then(|s| s.patch.get_named("enchantments")) {
        Some(DataComponent::Enchantments(list)) => list.clone(),
        _ => Vec::new(),
    }
}

/// Open the table, put the sword and the lapis in, and wait for the offers.
/// Returns `(seed data slot, the menu slot the sword came from)`.
fn open_with_sword(srv: &mut TestServer, c: &mut FakeClient) -> (i32, i16) {
    c.place(srv, TABLE, 1);
    c.until(srv, "enchant menu", 3000, |c| c.open_id != 0 && c.open_items.len() == 38);
    let sword = player_slot_idx(c.wait_inv_slot(srv, "diamond_sword"), 2);
    c.click_open(srv, sword);
    c.click_open(srv, 0);
    let lapis = player_slot_idx(c.wait_inv_slot(srv, "lapis_lazuli"), 2);
    c.click_open(srv, lapis);
    c.click_open(srv, 1);
    c.until(srv, "enchant inputs", 3000, |c| {
        c.open_slot_name(0) == Some("minecraft:diamond_sword")
            && c.open_slot_name(1) == Some("minecraft:lapis_lazuli")
    });
    c.until(srv, "offers", 3000, |c| c.open_data.iter().take(3).any(|d| *d > 0));
    (c.open_data[3] as i32, sword)
}

fn click_button(srv: &mut TestServer, c: &mut FakeClient, button: i32) {
    c.send(
        ContainerButtonClick::ID,
        &ContainerButtonClick { container_id: c.open_id, button_id: button },
    );
    srv.tick_n(1);
    c.barrier(srv);
    c.sync(srv, 1);
}

/// The `enchantmentSeed` data slot is the reroll: after a successful enchant it
/// carries the player's NEW seed (and the enchanted item offers nothing), and a
/// second click on the same item is refused instead of adding another
/// enchantment (row 25's "wooden spear ended with Lunge I, Smite I and
/// Knockback I").
#[test]
fn an_enchant_rerolls_the_seed_and_is_never_applied_twice() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 0 minecraft:enchanting_table");
    place_bookshelves(&mut srv, 15);
    let out = srv.cmd(&format!("xp add {N} 40 levels"));
    assert!(out.contains("levels"), "xp: {out}");
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "lapis_lazuli", 16);
    c.sync(&mut srv, 4);

    let (seed_at_open, _sword_slot) = open_with_sword(&mut srv, &mut c);
    // `ClientboundContainerSetDataPacket` carries the value as a SHORT
    // (`ClientboundContainerSetDataPacket`),
    // so the client's view is the low 16 bits of the player's seed.
    assert_eq!(
        seed_at_open,
        (SEED as i16) as i32,
        "the menu opens with the player's seed in data slot 3"
    );
    assert!(c.open_data[2] >= 30, "15 shelves always offer 30+ in the third slot, got {:?}", c.open_data);

    let xp_before = srv.player(N).xp_level;
    click_button(&mut srv, &mut c, 2);

    // The item is enchanted, and `slotsChanged` clears the offers.
    c.until(&mut srv, "enchanted item and cleared offers", 3000, |c| {
        c.open_data.iter().take(3).all(|d| *d == 0)
    });
    let enchanted = server_slot0(&srv);
    let list = enchantments(&enchanted.0);
    assert!(!list.is_empty(), "the sword carries enchanted, got {enchanted:?}");
    assert_eq!(
        srv.player(N).xp_level,
        xp_before - 3,
        "button 2 costs three levels (`Player.onEnchantmentPerformed`, EnchantmentMenu)"
    );

    // The client saw the NEW seed (`enchantmentSeed.set(player.getEnchantmentSeed())`),
    // not the one the menu opened with.
    let new_seed = srv.player(N).enchantment_seed;
    assert_ne!(new_seed, SEED, "the player's seed was rerolled");
    assert_eq!(
        c.open_data[3] as i32,
        (new_seed as i16) as i32,
        "container_set_data slot 3 carries the new seed (client view, wire short)"
    );
    assert_eq!(server_data(&srv)[3], new_seed, "and the server menu holds it");

    // A second click on the same, now enchanted item is refused: no XP, no lapis,
    // no extra enchantment.
    let lapis_before = c.open_items[1].0.as_ref().map(|s| s.count).unwrap_or(0);
    let xp_before_second = srv.player(N).xp_level;
    click_button(&mut srv, &mut c, 2);
    assert_eq!(srv.player(N).xp_level, xp_before_second, "the refused click spends no XP");
    assert_eq!(
        c.open_items[1].0.as_ref().map(|s| s.count).unwrap_or(0),
        lapis_before,
        "the refused click spends no lapis"
    );
    assert_eq!(
        enchantments(&server_slot0(&srv).0),
        list,
        "the refused click adds no enchantment"
    );

    // Take the enchanted sword out and put the second one in: the table offers
    // again, computed from the NEW seed (so the offers rerolled, they are not the
    // first item's list).
    c.click_open(&mut srv, 0);
    c.until(&mut srv, "enchanted sword on the cursor", 3000, |c| {
        c.open_slot_name(0).is_none()
    });
    // Park it in the LAST player slot so `wait_inv_slot` (first name match)
    // finds the fresh sword, not this enchanted one.
    let park = 2 + 35;
    assert!(c.open_slot_name(park as usize).is_none(), "the last player slot is empty");
    c.click_open(&mut srv, park);
    c.until(&mut srv, "enchanted sword parked", 3000, |c| {
        c.open_slot_name(park as usize) == Some("minecraft:diamond_sword")
    });
    let second = player_slot_idx(c.wait_inv_slot(&mut srv, "diamond_sword"), 2);
    c.click_open(&mut srv, second);
    c.click_open(&mut srv, 0);
    c.until(&mut srv, "offers for a fresh sword", 3000, |c| {
        c.open_data.iter().take(3).any(|d| *d > 0)
    });
    assert_eq!(
        c.open_data[3] as i32,
        (new_seed as i16) as i32,
        "the rerolled seed persists for the next item"
    );
}

/// `EnchantmentMenu.clickMenuButton` plays
/// `level.playSound(null, pos, ENCHANTMENT_TABLE_USE, BLOCKS, 1.0, random*0.1 + 0.9)`
/// only after an accepted enchant: once at the table centre, source BLOCKS,
/// and silent on a refused click.
#[test]
fn an_accepted_enchant_plays_the_table_use_sound_and_a_refused_one_does_not() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 0 minecraft:enchanting_table");
    place_bookshelves(&mut srv, 15);
    let out = srv.cmd(&format!("xp add {N} 40 levels"));
    assert!(out.contains("levels"), "xp: {out}");
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "lapis_lazuli", 16);
    c.sync(&mut srv, 4);
    open_with_sword(&mut srv, &mut c);
    let use_sound = |c: &FakeClient| -> Vec<wp::Sound> {
        c.all::<wp::Sound>()
            .into_iter()
            .filter(|s| s.sound == SoundEvent::named("minecraft:block.enchantment_table.use"))
            .collect()
    };

    c.clear_journal();
    click_button(&mut srv, &mut c, 2);
    c.until(&mut srv, "enchanted item and cleared offers", 3000, |c| {
        c.open_data.iter().take(3).all(|d| *d == 0)
    });
    assert!(
        !enchantments(&server_slot0(&srv).0).is_empty(),
        "the accepted click enchanted the item"
    );
    let sounds = use_sound(&c);
    assert_eq!(sounds.len(), 1, "one table use sound for the accepted enchant");
    let sound = &sounds[0];
    assert_eq!((sound.x, sound.y, sound.z), (12, 1612, 4), "the sound is at the table centre in eighths");
    assert_eq!(sound.source, 4, "SoundSource.BLOCKS");
    assert_eq!(sound.volume, 1.0, "volume 1.0");
    assert!((0.9..=1.0).contains(&sound.pitch), "pitch 0.9..1.0, got {}", sound.pitch);

    c.clear_journal();
    click_button(&mut srv, &mut c, 2);
    assert!(
        use_sound(&c).is_empty(),
        "a refused enchant click must not play the table use sound"
    );
}

/// `EnchantmentHelper.getEnchantmentCost` (EnchantmentHelper) for the three buttons, drawn from one
/// `RandomSource` seeded with the menu's seed the way `EnchantmentMenu.slotsChanged` draws them (a sword has
/// enchantability 15).
fn vanilla_costs(seed: i32, bookcases: i32) -> [i32; 3] {
    let mut random = mc_random::LegacyRandomSource::new(seed as i64);
    let bookcases = bookcases.min(15);
    let mut out = [0i32; 3];
    for (slot, cost) in out.iter_mut().enumerate() {
        let selected = random.next_int_bound(8) + 1 + (bookcases >> 1) + random.next_int_bound(bookcases + 1);
        let value = match slot {
            0 => (selected / 3).max(1),
            1 => selected * 2 / 3 + 1,
            _ => selected.max(bookcases * 2),
        };
        *cost = if value < slot as i32 + 1 { 0 } else { value };
    }
    out
}

/// The enchantments of a stack's `stored_enchantments` component (an enchanted book).
fn stored(stack: &Option<mc_protocol::item::ItemStack>) -> Vec<(i32, i32)> {
    match stack.as_ref().and_then(|s| s.patch.get_named("stored_enchantments")) {
        Some(DataComponent::Enchantments(list)) => list.clone(),
        _ => Vec::new(),
    }
}

/// `open_with_sword` for any enchantable item in the flat inventory: waits until the offers are shown.
fn open_with_item(srv: &mut TestServer, c: &mut FakeClient, item: &str) {
    c.place(srv, TABLE, 1);
    c.until(srv, "enchant menu", 3000, |c| c.open_id != 0 && c.open_items.len() == 38);
    let slot = player_slot_idx(c.wait_inv_slot(srv, item), 2);
    c.click_open(srv, slot);
    c.click_open(srv, 0);
    let lapis = player_slot_idx(c.wait_inv_slot(srv, "lapis_lazuli"), 2);
    c.click_open(srv, lapis);
    c.click_open(srv, 1);
    let want = format!("minecraft:{item}");
    c.until(srv, "enchant inputs", 3000, move |c| {
        c.open_slot_name(0) == Some(want.as_str()) && c.open_slot_name(1) == Some("minecraft:lapis_lazuli")
    });
    c.until(srv, "offers", 3000, |c| c.open_data.iter().take(3).any(|d| *d > 0));
}

/// `EnchantingTableBlock.isValidBookShelf` (EnchantingTableBlock) reads the transmitter at
/// `(offset.x/2, offset.y, offset.z/2)`, so the middle cell sits at the shelf's own height. A stone block at
/// the upper layer's middle cell takes that shelf out of the count: a table with only that shelf counts none.
#[test]
fn a_bookshelf_counts_only_with_a_transmitter_at_its_own_height() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 0 minecraft:enchanting_table");
    srv.cmd(&format!("setblock {} {} {} minecraft:bookshelf", TABLE.x + 2, TABLE.y + 1, TABLE.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", TABLE.x + 1, TABLE.y + 1, TABLE.z));
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "lapis_lazuli", 16);
    let out = srv.cmd(&format!("xp add {N} 40 levels"));
    assert!(out.contains("levels"), "xp: {out}");
    c.sync(&mut srv, 4);
    open_with_sword(&mut srv, &mut c);
    assert_ne!(vanilla_costs(SEED, 0), vanilla_costs(SEED, 1), "zero and one shelf must offer different costs");
    let got: Vec<i32> = c.open_data.iter().take(3).map(|d| *d as i32).collect();
    assert_eq!(got, vanilla_costs(SEED, 0).to_vec(), "the shelf behind the stone is not counted");
}

/// `EnchantmentMenu.getEnchantmentList` (EnchantmentMenu) removes one of a book's offers before the
/// clue is picked from the list, so the clue shown for a button is an enchantment that button adds.
#[test]
fn a_book_clue_is_an_enchantment_its_button_adds() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 0 minecraft:enchanting_table");
    place_bookshelves(&mut srv, 15);
    srv.give(N, "book", 1);
    srv.give(N, "lapis_lazuli", 16);
    let out = srv.cmd(&format!("xp add {N} 40 levels"));
    assert!(out.contains("levels"), "xp: {out}");
    c.sync(&mut srv, 4);
    open_with_item(&mut srv, &mut c, "book");
    let button = (0..3).find(|&b| c.open_data[b] > 0 && c.open_data[4 + b] >= 0).expect("a button with a clue");
    let clue = (c.open_data[4 + button] as i32, c.open_data[7 + button] as i32);
    click_button(&mut srv, &mut c, button as i32);
    c.until(&mut srv, "enchanted book", 3000, |c| c.open_slot_name(0) == Some("minecraft:enchanted_book"));
    let book = server_slot0(&srv);
    assert!(
        stored(&book.0).contains(&clue),
        "the clue {clue:?} of button {button} is one of the enchantments it adds: {:?}",
        stored(&book.0)
    );
}
