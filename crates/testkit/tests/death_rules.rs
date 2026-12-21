//! Death rules a UHC game leans on: the loot scatter, the XP drop, the
//! vanishing curse, `keepInventory`, item despawn, respawn and the death
//! messages.
//!
//! Vanilla anchors: `Player.die` (`Player`),
//! `Player.dropEquipment`, `destroyVanishingCursedItems`
//! `Inventory.dropAll` (`Inventory`),
//! `ExperienceOrb`/`LivingEntity.getExperienceReward`.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "DeathT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // `setup_platform` turns `keep_inventory` on for its own tests; every rule
    // exercised here is the vanilla default (off), so put it back.
    srv.cmd("gamerule keep_inventory false");
    srv.tick();
    (srv, c)
}

/// Alive `ExperienceOrb` values — the death drop is split into orbs.
fn orb_xp(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            // `ExperienceOrb` pays `value` once per `count` on pickup
            // (`playerTouch`/`count--`), so an orb's whole worth is
            // `value * count`.
            beichen_player::entity::store::EntData::Orb { value, count, .. } => Some(*value * *count),
            _ => None,
        })
        .sum()
}

fn dropped(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => {
                Some(stack.item.name().to_string())
            }
            _ => None,
        })
        .collect()
}

/// Item names in entity-id order, so a test can read the order the drops spawned in.
fn drops_in_spawn_order(srv: &TestServer) -> Vec<String> {
    let mut items: Vec<(i32, String)> = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(*eid)?.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => Some((*eid, stack.item.name().to_string())),
            _ => None,
        })
        .collect();
    items.sort_by_key(|(eid, _)| *eid);
    items.into_iter().map(|(_, name)| name).collect()
}

/// Moves the first inventory stack named `name` out of the inventory (for the cursor or the grid).
fn take_slot(srv: &mut TestServer, name: &str) -> mc_protocol::item::Slot {
    let p = srv.player_mut(N);
    let slot = p
        .inventory
        .slots
        .iter_mut()
        .find(|s| s.0.as_ref().is_some_and(|st| st.item.name() == name))
        .expect("the stack is in the inventory");
    mc_protocol::item::Slot(slot.0.take())
}

/// Kills and respawns the test player through the client, the way a real death ends.
fn die_and_respawn(srv: &mut TestServer, c: &mut FakeClient) {
    srv.cmd("kill DeathT");
    srv.tick();
    c.sync(srv, 2);
    c.respawn(srv);
    c.barrier(srv);
    srv.tick_n(3);
}

/// `LivingEntity.getExperienceReward` (`Player` override): `7 * xpLevel`,
/// capped at 100, dropped as orbs unless `keepInventory` or the sculk
/// catalyst already consumed it.
#[test]
fn death_drops_seven_per_level_capped_at_one_hundred() {
    let (mut srv, mut c) = boot();
    srv.cmd("xp set DeathT 3 levels");
    srv.tick();
    let before = srv.player(N).xp_level;
    assert_eq!(before, 3, "the player has 3 levels");
    srv.cmd("kill DeathT");
    srv.tick();

    // 3 * 7 = 21 total orb experience; the port splits it into orbs, so sum
    // the values rather than looking for a single orb.
    let xp = orb_xp(&srv);
    assert_eq!(xp, 21, "3 levels drop 7 * 3 = 21 experience");
    // `ServerPlayer.die` leaves the experience in memory in vanilla, until `restoreFrom` (`ServerPlayer`).
    // Here a scattering death zeroes the level and total once the orbs spawn, so the dead player keeps none of it; the
    // guard for our join path is `a_disconnect_while_dead_does_not_keep_the_experience`.
    assert_eq!(srv.player(N).xp_level, 0, "the orbs carry the level");
    assert_eq!(srv.player(N).xp_total, 0, "the orbs carry the total");
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(3);
    assert_eq!(srv.player(N).xp_level, 0, "the respawned player starts at level 0");
    assert_eq!(srv.player(N).xp_total, 0, "the respawned player starts with a total of 0");
}

/// `Player.getBaseExperienceReward` is 0 for a spectator (`Player`): a spectator's death drops no
/// experience orbs, and `restoreFrom` transfers the level to the fresh player (`ServerPlayer`).
#[test]
fn a_spectator_death_drops_no_experience() {
    let (mut srv, mut c) = boot();
    srv.cmd("xp set DeathT 3 levels");
    srv.tick();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    srv.cmd("kill DeathT");
    srv.tick();
    assert_eq!(srv.player(N).xp_level, 3, "the spectator's death keeps the level until the respawn");
    assert_eq!(orb_xp(&srv), 0, "a spectator drops no experience");
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(3);
    assert_eq!(srv.player(N).xp_level, 3, "a spectator keeps its level through the respawn");
}

