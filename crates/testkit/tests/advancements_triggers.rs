//! Criterion triggers on the live server: the game's own events (an item in the inventory, a
//! consumed food, a dimension change, a kill) award the vanilla criteria they match, and a recipe
//! unlock completes a recipe advancement once its item criterion is in.
//!
//! Vanilla: `InventoryChangeTrigger` (`ServerPlayer.containerListener`), `KilledTrigger`,
//! `ChangeDimensionTrigger`, `ConsumeItemTrigger`, `RecipeUnlockedTrigger` (`ServerRecipeBook`).

use beichen_server::gameplay::advancements::{self, tree};
use beichen_testkit::{FakeClient, TestServer};
use mc_advancements::TriggerKind;
use mc_data::math::BlockPos;
use mc_loot::{DamageSourceInfo, EntityInfo};
use mc_protocol::item::{DataComponentPatch, ItemStack};
use mc_protocol::Identifier;

const N: &str = "TrigA";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    let mut c = c;
    c.sync(&mut srv, 3);
    (srv, c)
}

fn done(srv: &TestServer, eid: i32, id: &str) -> bool {
    let t = tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(t, idx))
}

fn criterion_done(srv: &TestServer, eid: i32, id: &str, criterion: &str) -> bool {
    advancements::state_of(&srv.server, eid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done(criterion))
}

fn stack(item: &str) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(item).unwrap_or_else(|| panic!("{item} exists")),
        count: 1,
        patch: DataComponentPatch::default(),
    }
}

#[test]
fn obtaining_a_crafting_table_grants_story_root() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    assert!(!done(&srv, eid, "minecraft:story/root"));

    srv.give(N, "crafting_table", 1);
    srv.tick_n(2);
    assert!(done(&srv, eid, "minecraft:story/root"), "inventory_changed grants the root");

    // The tick flush tells the client about it.
    c.until(&mut srv, "root update", 200, |c| {
        c.all::<mc_protocol::packets::play_clientbound_ui::UpdateAdvancements>()
            .iter()
            .any(|u| u.added.iter().any(|a| a.holder.id.path == "story/root"))
    });
}

/// `recipes/brewing/golden_carrot` requires `[["has_the_recipe", "has_gold_nugget"]]`: one OR set
/// (`Advancement.Builder.recipeAdvancement`'s `Strategy.OR` → `AdvancementRequirements.anyOf`,
/// `AdvancementRequirements`). Either criterion completes it.
#[test]
fn held_ingredient_completes_an_any_of_recipe_advancement() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let golden = "minecraft:recipes/brewing/golden_carrot";

    srv.give(N, "gold_nugget", 1);
    srv.tick_n(2);
    assert!(criterion_done(&srv, eid, golden, "has_gold_nugget"));
    assert!(done(&srv, eid, golden), "one criterion of an OR set completes it");
    assert!(!criterion_done(&srv, eid, golden, "has_the_recipe"), "the recipe was not unlocked");
}

#[test]
fn recipe_unlock_completes_its_recipe_advancement() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let golden = "minecraft:recipes/brewing/golden_carrot";
    assert!(!done(&srv, eid, golden));

    // Unlocking the recipe raises `recipe_unlocked` and completes the advancement.
    advancements::award_recipes(&mut srv.server, eid, &["minecraft:golden_carrot".to_string()]);
    assert!(advancements::knows_recipe(&srv.server, eid, "minecraft:golden_carrot"));
    assert!(criterion_done(&srv, eid, golden, "has_the_recipe"));
    assert!(done(&srv, eid, golden));

    // A second unlock of a known recipe is not a new unlock: nothing changes.
    advancements::award_recipes(&mut srv.server, eid, &["minecraft:golden_carrot".to_string()]);
    assert!(done(&srv, eid, golden));
}

#[test]
fn consuming_food_completes_the_consumed_item_criterion() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    advancements::consumed(&mut srv.server, eid, &stack("minecraft:apple"));
    assert!(done(&srv, eid, "minecraft:husbandry/root"), "consume_item with no item filter");
}

#[test]
fn changed_dimension_matches_the_destination() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let overworld = Identifier::new("minecraft", "overworld");
    advancements::dimension_changed(&mut srv.server, eid, &overworld, &Identifier::new("minecraft", "the_nether"));
    assert!(!done(&srv, eid, "minecraft:end/root"), "to the nether is not the end");
    advancements::dimension_changed(&mut srv.server, eid, &overworld, &Identifier::new("minecraft", "the_end"));
    assert!(done(&srv, eid, "minecraft:end/root"));
}

