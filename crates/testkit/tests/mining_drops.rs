//! The drops matrix a survival miner meets: which tool tier harvests which
//! block, Silk Touch against Fortune on every ore, and the special cases
//! (gravel's flint, leaves, glass). Every expectation is the vanilla loot
//! table's, reached through the real break path:
//!
//! - wrong tier drops **nothing** (`ServerPlayerGameMode.destroyBlock`'s
//!   `changed && canDestroy` gate, `ServerPlayerGameMode` +
//!   `Player.hasCorrectToolForDrops`, `Player`);
//! - Silk Touch runs the table with `silk_touch` and the tables swap the item
//!   to the block (`EnchantmentHelper.processBlockExperience` zeroes XP too);
//! - Fortune multiplies through `ApplyBonus`'s `ore_drops`
//!   (`OreDrops.calculateNewCount`: `count * (max(0, rand(level+2)-1) + 1)`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "Drops";

fn boot(tool: Option<&str>) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    if let Some(item) = tool {
        srv.give(N, item, 1);
        c.hold(&mut srv, item);
    }
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Drop item names on the ground, sorted.
/// Item entities at the block under test ONLY. A live mob elsewhere in the
/// world can drop an item of its own (a chicken's egg, a cow's leather), so a
/// world-wide item scan would fold those into the assertion — that bit the
/// diamond-ore test once the natural-spawn RNG shifted.
fn drops(srv: &TestServer) -> Vec<String> {
    let mut v: Vec<String> = srv
        .item_entities()
        .iter()
        .filter(|(_, pos)| (pos.x - 2.5).abs() < 1.5 && (pos.y - 201.0).abs() < 1.5 && (pos.z - 0.5).abs() < 1.5)
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

/// The stack counts of `item` on the ground, read right after
/// [`break_block`] (which clears the ground first), so a concurrent mob's
/// item entity cannot leak in.
fn drop_stacks(srv: &TestServer, item: &str) -> Vec<i32> {
    srv.item_entities()
        .iter()
        .filter(|(_, pos)| (pos.x - 2.5).abs() < 1.5 && (pos.y - 201.0).abs() < 1.5 && (pos.z - 0.5).abs() < 1.5)
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == item => Some(stack.count),
            _ => None,
        })
        .collect()
}

/// Break `block` at a fresh position with the held tool; returns the drops.
fn break_block(srv: &mut TestServer, c: &mut FakeClient, block: &str) -> Vec<String> {
    // Clear any previous drops first so each case is independent.
    let ids: Vec<i32> = srv
        .item_entities()
        .iter()
        .map(|(eid, _)| *eid)
        .collect();
    for eid in ids {
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.removed = true;
        }
    }
    // Let the removal land in the tick loop before the new break: a stale
    // item entity from the previous case would otherwise still be listed when
    // the caller reads the drops (`items_despawn` runs a tick).
    srv.tick_n(2);
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
    c.sync(srv, 2);
    c.dig_ticks(srv, pos, 1, hold_ticks(srv, pos, block));
    c.sync(srv, 4);
    drops(srv)
}

/// The exact number of ticks the server's own break formula needs, plus one.
///
/// These tests are about the **drops matrix**, not about timing: what the
/// drops depend on is the tool's tier and its enchantments at the moment
/// `break_block` runs, and the break itself is applied by the normal
/// `ServerPlayerGameMode` path whichever tick it lands on. Holding the button
/// for the harness's upper bound ([`beichen_testkit`]-side `DIG_TICKS`, 400)
/// instead made every one of the file's ~150 digs spend 400 ticks, which is
/// the whole 249 s this binary took.
///
/// The count comes from the server's own `destroy_progress` (the port of
/// `Player.getDestroySpeed` / the `progress = speed / hardness / divisor`
/// formula, `Player`), asked at the block's position with the
/// player's live held item — so a wrong-tier tool really does get the `/100`
/// divisor and a fast tool the `/30` one. `+1` because the server's progress
/// at tick `n` is `destroy_progress * (n + 1)`.
///
/// The real break *time* is asserted by `mining_time.rs`
/// (`hand_mined_dirt_matches_the_vanilla_number`,
/// `a_wooden_pick_on_stone_is_faster_than_the_hand`), which measures ticks from
/// START to air; this file must not pay for that again per case.
fn hold_ticks(srv: &TestServer, pos: BlockPos, block: &str) -> u32 {
    let eid = srv.eid(N);
    let state = srv.server.overworld().world.block_state(pos);
    assert!(
        !state.is_air(),
        "hold_ticks: {block} was not placed at {pos:?} (setblock failed?)"
    );
    let per_tick = beichen_server::gameplay::blocks::destroy_progress_for_test(
        &srv.server, eid, pos, state,
    );
    assert!(
        per_tick > 0.0,
        "hold_ticks: {block} has no break progress (hardness 0 or unbreakable) — \
         such a block breaks instantly and this helper does not apply"
    );
    // The smallest n with `per_tick * (n + 1) >= 1.0`.
    let needed = (1.0 / per_tick).ceil() as u32;
    needed.max(1)
}