/// `ServerPlayer.die` skips `dropAllDeathLoot` for a spectator (`ServerPlayer`): nothing scatters, and
/// `restoreFrom` hands the inventory to the fresh player (`transferInventoryXpAndScore`, `ServerPlayer`).
#[test]
fn a_spectator_death_keeps_the_inventory() {
    let (mut srv, mut c) = boot();
    srv.cmd("give DeathT minecraft:diamond 3");
    srv.tick_n(2);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    srv.cmd("kill DeathT");
    srv.tick();
    assert!(dropped(&srv).is_empty(), "a spectator's death scatters nothing (got {:?})", dropped(&srv));
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(3);
    let has_diamond = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .any(|s| s.item.name() == "minecraft:diamond" && s.count == 3);
    assert!(has_diamond, "the diamonds survive a spectator's respawn");
}

/// `keepInventory` keeps the experience through the death and the respawn: `getBaseExperienceReward` is 0
/// (`Player`) and `restoreFrom` transfers the level, progress and total (`ServerPlayer`).
#[test]
fn keep_inventory_keeps_the_xp_through_the_respawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule keep_inventory true");
    srv.cmd("xp set DeathT 5 levels");
    srv.tick_n(2);
    let total = srv.player(N).xp_total;
    die_and_respawn(&mut srv, &mut c);
    assert_eq!(srv.player(N).xp_level, 5, "the level survives a keepInventory death");
    assert_eq!(srv.player(N).xp_total, total, "the total survives a keepInventory death");
    assert_eq!(orb_xp(&srv), 0, "keepInventory drops no experience");
}

/// `PlayerList.respawn` removes the dead player: `Player.remove` → `InventoryMenu.removed` drops the cursor, then the
/// 2x2 grid, each aimed (`AbstractContainerMenu`). The death scatters only the inventory, so the cursor
/// and the grid wait for the respawn, and they drop there even under `keepInventory`.
#[test]
fn the_cursor_and_crafting_grid_drop_at_the_respawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("give DeathT minecraft:stone 5");
    srv.cmd("give DeathT minecraft:oak_planks 4");
    srv.tick_n(2);
    let stone = take_slot(&mut srv, "minecraft:stone");
    let planks = take_slot(&mut srv, "minecraft:oak_planks");
    srv.player_mut(N).inventory.carried = stone;
    srv.player_mut(N).craft_grid[0] = planks;
    srv.tick_n(2);
    srv.cmd("kill DeathT");
    srv.tick();
    assert!(dropped(&srv).is_empty(), "the death drops neither the cursor nor the grid (got {:?})", dropped(&srv));
    assert!(srv.player(N).inventory.carried.0.is_some(), "the cursor is held until the respawn");
    assert!(srv.player(N).craft_grid[0].0.is_some(), "the grid keeps its item until the respawn");
    c.sync(&mut srv, 2);
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(3);
    assert_eq!(
        drops_in_spawn_order(&srv),
        ["minecraft:stone", "minecraft:oak_planks"],
        "the respawn drops the cursor first, then the grid"
    );
    assert!(srv.player(N).inventory.carried.0.is_none(), "the cursor is empty after the respawn");
    assert!(srv.player(N).craft_grid[0].0.is_none(), "the grid is empty after the respawn");
}

/// `keepInventory` does not keep the cursor: `InventoryMenu.removed` drops it at the respawn whatever the gamerule.
#[test]
fn keep_inventory_still_drops_the_cursor_at_the_respawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule keep_inventory true");
    srv.cmd("give DeathT minecraft:stone 5");
    srv.tick_n(2);
    let stone = take_slot(&mut srv, "minecraft:stone");
    srv.player_mut(N).inventory.carried = stone;
    die_and_respawn(&mut srv, &mut c);
    assert_eq!(drops_in_spawn_order(&srv), ["minecraft:stone"], "the cursor drops under keepInventory");
}

/// `destroyVanishingCursedItems` walks the `Inventory` only (`Player`): a vanishing-cursed stack on the
/// cursor is dropped at the respawn, not destroyed.
#[test]
fn a_vanishing_cursed_cursor_item_drops_at_the_respawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("give DeathT minecraft:diamond_sword[minecraft:enchantments={\"minecraft:vanishing_curse\":1}] 1");
    srv.tick_n(2);
    let sword = take_slot(&mut srv, "minecraft:diamond_sword");
    srv.player_mut(N).inventory.carried = sword;
    die_and_respawn(&mut srv, &mut c);
    assert_eq!(drops_in_spawn_order(&srv), ["minecraft:diamond_sword"], "the cursed cursor item is not destroyed");
}

