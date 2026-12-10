#[allow(unused_imports)]
use bytes::Bytes;
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
#[allow(unused_imports)]
use mc_nbt::{Compound, Tag};
#[allow(unused_imports)]
use mc_protocol::item::{DataComponent, ItemStack, Slot};
#[allow(unused_imports)]
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
#[allow(unused_imports)]
use mc_protocol::packets::play_clientbound_world as wp;
#[allow(unused_imports)]
use mc_protocol::{Encode, Identifier};
#[allow(unused_imports)]
use mc_rules::attributes::{self, AttributeMap, EquipmentSlot};
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput, HurtResult};
#[allow(unused_imports)]
use mc_rules::durability;
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, MobEffectInstance, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant::Rand;
#[allow(unused_imports)]
use mc_rules::food::{self, FoodData, FoodTickAction, FoodTickCtx};

#[allow(unused_imports)]
use beichen_player::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::store::EntData;
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::gamerules;

#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::CombatOps as _;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// Death / respawn
// ---------------------------------------------------------------------------

/// `ReplayMarkerListener.extractDeathCauseMeta` — the non-player
/// killer pair: `killer.getType().name()` (`ZOMBIE`) and
/// `killer.getCustomName()` else `killer.getName()`.
///
/// Java reads `source.getCausingEntity()`, then `source.getDirectEntity()`.
/// The port keeps no eid on those queries, so the same two entities resolve
/// from what the death path recorded: the 100-tick `lastHurtByMob` (the living
/// attacker `resolveMobResponsibleForDamage` stored, melee or shot) and the
/// projectile `direct_eid`. `None` when the culprit is a player — the caller
/// writes the player pair instead — or unattributed.
pub(super) fn death_killer_entity(
    server: &ServerState,
    victim: i32,
    source: &DamageSource<'_>,
) -> Option<(String, String)> {
    let recent_mob = server.players().players.get(&victim).and_then(|p| {
        let (attacker, stamp) = p.last_hurt_by_mob?;
        (p.tick_count - stamp <= 100).then_some(attacker)
    });
    let caused_by_player = source.causing.as_ref().is_some_and(|c| c.is_player)
        || recent_mob.is_some_and(|a| server.players().players.contains_key(&a));
    if caused_by_player {
        return None;
    }
    let eid = recent_mob.or(source.direct_eid)?;
    let e = server.entity_of(eid)?;
    let type_name = e.kind.type_name();
    // `EntityType.name()` — the Bukkit enum constant of the registry path.
    let type_enum = type_name.rsplit(':').next().unwrap_or(type_name).to_ascii_uppercase();
    let display = e
        .custom_name
        .clone()
        .map(|t| t.to_plain())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            // `Entity.getName()` = `translatable(getType().getDescriptionId())`.
            let key = format!("entity.{}", type_name.replace(':', "."));
            mc_data::lang::en_us(&key).map(str::to_string).unwrap_or_else(|| type_enum.clone())
        });
    Some((type_enum, display))
}