#[test]
fn player_kill_matches_the_victim_predicate() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let damage = DamageSourceInfo {
        damage_type: Some("minecraft:player_attack"),
        direct_entity: None,
        source_entity: None,
        is_direct: true,
    };
    let cow = EntityInfo { type_name: Some("minecraft:cow"), is_living: true, ..Default::default() };
    advancements::killed(&mut srv.server, eid, TriggerKind::PlayerKilledEntity, &cow, &damage);
    assert!(!criterion_done(&srv, eid, "minecraft:adventure/kill_a_mob", "minecraft:zombified_piglin"));

    let piglin = EntityInfo { type_name: Some("minecraft:zombified_piglin"), is_living: true, ..Default::default() };
    advancements::killed(&mut srv.server, eid, TriggerKind::PlayerKilledEntity, &piglin, &damage);
    assert!(criterion_done(&srv, eid, "minecraft:adventure/kill_a_mob", "minecraft:zombified_piglin"));
}

/// Block-position triggers on the live server (`ItemUsedOnLocationTrigger`, shared by
/// `placed_block` and `item_used_on_block`). `placed_block` (`BlockItem`): a nether wart
/// placed on soul sand completes `plant_seed`'s `nether_wart` criterion, a `block_state_property`
/// over the placed block. `item_used_on_block` (`HoneycombItem` through
/// `ServerPlayerGameMode/398`): honeycomb on a copper block completes `wax_on`, a
/// `location_check` on the clicked block with a `match_tool` on the honeycomb.
#[test]
fn placing_a_wart_and_waxing_copper_complete_their_location_criteria() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.cmd("setblock 4 200 0 minecraft:soul_sand");
    srv.cmd("setblock 6 200 0 minecraft:copper_block");
    srv.give(N, "nether_wart", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "nether_wart");
    assert!(!criterion_done(&srv, eid, "minecraft:husbandry/plant_seed", "nether_wart"));
    c.place(&mut srv, mc_data::math::BlockPos::new(4, 200, 0), 1);
    srv.tick_n(2);
    let wart = mc_data::math::BlockPos::new(4, 201, 0);
    assert_eq!(srv.server.overworld().world.block_state(wart).block().name(), "minecraft:nether_wart", "the wart is placed");
    assert!(criterion_done(&srv, eid, "minecraft:husbandry/plant_seed", "nether_wart"), "placed_block completes the criterion");

    srv.give(N, "honeycomb", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "honeycomb");
    assert!(!criterion_done(&srv, eid, "minecraft:husbandry/wax_on", "wax_on"));
    let copper = mc_data::math::BlockPos::new(6, 200, 0);
    c.place(&mut srv, copper, 1);
    srv.tick_n(2);
    assert_eq!(srv.server.overworld().world.block_state(copper).block().name(), "minecraft:waxed_copper_block", "the copper is waxed");
    assert!(criterion_done(&srv, eid, "minecraft:husbandry/wax_on", "wax_on"), "item_used_on_block completes the criterion");
}

fn find_mob(srv: &TestServer, kind: &str) -> Option<i32> {
    srv.server.overworld().entities.iter().find(|e| !e.removed && e.kind.type_name() == kind).map(|e| e.eid)
}

/// `filled_bucket` (`Bucketable`): a water bucket on a tadpole takes it, and the
/// `tadpole_in_a_bucket` criterion (`items: tadpole_bucket`) completes.
#[test]
fn bucketing_a_tadpole_completes_tadpole_in_a_bucket() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:tadpole 2.5 201 2.5 {Age:500,AgeLocked:1b}");
    assert!(out.contains("Summoned"), "summon: {out}");
    let tadpole = find_mob(&srv, "minecraft:tadpole").expect("the tadpole is live");
    assert!(!done(&srv, eid, "minecraft:husbandry/tadpole_in_a_bucket"));
    srv.give(N, "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    c.interact_entity(&mut srv, tadpole, 0);
    srv.tick_n(2);
    assert!(find_mob(&srv, "minecraft:tadpole").is_none(), "the tadpole is bucketed away");
    let held = srv.player(N).inventory.main_hand().0.as_ref().map(|s| s.item.name());
    assert_eq!(held, Some("minecraft:tadpole_bucket"), "the bucket taken");
    assert!(done(&srv, eid, "minecraft:husbandry/tadpole_in_a_bucket"), "filled_bucket completes the advancement");
}