/// `Player.drop` throws from `getEyeY() - 0.3` (`LivingEntity`) and the eye follows the pose: a crouching
/// player's scatter starts 0.35 blocks below a standing player's (1.27 against 1.62 eye height).
#[test]
fn a_crouching_death_scatters_from_the_crouch_eye_height() {
    let (mut srv, _c) = boot();
    srv.cmd("give DeathT minecraft:diamond 1");
    srv.tick_n(2);
    srv.player_mut(N).pose = beichen_player::pose::CROUCHING;
    let feet_y = srv.player(N).pos.y;
    let before: Vec<i32> = srv.item_entities().iter().map(|(eid, _)| *eid).collect();
    // Read the spawn position before any tick moves the item.
    srv.cmd("kill DeathT");
    let (_, pos) = srv
        .item_entities()
        .into_iter()
        .find(|(eid, _)| !before.contains(eid))
        .expect("the diamond drops");
    // The item box is 0.25 tall, so its centre sits 0.125 above its origin (`spawn_entity` centre convention).
    let want = feet_y + 1.27 - 0.3 + 0.125;
    assert!((pos.y - want).abs() < 1e-6, "the crouch scatter origin is at {want}, got {}", pos.y);
}

/// The 100-experience cap: 30 levels would be 210 uncapped.
#[test]
fn death_xp_is_capped_at_one_hundred() {
    let (mut srv, _c) = boot();
    srv.cmd("xp set DeathT 30 levels");
    srv.tick();
    assert_eq!(srv.player(N).xp_level, 30);
    srv.cmd("kill DeathT");
    srv.tick();
    let xp = orb_xp(&srv);
    assert_eq!(xp, 100, "30 levels drop min(30 * 7, 100) = 100");
}

/// `keepInventory` true keeps everything and drops no experience
/// (`Player.dropEquipment` is skipped entirely, `getExperienceReward`
/// returns 0).
#[test]
fn keep_inventory_keeps_the_items_and_the_xp() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule keep_inventory true");
    srv.cmd("give DeathT minecraft:diamond 3");
    srv.cmd("give DeathT minecraft:iron_sword 1");
    srv.cmd("xp set DeathT 5 levels");
    srv.tick_n(2);
    assert!(dropped(&srv).is_empty(), "nothing dropped yet");
    srv.cmd("kill DeathT");
    srv.tick();

    assert!(
        dropped(&srv).is_empty(),
        "keepInventory drops nothing (got {:?})",
        dropped(&srv)
    );
    let xp = orb_xp(&srv);
    assert_eq!(xp, 0, "keepInventory drops no experience");
    // The inventory survives the death.
    let has_diamond = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .any(|s| s.item.name() == "minecraft:diamond" && s.count == 3);
    assert!(has_diamond, "the diamonds survive a keepInventory death");
}

/// `keepInventory` false scatters the whole inventory
/// (`Player.dropEquipment` → `inventory.dropAll`).
#[test]
fn a_vanilla_death_scatters_the_inventory() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule keep_inventory false");
    srv.cmd("give DeathT minecraft:diamond 3");
    srv.cmd("give DeathT minecraft:cobblestone 12");
    srv.tick_n(2);
    srv.cmd("kill DeathT");
    srv.tick();
    let drops = dropped(&srv);
    assert!(
        drops.iter().any(|d| d == "minecraft:diamond"),
        "the diamonds are dropped (got {drops:?})"
    );
    assert!(
        drops.iter().any(|d| d == "minecraft:cobblestone"),
        "the cobblestone is dropped (got {drops:?})"
    );
    let kept = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .count();
    assert_eq!(kept, 0, "the inventory is empty after a vanilla death");
}

/// `Inventory.dropAll` (`Inventory`) walks hotbar 0-8, then the
/// main grid, then `EntityEquipment.dropAll` in `EquipmentSlot` ordinal order
/// (`EntityEquipment`): offhand, feet, legs, chest, head. Each
/// stack is `createItemStackToDrop(stack, true, false)`
/// (`LivingEntity`): pickup delay 40 and no thrower.
#[test]
fn a_death_scatter_follows_dump_all_order_without_a_thrower() {
    let (mut srv, _c) = boot();
    let put = |srv: &mut TestServer, flat: usize, name: &str| {
        let item = mc_data::item::Item::from_name(name).expect(name);
        let p = srv.player_mut(N);
        p.inventory.slots[flat] = mc_protocol::item::Slot(Some(mc_protocol::item::ItemStack {
            item,
            count: 1,
            patch: Default::default(),
        }));
        p.inventory.dirty.insert(flat);
    };
    // Flat slots: 36 = hotbar 0, 9 = main 9, 45 = offhand, 8 = feet.
    put(&mut srv, 8, "minecraft:iron_boots");
    put(&mut srv, 45, "minecraft:golden_apple");
    put(&mut srv, 9, "minecraft:cobblestone");
    put(&mut srv, 36, "minecraft:diamond");
    srv.player_mut(N).equipment_dirty = true;
    srv.tick_n(2);
    let before: Vec<i32> = srv.item_entities().iter().map(|(eid, _)| *eid).collect();
    srv.cmd("kill DeathT");
    srv.tick();
    let mut fresh: Vec<i32> = srv
        .item_entities()
        .iter()
        .map(|(eid, _)| *eid)
        .filter(|eid| !before.contains(eid))
        .collect();
    fresh.sort_unstable();
    let names: Vec<String> = fresh
        .iter()
        .filter_map(|eid| match &srv.server.entity_of(*eid)?.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        ["minecraft:diamond", "minecraft:cobblestone", "minecraft:golden_apple", "minecraft:iron_boots"],
        "the scatter follows Inventory.dropAll order"
    );
    for eid in &fresh {
        match &srv.server.entity_of(*eid).expect("a fresh drop is alive").data {
            beichen_player::entity::store::EntData::Item { thrower, pickup_delay, .. } => {
                assert!(thrower.is_none(), "a dump-all drop has no thrower (thrownFromHand is false)");
                assert!(*pickup_delay >= 39, "pickup delay is 40 at spawn (got {pickup_delay})");
            }
            _ => panic!("expected an item entity"),
        }
    }
}