/// `Player.die` (`Player`) — drops, death message,
/// `player_combat_kill`, experience, `set_health(0)` to the client.
/// The `on_death_ctx` hook runs after the drop list is captured but before
/// items scatter; its [`DeathOutcome`](beichen_state::hooks::DeathOutcome)
/// suppresses the scatter and/or the public chat broadcast (Meetups
/// death-chest scenarios + kill feed).
pub fn die(server: &mut ServerState, eid: i32, source: &DamageSource<'_>) {
    // `LivingEntity.die` (LivingEntity): a sleeper stops sleeping first.
    if server.players().players.get(&eid).is_some_and(|p| p.sleeping_pos.is_some()) {
        server.stop_sleeping(eid);
    }
    // `LivingEntity.die` (`LivingEntity`) stops any active use after the sleep stop.
    stop_using_item(server, eid);
    server.bedrock_on_player_death(eid);
    // 1) Mark dead.
    server.replay_record_death(eid);
    let death_dimension = server
        .players().players
        .get(&eid)
        .map(|p| server.level(p.level).dimension.clone());
    let (name, pos) = {
        server.mob_ai_players_changed();
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        // `ServerPlayer.die` → `resetStat(TIME_SINCE_DEATH)` /
        // `resetStat(TIME_SINCE_REST)` (`ServerPlayer`).
        p.stats.reset_on_death();
        p.dead = true;
        p.experience_consumed = false;
        // `Player.die` → `setLastDeathLocation(Optional.of(GlobalPos.of(
        // this.level().dimension(), this.blockPosition())))` (`Player`,
        // `ServerPlayer`): the dimension AND the block position at the
        // moment of death, shipped in `ClientboundRespawnPacket`.
        p.last_death_location = death_dimension.map(|dimension| wp::GlobalPos {
            dimension,
            pos: block_pos_of(p.pos),
        });
        // `ServerPlayer.die` → `connection.markClientUnloadedAfterDeath`
        // (`ServerPlayer` → `ServerGamePacketListenerImpl`).
        p.waiting_for_respawn = true;
        p.health = 0.0;
        p.meta_dirty = true;
        // `ServerPlayer.die` → `this.clearFire()` (`ServerPlayer`) and
        // `Player.die` → `this.clearFire()` (`Player`). `clearFire` is
        // `setRemainingFireTicks(min(0, remaining))` (`Entity`) —
        // SILENT: the extinguish sound belongs to
        // `playEntityOnFireExtinguishedSound`, which vanilla
        // calls from `applyEffectsFromBlocks` when the fire went out during the
        // tick (`Entity`): `tick_env` decides it against the
        // `wasOnFire` it read before the lava hurt that led here.
        p.fire_ticks = 0;
        p.shared_flag_bits &= !beichen_player::shared_flags::ON_FIRE;
        p.pose = beichen_player::pose::DYING;
        p.meta_dirty = true;
        (p.identity.name.clone(), p.pos)
    };
    // `ServerPlayer.die` (`ServerPlayer`): remove owned ender pearls when `ender_pearls_vanish_on_death` is on.
    if gamerules::get_bool(&server.core().gamerules, "ender_pearls_vanish_on_death") {
        let pearls: Vec<i32> = server
            .worlds().levels
            .iter()
            .flat_map(|l| l.entities.iter())
            .filter(|e| {
                !e.removed
                    && matches!(
                        &e.data,
                        EntData::Throwable {
                            kind: beichen_player::entity::store::ThrowableKind::EnderPearl,
                            owner: Some(o),
                            ..
                        } if *o == eid
                    )
            })
            .map(|e| e.eid)
            .collect();
        for pearl_eid in pearls {
            server.remove_entity_with_cause(
                pearl_eid,
                beichen_player::entity::store::RemovalCause::Discard,
            );
        }
    }
    // `this.gameEvent(GameEvent.ENTITY_DIE)` (`ServerPlayer`) with the
    // catalyst hits resolved at once (`CatalystListener.handleGameEvent`,
    // `SculkCatalystBlockEntity`). The reward is the player's
    // level-based experience (`min(level * 7, 100)` unless keep-inventory,
    // the same figure as the death orb below).
    {
        let level = server.player_level(eid);
        let reward = if death_scatters(server, eid) {
            server.players().players.get(&eid).map(|p| (p.xp_level * 7).min(100)).unwrap_or(0)
        } else {
            0
        };
        let hits = server.sculk_catalyst_post_collect(
            level,
            beichen_world::game_event::GameEvent::ENTITY_DIE,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        let mut consumed = false;
        for hit in hits {
            if consumed {
                break;
            }
            consumed = server.sculk_catalyst_apply_hit(level, hit, reward, true);
        }
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.experience_consumed = consumed;
        }
    }
    // 2) Capture the drop list BEFORE the mode sees it — death-chest
    //    scenarios consume these stacks instead of scattering them. Bukkit
    //    parity: `PlayerDeathEvent.getDrops()` is empty under
    //    `keep_inventory` (rounds run with it false — Java
    //    `MeetupsGame` flips the venue rule at round start).
    let scatter = death_scatters(server, eid);
    // `Player.dropEquipment` (`Player`) runs
    // `destroyVanishingCursedItems()` BEFORE `inventory.dropAll()`
    // : every stack carrying an enchantment whose effects include
    // `PREVENT_EQUIPMENT_DROP` — i.e. `minecraft:vanishing_curse` — is
    // REMOVED from the inventory and never scattered. Vanishing is per-item,
    // not per-slot, so it is applied to the captured drop list here and the
    // cursed slots are cleared before the scatter below.
    let mut drops: Vec<ItemStack> = Vec::new();
    if scatter {
        // `Inventory.dropAll` order (`Inventory`): items 0..36
        // (hotbar 0-8 = flats 36..44, then main 9-35), then
        // `EntityEquipment.dropAll` in `EquipmentSlot` ordinal order
        // (`EntityEquipment`, `EquipmentSlot`): offhand
        // (flat 45), feet (8), legs (7), chest (6), head (5). BODY and SADDLE
        // are not modelled for players. Flats 0..4 are the transient craft
        // mirror, not part of `dropAll`; a stack there is still scattered after
        // the vanilla set so no item is lost.
        let order: Vec<usize> = (36..45).chain(9..36).chain([45, 8, 7, 6, 5]).chain(0..5).collect();
        let mut cursed_curse = Vec::new();
        if let Some(p) = server.players().players.get(&eid) {
            for &idx in &order {
                match p.inventory.slots[idx].0.as_ref() {
                    Some(stack) if prevents_equipment_drop(stack) => cursed_curse.push(idx),
                    Some(stack) => drops.push(stack.clone()),
                    None => {}
                }
            }
        }
        if !cursed_curse.is_empty() {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                for idx in &cursed_curse {
                    p.inventory.slots[*idx] = Slot(None);
                }
            }
        }
    }

    // 3) `GameMode::on_death_ctx` (`PlayerDeathEvent` position) — killer
    //    resolved via `last_attacker` (player-attack sources only mark
    //    `causing_is_player`; the *which* lives on the victim record).
    //    When `game` is checked out (host-driven damage inside the mode's
    //    own `on_tick` → `die`), the event is parked in
    //    `pending_death_events` and the mode drains it next tick.
    // `getKillCredit` → `lastHurtByPlayer` (LivingEntity):
    // the recorded attacker only counts while its memory is alive —
    // `lastHurtByPlayerMemoryTime` counts down from 100 and clears the
    // reference (LivingEntity). Outside the 100-tick window
    // (or once the attacker logged off) the kill is unattributed, same
    // as vanilla — a stale mark must not credit an old skirmish for a
    // later environmental death.
    let killer = server
        .players_mut().last_attacker
        .remove(&eid)
        .filter(|(_, tick)| server.core().tick_count.saturating_sub(*tick) < 100)
        .map(|(att, _)| att)
        .filter(|&att| server.players().players.contains_key(&att));
    // `ServerPlayer.die` → `awardStat(Stats.ENTITY_KILLED_BY.get(killer.getType()))`
    // (`ServerPlayer`): the CAUSING entity's type (the mob, not the
    // projectile it fired) and only when there is one. This runs inside
    // `ServerPlayer.die`, before the `resetStat` lines above in our port's
    // order, so it cannot be lost to `reset_on_death` (a different stat).
    if let Some(ty) = source.causing.as_ref().and_then(|c| c.entity_type_name) {
        server.award_killed_by(eid, ty, 1);
    }
    // `ServerPlayer.die` (ServerPlayer): the victim's death count, then the killer's kill score.
    beichen_state::scoreboard::player_died(server.players_mut(), &name);
    if let Some(k) = killer {
        beichen_state::scoreboard::award_kill(server.players_mut(), k, eid);
    }
    // Advancement triggers for the death: the credited player's `PLAYER_KILLED_ENTITY`, and the
    // victim's `ENTITY_KILLED_PLAYER` with the causing entity (`Entity`).
    server.adv_player_died(eid, killer, source);
    // `ReplayMarkerListener.plainDeathMessage`: the vanilla death
    // message as plain text. Step 5 broadcasts this same component, so it is
    // built once here and reused there.
    // `CombatTracker.getDeathMessage` (`ServerPlayer.die`, `ServerPlayer`) reads the tracker before
    // `recheckStatus` clears it. The victim and the kill credit are display names (`Entity.getDisplayName`).
    let victim = crate::combat_tracker_support::entity_name_of(server, eid).unwrap_or_else(|| {
        mc_rules::combat_tracker::EntityName {
            type_id: "minecraft:player".to_string(),
            uuid: uuid::Uuid::nil(),
            name: mc_protocol::text::Text::literal(name.clone()),
            player_name: Some(name.clone()),
        }
    });
    // `DamageSource.getLocalizedDeathMessage` with no causing or direct entity names `victim.getKillCredit()`: the last
    // player attacker, else the last mob that hurt the victim (`LivingEntity.getKillCredit`, `LivingEntity`).
    let credit = killer.or_else(|| {
        server.players().players.get(&eid).and_then(|p| {
            let (mob, stamp) = p.last_hurt_by_mob?;
            (p.tick_count - stamp <= 100).then_some(mob)
        })
    });
    let kill_credit = credit.and_then(|k| crate::combat_tracker_support::entity_name_of(server, k));
    let tracker = server.players().players.get(&eid).map(|p| p.combat.clone()).unwrap_or_default();
    let msg = tracker.death_message(&victim, kill_credit.as_ref());
    let mut outcome = beichen_state::hooks::DeathOutcome::default();
    // Masked: `DeathInfo` is only built (and `pending_death_events` only
    // fed) when the mode overrides `on_death_ctx`.
    if server.listens(beichen_state::hooks::EventKind::DeathCtx) {
        let death_message = Some(msg.to_plain()).filter(|m| !m.trim().is_empty());
        // `ReplayMarkerListener.extractDeathCauseMeta`: the
        // causing entity, then the direct entity; player kills use `killer`.
        let (killer_type, entity_killer_name) = match killer {
            Some(_) => (None, None),
            None => match death_killer_entity(server, eid, source) {
                Some((ty, name)) => (Some(ty), Some(name)),
                None => (None, None),
            },
        };
        let info = beichen_state::hooks::DeathInfo {
            victim: eid,
            killer,
            cause: source.ty.name,
            pos,
            drops: drops.clone(),
            death_message_component: death_message.as_ref().map(|_| msg.clone()),
            death_message,
            killer_type,
            killer_name: entity_killer_name,
            deferred_line: false,
        };
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            outcome = g.on_death_ctx(server.as_host_ops_mut(), info);
        } else {
            server.players_mut().pending_death_events.push(info);
        }
        let _ = server.swap_game_slot(g);
    }

    // 4) The death screen and the death chat line (`ServerPlayer.die`, `ServerPlayer`): both go out
    //    before `dropAllDeathLoot`, the death-count score and the XP below. The death screen goes to the victim
    //    alone (`this.connection.send`); with `showDeathMessages` off it carries `CommonComponents.EMPTY`.
    //    `suppress_message` kills only the public chat line (the mode's kill feed replaces it). `msg` was built
    //    above for the replay marker's `death_message` (`ReplayMarkerListener`).
    let show_death_messages = gamerules::get_bool(&server.core().gamerules, gamerules::rules::SHOW_DEATH_MESSAGES);
    if let Some(p) = server.players().players.get(&eid) {
        let message = if show_death_messages { msg.clone() } else { mc_protocol::text::Text::literal("") };
        p.conn.send(wp::PlayerCombatKill::ID, &wp::PlayerCombatKill { player_id: eid, message });
    }
    if show_death_messages && !outcome.suppress_message {
        broadcast_death_message(server, eid, msg);
    }

    // 5) Drops — `ServerPlayer.die` → `dropAllDeathLoot` (`ServerPlayer`) → `Player.dropEquipment`
    //    (`Player`): the inventory scatters unless `keep_inventory`, a spectator's death drops nothing,
    //    or the mode consumed the stacks (`getDrops().clear()` in Meetups death-chest scenarios). The cursor and the
    //    2x2 grid are not part of it: they drop when `PlayerList.respawn` removes this player (`respawn_with`).
    let mode_consumed = outcome.suppress_drops;
    let final_drops = outcome.drops.unwrap_or(drops);
    if scatter {
        // `Inventory.dropAll` (`Inventory`): each stack's origin and velocity come from the player (its eye,
        // its own `Entity.random`), drawn before any slot is cleared, so no lookup after a stack has left the inventory
        // can lose it. Mode-consumed stacks draw nothing.
        let (level, scattered) = {
            let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
            let level = p.level;
            let scattered: Vec<_> = if mode_consumed {
                Vec::new()
            } else {
                final_drops.into_iter().filter(|s| s.count > 0).map(|s| (beichen_state::entity_util::inventory_drop(p), s)).collect()
            };
            for s in p.inventory.slots.iter_mut() {
                *s = Slot(None);
            }
            p.inventory.dirty.extend(0..46);
            p.sync_inventory();
            (level, scattered)
        };
        for (drop, stack) in scattered {
            server.drop_inventory_stack(level, drop, stack);
        }
    }
    // XP — `dropExperience` (`LivingEntity`) with `isAlwaysExperienceDropper` (`Player`):
    // the orbs of `getBaseExperienceReward` (`Player`), `min(level * 7, 100)` unless the death is
    // scatter-free (keep-inventory or a spectator). A scatter-free death keeps the level, progress and total until the
    // respawn: `restoreFrom` transfers them (`ServerPlayer`).
    {
        let Some(p) = server.players().players.get(&eid) else { return };
        let default_xp = if scatter && !p.experience_consumed { (p.xp_level * 7).min(100) } else { 0 };
        let xp_reward = outcome.dropped_xp.unwrap_or(default_xp).max(0);
        if xp_reward > 0 {
            let (pos, lvl) = (p.pos, p.level);
            server.spawn_experience_orb(lvl, pos, xp_reward);
        }
    }
    if scatter {
        // The orbs carry the experience now. Clear it before the corpse can
        // be saved or an immediate respawn can retain it as a spectator.
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        p.xp_progress = 0.0;
        p.xp_level = 0;
        p.xp_total = 0;
        p.sync_xp();
    }

    // 6) Death animation + health sync. `entity_event` 3 = death pose
    //    (`LivingEntity.handleEntityEvent` case 3 → `deathTime = 300`);
    //    the death screen itself is driven by `player_combat_kill`.
    server.broadcast_entity_event(eid, mc_data::entity_event::DEATH);
    // `ServerPlayer.die` → `this.getCombatTracker().recheckStatus()` (`ServerPlayer`,
    // 26.3, after the `broadcastEntityEvent(this, 3)`). The player is dead, so
    // `alive` is false and an open combat window ends now (`PlayerCombatEnd`). 26.3
    // `LivingEntity.die` no longer calls it (`LivingEntity`); `LivingEntity.remove`
    // calls it instead, which has no client-visible effect for non-players.
    crate::combat_tracker_support::recheck_combat(server, eid, false);
    // The 0-health `update_health` is NOT sent here. `ServerPlayer.doTick`
    // sends it at the END of the tick, AFTER `foodData.tick`
    // (`ServerPlayer` vs), and a death drains saturation in
    // that food tick — so a snapshot taken here carries the pre-drain value
    // (the `lava` scenario read 2 where vanilla sends 1). The dead-player early
    // return in `tick_player` sends it through the same gate instead, which
    // also covers a death from outside the tick (`/kill`).
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.meta_dirty = true;
    }

    // 7) `immediate_respawn` gamerule → skip the death screen. The respawn is sent from
    //    `tick_player`'s dead branch, after `sync_health_if_changed` has sent the 0-health
    //    `update_health`: respawning here would reset health to 20 before that end-of-tick sync,
    //    so the client never sees health 0. Purpur 26.3 sends it (`health [0, 20]`,
    //    `docs/perf/uhc-soak-2026-11-23.md`).
}

