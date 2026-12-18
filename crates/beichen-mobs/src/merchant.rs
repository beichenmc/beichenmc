//! Villager trading — the server half of `MerchantMenu`.
//!
//! Vanilla anchors: `Merchant.openTradingScreen` (`Merchant`),
//! `AbstractVillager.mobInteract` (main hand, not trading, not a baby →
//! `setTradingPlayer` + `openTradingScreen`),
//! `ServerPlayer.sendMerchantOffers` (`ServerPlayer`),
//! `MerchantMenu.tryMoveItems`/`moveFromInventoryToPaymentSlot`
//! (`MerchantMenu`), `Villager.notifyTrade`
//! (`Villager`: `offer.increaseUses()`, `rewardTradeXp`), and
//! `Villager.shouldIncreaseLevel`/`increaseMerchantCareer`
//! (`Villager`).
//!
//! The menu itself (slots, click engine, `MerchantContainer.updateSellItem`)
//! lives in `beichen_menu`; this module opens it for a trader entity, fills
//! the payment slots when the client selects a trade, and writes a taken
//! trade back onto the villager (uses/demand/XP/level + a fresh offer list
//! from the `mc_loot` trade registry when the profession levels up).

use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_menu::MerchantEvent;
use beichen_player::entity::store::EntData;
use beichen_player::conn::ConnExt;

/// `VillagerData.NEXT_LEVEL_XP_THRESHOLDS` (`VillagerData`) — XP needed
/// at `level` to reach `level + 1`; `level == 5` is the max.
fn max_xp_per_level(level: i32) -> i32 {
    match level {
        1 => 10,
        2 => 70,
        3 => 150,
        4 => 250,
        _ => i32::MAX,
    }
}
fn can_level_up(level: i32) -> bool {
    level < 5
}

/// The trader's data the menu needs (read out of the villager entity).
struct TraderInfo {
    level: i32,
    xp: i32,
    offers: mc_protocol::item::MerchantOffers,
    /// `minecraft:<biome>` villager variant, for the `merchant_predicate`
    /// filtering when the offers are regenerated.
    variant: Option<String>,
    profession: String,
    /// `Merchant.showProgressBar()` — `AbstractVillager` true
    /// (`AbstractVillager`), `WanderingTrader` false
    /// (`WanderingTrader`).
    show_progress: bool,
    /// `Merchant.canRestock()` — `Villager` true (`Villager`),
    /// `WanderingTrader` false (`Merchant`).
    can_restock: bool,
}

fn trader_info(server: &beichen_state::ServerState, entity_id: i32) -> Option<TraderInfo> {
    let e = server.entity_of(entity_id)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        beichen_player::entity::living::MobVariant::Villager {
            profession,
            kind,
            level,
            xp,
            offers,
            ..
        } => Some(TraderInfo {
            level: *level,
            xp: *xp,
            offers: offers.copy(),
            variant: Some(kind.clone()),
            profession: profession.clone(),
            show_progress: true,
            can_restock: true,
        }),
        // `WanderingTrader` — `Merchant` level 1, no XP, the three
        // `wandering_trader/*` sets (`WanderingTrader`).
        beichen_player::entity::living::MobVariant::WanderingTrader { offers, .. } => {
            Some(TraderInfo {
                level: 1,
                xp: 0,
                offers: offers.copy(),
                variant: None,
                profession: "minecraft:none".to_string(),
                show_progress: false,
                can_restock: false,
            })
        }
        _ => None,
    }
}

/// `AbstractVillager.getOffers` lazy init (`AbstractVillager`):
/// an offer list that neither NBT nor an earlier `updateTrades` filled is
/// generated on first access — for a villager the profession's current-level
/// `TradeSet` (`Villager.updateTrades`, `Villager`, keyed
/// `<profession>/level_<level>` by `VillagerProfession.getTrades`), for a
/// wandering trader the three `wandering_trader/*` sets in `updateTrades`
/// order (`WanderingTrader`).
pub fn ensure_offers(server: &mut beichen_state::ServerState, entity_id: i32) {
    let uninitialized = {
        let Some(e) = server.entity_of(entity_id) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            beichen_player::entity::living::MobVariant::Villager { offers_init, .. }
            | beichen_player::entity::living::MobVariant::WanderingTrader { offers_init, .. } => {
                !*offers_init
            }
            _ => return,
        }
    };
    if !uninitialized {
        return;
    }
    let Some(info) = trader_info(server, entity_id) else { return };
    let sets: Vec<String> = if matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(&m.variant, beichen_player::entity::living::MobVariant::WanderingTrader { .. })
    ) {
        [
            "minecraft:wandering_trader/buying",
            "minecraft:wandering_trader/uncommon",
            "minecraft:wandering_trader/common",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    } else if short_profession(&info.profession) == "none" {
        // `VillagerProfession.NONE` has no trade sets (`getTrades` returns
        // null) — the generated list stays empty.
        Vec::new()
    } else {
        vec![format!(
            "minecraft:{}/level_{}",
            short_profession(&info.profession),
            info.level
        )]
    };
    let generated = draw_trade_sets(server, entity_id, &sets);
    if let Some(e) = server.entity_of_mut(entity_id) {
        if let EntData::Mob(mob) = &mut e.data {
            match &mut mob.variant {
                beichen_player::entity::living::MobVariant::Villager {
                    offers: live,
                    offers_init,
                    ..
                }
                | beichen_player::entity::living::MobVariant::WanderingTrader {
                    offers: live,
                    offers_init,
                    ..
                } => {
                    // Another caller may have initialized meanwhile.
                    if !*offers_init {
                        *live = generated;
                        *offers_init = true;
                    }
                }
                _ => {}
            }
        }
    }
}