/// `LivingEntity.tickEffects` (`LivingEntity`,
/// 26.3) iterates the live effect map: a lower-id damaging effect whose action
/// pops a totem clears/replaces that map, and the fail-fast iterator stops the
/// pass instead of replaying pre-totem instances. The fresh Absorption II must
/// survive the same tick that removed the old Absorption.
#[test]
fn a_totem_pop_keeps_its_fresh_absorption_through_the_effect_pass() {
    use beichen_server::gameplay::health::effect_id;
    use mc_rules::effects::{MobEffect, MobEffectInstance};

    let (mut srv, _c) = boot();
    srv.give(N, "totem_of_undying", 1);
    {
        let p = srv.player_mut(N);
        let totem = p
            .inventory
            .slots
            .iter()
            .position(|s| s.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:totem_of_undying"))
            .expect("given totem");
        p.inventory.slots.swap(45, totem);
        p.health = 1.0;
        p.absorption = 4.0;
        p.effects.clear();
        let damage = MobEffect::from_name("minecraft:instant_damage").expect("instant damage");
        let absorption = MobEffect::from_name("minecraft:absorption").expect("absorption");
        p.effects.insert(
            damage.id,
            MobEffectInstance::with_details(&damage, 1, 5, false, true, true),
        );
        p.effects.insert(
            absorption.id,
            MobEffectInstance::with_details(&absorption, 1, 0, false, true, true),
        );
    }
    srv.tick();
    assert_eq!(srv.health(N), 1.0, "the totem prevents the instant-damage death");
    assert_eq!(srv.count_item(N, "totem_of_undying"), 0, "the totem is consumed");
    let p = srv.player(N);
    let fresh = p
        .effects
        .get(&effect_id("minecraft:absorption"))
        .unwrap_or_else(|| panic!("the totem's fresh Absorption II survived, effects {:?}", p.effects));
    assert_eq!((fresh.amplifier, fresh.duration), (1, 100), "Absorption II, 100 ticks");
    assert_eq!(p.absorption, 8.0, "the fresh absorption amount remains");
}

/// `Player.destroyVanishingCursedItems` (`Player`): a stack with
/// `minecraft:vanishing_curse` is DESTROYED, not dropped, while the rest of
/// the inventory still scatters.
#[test]
fn a_vanishing_cursed_item_is_destroyed_not_dropped() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule keep_inventory false");
    // `ItemEnchantments.CODEC` is a FLAT `{<id>: <level>}` map
    // (`ItemEnchantments`); a `{levels: {…}}` wrapper is the loot
    // `EnchantmentPredicate` shape and is rejected.
    let out = srv.cmd("give DeathT minecraft:diamond_sword[minecraft:enchantments={\"minecraft:vanishing_curse\":1}] 1");
    assert!(out.contains("Gave"), "the enchanted sword is given: {out}");
    srv.cmd("give DeathT minecraft:stone 5");
    srv.tick_n(2);
    let inv: Vec<String> = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .map(|s| {
            let ench = match s.patch.get_named("enchantments") {
                Some(mc_protocol::item::DataComponent::Enchantments(l)) => format!("{l:?}"),
                _ => "none".to_string(),
            };
            format!("{} x{} ench={}", s.item.name(), s.count, ench)
        })
        .collect();
    assert!(
        inv.iter().any(|i| i.starts_with("minecraft:diamond_sword") && !i.ends_with("ench=none")),
        "the cursed sword is in the inventory WITH its enchantment (got {inv:?})"
    );
    let before = dropped(&srv);
    assert!(before.is_empty(), "nothing dropped yet (got {before:?})");
    srv.cmd("kill DeathT");
    srv.tick();
    let drops = dropped(&srv);
    assert!(
        !drops.iter().any(|d| d == "minecraft:diamond_sword"),
        "the cursed sword is destroyed, never dropped (got {drops:?})"
    );
    assert!(
        drops.iter().any(|d| d == "minecraft:stone"),
        "the uncursed stone still drops (got {drops:?})"
    );
}

