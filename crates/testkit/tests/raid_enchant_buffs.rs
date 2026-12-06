//! `Raid.applyRaidBuffs` — the vindicator and pillager weapon enchantment
//! rolls (`Vindicator`, `Pillager`) driven by
//! `Raid.getEnchantOdds` (`Raid`) and resolved by
//! `enchantItemFromProvider` against an `EnchantmentProvider` from
//! `VanillaEnchantmentProviders` (`SingleEnchantment`,
//! `EnchantmentsByCost`, `EnchantmentsByCostWithDifficulty`).
//!
//! Vanilla, per raider:
//! ```java
//! boolean shouldEnchant = this.random.nextFloat() <= raid.getEnchantOdds();
//! if (shouldEnchant) { … EnchantmentHelper.enchantItemFromProvider(weapon,
//!     level.registryAccess(), provider, level.getCurrentDifficultyAt(pos), this.random); }
//! ```
//! with the raid omen level deciding the odds: 2 → 0.1, 3 → 0.25, 4 → 0.5,
//! 5 → 0.75, anything else → 0.0.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::raids;
use beichen_server::level::LevelId;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::DataComponent;

const N: &str = "RaidBuff";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    srv.cmd("forceload add -48 -48 48 48");
    srv.cmd("fill -47 199 -47 47 199 47 minecraft:bedrock");
    srv.cmd("fill -47 200 -47 47 200 47 minecraft:stone");
    srv.cmd("fill -47 201 -47 47 220 47 minecraft:air");
    srv.cmd("difficulty hard");
    srv.cmd("setblock 0 200 0 minecraft:bell");
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:meeting", |_, _| true, BlockPos::new(0, 200, 0), 8);
    assert!(claimed.is_some(), "the bell POI is claimed");
    (srv, c)
}

/// `Vindicator.populateDefaultEquipmentSlots`'s `IRON_AXE`
/// (`Vindicator`) for a `/summon`ed (not raid-spawned) raider.
fn give_axe(srv: &mut TestServer, eid: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = mc_protocol::item::ItemStack {
            item: mc_data::item::Item::from_name("minecraft:iron_axe").expect("iron_axe"),
            count: 1,
            patch: Default::default(),
        };
    }
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, z: f64, nbt: &str) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    let out = srv.cmd(&format!("summon minecraft:{kind} {x} 201 {z} {nbt}"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    let want = format!("minecraft:{kind}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == want)
        .map(|e| e.eid)
        .expect("summoned mob")
}

/// The main-hand stack's `(enchantment name, level)` pairs, ascending by id.
fn main_hand_enchantments(srv: &TestServer, eid: i32) -> Vec<(String, i32)> {
    let e = srv.server.entity_of(eid).expect("mob");
    let EntData::Mob(mob) = &e.data else { return Vec::new() };
    let stack = &mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
    let Some(DataComponent::Enchantments(list)) = stack.patch.get_named("enchantments") else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|(id, lv)| {
            mc_data::synced::ALL
                .iter()
                .find(|r| r.name == "minecraft:enchantment")
                .and_then(|r| r.entries.get(*id as usize))
                .map(|n| (n.to_string(), *lv))
        })
        .collect()
}

/// `Raid.getEnchantOdds` (`Raid`): only omen levels 2..=5 give a
/// non-zero chance.
#[test]
fn the_enchant_odds_come_from_the_raid_omen_level() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let omen = mc_rules::effects::MobEffect::from_name("minecraft:raid_omen").expect("omen");
    let setup = |srv: &mut TestServer, level: i32| {
        for name in ["minecraft:raid_omen"] {
            if let Some(e) = mc_rules::effects::MobEffect::from_name(name) {
                beichen_server::gameplay::health::remove_effect(&mut srv.server, player, e.id);
            }
        }
        beichen_server::gameplay::health::apply_effect(
            &mut srv.server,
            player,
            mc_rules::effects::MobEffectInstance::with_details(omen, 600, level - 1, false, true, true),
        );
        srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
        raids::raid_omen_expired(&mut srv.server, player);
        beichen_server::gameplay::health::remove_effect(&mut srv.server, player, omen.id);
        srv.server
            .level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .expect("raids")
            .raids
            .keys()
            .copied()
            .next()
            .expect("raid")
    };
    // Expected odds table (`Raid.getEnchantOdds`).
    for (amplifier_level, expected) in [(1, 0.0f32), (2, 0.1), (3, 0.25), (4, 0.5), (5, 0.75)] {
        if srv
            .server
            .level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .is_some_and(|s| !s.raids.is_empty())
        {
            // Stop the previous raid so the omen path creates a fresh one.
            let ids: Vec<i32> = srv
                .server
                .level(LevelId::OVERWORLD)
                .raids
                .as_ref()
                .map(|s| s.raids.keys().copied().collect())
                .unwrap_or_default();
            for id in ids {
                raids::stop(&mut srv.server, LevelId::OVERWORLD, id);
            }
            srv.tick();
        }
        let raid_id = setup(&mut srv, amplifier_level);
        let odds = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
            .expect("raid")
            .enchant_odds();
        assert_eq!(
            odds, expected,
            "omen level {amplifier_level} → enchant odds {expected} (Raid)"
        );
    }
}