/// The offer list `updateTrades` would add for this trader — one draw per
/// `TradeSet` name through the `mc_loot` trade registry
/// (`AbstractVillager.addOffersFromTradeSet`, `AbstractVillager`).
/// Vanilla draws from the set's `RandomSequence` (positional randomness);
/// each named sequence lives in `server.random_sequences`
/// (`TradeSet`, `RandomSequences`), so a set's offers are
/// deterministic per world and advance on every draw.
pub fn draw_trade_sets(
    server: &mut beichen_state::ServerState,
    entity_id: i32,
    sets: &[String],
) -> mc_protocol::item::MerchantOffers {
    let mut out = mc_protocol::item::MerchantOffers::new();
    let Some(reg) = mc_loot::trade_registry() else { return out };
    let Some(info) = trader_info(server, entity_id) else { return out };
    // `LootParams` ORIGIN is the trader's position, in the trader's level (`AbstractVillager`).
    let Some(e) = server.entity_of(entity_id) else { return out };
    let origin = [e.pos.x, e.pos.y, e.pos.z];
    let level = server.entity_level(entity_id);
    // The world seed and the sequences are read before the explorer context
    // takes its own `&mut Server`.
    let world_seed = server.core().profile.world.seed;
    // `tradeSet.randomSequence()` per set (`TradeSet`), with the
    // sequence created (and advanced below) in the server's store. The
    // handles are taken before the explorer context borrows `&mut Server`.
    let mut sequence_rngs: Vec<mc_random::RandomSource> = sets
        .iter()
        .map(|set| {
            let key = reg.random_sequence(set).unwrap_or("");
            mc_random::RandomSource::Xoroshiro(
                server.core_mut().random_sequences.get(key, world_seed).clone(),
            )
        })
        .collect();
    let keys: Vec<String> = sets
        .iter()
        .map(|set| reg.random_sequence(set).unwrap_or("").to_string())
        .collect();
    let mut explorers = beichen_gameplay_world::maps::explorer::TraderExplorer {
        server,
        level,
        origin,
        source: beichen_gameplay_world::maps::explorer::ExplorerMapSource::VillagerTrade,
    };
    for (set, sequence_rng) in sets.iter().zip(sequence_rngs.iter_mut()) {
        // `AbstractVillager.addOffersFromTradeSet` (`AbstractVillager`):
        // `new LootContext.Builder(...).create(tradeSet.randomSequence())`,
        // and `LootContext.Builder.create(Optional<Identifier>)` picks
        // `server.getRandomSequence(key)` when the set names one
        // (`LootContext`). The sequence is per-world and
        // persistent, so a villager's offers are reproducible from the world
        // seed instead of being drawn from a per-call RNG.
        let mut rng = beichen_gameplay_world::brushable::VanillaRng(sequence_rng);
        let offers = reg.offers(set, info.variant.as_deref(), &mut rng, &mut explorers);
        for offer in offers.iter() {
            out.push(offer.copy_offer());
        }

    }
    drop(explorers);
    // Store every advanced sequence back: vanilla keeps the live instance, so
    // the next villager drawing the same key continues the stream
    // (`RandomSequences.get` returns the stored instance,
    // `RandomSequences`).
    for (key, sequence_rng) in keys.iter().zip(sequence_rngs.into_iter()) {
        if let mc_random::RandomSource::Xoroshiro(inner) = sequence_rng {
            server.core_mut().random_sequences.put(key, inner);
        }
    }
    acquire_trade_seam(server, entity_id, out)
}

/// Two offers are duplicates when they share identical cost slots and result
/// stack (including component patches such as enchantments or potions).
fn offers_equivalent(
    a: &mc_protocol::item::MerchantOffer,
    b: &mc_protocol::item::MerchantOffer,
) -> bool {
    a.base_cost_a == b.base_cost_a && a.cost_b == b.cost_b && a.result == b.result
}

/// Paper `VillagerAcquireTradeEvent` — one event per generated offer, fired
/// between `VillagerTrade.getOffer` and `merchantOffers.add`
/// (`AbstractVillager.tryAcquireTrade`, `AbstractVillager` #5; the
/// vanilla `addOffersFromItemListings[WithoutDuplicates]` loops it calls are
/// `AbstractVillager`). `event.setRecipe(...)` swaps the offer and
/// `event.setCancelled(true)` drops it, so the returned list is what the
/// trader actually acquires. Deduplicates against both the trader's existing
/// offers and earlier offers in the same batch; when a listener replaces an
/// offer with a duplicate, retries the listener up to a small bound before
/// dropping the colliding entry.
fn acquire_trade_seam(
    server: &mut beichen_state::ServerState,
    entity_id: i32,
    offers: mc_protocol::item::MerchantOffers,
) -> mc_protocol::item::MerchantOffers {
    const MAX_DEDUP_RETRIES: usize = 8;
    let existing = trader_info(server, entity_id)
        .map(|t| t.offers)
        .unwrap_or_else(mc_protocol::item::MerchantOffers::new);
    if !server.listens(beichen_state::hooks::EventKind::VillagerAcquireTrade) {
        let mut kept = mc_protocol::item::MerchantOffers::new();
        for offer in offers.0 {
            let dup = existing.iter().any(|o| offers_equivalent(o, &offer))
                || kept.iter().any(|o| offers_equivalent(o, &offer));
            if !dup {
                kept.push(offer);
            }
        }
        return kept;
    }
    let Some(trader) = trader_info(server, entity_id) else { return offers };
    let mut kept = mc_protocol::item::MerchantOffers::new();
    // The mode is taken out of the server for the dispatch, the same slice
    // `apply_menu_events` hands to `on_trade`.
    let mut g = server.take_game_slot();
    if let Some(mode) = g.as_mut() {
        for offer in offers.iter() {
            for _attempt in 0..MAX_DEDUP_RETRIES {
                // `event.getRecipe()` starts as the vanilla offer.
                let mut event_offer = Some(offer.copy_offer());
                let info = beichen_state::hooks::AcquireTradeInfo {
                    profession: trader.profession.as_str(),
                    villager_level: trader.level,
                    offer: &mut event_offer,
                };
                mode.on_villager_acquire_trade(server.as_host_ops_mut(), entity_id, info);
                let Some(candidate) = event_offer else {
                    break;
                };
                let dup = existing.iter().any(|o| offers_equivalent(o, &candidate))
                    || kept.iter().any(|o| offers_equivalent(o, &candidate));
                if !dup {
                    kept.push(candidate);
                    break;
                }
            }
        }
    } else {
        for offer in offers.0 {
            let dup = existing.iter().any(|o| offers_equivalent(o, &offer))
                || kept.iter().any(|o| offers_equivalent(o, &offer));
            if !dup {
                kept.push(offer);
            }
        }
    }
    let _ = server.swap_game_slot(g);
    kept
}