/// A dropped item lives `item-despawn-rate` ticks (vanilla 6000 =
/// 5 minutes), `ItemEntity`.
#[test]
fn a_dropped_item_despawns_after_6000_ticks() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule keep_inventory false");
    srv.cmd("give DeathT minecraft:diamond 1");
    srv.tick_n(2);
    srv.cmd("kill DeathT");
    srv.tick();
    assert_eq!(dropped(&srv).len(), 1, "one diamond on the ground");
    let (item_eid, _) = *srv.item_entities().first().expect("one item entity");
    let age = srv.server.entity_of(item_eid).map(|e| e.tick_count()).unwrap_or(0);
    assert!(age < 6000, "the item entity ages (got {age})");
    // Tick to just under the limit: still there.
    // Only this drop is checked. The terrain around the origin is loaded and holds ambient chickens, which lay eggs on
    // their own clock (a `minecraft:egg` 14 ticks old sat at y≈64 in the failing run), so a count of every overworld item
    // is not the diamond's lifetime. The diamond's entity is the one the lifetime applies to.
    let on_ground = |srv: &TestServer| srv.server.entity_of(item_eid).is_some_and(|e| !e.removed);
    srv.tick_n(5900);
    assert!(on_ground(&srv), "still there at ~5900 ticks");
    srv.tick_n(200);
    assert!(!on_ground(&srv), "despawned past 6000 ticks");
}

/// `doImmediateRespawn` (`ServerPlayer.die` → the gamerule skips the death
/// screen) respawns the player on the death tick.
#[test]
fn immediate_respawn_revives_without_a_death_screen() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule immediate_respawn true");
    srv.tick();
    srv.cmd("kill DeathT");
    srv.tick_n(2);
    let p = srv.player(N);
    assert!(!p.dead, "the player is alive again");
    assert!(
        !p.waiting_for_respawn,
        "the client is not left waiting for a respawn screen"
    );
    assert!(p.health > 0.0, "health is restored (got {})", p.health);
}

/// The last `*server*` system-chat line. `plain()` renders a translatable as
/// its key plus the concatenated arguments, so the vanilla key is the prefix.
fn death_chat(c: &FakeClient) -> Option<String> {
    c.chat
        .iter()
        .filter(|(who, _)| who == "*server*")
        .map(|(_, text)| text.clone())
        .next_back()
}

/// The death message, waited for instead of sampled.
///
/// The broadcast is a cross-thread hop: `die` queues the `system_chat`
/// frame on the connection's writer task, and the frame reaches this
/// client's journal only when the ferry drains it. A fixed `sync(2)` is a
/// wall-clock bet on that hop — under a parallel `cargo test` (16 test
/// binaries, each with its own runtime) two ticks of 1 ms regularly lose it,
/// which is the `death_rules` flake: the message is late, never missing.
///
/// Waiting on the client view for a condition that can depend on later ticks
/// is exactly what `FakeClient::until` is for (`barrier` is the wrong tool —
/// it orders client→server packets, not this server→client broadcast). The
/// bound is generous because ticks, not wall time, are the limit
/// (`HANG_GUARD` is the fail-safe).
fn death_chat_wait(srv: &mut TestServer, c: &mut FakeClient, label: &str) -> String {
    c.until(srv, label, 200, |c| {
        death_chat(c).is_some_and(|m| m.starts_with("death."))
    });
    death_chat(c).expect("a death message")
}

/// `CombatTracker.getDeathMessage` (`CombatTracker`) through
/// `death.attack.<msg>`: one real death per common cause, asserting the key
/// the server actually broadcast equals the one its own damage-type data
/// implies (`damage.attack.` + `DamageType.msg_id`, `DamageSource
/// .getLocalizedDeathMessage`). `show_death_messages` defaults to true
/// (`beichen-world/src/gamerules.rs:122`), so no setup is needed.
///
/// Cases with a `FALL_VARIANTS` / `INTENTIONAL_GAME_DESIGN` message type are
/// excluded here: they take `getFallMessage`/the bracketed pair instead, which
/// `combat_tracker.rs` covers at the unit level.
#[test]
fn each_common_cause_broadcasts_its_vanilla_death_key() {
    use mc_rules::damage::DeathMessageType;
    let cases = [
        "minecraft:lava",
        "minecraft:drown",
        "minecraft:wither",
        "minecraft:generic_kill",
        "minecraft:out_of_world",
        "minecraft:cactus",
        "minecraft:hot_floor",
        "minecraft:in_fire",
        "minecraft:freeze",
        "minecraft:sweet_berry_bush",
    ];
    for source in cases {
        let ty = mc_rules::damage::damage_type(source).unwrap_or_else(|| panic!("{source} exists"));
        assert_eq!(
            ty.death_message_type,
            DeathMessageType::Default,
            "{source} uses the plain death.attack.* family"
        );
        let expected = format!("death.attack.{}", ty.msg_id);
        let (mut srv, mut c) = boot();
        let eid = srv.eid(N);
        let src = beichen_server::gameplay::health::mk_simple_source(source);
        beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1000.0, None);
        let msg = death_chat_wait(&mut srv, &mut c, source);
        assert!(
            msg.starts_with(&expected),
            "{source} broadcasts {expected} (got {msg:?})"
        );
    }
}