/// `wolf.tame` → `TAME_ANIMAL.trigger` (`TamableAnimal`): a tamed wolf completes
/// `husbandry/tame_an_animal` (no conditions).
#[test]
fn taming_a_wolf_and_buying_a_trade_complete_their_criteria() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:wolf 2.5 201 2.5 {Tame:0b}");
    assert!(out.contains("Summoned"), "summon: {out}");
    let wolf = find_mob(&srv, "minecraft:wolf").expect("the wolf is live");
    assert!(!done(&srv, eid, "minecraft:husbandry/tame_an_animal"), "fresh player");
    // Each failed roll consumes one bone (`Wolf.mobInteract`), so the stack must cover the
    // 64-attempt loop below; 16 bones left a ~0.15% chance of running dry before the roll hit.
    srv.give(N, "bone", 64);
    c.hold(&mut srv, "bone");
    // The tame roll is `random.nextInt(3) == 0` (`Wolf`); stop at the first success.
    for _ in 0..64 {
        if wolf_tamed(&srv, wolf) {
            break;
        }
        c.interact_entity(&mut srv, wolf, 0);
        srv.tick_n(1);
    }
    assert!(wolf_tamed(&srv, wolf), "the wolf tamed");
    assert!(done(&srv, eid, "minecraft:husbandry/tame_an_animal"), "tame_animal completes the advancement");
}

fn wolf_tamed(srv: &TestServer, eid: i32) -> bool {
    let Some(e) = srv.server.entity_of(eid) else { return false };
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return false };
    matches!(mob.variant, beichen_player::entity::living::MobVariant::Wolf { tame: true, .. })
}

/// `AbstractVillager.notifyTrade` → `TRADE.trigger` (`AbstractVillager`): taking a
/// librarian's offer completes `adventure/trade` (no conditions).
#[test]
fn taking_a_villager_trade_completes_the_trade_advancement() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    srv.give(N, "paper", 40);
    let out = srv.cmd(&format!("summon minecraft:villager 0 201 2 {OFFER_NBT}"));
    assert!(out.contains("Summoned"), "summon: {out}");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert!(!done(&srv, eid, "minecraft:adventure/trade"), "fresh player");
    // The trade screen needs the `adventure/root` tab open in this tests' brand-new player.
    assert!(srv.cmd(&format!("advancement grant {N} only minecraft:adventure/root")).contains("Granted"));
    let vid = find_mob(&srv, "minecraft:villager").expect("the villager is live");
    c.interact_entity(&mut srv, vid, 0);
    c.select_trade(&mut srv, 0);
    c.click_open(&mut srv, 2);
    srv.tick_n(2);
    assert!(done(&srv, eid, "minecraft:adventure/trade"), "villager_trade completes the advancement");
    let uses = srv
        .server
        .entity_of(vid)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => match &mob.variant {
                beichen_player::entity::living::MobVariant::Villager { offers, .. } => offers.get(0).map(|o| o.uses),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(-1);
    assert_eq!(uses, 1, "offer.increaseUses ran");
}

/// One librarian trade: 24 paper → 1 emerald (`villager_trade` test, `adventure/trade.json`).
/// Level 2 so `ResetProfession` (`ResetProfession`, which fires at
/// `level() <= 1` with zero XP and no job site) does not strip the summoned
/// profession before the trade.
const OFFER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);

/// `EnderEyeItem.use` → `USED_ENDER_EYE.trigger` (`EnderEyeItem`) and
/// `CrossbowItem.fireProjectiles` → `SHOT_CROSSBOW.trigger` (`CrossbowItem`): the
/// `adventure/eye_spy` (`item: ender_eye`) and `adventure/ol_betsy` (`item: crossbow`) criteria.
#[test]
fn throwing_an_eye_and_shooting_a_crossbow_complete_their_criteria() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    // Granting the tab root opens (and listens for) every criterion under `adventure/`.
    let out = srv.cmd(&format!("advancement grant {N} only minecraft:adventure/root"));
    assert!(out.starts_with("Granted the advancement"), "root: {out}");
    srv.give(N, "ender_eye", 1);
    srv.give(N, "crossbow", 1);
    srv.give(N, "arrow", 16);
    c.hold(&mut srv, "ender_eye");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    // This snapshot carries no `used_ender_eye` criterion (no `adventure/eye_spy` file), so the
    // call is exercised on the no-listener fast path: no criterion of the kind listens.
    assert!(
        advancements::state_of(&srv.server, eid)
            .is_none_or(|s| s.listener_count(TriggerKind::UsedEnderEye) == 0),
        "no used_ender_eye criterion is open"
    );

    c.hold(&mut srv, "crossbow");
    c.sync(&mut srv, 2);
    let before = c.inv_count("crossbow");
    assert!(before >= 1, "crossbow held");
    c.use_item(&mut srv, 0);
    srv.tick_n(30);
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(done(&srv, eid, "minecraft:adventure/ol_betsy"), "shot_crossbow completes ol_betsy");
}