/// `AbstractVillager.isTrading` — a player currently has this trader's
/// merchant menu open (the port tracks the trading player through the open
/// menu instead of `Merchant.tradingPlayer`).
pub fn is_trading(server: &beichen_state::ServerState, entity_id: i32) -> bool {
    server.players().players.values().any(|p| {
        matches!(
            p.open_menu.as_ref(),
            Some(m) if matches!(m.kind, beichen_menu::MenuKind::Merchant { entity_id: id } if id == entity_id)
        )
    })
}

/// `Merchant.getTradingPlayer()` over the player table: the player whose open
/// merchant menu is this trader, the same test [`is_trading`] makes.
pub fn trading_player_of(
    players: &rustc_hash::FxHashMap<i32, beichen_player::Player>,
    entity_id: i32,
) -> Option<i32> {
    players.values().find_map(|p| match p.open_menu.as_ref() {
        Some(m) if matches!(m.kind, beichen_menu::MenuKind::Merchant { entity_id: id } if id == entity_id) => {
            Some(p.eid)
        }
        _ => None,
    })
}

/// `AbstractVillager.mobInteract`'s `noOffers` check
/// (`Villager`) — the (lazily generated) offer list.
pub fn has_offers(server: &beichen_state::ServerState, entity_id: i32) -> bool {
    trader_info(server, entity_id)
        .map(|i| !i.offers.is_empty())
        .unwrap_or(false)
}

/// `Merchant.openTradingScreen` — bump `containerCounter`, send
/// `ClientboundOpenScreenPacket` (menu type `minecraft:merchant`) and the
/// offer list, then sync the menu contents.
pub fn open_trade_menu(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32) {
    if trader_info(server, entity_id).is_none() {
        return;
    }
    // `AbstractVillager.getOffers()` — the lazy `updateTrades` fill runs
    // before `startTrading` reads the offers.
    ensure_offers(server, entity_id);
    // `Villager.startTrading` (`Villager`):
    // `updateSpecialPrices(player)` runs before the screen opens, so the
    // offers on the wire already carry the reputation reduction.
    update_special_prices(server, player_id, entity_id);
    let Some(info) = trader_info(server, entity_id) else { return };
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        beichen_gameplay_world::inventory::close_open_menu_for_replace(server, player_id);
    }
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    // `BuiltInRegistries.MENU`: `minecraft:merchant` is registry id
    // 19 (`minecraft:generic_9x1`..=`minecraft:stonecutter` occupy
    // 0..=24), resolved through the registry table
    // (`ByteBufCodecs.registry`).
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:merchant")
        .unwrap_or(19);
    let menu = beichen_menu::menus::merchant_menu(
        id,
        entity_id,
        info.offers.copy(),
        info.level,
        info.xp,
        info.show_progress,
        info.can_restock,
    );
    // `AbstractVillager.getDisplayName()`: the entity's custom name
    // (`Entity.getDisplayName`) when set, else the type's translated name —
    // `entity.minecraft.wandering_trader` for a wandering trader.
    let wandering = matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::Mob(mob))
            if matches!(
                mob.variant,
                beichen_player::entity::living::MobVariant::WanderingTrader { .. }
            )
    );
    let title = match server.entity_of(entity_id).and_then(|e| e.custom_name.as_deref().cloned()) {
        Some(name) => name,
        None => {
            let (type_name, key, fallback) = if wandering {
                (
                    "minecraft:wandering_trader",
                    "entity.minecraft.wandering_trader",
                    "Wandering Trader",
                )
            } else {
                ("minecraft:villager", "entity.minecraft.villager", "Villager")
            };
            match mc_data::entity::EntityType::from_name(type_name) {
                Some(_) => mc_protocol::text::Text::translatable(key),
                None => mc_protocol::text::Text::literal(fallback),
            }
        }
    };
    beichen_gameplay_world::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title,
    });
    p.open_menu = Some(menu);
    // `Merchant.openTradingScreen` (`Merchant`): the offers go out
    // only when the list is non-empty.
    if !info.offers.is_empty() {
        send_offers(server, player_id, id, info.level, info.xp);
    }
    beichen_gameplay_world::inventory::broadcast_open_menu_full(server, player_id);
}