/// The `/kill` path (`server/command` → `health::kill_player` →
/// `generic_kill`, `KillCommand`): the victim sees `death.attack.genericKill`
/// and dies through the same `die` path as any other source.
#[test]
fn kill_command_broadcasts_the_generic_kill_message() {
    let (mut srv, mut c) = boot();
    srv.cmd("kill DeathT");
    let msg = death_chat_wait(&mut srv, &mut c, "generic kill message");
    assert!(
        msg.starts_with("death.attack.genericKill"),
        "/kill uses generic_kill (got {msg:?})"
    );
    assert!(srv.player(N).dead, "and the player is dead");
}

/// `CombatTracker.getDeathMessage`'s `FALL_VARIANTS` arm
/// (`CombatTracker`): a fatal fall whose tracker holds a
/// significant fall (`> 5.0`, `getMostSignificantFall`) reports
/// `death.fell.accident.<location>`, not `death.attack.fall`. This drives a
/// REAL fall (the player's fall distance is banked by the movement path), so
/// the assertion covers the tracker wiring rather than the key table.
#[test]
fn a_significant_fall_reports_the_fell_accident_key() {
    let (mut srv, mut c) = boot();
    // Bank a fall distance well over the 5.0 `SIGNIFICANT_FALL` threshold at
    // the moment of the hurt: `CombatTracker.recordDamage` reads the victim's
    // fall distance then (`CombatTracker`), so it must be set
    // immediately before `hurt_player`, not a tick earlier (the movement path
    // clears it on landing).
    let eid = srv.eid(N);
    srv.player_mut(N).on_ground = true;
    srv.player_mut(N).fall_distance = 30.0;
    srv.player_mut(N).last_fall_distance = 30.0;
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:fall");
    beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1000.0, None);
    let msg = death_chat_wait(&mut srv, &mut c, "fall death message");
    assert!(
        msg.starts_with("death.fell.accident."),
        "a significant fall broadcasts death.fell.accident.* (got {msg:?})"
    );
}

/// The 100-tick attribution window the death path applies to
/// `last_attacker` (`LivingEntity.lastHurtByPlayerMemoryTime`, 100 ticks;
/// `health::die` filters on `tick_count - stamp < 100`): a stale mark must
/// not credit an old skirmish for a later environmental death.
#[test]
fn a_stale_attacker_mark_is_not_credited() {
    let (mut srv, mut c) = boot();
    let victim = srv.eid(N);
    // A mark stamped 200 ticks in the past.
    let stale_tick = srv.server.core.tick_count.saturating_sub(200);
    srv.server
        .players.last_attacker
        .insert(victim, (victim, stale_tick));
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:lava");
    beichen_server::gameplay::health::hurt_player(&mut srv.server, victim, src, 1000.0, None);
    let msg = death_chat_wait(&mut srv, &mut c, "stale-mark death message");
    assert!(
        msg.starts_with("death.attack.lava"),
        "a stale mark leaves the plain cause key (got {msg:?})"
    );
    // The mark is consumed either way: `die` removes it from the map.
    assert!(
        !srv.server.players.last_attacker.contains_key(&victim),
        "the death consumes the attacker mark"
    );
}

/// The respawn puts the player at the level's spawn point when they have no
/// bed (`ServerPlayer.findRespawnPositionAndUseSpawnBlock` falls back to
/// `level.getSharedSpawnPos`). The UHC flow leans on this after a death with
/// no bed.
#[test]
fn a_bedless_respawn_returns_to_the_shared_spawn() {
    let (mut srv, mut c) = boot();
    let spawn = srv.server.overworld().world.level_dat.spawn;
    srv.cmd("kill DeathT");
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "dead");
    c.respawn(&mut srv);
    // The respawn command crosses the socket on its own clock; the barrier returns once the server has applied it.
    c.barrier(&mut srv);
    srv.tick_n(3);
    let p = srv.player(N);
    assert!(!p.dead, "alive after respawn");
    let (sx, sy, sz) = (spawn.x as f64, spawn.y as f64, spawn.z as f64);
    let d = ((p.pos.x - sx).powi(2) + (p.pos.z - sz).powi(2)).sqrt();
    assert!(
        d < 12.0,
        "the respawn lands near the shared spawn ({spawn:?}, player at {:?})",
        p.pos
    );
    let _ = sy;
}