/// The public death chat line, routed by the victim's team `deathMessageVisibility` (`ServerPlayer.die`,
/// `ServerPlayer`): no team or `ALWAYS` → everyone (`PlayerList.broadcastSystemMessage`);
/// `HIDE_FOR_OTHER_TEAMS` → the victim's teammates, the victim excluded (`broadcastSystemToTeam`,
/// `PlayerList`); `HIDE_FOR_OWN_TEAM` → every player on a different team, which also leaves the victim
/// out (`broadcastSystemToAllExceptTeam`, `PlayerList`); `NEVER` → nobody.
pub(super) fn broadcast_death_message(server: &ServerState, victim: i32, msg: mc_protocol::text::Text) {
    use mc_protocol::packets::play_clientbound_ui::{SystemChat, TeamVisibility};
    let Some(subject) = server.players().players.get(&victim) else { return };
    let victim_team = server.players().scoreboard.team_of(&subject.identity.name);
    let team = victim_team.map(|(name, _)| name);
    let visibility = victim_team.map(|(_, t)| t.death_message_visibility).unwrap_or(TeamVisibility::Always);
    let mut body = Vec::with_capacity(64);
    SystemChat { content: msg, overlay: false }.encode(&mut body);
    let frame = beichen_net::frame_one(SystemChat::ID, &body, server.play_threshold());
    for (&eid, p) in server.players().players.iter() {
        // SuperVanish's GeneralListener.onPlayerDeath / Broadcast.announceSilentDeath:
        // staff who can see a vanished victim still get the line, subject to vanilla's team rule.
        if subject.hidden_by_default && p.hides_entity(victim) {
            continue;
        }
        let member_of = server.players().scoreboard.team_of(&p.identity.name).map(|(name, _)| name);
        let receives = match visibility {
            TeamVisibility::Always => true,
            TeamVisibility::Never => false,
            TeamVisibility::HideForOtherTeams => eid != victim && member_of == team,
            TeamVisibility::HideForOwnTeam => member_of != team,
        };
        if receives {
            p.conn.send_frame(&frame);
        }
    }
}