/// `ServerPlayer.sendMerchantOffers` (`ServerPlayer`).
pub fn send_offers(server: &mut beichen_state::ServerState, player_id: i32, container_id: i32, level: i32, xp: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    let Some(state) = menu.merchant.as_ref() else { return };
    let packet = wp::MerchantOffers {
        container_id,
        offers: state.offers.copy(),
        villager_level: level,
        villager_xp: xp,
        show_progress: state.show_progress,
        can_restock: state.can_restock,
    };
    p.conn.send(wp::MerchantOffers::ID, &packet);
}

/// `ServerboundSelectTradePacket` → `MerchantMenu.setSelectionHint` +
/// `tryMoveItems` (`ServerGamePacketListenerImpl.handleSelectTrade`).
pub fn select_trade(server: &mut beichen_state::ServerState, player_id: i32, index: i32) {
    // `handleSelectTrade` (`ServerGamePacketListenerImpl`): the packet is only
    // handled for a `MerchantMenu`, and only while `menu.stillValid(player)` — a trade selection
    // against a dead, out-of-reach or no-longer-trading trader is dropped before
    // `setSelectionHint`/`tryMoveItems` touch the payment slots.
    let entity_id = match server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()) {
        Some(m) => match m.kind {
            beichen_menu::MenuKind::Merchant { entity_id } => entity_id,
            _ => return,
        },
        None => return,
    };
    if !still_valid(server, player_id, entity_id) {
        return;
    }
    let enchantments = server.core().enchantments.clone();
    use beichen_menu::click::MenuCtx;
    let lid = server.player_level(player_id);
    let (_, worlds, players_dom, _) = server.state_split_mut();
    let (world, players) = (&worlds.levels[lid.0 as usize].world, &mut players_dom.players);
    let Some(p) = players.get_mut(&player_id) else { return };
    let Some(mut menu) = p.open_menu.take() else { return };
    if !matches!(menu.kind, beichen_menu::MenuKind::Merchant { .. }) {
        p.open_menu = Some(menu);
        return;
    }
    if index < 0 || (index as usize) >= menu.merchant.as_ref().map(|s| s.offers.len()).unwrap_or(0) {
        p.open_menu = Some(menu);
        return;
    }
    beichen_menu::menus::set_merchant_selection_hint(&mut menu, index);
    // `MerchantMenu.tryMoveItems(index)`: with both payment slots empty, pull
    // matching stacks from the player inventory (`moveFromInventoryToPaymentSlot`).
    let cost_a = {
        let Some(state) = menu.merchant.as_ref() else {
            p.open_menu = Some(menu);
            return;
        };
        state.offers.get(index as usize).map(|o| o.base_cost_a.clone())
    };
    let cost_b = menu
        .merchant
        .as_ref()
        .and_then(|s| s.offers.get(index as usize))
        .and_then(|o| o.cost_b.clone());
    let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let xp = p.xp_level;
    {
        let mut ctx = MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: None,
            creative,
            enchantments: &enchantments,
            spectator: false,
            xp_level: xp,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
            bundle_sounds: Vec::new(),
        };
        // `MerchantMenu.tryMoveItems` (`MerchantMenu`): first the
        // payment slots' leftovers go back into the player inventory
        // (`moveItemStackTo(oldCost, 3, 39, true)` — abort when nothing can
        // move, i.e. a full inventory), then the slots refill for the newly
        // selected offer.
        let mut can_fill = true;
        let mut payments_changed = false;
        for slot in [0usize, 1usize] {
            let mut stack = beichen_menu::slot_item(&menu.locals[slot]);
            if stack.is_empty() {
                continue;
            }
            if !beichen_menu::click::move_item_stack_to(&mut ctx, &mut menu, &mut stack, 3, 39, true)
            {
                can_fill = false;
                break;
            }
            // `tradeContainer.setItem(paymentSlot, oldCost)` — the leftover.
            menu.locals[slot] = beichen_menu::to_slot(stack);
            payments_changed = true;
        }
        // `moveFromInventoryToPaymentSlot` tops up the payment slot of the
        // same item and skips an incompatible leftover, so no empty-slot
        // guard: a partial move-back still refills the other cost slot.
        let mut refilled = false;
        if can_fill {
            if let Some(cost_a) = &cost_a {
                refilled = move_from_inventory_to_payment_slot(&mut ctx, &mut menu, 0, cost_a) || refilled;
            }
            if let Some(cost_b) = &cost_b {
                refilled = move_from_inventory_to_payment_slot(&mut ctx, &mut menu, 1, cost_b) || refilled;
            }
        }
        if payments_changed && !refilled {
            // The move-back changed the payments but nothing refilled, so no
            // `setItem`/`slotsChanged` recomputed the result since
            // `setSelectionHint` ran against the pre-move payments: refresh
            // once from the actual slots instead of leaving a stale result
            // (or none) for the newly selected offer.
            beichen_menu::menus::slots_changed(&mut ctx, &mut menu);
        }
        if ctx.equipment_dirty {
            p.equipment_dirty = true;
        }
    }
    p.open_menu = Some(menu);
    beichen_gameplay_world::inventory::broadcast_open_menu(server, player_id);
    // `setSelectionHint` → `updateSellItem` → `notifyTradeUpdated`
    // (`MerchantMenu`): the sound event recorded above.
    apply_menu_events(server, player_id);
}