/// The UHC flow after a death: `/gamemode spectator` while dead, then
/// respawn. Vanilla's `GameMode` change is authoritative even for a dead
/// player (`ServerPlayer.setGameMode` has no `isDeadOrDying` gate), and the
/// respawn must keep the spectator gamemode rather than restoring survival —
/// otherwise a UHC death would put the eliminated player back in the game.
#[test]
fn a_spectator_set_after_death_survives_the_respawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("kill DeathT");
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "dead");
    let out = srv.cmd("gamemode spectator DeathT");
    assert!(!out.contains("rror"), "gamemode accepted: {out}");
    assert_eq!(
        srv.player(N).gamemode,
        beichen_player::GAMEMODE_SPECTATOR,
        "a dead player can be set to spectator"
    );
    c.respawn(&mut srv);
    // The respawn command crosses the socket on its own clock; the barrier returns once the server has applied it.
    c.barrier(&mut srv);
    srv.tick_n(3);
    let p = srv.player(N);
    assert!(!p.dead, "alive after respawn");
    assert_eq!(
        p.gamemode,
        beichen_player::GAMEMODE_SPECTATOR,
        "the respawn keeps the spectator gamemode (UHC elimination)"
    );
}

/// A player who dies with a chest open respawns with no open menu and the chest's opener count dropped, and the
/// client gets no `ContainerClose`. Vanilla: `PlayerList.respawn` removes the dead player (`PlayerList`),
/// whose `Player.remove` closes the menu server-side (`Player`: `doCloseContainer` → `removed` →
/// `stopOpen`, `ServerPlayer`, no packet). The fresh player starts with its inventory menu.
#[test]
fn a_death_with_a_chest_open_closes_it_without_a_close_packet() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule immediate_respawn true");
    srv.cmd("setblock 2 201 0 minecraft:chest");
    srv.tick();
    c.place(&mut srv, BlockPos::new(2, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest GUI must open");
    let chest = (LevelId::OVERWORLD, BlockPos::new(2, 201, 0));
    assert_eq!(srv.server.worlds.chest_open_counts.get(&chest).copied(), Some(1), "one opener before the death");
    c.clear_journal();
    srv.cmd("kill DeathT");
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    assert!(srv.server.players.players.values().all(|p| p.open_menu.is_none()), "the respawned player has no open menu");
    assert!(!srv.server.worlds.chest_open_counts.contains_key(&chest), "the death stops the chest's opener");
    assert!(c.all::<wp::ContainerClose>().is_empty(), "the respawn sends no ContainerClose");
}

/// A scattering death hands its experience to the orbs. Reconnecting before
/// respawn preserves the corpse and must not move the experience back to the player.
#[test]
fn a_disconnect_while_dead_does_not_keep_the_experience() {
    let (mut srv, c) = boot();
    srv.cmd("xp set DeathT 3 levels");
    srv.tick();
    let uuid = srv.player(N).identity.uuid;
    srv.cmd("kill DeathT");
    srv.tick();
    assert_eq!(orb_xp(&srv), 21, "the death drops 3 * 7 experience");
    drop(c);
    let start = srv.server.core.tick_count;
    while srv.server.players.players.values().any(|p| p.identity.name == N) {
        assert!(srv.server.core.tick_count - start < 400, "the player is removed after the disconnect");
        srv.tick_n(1);
    }
    // The disconnect's save holds no experience: the orbs carry it.
    let dir = srv.server.overworld().world.dir.clone();
    let saved = beichen_world::playerdata::read_player_data(&dir, &uuid).root;
    assert_eq!(saved.get_int("XpLevel"), Some(0), "the dead player's save holds no levels");
    assert_eq!(saved.get_int("XpTotal"), Some(0), "the dead player's save holds no experience total");
    let _rejoined = FakeClient::connect(&mut srv, N);
    srv.tick_n(3);
    assert!(srv.player(N).dead, "rejoining does not respawn the corpse");
    assert_eq!(srv.player(N).xp_total, 0, "the corpse cannot pick up its own orbs");
    assert_eq!(orb_xp(&srv), 21, "the experience is still in the orbs");
}

/// `Inventory.dropAll` drops each slot as its own item (`Inventory`): a scattering death spawns every stack.
#[test]
fn a_scattering_death_drops_every_stack() {
    let (mut srv, _c) = boot();
    srv.cmd("give DeathT minecraft:diamond 3");
    srv.cmd("give DeathT minecraft:iron_ingot 5");
    srv.cmd("give DeathT minecraft:oak_planks 7");
    srv.tick_n(2);
    srv.cmd("kill DeathT");
    srv.tick();
    let names = dropped(&srv);
    for want in ["minecraft:diamond", "minecraft:iron_ingot", "minecraft:oak_planks"] {
        assert!(names.iter().any(|n| n.as_str() == want), "{want} scatters: {names:?}");
    }
}

/// Ages `pos`'s chunk past the unload grace and runs the housekeeping tick that evicts it (the unviewed-chunk sweep).
fn force_unload_chunk(srv: &mut TestServer, pos: BlockPos) {
    let cp = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
    srv.server.overworld_mut().world.chunks.get_mut(&cp).expect("chunk resident").unviewed_ticks = 200;
    srv.tick_until("the chunk unloads", 60, |s| !s.overworld().world.chunks.contains_key(&cp));
    srv.cmd("save-all flush");
}

/// BUG #19: a death while the bed's chunk is unloaded (the chunk goes 200 ticks after its last viewer leaves) must
/// load it and respawn at the bed. Vanilla's `findRespawnPositionAndUseSpawnBlock` reads the block through a
/// synchronous `getBlockState` (`ServerPlayer`); the port answered the cold chunk with the shared spawn.
#[test]
fn a_respawn_with_the_bed_chunk_unloaded_loads_it_and_uses_the_bed() {
    let (mut srv, mut c) = boot();
    let foot = BlockPos::new(520, 201, 520);
    let head = BlockPos::new(521, 201, 520);
    srv.ensure_chunks(foot, 0);
    srv.cmd("fill 517 199 517 524 204 524 minecraft:air");
    srv.cmd("fill 517 200 517 524 200 524 minecraft:stone");
    srv.cmd("setblock 520 201 520 minecraft:red_bed[facing=east,part=foot]");
    srv.cmd("setblock 521 201 520 minecraft:red_bed[facing=east,part=head]");
    assert_eq!(srv.block_name(head), "minecraft:red_bed", "the bed is built");
    srv.player_mut(N).respawn_point = Some(beichen_player::RespawnConfig {
        pos: head,
        dimension: "minecraft:overworld".to_string(),
        angle: 0.0,
        pitch: 0.0,
        forced: false,
    });
    force_unload_chunk(&mut srv, head);
    assert!(srv.server.overworld().world.chunk(mc_data::math::ChunkPos::new(32, 32)).is_none(), "the bed chunk is cold");

    srv.cmd("kill DeathT");
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "dead");
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_until("the respawn resolves", 400, |s| s.players.players.values().any(|p| !p.dead));
    let p = srv.player(N);
    let d = ((p.pos.x - 521.0).powi(2) + (p.pos.z - 520.0).powi(2)).sqrt();
    assert!(d < 4.0, "the respawn lands at the bed, not the shared spawn: player at {:?}", p.pos);
    assert!(p.pos.y > 199.0 && p.pos.y < 205.0, "on the bed's floor: {:?}", p.pos);
}