/// Menu wire index of a flat inventory slot in the smithing menu (4 locals, then flat 9..44).
fn smithing_menu_idx(flat: i16) -> i16 {
    flat - 5
}

/// `recipe_crafted` through a real smithing take (`SmithingMenu.onTake` → `awardUsedRecipes`,
/// `SmithingMenu`; the criterion `RecipeCraftedTrigger.TriggerInstance.matches` on the
/// recipe id) and `enter_block` through the player's inside-block scan (`ServerPlayer.onInsideBlock`,
/// `ServerPlayer`): the `recipes/transportation/oak_boat` criterion `in_water`
/// (`blocks: minecraft:water`).
#[test]
fn smithing_a_trim_and_entering_water_complete_their_criteria() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    let trim = "minecraft:adventure/trim_with_any_armor_pattern";
    let crit = "armor_trimmed_minecraft:coast_armor_trim_smithing_template_smithing_trim";
    assert!(!criterion_done(&srv, eid, trim, crit), "fresh player");
    srv.cmd("setblock 1 201 0 minecraft:smithing_table");
    srv.give(N, "coast_armor_trim_smithing_template", 1);
    srv.give(N, "iron_chestplate", 1);
    srv.give(N, "iron_ingot", 1);
    c.sync(&mut srv, 4);
    c.place(&mut srv, mc_data::math::BlockPos::new(1, 201, 0), 1);
    // SmithingMenu: template 0, base 1, addition 2, result 3, then the 36 player slots.
    c.until(&mut srv, "smithing menu", 3000, |c| c.open_id != 0 && c.open_items.len() == 40);
    for (item, slot) in [("coast_armor_trim_smithing_template", 0i16), ("iron_chestplate", 1), ("iron_ingot", 2)] {
        let flat = c.wait_inv_slot(&mut srv, item);
        c.click_open(&mut srv, smithing_menu_idx(flat));
        c.click_open(&mut srv, slot);
        let want = format!("minecraft:{item}");
        c.until(&mut srv, "smithing input", 3000, |c| c.open_slot_name(slot as usize) == Some(want.as_str()));
    }
    assert_eq!(c.open_slot_name(3), Some("minecraft:iron_chestplate"), "trim result");
    assert!(!criterion_done(&srv, eid, trim, crit), "not taken yet");
    c.click_open(&mut srv, 3);
    srv.tick_n(2);
    assert!(criterion_done(&srv, eid, trim, crit), "recipe_crafted completes the trim criterion");
    c.close_menu(&mut srv);

    // `ServerPlayer.onInsideBlock` → ENTER_BLOCK: water at the player's feet and head cells.
    srv.cmd("setblock 0 201 0 minecraft:water");
    srv.cmd("setblock 0 202 0 minecraft:water");
    srv.tick_n(3);
    assert!(
        criterion_done(&srv, eid, "minecraft:recipes/transportation/oak_boat", "in_water"),
        "enter_block matches the water state"
    );
}

fn love_cause(srv: &TestServer, eid: i32) -> Option<uuid::Uuid> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => mob.love_cause,
        _ => None,
    }
}