/// `MerchantMenu.moveFromInventoryToPaymentSlot` (`MerchantMenu`).
fn move_from_inventory_to_payment_slot(
    ctx: &mut beichen_menu::click::MenuCtx,
    menu: &mut beichen_menu::Menu,
    payment_slot: usize,
    cost: &mc_protocol::item::ItemCost,
) -> bool {
    let mut moved = false;
    for i in 3..39usize {
        let inv_item = beichen_menu::slot_get(menu, ctx.inv, i);
        if inv_item.is_empty() || !cost.test(&inv_item) {
            continue;
        }
        let current = beichen_menu::slot_item(&menu.locals[payment_slot]);
        if !current.is_empty() && !beichen_menu::same_item_same_components(&inv_item, &current) {
            continue;
        }
        let max_stack = beichen_menu::max_stack_size(&inv_item);
        let move_count = (max_stack - current.count).min(inv_item.count);
        if move_count <= 0 {
            continue;
        }
        // `inventoryItem.copyWithCount(currentPaymentItem.getCount() + moveCount)`
        // — the *source* stack's item, not the (possibly empty) payment one.
        let mut new_payment = inv_item.clone();
        new_payment.count = current.count + move_count;
        let mut source = inv_item;
        source.count -= move_count;
        beichen_menu::slot_set(menu, ctx.inv, i, source);
        menu.locals[payment_slot] = beichen_menu::to_slot(new_payment.clone());
        moved = true;
        if new_payment.count >= max_stack {
            break;
        }
    }
    if moved {
        beichen_menu::menus::slots_changed(ctx, menu);
    }
    moved
}

/// Drain the open merchant menu's ordered events ([`MerchantEvent`], pushed by
/// the click engine) and apply them to the trader in click order:
/// - `Traded` → `MerchantResultSlot.onTake` → `Merchant.notifyTrade`
///   (`AbstractVillager`, `MerchantResultSlot`): uses,
///   the trade XP and deferred level-up, the trade-XP orb, `PlayerTradeEvent`;
/// - `TradeUpdated` → `AbstractVillager.notifyTradeUpdated`
///   (`AbstractVillager`): the throttled yes/no sound.
///
/// After a batch that took a trade the reputation event runs once
/// (`lastTradedPlayer` is consumed once per tick, `Villager`),
/// then the menu snapshot and the client's offer list are re-synced.
///
/// Returns whether the batch contained a take.
pub fn apply_menu_events(server: &mut beichen_state::ServerState, player_id: i32) -> bool {
    let (entity_id, container_id, events) = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
        let Some(menu) = p.open_menu.as_mut() else { return false };
        let beichen_menu::MenuKind::Merchant { entity_id } = menu.kind else { return false };
        let container_id = menu.id;
        let Some(state) = menu.merchant.as_mut() else { return false };
        if state.events.is_empty() {
            return false;
        }
        (entity_id, container_id, std::mem::take(&mut state.events))
    };
    let mut traded = false;
    for event in events {
        match event {
            MerchantEvent::Traded(index) => {
                let result = notify_trade(server, entity_id, index);
                if let Some(result) = &result {
                    // `MerchantResultSlot.onTake` (`MerchantResultSlot`):
                    // a completed take awards `TRADED_WITH_VILLAGER` for every
                    // trade batch entry (a shift-click can take several).
                    beichen_gameplay_world::statistics::award_traded_with_villager(server, player_id);
                    // `MerchantResultSlot.checkTakeAchievements`:
                    // `carried.onCraftedBy(player, removeCount)` banks the result
                    // stack this take removed (`ItemStack`).
                    beichen_gameplay_world::statistics::award_item_crafted(
                        server,
                        player_id,
                        result.item.name(),
                        result.count,
                    );
                }
                if let Some(result) = result {
                    // `AbstractVillager.notifyTrade` (`AbstractVillager`):
                    // `TRADE.trigger(player, this, offer.getResult())` after `rewardTradeXp`.
                    beichen_gameplay_world::advancements::villager_traded(server, player_id, entity_id, &result);
                }
                // `PlayerTradeEvent` (Paper `MerchantResultSlot.onTake`): the
                // offer was taken, so the mode's trade hook fires
                // (`TradeParanoiaScen`).
                let mut g = server.take_game_slot();
                if let Some(mode) = g.as_mut() {
                    mode.on_trade(server.as_host_ops_mut(), player_id);
                }
                let _ = server.swap_game_slot(g);
                traded = true;
            }
            MerchantEvent::TradeUpdated(has_result) => {
                trade_updated_sound(server, entity_id, has_result);
            }
        }
    }
    if !traded {
        return false;
    }
    // `Villager.customServerAiStep`'s reputation half (`Villager`).
    trade_reputation(server, player_id, entity_id);
    // Re-sync the menu snapshot and the client's offer list (the packet is
    // the port's existing trade re-sync; the vanilla client mirrors uses/XP
    // itself through `ClientSideMerchant`).
    if let Some(info) = trader_info(server, entity_id) {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            if let Some(menu) = p.open_menu.as_mut() {
                beichen_menu::menus::set_merchant_offers(menu, info.offers.copy(), info.xp, info.level);
            }
        }
        send_offers(server, player_id, container_id, info.level, info.xp);
    }
    true
}