#[test]
fn a_respawn_loads_the_cold_border_clamped_column_before_selecting_height() {
    let (mut srv, mut c) = boot();
    let target = BlockPos::new(520, 220, 520);
    srv.ensure_chunks(target, 0);
    srv.cmd("setworldspawn 0 201 0");
    srv.cmd("setblock 520 220 520 minecraft:stone");
    force_unload_chunk(&mut srv, target);
    srv.cmd("kill DeathT");
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead);
    srv.cmd("worldborder center 525 525");
    srv.cmd("worldborder set 10 0");
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_until("the clamped column loads", 400, |s| s.players.players.values().any(|p| !p.dead));
    let pos = srv.player(N).pos;
    assert_eq!((pos.x, pos.z), (520.5, 520.5));
    // The shared-spawn transition starts one block above first available
    // (221 here), not at the raw level spawn's Y=201 or the unloaded ceiling.
    assert_eq!(pos.y, 222.0);
    assert_eq!(srv.block_name(target), "minecraft:stone");
}

/// BUG #19 (second half): the shared spawn's column is cold too, so `top_solid` read the build ceiling and the player
/// respawned at Y=321 in mid-air, a fatal fall. The respawn waits for the spawn chunk and lands on its surface.
#[test]
fn a_bedless_respawn_with_the_spawn_chunk_unloaded_never_drops_from_the_build_ceiling() {
    let (mut srv, mut c) = boot();
    let spawn = srv.server.overworld().world.level_dat.spawn;
    // Away from the spawn so its chunk loses its viewers, and unpinned so the sweep can evict it.
    srv.cmd("forceload remove -16 -16 16 16");
    srv.tp(N, 520.5, 201.0, 520.5);
    srv.ensure_chunks(BlockPos::new(520, 201, 520), 1);
    srv.tick_n(2);
    force_unload_chunk(&mut srv, spawn);
    srv.cmd("kill DeathT");
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "dead");
    c.respawn(&mut srv);
    c.barrier(&mut srv);
    srv.tick_until("the respawn resolves", 400, |s| s.players.players.values().any(|p| !p.dead));
    let p = srv.player(N);
    assert!(p.pos.y < 300.0, "the player is not dropped from the build ceiling: {:?}", p.pos);
    let d = ((p.pos.x - spawn.x as f64).powi(2) + (p.pos.z - spawn.z as f64).powi(2)).sqrt();
    assert!(d < 12.0, "the respawn lands at the shared spawn ({spawn:?}): {:?}", p.pos);
}
