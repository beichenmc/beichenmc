//! `CombatTracker` (`CombatTracker`) + `FallLocation` (`FallLocation`), over the `CombatEntry`
//! records each hit appends: the death-message families, `getMostSignificantFall`, the combat timers, the packet
//! edges and the `tickCount % 20` recheck cadence.
//! - `getDeathMessage` switches on `DamageType.deathMessageType`: `fall_variants` → `getFallMessage`
//!   (`death.fell.assist[.item]`, `.finish[.item]`, `.killer`, `death.fell.accident.<location>`), the
//!   intentional-game-design pair with its bug link, else `DamageSource.getLocalizedDeathMessage`
//!   (`death.attack.<msg>[.player|.item]`).
//! - `recheckStatus` + `getCombatDuration`: the 300/100-tick windows; the enter/end packets come from
//!   `LivingEntity.onEnter/LeaveCombat`; `LivingEntity.tick` rechecks only when `tickCount % 20 == 0`.
//! - `FallLocation.blockToFallLocation`: ladder/trapdoor, vine, the two nether vine pairs, scaffolding, the
//!   climbable catch-all.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::{Text, TextArg, TextContent};
use mc_rules::combat_tracker::{
    CombatEntryOwned, CombatTracker, EntityName, FallLocation, ItemName, RESET_COMBAT_STATUS_TIME,
    RESET_DAMAGE_STATUS_TIME,
};
use mc_rules::damage::DeathMessageType;
use uuid::Uuid;

/// `mk_simple_source`-shaped source for a damage type (the test only needs the type: attribution comes from the
/// entry arguments).
fn mk_source(name: &str) -> mc_rules::damage::DamageSource<'static> {
    mc_rules::damage::DamageSource {
        ty: mc_rules::damage::damage_type(name).expect(name),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: None,
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: false,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    }
}

const N: &str = "TrackerBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// A player as a death-message argument (`Player.getDisplayName`).
fn player(name: &str) -> EntityName {
    EntityName {
        type_id: "minecraft:player".to_string(),
        uuid: Uuid::from_u128(1),
        name: Text::literal(name),
        player_name: Some(name.to_string()),
    }
}

/// An unnamed zombie as a death-message argument: its name is its type's translation (`Entity.getName`).
fn zombie() -> EntityName {
    EntityName {
        type_id: "minecraft:zombie".to_string(),
        uuid: Uuid::from_u128(2),
        name: Text::translatable("entity.minecraft.zombie"),
        player_name: None,
    }
}

/// A custom-named iron sword in hand: `ItemStack.getDisplayName` source.
fn named_sword(custom: &str) -> ItemName {
    ItemName {
        item_id: "minecraft:iron_sword".to_string(),
        custom_name: Text::literal(custom),
        rarity_color: "white",
    }
}

/// A hit: `source` is `causing`/`direct`, `item` the causing living entity's custom-named item.
fn entry(
    type_name: &'static str,
    damage: f32,
    fall_location: Option<FallLocation>,
    fall_distance: f32,
    causing: Option<EntityName>,
    direct: Option<EntityName>,
    item: Option<ItemName>,
) -> CombatEntryOwned {
    let living = causing.is_some();
    CombatEntryOwned::record(
        &mk_source(type_name),
        damage,
        fall_location,
        fall_distance,
        causing,
        direct,
        item,
        living,
    )
}

/// The death message's translation key and its component arguments.
fn key_and_args(text: &Text) -> (String, Vec<Text>) {
    match &text.content {
        TextContent::Translatable { key, args, .. } => (
            key.clone(),
            args.iter()
                .map(|a| match a {
                    TextArg::Component(c) => (**c).clone(),
                    TextArg::Primitive(_) => panic!("death messages carry component arguments"),
                })
                .collect(),
        ),
        other => panic!("death message is not translatable: {other:?}"),
    }
}

/// The plain argument texts, victim first.
fn plain_args(text: &Text) -> Vec<String> {
    key_and_args(text).1.iter().map(Text::to_plain).collect()
}

fn key_of(text: &Text) -> String {
    key_and_args(text).0
}