/// `bred_animals` (`Animal.finalizeSpawnChildFromBreeding` `Animal`) and
/// `effects_changed` (`ServerPlayer.onEffectAdded` `ServerPlayer`): two fed cows
/// breed and complete `husbandry/breed_an_animal`; a full potion-effect set completes
/// `nether/all_potions`' `all_effects` map.
#[test]
fn breeding_cows_and_gaining_effects_complete_their_criteria() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:cow 1.5 201 1.5 {}");
    srv.cmd("summon minecraft:cow 2.5 201 1.5 {}");
    srv.tick_n(2);
    let cows: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .collect();
    assert_eq!(cows.len(), 2, "two cows summoned");
    assert!(!done(&srv, eid, "minecraft:husbandry/breed_an_animal"), "fresh player");
    srv.give(N, "wheat", 8);
    c.hold(&mut srv, "wheat");
    for &cow in &cows {
        c.interact_entity(&mut srv, cow, 0);
        // Interacts are applied at dispatch, and the socket delivers them on wall time: a fixed tick
        // after the send may run before the server has read the packet. The barrier proves it was read.
        c.barrier(&mut srv);
    }
    let me = srv.player(N).identity.uuid;
    assert_eq!(love_cause(&srv, cows[0]), Some(me), "the feeding player is the love cause");
    assert_eq!(love_cause(&srv, cows[1]), Some(me), "the feeding player is the love cause");
    let mut bred = false;
    for _ in 0..40 {
        srv.tick_n(5);
        if done(&srv, eid, "minecraft:husbandry/breed_an_animal") {
            bred = true;
            break;
        }
    }
    assert!(bred, "bred_animals completes breed_an_animal");

    // `nether/all_potions` `all_effects`: the whole effect map must be active at once.
    let potion_effects = [
        "fire_resistance", "infested", "invisibility", "jump_boost", "night_vision", "oozing", "poison",
        "regeneration", "resistance", "slow_falling", "slowness", "speed", "strength", "water_breathing",
        "weakness", "weaving", "wind_charged",
    ];
    for effect in potion_effects {
        let out = srv.cmd(&format!("effect give {N} minecraft:{effect} 60 0 true"));
        // `commands.effect.give.success.single` = "Applied effect %s to %s", the effect by its
        // `MobEffect.getDisplayName()` (`effect.minecraft.<id>` in the 26.3 en_us.json).
        let display = en_us(&format!("effect.minecraft.{effect}"));
        assert_eq!(out, format!("Applied effect {display} to {N}"), "effect {effect}");
    }
    srv.tick_n(2);
    assert!(
        criterion_done(&srv, eid, "minecraft:nether/all_potions", "all_effects"),
        "effects_changed matches the full effect map"
    );
}

// ---------------------------------------------------------------------------
// Totem death protection (`LivingEntity.checkTotemDeathProtection`)
// ---------------------------------------------------------------------------

/// `LivingEntity.checkTotemDeathProtection` (`LivingEntity`): fatal damage with a
/// totem in the off hand sets health to 1, applies the totem's three effects, consumes the totem,
/// broadcasts entity event 35 and completes `adventure/totem_of_undying`'s `used_totem`.
#[test]
fn a_totem_in_the_offhand_prevents_the_death() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    assert!(!done(&srv, eid, "minecraft:adventure/totem_of_undying"), "fresh player");
    srv.give(N, "totem_of_undying", 1);
    // The swap click reads the client mirror slot, which can lag the give by a tick under load;
    // retry against the server-side offhand until the totem lands (SWAP button 40 = offhand).
    let mut placed = false;
    for _ in 0..40 {
        let flat = c.wait_inv_slot(&mut srv, "totem_of_undying");
        c.swap_click(&mut srv, flat, 40);
        if srv.player(N).inventory.slots[45].0.as_ref().map(|s| s.item.name())
            == Some("minecraft:totem_of_undying")
        {
            placed = true;
            break;
        }
        srv.tick_n(1);
    }
    assert!(
        placed,
        "the totem sits in the off hand (`InteractionHand.values()` reaches it), inventory {:?}",
        srv.player(N).inventory.slots
    );
    let events = c.entity_events.len();
    let out = srv.cmd(&format!("damage {N} 100 minecraft:generic"));
    assert!(out.contains("Applied"), "damage: {out}");
    // Immediately after the hit (before any tick runs the totem's regeneration II, whose first
    // `50 >> amplifier` interval tick lands on the applied duration).
    assert_eq!(srv.health(N), 1.0, "the totem sets health to 1");
    assert_eq!(srv.count_item(N, "totem_of_undying"), 0, "the totem is consumed");
    {
        use beichen_server::gameplay::health::effect_id;
        let p = srv.player(N);
        let effect = |name: &str| p.effects.get(&effect_id(name)).cloned();
        let regen = effect("minecraft:regeneration").expect("regeneration applied");
        assert_eq!((regen.amplifier, regen.duration), (1, 900), "regeneration II, 900 ticks");
        let absorb = effect("minecraft:absorption").expect("absorption applied");
        assert_eq!((absorb.amplifier, absorb.duration), (1, 100), "absorption II, 100 ticks");
        let fire = effect("minecraft:fire_resistance").expect("fire resistance applied");
        assert_eq!((fire.amplifier, fire.duration), (0, 800), "fire resistance, 800 ticks");
        assert_eq!(p.absorption, 8.0, "absorption onEffectStarted: 4.0 * (amplifier + 1)");
    }
    c.sync(&mut srv, 2);
    assert!(
        c.entity_events[events..].iter().any(|&(e, id)| e == eid && id == 35),
        "entity event 35 (totem animation), saw {:?}",
        &c.entity_events[events..]
    );
    assert!(
        criterion_done(&srv, eid, "minecraft:adventure/totem_of_undying", "used_totem"),
        "used_totem fires with the consumed totem"
    );
    assert!(done(&srv, eid, "minecraft:adventure/totem_of_undying"), "the goal completes");
}