/// `Player.hasCorrectToolForDrops` (`Player`): an ore that
/// requires the right tool drops NOTHING from a wooden pickaxe, and the same
/// ore drops itself (through `ore_drops`) from an iron one.
#[test]
fn an_iron_ore_needs_a_stone_tier_pick() {
    let (mut srv, mut c) = boot(Some("wooden_pickaxe"));
    assert!(
        break_block(&mut srv, &mut c, "minecraft:iron_ore").is_empty(),
        "a wooden pick cannot harvest iron ore"
    );

    let (mut srv2, mut c2) = boot(Some("stone_pickaxe"));
    assert_eq!(
        break_block(&mut srv2, &mut c2, "minecraft:iron_ore"),
        vec!["minecraft:raw_iron".to_string()],
        "a stone pick harvests iron ore into raw iron"
    );
}

/// Diamond and emerald ores need iron; gold and redstone need iron; coal only
/// needs wood; lapis needs stone. Each is the vanilla `mineable/*_pickaxe`
/// tag's `requiresCorrectToolForDrops` gate.
#[test]
fn the_ore_tiers_are_the_vanilla_tags() {
    // Tiers are the vanilla `block/needs_*_tool` tags: `needs_stone_tool`,
    // `needs_iron_tool` and `needs_diamond_tool` hold every ore that needs a
    // better pick; an ore in none of them needs only wood.
    let cases: &[(&str, &str, &str, bool)] = &[
        // (ore, wrong-tier pick, right-tier pick, right tier survives)
        ("minecraft:coal_ore", "wooden", "wooden", true),
        ("minecraft:lapis_ore", "wooden", "stone", true),
        ("minecraft:copper_ore", "wooden", "stone", true),
        ("minecraft:gold_ore", "stone", "iron", true),
        ("minecraft:diamond_ore", "stone", "iron", true),
        ("minecraft:emerald_ore", "stone", "iron", true),
        ("minecraft:redstone_ore", "stone", "iron", true),
        ("minecraft:ancient_debris", "stone", "diamond", true),
        // Nether gold ore is `requiresCorrectToolForDrops` but in NO
        // `needs_*_tool` tag, so a wooden pickaxe harvests it.
        ("minecraft:nether_gold_ore", "wooden", "wooden", true),
        ("minecraft:nether_quartz_ore", "wooden", "wooden", true),
    ];
    for (ore, wrong, right, survives) in cases {
        let (mut srv, mut c) = boot(Some(&format!("{wrong}_pickaxe")));
        let bad = break_block(&mut srv, &mut c, ore);
        let (mut srv2, mut c2) = boot(Some(&format!("{right}_pickaxe")));
        let good = break_block(&mut srv2, &mut c2, ore);
        if *wrong != *right {
            assert!(
                bad.is_empty(),
                "{ore} must drop nothing from a {wrong} pick (got {bad:?})"
            );
        }
        assert!(
            !good.is_empty() == *survives,
            "{ore} from a {right} pick (got {good:?})"
        );
    }
}