#[test]
fn the_damage_type_data_carries_the_death_message_types() {
    use mc_rules::damage::damage_type;
    assert_eq!(damage_type("minecraft:fall").unwrap().death_message_type, DeathMessageType::FallVariants);
    assert_eq!(damage_type("minecraft:ender_pearl").unwrap().death_message_type, DeathMessageType::FallVariants);
    assert_eq!(
        damage_type("minecraft:bad_respawn_point").unwrap().death_message_type,
        DeathMessageType::IntentionalGameDesign
    );
    assert_eq!(damage_type("minecraft:player_attack").unwrap().death_message_type, DeathMessageType::Default);
}

#[test]
fn the_fall_locations_map_like_vanilla() {
    assert_eq!(FallLocation::of_climbable("minecraft:ladder", false), FallLocation::Ladder);
    assert_eq!(FallLocation::of_climbable("minecraft:oak_trapdoor", true), FallLocation::Ladder);
    assert_eq!(FallLocation::of_climbable("minecraft:vine", false), FallLocation::Vines);
    assert_eq!(FallLocation::of_climbable("minecraft:weeping_vines_plant", false), FallLocation::WeepingVines);
    assert_eq!(FallLocation::of_climbable("minecraft:twisting_vines", false), FallLocation::TwistingVines);
    assert_eq!(FallLocation::of_climbable("minecraft:scaffolding", false), FallLocation::Scaffolding);
    assert_eq!(FallLocation::of_climbable("minecraft:oak_fence", false), FallLocation::OtherClimbable);
    assert_eq!(FallLocation::Water.language_key(), "death.fell.accident.water");
    assert_eq!(FallLocation::Ladder.language_key(), "death.fell.accident.ladder");
    assert_eq!(FallLocation::Generic.language_key(), "death.fell.accident.generic");
}

#[test]
fn the_death_message_families_match_the_vanilla_keys() {
    // A mob kill: `death.attack.<msg>` with the victim then the attacker's display name.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 3.0, None, 0.0, Some(zombie()), None, None));
    let msg = t.death_message(&player("Steve"), None);
    assert_eq!(key_of(&msg), "death.attack.mob");
    assert_eq!(plain_args(&msg), ["Steve", "Zombie"]);

    // A player kill: the plain key; `.player` is the kill-credit arm only (DamageSource).
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:player_attack", 3.0, None, 0.0, Some(player("Alex")), None, None));
    assert_eq!(key_of(&t.death_message(&player("Steve"), None)), "death.attack.player");

    // A significant fall with no knock-off: `death.fell.accident.generic`.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:fall", 9.0, None, 12.0, None, None, None));
    assert_eq!(key_of(&t.death_message(&player("Steve"), None)), "death.fell.accident.generic");
    for (loc, key) in [
        (FallLocation::Vines, "death.fell.accident.vines"),
        (FallLocation::Scaffolding, "death.fell.accident.scaffolding"),
        (FallLocation::Water, "death.fell.accident.water"),
        (FallLocation::OtherClimbable, "death.fell.accident.other_climbable"),
    ] {
        let mut t = CombatTracker::default();
        t.record_damage(0, true, entry("minecraft:fall", 9.0, Some(loc), 12.0, None, None, None));
        assert_eq!(key_of(&t.death_message(&player("Steve"), None)), key);
    }

    // Knocked off by an attacker, then finished by a fall: the knock-off entry is the previous one, so
    // `death.fell.assist` names the attacker.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 1.0, None, 0.0, Some(zombie()), None, None));
    t.record_damage(1, true, entry("minecraft:fall", 9.0, None, 12.0, None, None, None));
    let msg = t.death_message(&player("Steve"), None);
    assert_eq!(key_of(&msg), "death.fell.assist");
    assert_eq!(plain_args(&msg), ["Steve", "Zombie"]);

    // Knocked off unattributed and finished by the killer: the killer is the killing blow's causing entity
    // (`killingSource.getEntity()`, CombatTracker), so `death.fell.finish` names it.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 1.0, None, 0.0, None, None, None));
    t.record_damage(1, true, entry("minecraft:fall", 9.0, None, 12.0, Some(player("Alex")), None, None));
    let msg = t.death_message(&player("Steve"), None);
    assert_eq!(key_of(&msg), "death.fell.finish");
    assert_eq!(plain_args(&msg), ["Steve", "Alex"]);

    // A kill credit alone does not name the killer of a fall: no killing-blow causer means `death.fell.killer`
    // (CombatTracker).
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 1.0, None, 0.0, None, None, None));
    t.record_damage(1, true, entry("minecraft:fall", 9.0, None, 12.0, None, None, None));
    assert_eq!(key_of(&t.death_message(&player("Steve"), Some(&player("Alex")))), "death.fell.killer");

    // A lone fall stays an ACCIDENT even with an attacker attached: the fall is the knock-off source itself.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:fall", 9.0, None, 12.0, Some(zombie()), None, None));
    assert_eq!(key_of(&t.death_message(&player("Steve"), None)), "death.fell.accident.generic");

    // A knock-off with no attacker and no kill credit: `death.fell.killer`.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:lava", 1.0, Some(FallLocation::Generic), 0.0, None, None, None));
    t.record_damage(1, true, entry("minecraft:fall", 9.0, None, 12.0, None, None, None));
    assert_eq!(key_of(&t.death_message(&player("Steve"), None)), "death.fell.killer");

    // Intentional game design (`minecraft:bad_respawn_point`): the `.message` arm carries the `.link` component.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:bad_respawn_point", 20.0, None, 0.0, None, None, None));
    let msg = t.death_message(&player("Steve"), None);
    assert_eq!(key_of(&msg), "death.attack.badRespawnPoint.message");
    let link = &key_and_args(&msg).1[1];
    assert_eq!(link.style.click_event, Some(mc_protocol::text::ClickEvent::OpenUrl(
        "https://bugs.mojang.com/browse/MCPE-28723".to_string()
    )));

    // An empty tracker: `death.attack.generic`.
    let t = CombatTracker::default();
    assert_eq!(key_of(&t.death_message(&player("Steve"), None)), "death.attack.generic");
}