/// `AbstractVillager.notifyTrade` (`AbstractVillager`) on the
/// live trader: `offer.increaseUses()`, the throttle reset, then
/// `rewardTradeXp` (`Villager`, `WanderingTrader`).
/// Demand is untouched here — it only moves in `restock`/`catchUpDemand`
/// (`Villager`).
fn notify_trade(server: &mut beichen_state::ServerState, entity_id: i32, index: usize) -> Option<mc_protocol::item::ItemStack> {
    use beichen_player::entity::living::MobVariant;
    let (level_id, pos) = server.entity_of(entity_id).map(|e| (e.level, e.pos))?;
    let (offer_xp, reward_exp, is_villager, result) = {
        let e = server.entity_of_mut(entity_id)?;
        let EntData::Mob(mob) = &mut e.data else { return None };
        let is_villager = matches!(mob.variant, MobVariant::Villager { .. });
        // `this.ambientSoundTime = -this.getAmbientSoundInterval()` (`AbstractVillager`).
        let interval = crate::mobs::ambient::ambient_sound_interval(&mob.variant, !e.passengers.is_empty());
        mob.ambient_sound_time = -interval;
        let offers = match &mut mob.variant {
            MobVariant::Villager { offers, .. } | MobVariant::WanderingTrader { offers, .. } => offers,
            _ => return None,
        };
        let offer = offers.get_mut(index)?;
        offer.uses += 1;
        (offer.xp, offer.reward_exp, is_villager, offer.result.clone())
    };
    if is_villager {
        // `Villager.rewardTradeXp` (`Villager`, 26.3): the orb
        // draw happens first on the villager's stream,
        // `villagerXp += offer.getXp()`, and a level-up applies IMMEDIATELY —
        // 26.3 deleted the 40-tick `updateMerchantTimer`/
        // `increaseProfessionLevelOnUpdate` deferral, so
        // `increaseMerchantCareer` and the REGENERATION 200 land at the trade,
        // and the orb gains 5.
        let mut pop_xp = 3 + server.entity_random(entity_id).map(|rng| rng.next_int(4)).unwrap_or(0);
        let mut levelled = false;
        if let Some(e) = server.entity_of_mut(entity_id) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Villager { level, xp, .. } = &mut mob.variant {
                    *xp += offer_xp;
                    if can_level_up(*level) && *xp >= max_xp_per_level(*level) {
                        levelled = true;
                        pop_xp += 5;
                    }
                }
            }
        }
        if levelled {
            increase_merchant_career(server, entity_id);
            if let Some(regen) = mc_rules::effects::MobEffect::from_name("minecraft:regeneration") {
                let inst = mc_rules::effects::MobEffectInstance::new(regen, 200);
                crate::mobs::apply_effect_mob(server, entity_id, inst);
            }
        }
        if reward_exp {
            crate::entities::spawn_experience_orb_raw(
                server,
                level_id,
                Vec3::new(pos.x, pos.y + 0.5, pos.z),
                pop_xp,
            );
        }
    } else if reward_exp {
        // `WanderingTrader.rewardTradeXp` (`WanderingTrader`):
        // the draw happens only for XP-rewarding offers; no villager XP.
        let pop_xp = 3 + server.entity_random(entity_id).map(|rng| rng.next_int(4)).unwrap_or(0);
        crate::entities::spawn_experience_orb_raw(
            server,
            level_id,
            Vec3::new(pos.x, pos.y + 0.5, pos.z),
            pop_xp,
        );
    }
    Some(result)
}

/// `AbstractVillager.notifyTradeUpdated` (`AbstractVillager`):
/// `VILLAGER_YES`/`VILLAGER_NO` or the wandering trader's
/// `WANDERING_TRADER_YES`/`NO` (`WanderingTrader`), sent through
/// `makeSound` (`LivingEntity`) at `getVoicePitch`. The
/// vanilla `ambientSoundTime > -interval + 20` (`AbstractVillager`):
/// more than 20 ticks since the mob's shared `ambientSoundTime` counter was last
/// reset. An ambient sound (`Mob`) and a hurt also reset it, so the
/// window restarts from either; a sound resets it (`AbstractVillager`).
fn trade_updated_sound(server: &mut beichen_state::ServerState, entity_id: i32, has_result: bool) {
    use beichen_player::entity::living::MobVariant;
    let sound = {
        let Some(e) = server.entity_of_mut(entity_id) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let (yes, no) = match &mob.variant {
            MobVariant::Villager { .. } => ("minecraft:entity.villager.yes", "minecraft:entity.villager.no"),
            MobVariant::WanderingTrader { .. } => {
                ("minecraft:entity.wandering_trader.yes", "minecraft:entity.wandering_trader.no")
            }
            _ => return,
        };
        let interval = crate::mobs::ambient::ambient_sound_interval(&mob.variant, !e.passengers.is_empty());
        if mob.ambient_sound_time <= -interval + 20 {
            return;
        }
        mob.ambient_sound_time = -interval;
        if has_result { yes } else { no }
    };
    let pitch = crate::mobs::voice_pitch(server, entity_id);
    crate::mobs::interact::play_mob_sound(server, entity_id, sound, 1.0, pitch);
}

/// `minecraft:<profession>` → `<profession>` for the trade-set name.
fn short_profession(profession: &str) -> &str {
    profession.rsplit(':').next().unwrap_or(profession)
}

/// `Villager.increaseMerchantCareer` (`Villager`, 26.3):
/// `setVillagerData(withLevel(level + 1))` (the profession is unchanged, so
/// the offers survive) then `updateTrades` — the
/// new level's `TradeSet` is APPENDED to the existing offers
/// (`addOffersFromTradeSet` → `addOffersFromItemListings[WithoutDuplicates]`,
/// `AbstractVillager`), keeping the traded offers and their
/// `uses` in place.
pub fn increase_merchant_career(server: &mut beichen_state::ServerState, entity_id: i32) {
    let new_level = {
        let Some(e) = server.entity_of_mut(entity_id) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager { level, .. } = &mut mob.variant
        else {
            return;
        };
        *level += 1;
        *level
    };
    crate::mobs::villagers::push_villager_data(server, entity_id);
    let set = trader_info(server, entity_id).map(|info| {
        format!(
            "minecraft:{}/level_{}",
            short_profession(&info.profession),
            new_level
        )
    });
    let Some(set) = set else { return };
    let offers = draw_trade_sets(server, entity_id, &[set]);
    if let Some(e) = server.entity_of_mut(entity_id) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager { offers: live, .. } =
                &mut mob.variant
            {
                live.0.extend(offers.0);
            }
        }
    }
    // `updateTrades`' tail: `updateSpecialPrices(getTradingPlayer())`
    // (`Villager`, 26.3) — the new offers carry the reputation
    // and hero-of-the-village reductions too.
    reprice_for_trading_player(server, entity_id);
}