/// `ServerPlayer.die` runs `dropAllDeathLoot` only for a non-spectator (`ServerPlayer`), and
/// `Player.dropEquipment` (`Player`) skips the inventory under `keepInventory`: this gates the scatter and
/// the death orb's `Player.getBaseExperienceReward` (`Player`).
pub(super) fn death_scatters(server: &ServerState, eid: i32) -> bool {
    let keep = gamerules::get_bool(&server.core().gamerules, gamerules::rules::KEEP_INVENTORY);
    !keep && server.players().players.get(&eid).is_some_and(|p| p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
}

/// `EnchantmentHelper.has(stack, EnchantmentEffectComponents.PREVENT_EQUIPMENT_DROP)`
/// (`Player.destroyVanishingCursedItems`, `Player`; `Mob.dropCustomDeathLoot`,
/// `Mob`; `AbstractHorse.dropEquipment`, `AbstractHorse`): an ACTIVE
/// enchantment of the stack whose definition declares the `minecraft:prevent_equipment_drop`
/// effect. Vanilla iterates only the `enchantments` component
/// (`EnchantmentHelper.runIterationOnItem`, `EnchantmentHelper`) and tests
/// the effect component, not the enchantment's name; an enchanted book's `stored_enchantments`
/// are the recipes it holds, not effects on the book itself, so a stored Vanishing book is an
/// ordinary item and drops.
pub fn prevents_equipment_drop(stack: &ItemStack) -> bool {
    let Some(DataComponent::Enchantments(list)) = stack.patch.get(mc_data::components::ENCHANTMENTS) else {
        return false;
    };
    let reg = mc_rules::enchant::active_registry();
    list.iter().any(|(id, level)| {
        *level > 0
            && reg
                .name_of(*id)
                .and_then(|name| reg.get(name))
                .is_some_and(|def| def.effects.get("minecraft:prevent_equipment_drop").is_some())
    })
}


/// `kill_player` — `/kill` + `minecraft:generic_kill` path
/// (`ServerPlayer.kill` → `hurtServer(genericKill, Float.MAX_VALUE)`).
pub fn kill_player(server: &mut ServerState, eid: i32) {
    if server.players().players.get(&eid).map(|p| p.dead).unwrap_or(true) {
        return;
    }
    let src = mk_simple_source("minecraft:generic_kill");
    hurt_player(server, eid, src, f32::MAX, None);
}