/// `DamageSource.getLocalizedDeathMessage` (`DamageSource`): with no causing entity the direct entity
/// names the death, and no item is named since the direct entity is not living.
#[test]
fn a_direct_only_source_names_the_direct_entity_without_an_item() {
    let mut t = CombatTracker::default();
    let arrow = EntityName {
        type_id: "minecraft:arrow".to_string(),
        uuid: Uuid::from_u128(3),
        name: Text::translatable("entity.minecraft.arrow"),
        player_name: None,
    };
    t.record_damage(0, true, entry("minecraft:arrow", 6.0, None, 0.0, None, Some(arrow), None));
    let msg = t.death_message(&player("Steve"), Some(&player("Alex")));
    assert_eq!(key_of(&msg), "death.attack.arrow", "no causing entity: the kill credit is not used");
    assert_eq!(plain_args(&msg), ["Steve", "Arrow"]);
}

/// `CombatTracker.getFallMessage`: `finish.item` takes the killing blow's causing entity's custom item
/// (`getMessageForAssistedFall(killingEntity, …)`), not the knock-off's.
#[test]
fn a_finishing_fall_names_the_killers_custom_item() {
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 1.0, None, 0.0, None, None, None));
    t.record_damage(1, true, entry("minecraft:fall", 9.0, None, 12.0, Some(player("Alex")), None, Some(named_sword("Excalibur"))));
    let msg = t.death_message(&player("Steve"), Some(&player("Alex")));
    assert_eq!(key_of(&msg), "death.fell.finish.item");
    let args = key_and_args(&msg).1;
    assert_eq!(args.len(), 3);
    assert_eq!(args[2].to_plain(), "[Excalibur]", "the item is bracketed");
}