/// `checkTotemDeathProtection` is a `LivingEntity` method (`LivingEntity`), not a
/// `Player` one: a mob holding a totem survives lethal damage the same way (health 1, the three
/// death effects, the totem consumed, entity event 35). `USED_TOTEM` stays `ServerPlayer`-gated
/// so the mob fires no criterion.
#[test]
fn a_mob_holding_a_totem_survives_fatal_damage() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:vindicator 2.5 201 2.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon: {out}");
    srv.tick_n(2);
    let vid = find_mob(&srv, "minecraft:vindicator").expect("the vindicator is live");
    // Vanilla loads equipment through `HandItems`; the port's summon NBT does not carry it, so
    // the main hand is written directly (`LivingEntity.getMainHandItem`).
    {
        let e = srv.server.entity_of_mut(vid).expect("mob");
        let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = stack("minecraft:totem_of_undying");
    }
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    let events = c.entity_events.len();
    let out = srv.cmd("damage @e[type=minecraft:vindicator,limit=1] 100 minecraft:generic");
    assert!(out.contains("Applied"), "damage: {out}");
    // Right after the hit: the totem has run, the first regeneration tick has not (`50 >> 1`).
    assert_eq!(
        srv.server.entity_of(vid).map(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => m.living.health,
            _ => f32::NAN,
        }),
        Some(1.0),
        "the totem sets the mob's health to 1"
    );
    let effects_before = {
        let e = srv.server.entity_of(vid).expect("the vindicator survives the hit");
        let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        mob.living.effects.clone()
    };
    assert_eq!(
        effects_before
            .get(&beichen_server::gameplay::health::effect_id("minecraft:regeneration"))
            .map(|r| (r.amplifier, r.duration)),
        Some((1, 900)),
        "the totem's death effects reach the mob"
    );
    // The entity event goes out in the tick of the damage; `sync` only pumps once per tick, and the socket
    // delivers on wall time, so a fixed tick count can end before the packet is in the journal. The barrier's
    // second pong follows every packet the server sent during that tick.
    c.barrier(&mut srv);
    let e = srv.server.entity_of(vid).expect("the vindicator survives the hit");
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    assert!(!mob.living.dead, "the totem cancels the death");
    assert!(
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty(),
        "the totem is consumed from the main hand"
    );
    assert!(
        c.entity_events[events..].iter().any(|&(e, id)| e == vid && id == 35),
        "entity event 35 reaches the trackers, saw {:?}",
        &c.entity_events[events..]
    );
}

// ---------------------------------------------------------------------------
// `enchanted_item`, `brewed_potion`, `player_hurt_entity` (mob victims), `slept_in_bed`
// ---------------------------------------------------------------------------

/// Menu wire index of a flat inventory slot in a menu with `locals` local slots
/// (`addStandardInventorySlots`: flat 9..44 follow the locals).
fn player_slot_idx(flat: i16, locals: i16) -> i16 {
    flat - 9 + locals
}