/// `Vindicator.applyRaidBuffs` (`Vindicator`) and
/// `Pillager.applyRaidBuffs` (`Pillager`), driven directly with
/// the raider's own stream pinned by [`beichen_server::gameplay::entities::pin_entity_streams`].
///
/// The roll is `this.random.nextFloat() <= raid.getEnchantOdds()`; on a hit
/// the main-hand weapon gets the wave's provider (vindicator: sharpness 1, or
/// 2 above `getNumGroups(NORMAL)`; pillager: quick_charge 1 above
/// `getNumGroups(EASY)`, 2 above NORMAL, and nothing at all on waves 1-3).
#[test]
fn raid_buffs_enchant_the_weapon_at_the_wave_provider() {
    let (mut srv, _c) = boot();
    let vindicator = summon(&mut srv, "vindicator", 4.5, 0.5, "{NoAI:1b}");
    let pillager = summon(&mut srv, "pillager", -4.5, 0.5, "{NoAI:1b}");
    srv.tick();
    // `/summon` does not run `finalizeSpawn`, so the equipment
    // `populateDefaultEquipmentSlots` would have placed
    // (`Vindicator`, `Pillager`) is set here;
    // `applyRaidBuffs` enriches whatever is in the main hand.
    for (eid, item) in [(vindicator, "minecraft:iron_axe"), (pillager, "minecraft:crossbow")] {
        if let Some(e) = srv.server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = mc_protocol::item::ItemStack {
                item: mc_data::item::Item::from_name(item).expect("item"),
                count: 1,
                patch: Default::default(),
            };
        }
    }
    let main_hand = |srv: &TestServer, eid: i32| {
        let e = srv.server.entity_of(eid).expect("mob");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND]
            .item
            .name()
            .to_string()
    };
    assert_eq!(main_hand(&srv, vindicator), "minecraft:iron_axe");
    assert_eq!(main_hand(&srv, pillager), "minecraft:crossbow");

    // Odds 1.0 makes the roll `nextFloat() <= 1.0` always true, so the write
    // is deterministic whatever the stream does; odds 0.0 makes it always
    // false (the only value `nextFloat() <= 0` can hit is 0.0 itself).
    // Wave 5 > getNumGroups(NORMAL) = 5? No: `>` is strict, so wave 6 is the
    // POST_WAVE_5 arm and wave 5 is not.
    const NORMAL: i32 = 5;

    // --- vindicator, wave <= NORMAL → RAID_VINDICATOR (sharpness 1)
    beichen_server::gameplay::raids::apply_raid_buffs(
        &mut srv.server,
        LevelId::OVERWORLD,
        vindicator,
        0,
        2,
        1.0,
    );
    assert_eq!(
        main_hand_enchantments(&srv, vindicator),
        vec![("minecraft:sharpness".to_string(), 1)],
        "wave 2 (<= getNumGroups(NORMAL)) → RAID_VINDICATOR sharpness 1 — Vindicator"
    );

    // --- vindicator, wave > NORMAL → RAID_VINDICATOR_POST_WAVE_5 (2)
    let vindicator2 = summon(&mut srv, "vindicator", 6.5, 0.5, "{NoAI:1b}");
    srv.tick();
    give_axe(&mut srv, vindicator2);
    beichen_server::gameplay::raids::apply_raid_buffs(
        &mut srv.server,
        LevelId::OVERWORLD,
        vindicator2,
        0,
        NORMAL + 1,
        1.0,
    );
    assert_eq!(
        main_hand_enchantments(&srv, vindicator2),
        vec![("minecraft:sharpness".to_string(), 2)],
        "wave 6 (> getNumGroups(NORMAL)) → RAID_VINDICATOR_POST_WAVE_5 sharpness 2 — Vindicator"
    );

    // --- odds 0.0 → no write at all (the roll misses)
    let vindicator3 = summon(&mut srv, "vindicator", 8.5, 0.5, "{NoAI:1b}");
    srv.tick();
    give_axe(&mut srv, vindicator3);
    beichen_server::gameplay::raids::apply_raid_buffs(
        &mut srv.server,
        LevelId::OVERWORLD,
        vindicator3,
        0,
        NORMAL + 1,
        0.0,
    );
    assert_eq!(
        main_hand_enchantments(&srv, vindicator3),
        Vec::new(),
        "getEnchantOdds() == 0 leaves the weapon plain — Vindicator"
    );

    // --- pillager, wave <= getNumGroups(EASY) = 3 → provider null, nothing
    beichen_server::gameplay::raids::apply_raid_buffs(
        &mut srv.server,
        LevelId::OVERWORLD,
        pillager,
        0,
        1,
        1.0,
    );
    assert_eq!(
        main_hand_enchantments(&srv, pillager),
        Vec::new(),
        "wave 1 has no pillager provider (Pillager)"
    );

    // --- pillager, wave 4 (> EASY, <= NORMAL) → POST_WAVE_3 (quick_charge 1)
    beichen_server::gameplay::raids::apply_raid_buffs(
        &mut srv.server,
        LevelId::OVERWORLD,
        pillager,
        0,
        4,
        1.0,
    );
    assert_eq!(
        main_hand_enchantments(&srv, pillager),
        vec![("minecraft:quick_charge".to_string(), 1)],
        "wave 4 (> getNumGroups(EASY)) → RAID_PILLAGER_POST_WAVE_3 quick_charge 1 — Pillager"
    );

    // --- pillager, wave > NORMAL → POST_WAVE_5 (quick_charge 2); `upgrade`
    //     raises the level on the same crossbow.
    beichen_server::gameplay::raids::apply_raid_buffs(
        &mut srv.server,
        LevelId::OVERWORLD,
        pillager,
        0,
        NORMAL + 1,
        1.0,
    );
    assert_eq!(
        main_hand_enchantments(&srv, pillager),
        vec![("minecraft:quick_charge".to_string(), 2)],
        "wave 6 → RAID_PILLAGER_POST_WAVE_5 quick_charge 2 — Pillager"
    );

    // --- a raider type with no override is untouched: evoker, ravager, witch
    for kind in ["evoker", "ravager", "witch"] {
        let eid = summon(&mut srv, kind, 10.5, 0.5, "{NoAI:1b}");
        srv.tick();
        beichen_server::gameplay::raids::apply_raid_buffs(
            &mut srv.server,
            LevelId::OVERWORLD,
            eid,
            0,
            NORMAL + 1,
            1.0,
        );
        assert_eq!(
            main_hand_enchantments(&srv, eid),
            Vec::new(),
            "{kind} has an empty applyRaidBuffs override"
        );
    }
}
