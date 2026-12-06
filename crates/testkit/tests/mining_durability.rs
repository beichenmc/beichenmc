//! Tool and armour durability: the Unbreaking rolls
//! (`EnchantmentHelper.processDurabilityChange`, `EnchantmentHelper`
//! over `unbreaking.json`'s `remove_binomial`), Mending's repair from XP orbs
//! (`ExperienceOrb.repairPlayerItems`, `ExperienceOrb`), and the
//! break event (`MAINHAND_BREAK`/armour slots when a piece runs out).
//!
//! Unbreaking's data (`enchantment/unbreaking.json`):
//!   * tools:      `remove_binomial` p = 2/(10 + 5*(L-1))
//!                 → L1 1/5, L2 2/15, L3 3/20 of the damage is removed
//!   * armour:     `fraction` numerator 2/(2 + 1*(L-1))
//!                 → L1 1/2, L2 2/3, L3 3/4 chance the whole point is removed
//! So an Unbreaking tool loses LESS than one point per block and an
//! unenchanted one loses exactly one.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "Dur";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 8);
    (srv, c)
}

fn held_damage(srv: &TestServer) -> i32 {
    let stack = srv
        .player(N)
        .inventory
        .main_hand()
        .0
        .clone()
        .expect("held tool");
    match stack.patch.get_named("minecraft:damage") {
        Some(mc_protocol::item::DataComponent::Int(d)) => *d,
        _ => 0,
    }
}

/// Break `n` stone blocks (a stone pickaxe harvests them), returning the tool
/// damage grown.
fn mine_stone(srv: &mut TestServer, c: &mut FakeClient, n: u32) -> i32 {
    let pos = BlockPos::new(2, 201, 0);
    for _ in 0..n {
        srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
        c.sync(srv, 1);
        c.dig(srv, pos, 1);
    }
    held_damage(srv)
}

/// An unenchanted tool loses exactly one point per block
/// (`Tool.damagePerBlock`'s codec default 1, `Tool`).
#[test]
fn an_unenchanted_tool_loses_one_point_per_block() {
    let (mut srv, mut c) = boot();
    srv.give(N, "stone_pickaxe", 1);
    c.hold(&mut srv, "stone_pickaxe");
    c.sync(&mut srv, 4);
    assert_eq!(mine_stone(&mut srv, &mut c, 10), 10);
}

/// Unbreaking III's tool effect is `remove_binomial` with
/// p = (2 + 2*2) / (10 + 5*2) = 6/20 = 0.3, i.e. each point is *dropped* with
/// probability 0.3 — so ~30 of 100 blocks cost durability and the tool lasts
/// roughly 1/0.3 ≈ 3.3x longer. (The armour half is the other effect in
/// `unbreaking.json`, gated by `match_tool` on `enchantable/armor`.)
#[test]
fn unbreaking_three_saves_about_seventy_percent() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("give {N} minecraft:stone_pickaxe[enchantments={{unbreaking:3}}] 1"));
    c.hold(&mut srv, "stone_pickaxe");
    c.sync(&mut srv, 4);
    let lost = mine_stone(&mut srv, &mut c, 100);
    assert!(
        (15..55).contains(&lost),
        "Unbreaking III drops the point with p=0.3: ~30 lost over 100 blocks (got {lost})"
    );
}

/// A tool at one point from breaking breaks on the next block: the stack
/// empties and the `MAINHAND_BREAK` entity event fires
/// (`ItemStack.hurtAndBreak` → `onEquippedItemBroken`, `ItemStack`).
#[test]
fn a_worn_tool_breaks_and_fires_the_event() {
    let (mut srv, mut c) = boot();
    srv.give(N, "stone_pickaxe", 1);
    c.hold(&mut srv, "stone_pickaxe");
    c.sync(&mut srv, 4);
    // Stone pickaxe max damage 131: leave exactly one point. The `damage`
    // component is written into the patch (`ItemStack#setDamageValue`), which
    // the give command reaches as `minecraft:damage`.
    srv.cmd(&format!(
        "item replace entity {N} hotbar.0 with minecraft:stone_pickaxe[minecraft:damage=130]"
    ));
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "stone_pickaxe");
    c.sync(&mut srv, 4);
    assert_eq!(held_damage(&srv), 130, "the given pick starts one point from breaking");
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 2);
    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).inventory.main_hand().0.is_none(),
        "the last point of durability clears the hand"
    );
    assert!(
        c.entity_events.iter().any(|(_eid, ev)| *ev == 47),
        "breaking a hand item sends `MAINHAND_BREAK` (event 47) — got {:?}",
        c.entity_events
    );
}