/// `EnchantmentMenu.clickMenuButton` → `ENCHANTED_ITEM` (`EnchantmentMenu`): the button
/// click enchants the item in slot 0 and completes `story/enchant_item`.
#[test]
fn enchanting_an_item_completes_enchanted_item() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 1 201 0 minecraft:enchanting_table");
    let out = srv.cmd(&format!("xp add {N} 40 levels"));
    assert!(out.contains("levels"), "xp: {out}");
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "lapis_lazuli", 8);
    c.sync(&mut srv, 4);
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    // EnchantmentMenu: item 0, lapis 1, then the 36 player slots.
    c.until(&mut srv, "enchant menu", 3000, |c| c.open_id != 0 && c.open_items.len() == 38);
    let sword = player_slot_idx(c.wait_inv_slot(&mut srv, "diamond_sword"), 2);
    c.click_open(&mut srv, sword);
    c.click_open(&mut srv, 0);
    let lapis = player_slot_idx(c.wait_inv_slot(&mut srv, "lapis_lazuli"), 2);
    c.click_open(&mut srv, lapis);
    c.click_open(&mut srv, 1);
    c.until(&mut srv, "enchant inputs", 3000, |c| {
        c.open_slot_name(0) == Some("minecraft:diamond_sword")
            && c.open_slot_name(1) == Some("minecraft:lapis_lazuli")
    });
    assert!(!criterion_done(&srv, eid, "minecraft:story/enchant_item", "enchanted_item"), "fresh player");
    let cost = c.open_data[0];
    assert!(cost > 0, "the table offers the first enchantment (cost {cost})");
    let xp_before = srv.player(N).xp_level;
    c.send(
        mc_protocol::packets::play_serverbound::ContainerButtonClick::ID,
        &mc_protocol::packets::play_serverbound::ContainerButtonClick { container_id: c.open_id, button_id: 0 },
    );
    let mut took = false;
    for _ in 0..40 {
        srv.tick_n(1);
        c.sync(&mut srv, 1);
        if criterion_done(&srv, eid, "minecraft:story/enchant_item", "enchanted_item") {
            took = true;
            break;
        }
    }
    assert!(took, "ENCHANTED_ITEM fires on the accepted click");
    assert!(done(&srv, eid, "minecraft:story/enchant_item"), "story/enchant_item completes");
    // The break above keys off the server-side criterion; the button's slot
    // updates (lapis-1, the enchanted sword) ride the same tick's container
    // diff, so barrier before reading the client view (socket-delivery race,
    // 1 of 30 stress runs).
    c.barrier(&mut srv);
    assert_eq!(srv.player(N).xp_level, xp_before - 1, "button 0 costs one level");
    assert_eq!(
        c.open_items[1].0.as_ref().map(|s| s.count),
        Some(7),
        "button 0 consumes one lapis (the rest stays in the menu slot)"
    );
    // The enchanted sword carries an `enchantments` component (the applied list).
    let enchanted = c.open_items[0].clone();
    let has_enchant = matches!(
        enchanted.0.as_ref().map(|s| s.patch.get_named("enchantments")),
        Some(Some(mc_protocol::item::DataComponent::Enchantments(list))) if !list.is_empty()
    );
    assert!(has_enchant, "the sword is enchanted");
}

/// `BrewingStandMenu.PotionSlot.onTake` → `BREWED_POTION` (`BrewingStandMenu`):
/// taking a potion out of a brewing stand completes `nether/brew_potion`.
#[test]
fn taking_a_potion_out_of_a_brewing_stand_completes_brew_potion() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 1 201 0 minecraft:brewing_stand");
    let out = srv.cmd(&format!(
        "give {N} minecraft:potion[potion_contents={{potion:\"minecraft:swiftness\"}}] 1"
    ));
    assert!(out.contains("Gave") || out.contains("potion"), "give: {out}");
    c.sync(&mut srv, 4);
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    // BrewingStandMenu: bottles 0-2, ingredient 3, fuel 4, then the 36 player slots.
    c.until(&mut srv, "brewing menu", 3000, |c| c.open_id != 0 && c.open_items.len() == 41);
    assert_eq!(srv.count_item(N, "potion"), 1, "the potion is in the inventory");
    assert!(!criterion_done(&srv, eid, "minecraft:nether/brew_potion", "potion"), "fresh player");
    c.until(&mut srv, "potion in the mirror", 400, |c| c.inv_slot("potion").is_some());
    let flat = c.inv_slot("potion").expect("mirror slot") as i16;
    c.click_open(&mut srv, player_slot_idx(flat, 5));
    c.click_open(&mut srv, 0);
    c.until(&mut srv, "potion in the bottle slot", 3000, |c| {
        c.open_slot_name(0) == Some("minecraft:potion")
    });
    // Taking it back out is the `PotionSlot.onTake` that raises `BREWED_POTION`.
    c.click_open(&mut srv, 0);
    let mut took = false;
    for _ in 0..20 {
        srv.tick_n(1);
        c.sync(&mut srv, 1);
        if criterion_done(&srv, eid, "minecraft:nether/brew_potion", "potion") {
            took = true;
            break;
        }
    }
    assert!(took, "the take fires the trigger");
    assert!(done(&srv, eid, "minecraft:nether/brew_potion"), "nether/brew_potion completes");
}