/// `Villager.updateSpecialPrices(getTradingPlayer())` for whoever has this
/// trader's menu open — the tail of `catchUpDemand` (`Villager`),
/// `restock` and `updateTrades` (all 26.3).
pub fn reprice_for_trading_player(server: &mut beichen_state::ServerState, entity_id: i32) {
    let trading = server.players().players.iter().find_map(|(pid, p)| {
        match p.open_menu.as_ref() {
            Some(m) if matches!(m.kind, beichen_menu::MenuKind::Merchant { entity_id: id } if id == entity_id) => {
                Some(*pid)
            }
            _ => None,
        }
    });
    if let Some(player_id) = trading {
        update_special_prices(server, player_id, entity_id);
    }
}

/// The tail of `Villager.updateSpecialPrices` (`Villager`, 26.3):
/// with a trading player and a non-empty list, the trader's menu takes the
/// repriced list (`MerchantMenu.updateSellItem`; `set_merchant_offers` also
/// refreshes the menu's own snapshot) and `sendMerchantOffers` goes out under
/// the menu's container id. A player is trading only while this trader's
/// merchant menu is open, so the packet always targets that menu.
fn send_repriced_offers(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32) {
    let Some(info) = trader_info(server, entity_id) else { return };
    if info.offers.is_empty() {
        return;
    }
    let Some(container_id) = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .and_then(|m| match m.kind {
            beichen_menu::MenuKind::Merchant { entity_id: id } if id == entity_id => Some(m.id),
            _ => None,
        })
    else {
        return;
    };
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        if let Some(menu) = p.open_menu.as_mut() {
            beichen_menu::menus::set_merchant_offers(menu, info.offers.copy(), info.xp, info.level);
        }
    }
    send_offers(server, player_id, container_id, info.level, info.xp);
}

/// `Villager.onReputationEventFrom`'s tail (`Villager`, 26.3):
/// after any reputation event whose source is the trading player (same UUID),
/// the prices are recomputed.
pub fn reprice_for_reputation_source(server: &mut beichen_state::ServerState, entity_id: i32, source: uuid::Uuid) {
    let trading = server.players().players.iter().find_map(|(pid, p)| match p.open_menu.as_ref() {
        Some(m)
            if matches!(m.kind, beichen_menu::MenuKind::Merchant { entity_id: id } if id == entity_id)
                && p.identity.uuid == source =>
        {
            Some(*pid)
        }
        _ => None,
    });
    if let Some(player_id) = trading {
        update_special_prices(server, player_id, entity_id);
    }
}

/// `Villager.updateSpecialPrices(player)` (`Villager`): the
/// player's reputation against this villager discounts every offer by
/// `floor(reputation * priceMultiplier)`; the `hero_of_the_village` effect
/// discounts by `max(floor((0.3 + 0.0625 * amplifier) * baseCostA.count), 1)`.
fn update_special_prices(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32) {
    let Some(uuid) = server.players().players.get(&player_id).map(|p| p.identity.uuid) else {
        return;
    };
    // `this.resetSpecialPrices()` is the first statement of
    // `Villager.updateSpecialPrices` (`Villager`, 26.3): every
    // recompute starts from zero, so a second pass cannot stack a second
    // discount on the first.
    reset_special_prices(server, entity_id);
    let hero = server
        .players().players
        .get(&player_id)
        .and_then(|p| {
            p.effects
                .get(&beichen_combat::health::effect_id("minecraft:hero_of_the_village"))
        })
        .map(|e| e.amplifier);
    let Some(e) = server.entity_of_mut(entity_id) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let beichen_player::entity::living::MobVariant::Villager { gossips, offers, .. } =
        &mut mob.variant
    else {
        return;
    };
    let reputation = gossips.get_reputation(uuid, |_| true);
    if reputation != 0 {
        for offer in offers.0.iter_mut() {
            // `Mth.floor(reputation * offer.getPriceMultiplier())` — float
            // math (`Villager`).
            let reduction = (reputation as f32 * offer.price_multiplier).floor() as i32;
            offer.special_price_diff -= reduction;
        }
    }
    if let Some(amplifier) = hero {
        for offer in offers.0.iter_mut() {
            let modifier = 0.3 + 0.0625 * amplifier as f64;
            let cost_reduction = (modifier * offer.base_cost_a.count as f64).floor() as i32;
            offer.special_price_diff -= cost_reduction.max(1);
        }
    }
    send_repriced_offers(server, player_id, entity_id);
}

/// `Villager.resetSpecialPrices` (`Villager`, 26.3), the first
/// statement of `updateSpecialPrices` (`Villager`). 26.3 no longer
/// resets on trade close (the `stopTrading` override was removed), so prices
/// reset only when `updateSpecialPrices` recomputes them.
pub fn reset_special_prices(server: &mut beichen_state::ServerState, entity_id: i32) {
    let Some(e) = server.entity_of_mut(entity_id) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let beichen_player::entity::living::MobVariant::Villager { offers, .. } = &mut mob.variant
    else {
        return;
    };
    for offer in offers.0.iter_mut() {
        offer.special_price_diff = 0;
    }
}