/// Silk Touch returns the ore block itself for every ore, and Fortune leaves
/// it as the normal drop. `EnchantmentHelper.processBlockExperience` also
/// zeroes the block XP for silk touch, which `ore_xp.rs` pins separately.
#[test]
fn silk_touch_keeps_every_ore_block() {
    let ores = [
        "minecraft:coal_ore",
        "minecraft:iron_ore",
        "minecraft:gold_ore",
        "minecraft:diamond_ore",
        "minecraft:emerald_ore",
        "minecraft:lapis_ore",
        "minecraft:redstone_ore",
        "minecraft:nether_gold_ore",
        "minecraft:nether_quartz_ore",
        "minecraft:ancient_debris",
    ];
    let (mut srv, mut c) = boot(None);
    srv.cmd(&format!("give {N} minecraft:netherite_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "netherite_pickaxe");
    c.sync(&mut srv, 4);
    for ore in ores {
        let got = break_block(&mut srv, &mut c, ore);
        assert_eq!(got, vec![ore.to_string()], "silk touch on {ore}");
    }
}

/// Fortune III on diamond ore never yields less than one diamond and reaches
/// beyond one: `ore_drops` is `count * (max(0, rand(level+2) - 1) + 1)`, so
/// the multiplier is 1..=4 items and 4 appears eventually. 60 breaks must show
/// at least one multi-drop and never an empty drop.
#[test]
fn fortune_three_multiplies_diamond_ore() {
    let (mut srv, mut c) = boot(None);
    srv.cmd(&format!("give {N} minecraft:diamond_pickaxe[enchantments={{fortune:3}}] 1"));
    c.hold(&mut srv, "diamond_pickaxe");
    c.sync(&mut srv, 4);
    let mut saw_multi = false;
    let mut counts = Vec::new();
    for _ in 0..60 {
        let got = break_block(&mut srv, &mut c, "minecraft:diamond_ore");
        assert_eq!(got, vec!["minecraft:diamond".to_string()], "diamond ore drops diamonds");
        let stacks = drop_stacks(&srv, "minecraft:diamond");
        assert_eq!(stacks.len(), 1, "one diamond item entity per break (got {stacks:?})");
        let n = stacks[0];
        assert!((1..=4).contains(&n), "fortune III multiplies by 1..=4 (got {n})");
        if n > 1 {
            saw_multi = true;
        }
        counts.push(n);
    }
    assert!(saw_multi, "fortune III must multiply sometimes (saw {counts:?})");
}

/// Redstone ore's `ore_drops` is the same shape but the base drop is 4-5 dust
/// (`RedStoneOreBlock` loot table), so fortune III reaches 16-20.
#[test]
fn fortune_three_multiplies_redstone_ore() {
    let (mut srv, mut c) = boot(None);
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe[enchantments={{fortune:3}}] 1"));
    c.hold(&mut srv, "iron_pickaxe");
    c.sync(&mut srv, 4);
    let mut max = 0;
    for _ in 0..40 {
        break_block(&mut srv, &mut c, "minecraft:redstone_ore");
        let stacks = drop_stacks(&srv, "minecraft:redstone");
        assert_eq!(stacks.len(), 1, "one redstone item entity per break (got {stacks:?})");
        let n = stacks[0];
        assert!((4..=20).contains(&n), "redstone fortune III is 4..=20 dust (got {n})");
        max = max.max(n);
    }
    assert!(max > 5, "fortune III multiplies the 4-5 base (max seen {max})");
}

/// Gravel: `gravel` drops flint 10% of the time plain and up to 100% with
/// Fortune III (`minecraft:gravel` loot table: `alternatives` with a
/// `random_chance` 0.1, replaced by `random_chance_with_enchanted_bonus`
/// `{unenchanted_chance: 0.1, enchanted_chance: 0.25, enchantment: fortune}`).
#[test]
fn gravel_drops_flint_rarely_and_fortune_raises_the_odds() {
    let (mut srv, mut c) = boot(None);
    let mut plain_flint = 0;
    let mut plain_gravel = 0;
    // 120 breaks: P(no flint at 10%) = 0.9^120 ~ 3e-6, so the flint arm cannot
    // flake; `hold_ticks` keeps each dig at the ticks gravel needs.
    for _ in 0..120 {
        let got = break_block(&mut srv, &mut c, "minecraft:gravel");
        // A gravel block drops exactly one of flint/gravel; filter out
        // anything else on the ground (a nearby chicken's egg, whose item
        // entity is not this break's drop).
        let mine: Vec<String> = got
            .into_iter()
            .filter(|n| n == "minecraft:flint" || n == "minecraft:gravel")
            .collect();
        if mine == vec!["minecraft:flint".to_string()] {
            plain_flint += 1;
        } else {
            assert_eq!(mine, vec!["minecraft:gravel".to_string()], "gravel drops gravel or flint");
            plain_gravel += 1;
        }
    }
    assert!(plain_flint > 0, "flint appears at 10% over 120 breaks (saw 0)");
    assert!(plain_gravel > 60, "gravel is the common drop ({plain_gravel}/120)");

    let (mut srv2, mut c2) = boot(None);
    srv2.cmd(&format!("give {N} minecraft:iron_shovel[enchantments={{fortune:3}}] 1"));
    c2.hold(&mut srv2, "iron_shovel");
    c2.sync(&mut srv2, 4);
    let mut lucky_flint = 0;
    // The same 120-break sample as the plain arm: the two rates are compared
    // directly, so unequal sample sizes would compare noise.
    for _ in 0..120 {
        if break_block(&mut srv2, &mut c2, "minecraft:gravel")
            .into_iter()
            .any(|n| n == "minecraft:flint")
        {
            lucky_flint += 1;
        }
    }
    assert!(
        lucky_flint > plain_flint,
        "fortune III raises the flint odds ({lucky_flint} vs plain {plain_flint} of 120)"
    );
}

/// Glass drops nothing without Silk Touch and the block with it — the
/// `minecraft:glass` table's `silk_touch` condition with no fallback.
#[test]
fn glass_needs_silk_touch() {
    let (mut srv, mut c) = boot(Some("diamond_pickaxe"));
    assert!(
        break_block(&mut srv, &mut c, "minecraft:glass").is_empty(),
        "glass without silk touch drops nothing"
    );
    let (mut srv2, mut c2) = boot(None);
    srv2.cmd(&format!("give {N} minecraft:diamond_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c2.hold(&mut srv2, "diamond_pickaxe");
    c2.sync(&mut srv2, 4);
    assert_eq!(
        break_block(&mut srv2, &mut c2, "minecraft:glass"),
        vec!["minecraft:glass".to_string()],
        "silk touch keeps the pane"
    );
}

/// Leaves: shears drop the leaf block; a hand break drops saplings/sticks/apple
/// by chance (`minecraft:oak_leaves`: `survives_explosion` + the 5% sapling,
/// 2% stick, 0.5% apple rolls) and never the leaf itself.
#[test]
fn oak_leaves_drop_saplings_not_leaves() {
    let (mut srv, mut c) = boot(None);
    srv.cmd(&format!("give {N} minecraft:shears 1"));
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 4);
    assert_eq!(
        break_block(&mut srv, &mut c, "minecraft:oak_leaves[persistent=true]"),
        vec!["minecraft:oak_leaves".to_string()],
        "shears cut the leaves"
    );

    let (mut srv2, mut c2) = boot(None);
    let mut saw_sapling = false;
    // 120 breaks: P(no sapling at 5%) = 0.95^120 ~ 0.2%, so the test fails on
    // a real regression rather than on luck. 40 was 13% — it flaked 3 times in
    // a 20-run stress. A dig now costs only the ticks the block needs
    // (`hold_ticks`), so the larger sample is cheap.
    for _ in 0..120 {
        let got = break_block(&mut srv2, &mut c2, "minecraft:oak_leaves[persistent=true]");
        assert!(
            !got.contains(&"minecraft:oak_leaves".to_string()),
            "hand-broken leaves never drop themselves (got {got:?})"
        );
        if got.contains(&"minecraft:oak_sapling".to_string()) {
            saw_sapling = true;
        }
    }
    assert!(saw_sapling, "saplings appear at 5% over 120 breaks (saw none)");
}