/// `LivingEntity.hurtServer`'s `PLAYER_HURT_ENTITY` (`LivingEntity`) with a MOB
/// victim: an arrow hit completes `adventure/shoot_arrow`, whose `damage.type.direct_entity`
/// predicate reads the arrow and its `is_projectile` tag.
#[test]
fn shooting_a_mob_completes_player_hurt_entity() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule natural_health_regeneration false");
    let out = srv.cmd("summon minecraft:creeper 0.5 201 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon: {out}");
    srv.tick_n(2);
    let victim = find_mob(&srv, "minecraft:creeper").expect("the creeper is live");
    assert!(!done(&srv, eid, "minecraft:adventure/shoot_arrow"), "fresh player");
    srv.give(N, "bow", 1);
    srv.give(N, "arrow", 8);
    c.hold(&mut srv, "bow");
    c.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 201.6, z: 3.5 });
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(25);
    c.release_use(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(40);
    c.sync(&mut srv, 2);
    // A full draw is a crit: `ceil(|v| * 2)` (6 at power 1) plus `nextInt(damage/2 + 2)`
    // (AbstractArrow) is 6..10 damage. A 10 HP cow dies to the top of that range;
    // a creeper's 20 HP absorbs the whole band, so the victim is guaranteed to survive.
    assert!(srv.server.entity_of(victim).is_some(), "the creeper survives one arrow");
    assert!(
        criterion_done(&srv, eid, "minecraft:adventure/shoot_arrow", "shot_arrow"),
        "PLAYER_HURT_ENTITY fires for the mob victim"
    );
    assert!(done(&srv, eid, "minecraft:adventure/shoot_arrow"), "adventure/shoot_arrow completes");
}

/// `CriteriaTriggers.SLEPT_IN_BED.trigger(this)` (`ServerPlayer`): entering a bed
/// completes `adventure/sleep_in_bed` (a `PlayerTrigger`, no conditions).
#[test]
fn sleeping_in_a_bed_completes_slept_in_bed() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("setblock 3 201 0 minecraft:red_bed[part=foot,facing=east]");
    srv.cmd("setblock 4 201 0 minecraft:red_bed[part=head,facing=east]");
    srv.cmd("time set 13000");
    srv.tick_n(2);
    assert!(!done(&srv, eid, "minecraft:adventure/sleep_in_bed"), "fresh player");
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    srv.tick_n(2);
    assert_eq!(srv.player(N).sleeping_pos, Some(BlockPos::new(4, 201, 0)), "the player sleeps in the head half");
    assert!(
        criterion_done(&srv, eid, "minecraft:adventure/sleep_in_bed", "slept_in_bed"),
        "SLEPT_IN_BED fires when the player enters the bed"
    );
    assert!(done(&srv, eid, "minecraft:adventure/sleep_in_bed"), "adventure/sleep_in_bed completes");
}

/// The 26.3 English translation of `key` (via locally extracted `mc_data::lang::en_us`),
/// so an exact reply can be pinned against the release's lang table without a `vanilla-reference` tree.
fn en_us(key: &str) -> String {
    mc_data::lang::en_us(key)
        .unwrap_or_else(|| panic!("no en_us entry for {key}"))
        .to_string()
}

/// `wipe_inventory` leaves every slot empty and marks it dirty. The snapshot reports a change only
/// for a slot whose content changed: vanilla fires `inventory_changed` from `slotChanged`, which
/// `triggerSlotListeners` calls only when the menu's last-known stack differs
/// (`AbstractContainerMenu`, `ServerPlayer`).
#[test]
fn clearing_slots_that_are_already_empty_reports_no_change() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    srv.give(N, "dirt", 1);
    srv.tick_n(2);

    wipe(&mut srv, eid);
    assert!(advancements::inventory_snapshot(&srv.server, eid).is_some(), "the slot that held the dirt changed");
    srv.tick_n(2);

    // The client now holds the empty slots too: clearing them again changes nothing.
    wipe(&mut srv, eid);
    assert!(advancements::inventory_snapshot(&srv.server, eid).is_none(), "no slot changed");
}

/// The server-side effect of `wipe_inventory`: every slot empty, every slot dirty.
fn wipe(srv: &mut TestServer, eid: i32) {
    let player = srv.server.players.players.get_mut(&eid).expect("the player is online");
    for slot in player.inventory.slots.iter_mut() {
        slot.0 = None;
    }
    player.inventory.dirty.extend(0..46);
}