/// `ItemStack.getDisplayName` (`ItemStack`): the bracketed custom name, italic on the name, the
/// rarity colour on the brackets and a `ShowItem` hover.
#[test]
fn an_item_argument_is_bracketed_italic_and_hovers_as_the_item() {
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 3.0, None, 0.0, Some(player("Alex")), None, Some(named_sword("Excalibur"))));
    let msg = t.death_message(&player("Steve"), None);
    assert_eq!(key_of(&msg), "death.attack.mob.item");
    let item = &key_and_args(&msg).1[2];
    assert_eq!(key_of(item), "chat.square_brackets");
    assert_eq!(item.style.color.as_ref().map(|c| c.serialize()), Some("white".to_string()));
    assert!(matches!(item.style.hover_event, Some(mc_protocol::text::HoverEvent::ShowItem(_))));
    let wrapper = &key_and_args(item).1[0];
    assert_eq!(wrapper.style.italic, Some(true), "the custom name is italic");
    assert_eq!(wrapper.extra[0].to_plain(), "Excalibur");
}

/// `Entity.getDisplayName` (`Entity`) and `Player.decorateDisplayNameComponent`
/// (`Player`): a player's name suggests `/tell` on click, inserts the name, and hovers as the entity.
#[test]
fn an_entity_argument_hovers_as_the_entity_and_inserts_its_name() {
    let p = player("Steve").display();
    assert_eq!(p.to_plain(), "Steve");
    assert_eq!(p.style.click_event, Some(mc_protocol::text::ClickEvent::SuggestCommand("/tell Steve ".to_string())));
    assert_eq!(p.style.insertion.as_deref(), Some("Steve"));
    assert!(matches!(p.style.hover_event, Some(mc_protocol::text::HoverEvent::ShowEntity { .. })));

    let z = zombie().display();
    assert_eq!(z.style.click_event, None, "a mob has no click event");
    assert_eq!(z.style.insertion.as_deref(), Some("00000000-0000-0000-0000-000000000002"));
}

#[test]
fn get_most_significant_fall_prefers_the_best_fall_then_the_hardest_hit() {
    // Below the 5.0 threshold: no knock-off entry.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:fall", 4.0, None, 4.0, None, None, None));
    assert!(t.most_significant_fall().is_none(), "a 4-block fall is not significant");

    // 6 > 5: the best fall wins; the returned entry is the one BEFORE it (the knock-off), or the fall itself at index 0.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:fall", 6.0, None, 6.0, None, None, None));
    assert_eq!(t.most_significant_fall().map(|e| e.type_name), Some("minecraft:fall"));

    // Strictly increasing: the longer fall replaces the shorter; the entry before the biggest fall is returned.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:mob_attack", 1.0, None, 0.0, Some(zombie()), None, None));
    t.record_damage(1, true, entry("minecraft:fall", 2.0, None, 2.0, None, None, None));
    t.record_damage(2, true, entry("minecraft:fall", 20.0, None, 20.0, None, None, None));
    assert_eq!(
        t.most_significant_fall().map(|e| e.type_name),
        Some("minecraft:fall"),
        "`i > 0 ? entries.get(i - 1)` — the entry BEFORE the biggest fall is the short fall"
    );

    // No fall at all, but a > 5 fall_location hit: the alternative.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:lava", 8.0, Some(FallLocation::Generic), 0.0, None, None, None));
    assert_eq!(t.most_significant_fall().map(|e| e.type_name), Some("minecraft:lava"));
}

#[test]
fn the_combat_timers_run_the_300_and_100_tick_windows() {
    let mut t = CombatTracker::default();
    let edges = t.record_damage(10, true, entry("minecraft:player_attack", 3.0, None, 0.0, Some(player("Alex")), None, None));
    assert!(t.in_combat && t.taking_damage, "a living attacker enters combat");
    assert!(edges.entered_combat && edges.left_combat.is_none());
    assert_eq!(t.combat_duration(40), 30, "the duration counts from the start tick");

    // Inside the 300-tick combat window nothing resets.
    assert_eq!(t.recheck_status(10 + RESET_COMBAT_STATUS_TIME - 1, true), None);
    assert!(t.in_combat);
    // Past it the tracker ends combat (`LivingEntity.onLeaveCombat`) and the end edge carries the duration.
    assert_eq!(t.recheck_status(10 + RESET_COMBAT_STATUS_TIME + 1, true), Some(RESET_COMBAT_STATUS_TIME + 1));
    assert!(!t.in_combat && !t.taking_damage);
    assert!(t.entries.is_empty(), "`recheckStatus` clears the entries");

    // Without a living attacker only the damage flag is set: the 100-tick window applies and no combat starts.
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:fall", 3.0, None, 3.0, None, None, None));
    assert!(!t.in_combat, "environmental damage never enters combat");
    assert!(t.taking_damage);
    assert_eq!(t.recheck_status(RESET_DAMAGE_STATUS_TIME, true), None, "not past 100 yet");
    assert_eq!(t.recheck_status(RESET_DAMAGE_STATUS_TIME + 1, true), None, "no combat to end");
    assert!(!t.taking_damage);
}