/// `Villager.customServerAiStep`'s trade reputation half
/// (`Villager`): a completed trade is a `TRADE` reputation
/// event against the trader (`Villager.onReputationEventFrom`,
/// `TRADING` 2) plus the happy-villager entity event (14).
pub fn trade_reputation(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32) {
    let Some(uuid) = server.players().players.get(&player_id).map(|p| p.identity.uuid) else {
        return;
    };
    let Some(e) = server.entity_of_mut(entity_id) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let beichen_player::entity::living::MobVariant::Villager { gossips, .. } = &mut mob.variant
    else {
        return;
    };
    gossips.add(
        uuid,
        beichen_player::entity::gossip::GossipType::Trading,
        2,
    );
    reprice_for_reputation_source(server, entity_id, uuid);
    crate::entities::broadcast_entity_event(server, entity_id, mc_data::entity_event::VILLAGER_HAPPY);
}

/// `ServerPlayer.doTick`'s `containerMenu.stillValid` check
/// (`ServerPlayer`): a menu that is no longer valid is closed
/// (`closeContainer`, then the inventory menu comes back). For a merchant menu
/// the validity is `AbstractVillager.stillValid` (`AbstractVillager`).
pub fn close_if_invalid(server: &mut beichen_state::ServerState, player_id: i32) {
    let (container_id, entity_id) = {
        let Some(p) = server.players().players.get(&player_id) else { return };
        let Some(menu) = p.open_menu.as_ref() else { return };
        let beichen_menu::MenuKind::Merchant { entity_id } = menu.kind else { return };
        (menu.id, entity_id)
    };
    if still_valid(server, player_id, entity_id) {
        return;
    }
    close_merchant_menu(server, player_id, container_id);
}

/// `closeContainer` for a merchant menu: the server-side close, then the
/// `ClientboundContainerClosePacket` (the same pair as the GUI close path).
fn close_merchant_menu(server: &mut beichen_state::ServerState, player_id: i32, container_id: i32) {
    beichen_gameplay_world::inventory::handle_container_close(server, player_id, container_id);
    if let Some(p) = server.players().players.get(&player_id) {
        p.conn.send(wp::ContainerClose::ID, &wp::ContainerClose { container_id });
    }
}

/// `AbstractVillager.teleport` → `stopTrading` (`AbstractVillager`): every teleport of a trader, same
/// level or not, clears its trading player. The trader's merchant menu then closes, as the player's tick would close
/// it once `stillValid` fails (`ServerPlayer.doTick`, `ServerPlayer`). Called before the trader moves.
pub fn stop_trading(server: &mut beichen_state::ServerState, trader: i32) {
    let open = server.players().players.iter().find_map(|(pid, p)| match p.open_menu.as_ref() {
        Some(m) if matches!(m.kind, beichen_menu::MenuKind::Merchant { entity_id } if entity_id == trader) => Some((*pid, m.id)),
        _ => None,
    });
    if let Some((player_id, container_id)) = open {
        close_merchant_menu(server, player_id, container_id);
    }
}

/// `AbstractVillager.stillValid` (`AbstractVillager`): the trader
/// is alive, still in the player's level (`AbstractVillager.teleport` ends the
/// trade), and `Player.isWithinEntityInteractionRange(trader, 4.0)`
/// (`Player`): the distance from the eye to the trader's box
/// (`AABB.distanceToSqr`) is below `(entity_interaction_range + 4.0)²`.
///
/// The `getTradingPlayer() == player` half (`AbstractVillager`) is the port's
/// [`trading_player_of`]: the player whose open merchant menu is this trader. `Villager.mobInteract`
/// refuses to open a second one while a trader is already being traded (`Villager`,
/// `isTrading()`), so at most one player holds the menu and the derived trading player is exact.
/// A click or a trade selection by any other player is therefore invalid, as in vanilla
/// (`ServerGamePacketListenerImpl`).
pub fn still_valid(server: &beichen_state::ServerState, player_id: i32, entity_id: i32) -> bool {
    let Some(p) = server.players().players.get(&player_id) else { return false };
    let Some(trader) = server.entity_of(entity_id) else { return false };
    if trader.removed || trader.level != p.level {
        return false;
    }
    if trading_player_of(&server.players().players, entity_id) != Some(player_id) {
        return false;
    }
    let EntData::Mob(mob) = &trader.data else { return false };
    if mob.living.dead || mob.living.health <= 0.0 {
        return false;
    }
    // `Villager.customServerAiStep` (`Villager`, 26.3): `(offers == null ||
    // offers.isEmpty()) && isTrading()` → `stopTrading()`, which clears the trading player, so
    // `AbstractVillager.stillValid` (`getTradingPlayer() == player`) fails. `offers == null` is
    // the port's `!offers_init` (`AbstractVillager.getOffers`).
    // `MH-105`: reject any entity that converted in place (e.g. `ZombieVillager` or `Witch`)
    // so a stale merchant menu closes immediately and can never accept free trades.
    match &mob.variant {
        beichen_player::entity::living::MobVariant::Villager { offers, offers_init, .. } => {
            if !*offers_init || offers.0.is_empty() {
                return false;
            }
        }
        beichen_player::entity::living::MobVariant::WanderingTrader { .. } => {}
        _ => return false,
    }
    let Some(target_box) = beichen_combat::interaction_range::entity_box(server, entity_id) else { return false };
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return false };
    reach.within_entity(target_box, 4.0)
}