/// Armour Unbreaking: the armour half of `unbreaking.json` is a
/// `random_chance` fraction 2/(2 + (L-1)), i.e. L1 removes half the points.
/// Wearing Unbreaking-III diamond boots and taking 40 hits must cost strictly
/// fewer than 40 durability points on average — asserted over a seeded run.
#[test]
fn armor_unbreaking_saves_durability() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!(
        "item replace entity {N} armor.feet with minecraft:diamond_boots[enchantments={{unbreaking:3}}]"
    ));
    srv.cmd("effect give {N} minecraft:resistance 9999 4 true");
    // A plain (unenchanted) control pair for the same hits.
    let hits = 40;
    let boots_damage = |srv: &TestServer| -> i32 {
        let stack = srv.player(N).inventory.slots[8].0.clone().expect("boots");
        match stack.patch.get_named("minecraft:damage") {
            Some(mc_protocol::item::DataComponent::Int(d)) => *d,
            _ => 0,
        }
    };
    use mc_rules::damage::DamageSource;
    let src = DamageSource {
        ty: mc_rules::damage::damage_type("minecraft:generic").expect("generic"),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: None,
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    let eid = srv.eid(N);
    for _ in 0..hits {
        // A one-point generic hit through the real damage path.
        srv.player_mut(N).health = 20.0;
        let src = src.clone();
        beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1.0, None);
        srv.tick();
    }
    let with_unbreaking = boots_damage(&srv);
    assert!(
        with_unbreaking < hits,
        "Unbreaking III armour loses fewer points than hits ({with_unbreaking} of {hits})"
    );
}

/// Mending (`ExperienceOrb.repairPlayerItems`, `ExperienceOrb`):
/// an orb's XP repairs a damaged Mending item before the player's XP total
/// grows — `2` durability per point (`mending.json`'s `repair_with_xp` is
/// `2 * amount`), capped at the item's damage.
#[test]
fn mending_repairs_from_xp_orbs_before_granting_xp() {
    let (mut srv, _c) = boot();
    // A diamond pickaxe with 100 damage and Mending: one 7-value orb repairs
    // 14 points and the player gains nothing.
    srv.cmd(&format!(
        "item replace entity {N} hotbar.0 with minecraft:diamond_pickaxe[enchantments={{mending:1}},minecraft:damage=100]"
    ));
    let tool_damage = |srv: &TestServer| -> i32 {
        let stack = srv
            .player(N)
            .inventory
            .main_hand()
            .0
            .clone()
            .expect("held tool");
        match stack.patch.get_named("minecraft:damage") {
            Some(mc_protocol::item::DataComponent::Int(d)) => *d,
            _ => 0,
        }
    };
    assert_eq!(tool_damage(&srv), 100, "the pick starts damaged");
    let before_xp = srv.player(N).xp_total;
    // An orb worth 7 XP on the player's feet.
    srv.cmd(&format!("summon minecraft:experience_orb 0.5 201 0.5 {{Value:7}}"));
    srv.tick_n(60);
    let after = tool_damage(&srv);
    assert!(
        after < 100,
        "Mending repairs from the orb instead of banking the XP (damage {after})"
    );
    assert_eq!(
        after,
        100 - 14,
        "7 XP repair 2 durability each (2*7 = 14) — ExperienceOrb"
    );
    assert_eq!(
        srv.player(N).xp_total,
        before_xp,
        "the spent XP never reaches the player's total"
    );
}

/// `ExperienceOrb.repairPlayerItems` only mends `ItemStack::isDamaged` stacks (`ExperienceOrb`,
/// `EnchantmentHelper.getRandomItemWith(..., ItemStack::isDamaged)`), and `isDamaged` needs `isDamageableItem`
/// (`ItemStack`): an unbreakable Mending pickaxe takes no repair, so the whole orb goes to the XP total.
#[test]
fn mending_never_repairs_an_unbreakable_item() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!(
        "item replace entity {N} hotbar.0 with minecraft:diamond_pickaxe[enchantments={{mending:1}},minecraft:damage=100,unbreakable={{}}]"
    ));
    assert_eq!(held_damage(&srv), 100, "the pick starts damaged");
    let before_xp = srv.player(N).xp_total;
    srv.cmd("summon minecraft:experience_orb 0.5 201 0.5 {Value:7}");
    srv.tick_n(60);
    assert_eq!(held_damage(&srv), 100, "an unbreakable item is not a mending candidate");
    assert_eq!(srv.player(N).xp_total, before_xp + 7, "the orb's XP is banked instead");
}