/// `LivingEntity.tick` (`LivingEntity`): the recheck runs only on ticks divisible by 20, so a combat
/// that expired at tick 311 ends at tick 320, with the duration measured to that tick.
#[test]
fn the_combat_status_is_rechecked_only_every_20_ticks() {
    let mut t = CombatTracker::default();
    t.record_damage(10, true, entry("minecraft:player_attack", 3.0, None, 0.0, Some(player("Alex")), None, None));
    assert_eq!(t.tick_recheck(311, true), None, "311 is not a multiple of 20");
    assert_eq!(t.tick_recheck(320, true), Some(310), "the end lands on the 320 tick, duration 320 - 10");
}

/// `recordDamage` rechecks first (`CombatTracker`): a hit after the window ends reports the end edge of the
/// old combat and then the enter edge of the new one, in that order.
#[test]
fn a_hit_after_the_window_ends_the_old_combat_then_starts_a_new_one() {
    let mut t = CombatTracker::default();
    t.record_damage(0, true, entry("minecraft:player_attack", 3.0, None, 0.0, Some(player("Alex")), None, None));
    let edges = t.record_damage(400, true, entry("minecraft:player_attack", 3.0, None, 0.0, Some(player("Alex")), None, None));
    assert_eq!(edges.left_combat, Some(400), "the old combat ended at 400, duration 400 - 0");
    assert!(edges.entered_combat, "the new hit starts a new combat");
    assert_eq!(t.combat_start_time, 400);
}

#[test]
fn a_landed_hit_sends_the_enter_packet_and_the_window_sends_the_end_packet() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.give(N, "iron_sword", 1);
    c.hold(&mut srv, "iron_sword");
    // A second player takes the hit: the victim's client sees the combat enter.
    let mut v = FakeClient::connect(&mut srv, "Victim");
    srv.tp("Victim", 1.5, 201.0, 0.5);
    v.sync(&mut srv, 4);
    let vid = srv.eid("Victim");
    c.attack(&mut srv, vid);
    srv.tick_n(2);
    v.until(&mut srv, "combat enter", 200, |cl| cl.saw::<wp::PlayerCombatEnter>());
    // The end packet follows once the 300-tick combat window expires, on a multiple of 20 ticks.
    v.until(&mut srv, "combat end", 800, |cl| cl.saw::<wp::PlayerCombatEnd>());
}

/// `Entity.getDisplayName` of an unnamed mob is its type's translatable name (`EntityType.getDescription`,
/// `entity.minecraft.zombie`): a zombie kill's death message names "Zombie" on the client, never the raw registry
/// id. The 50-bot UHC rehearsal (2026-11-08) showed "was slain by minecraft:zombie".
#[test]
fn a_mob_kill_names_the_mob_by_its_translatable_name() {
    let (mut srv, mut c) = boot();
    srv.cmd("difficulty hard");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.player_mut(N).health = 1.0;
    srv.cmd("summon minecraft:zombie 1.5 201 0.5 {}");
    c.until(&mut srv, "death packet", 400, |cl| cl.saw::<wp::PlayerCombatKill>());
    let kill = c.all::<wp::PlayerCombatKill>().into_iter().last().expect("combat kill");
    let plain = kill.message.to_plain();
    assert_eq!(plain, format!("{N} was slain by Zombie"), "the mob is named by its translation");
    assert!(!plain.contains("minecraft:"), "no raw registry id: {plain}");
}
