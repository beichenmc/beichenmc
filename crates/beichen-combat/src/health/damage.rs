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
// Damage entry point — `hurtServer`
// ---------------------------------------------------------------------------

/// One committed player health change, for the test diagnostic ring
/// (`Server::player_damage_log`).
///
/// This is the only way a test can name *what* hurt a player: the port models
/// damage as a pure function (`hurt_player_full` → `HurtResult`) and keeps no
/// `lastDamageSource` on the player, so without this a failing damage test can
/// only report the delta and guess at the cause.
pub use beichen_state::misc_state::{PLAYER_DAMAGE_LOG_CAP, PlayerDamageEvent};

/// Append one event to the bounded ring (oldest dropped at the cap).
pub(super) fn record_player_damage(server: &mut ServerState, event: PlayerDamageEvent) {
    if server.players().player_damage_log.len() < PLAYER_DAMAGE_LOG_CAP {
        server.players_mut().player_damage_log.push(event);
    } else {
        server.players_mut().player_damage_log.remove(0);
        server.players_mut().player_damage_log.push(event);
    }
}

/// Whether `LivingEntity.hurtServer` drops this hit before Paper builds its
/// `EntityDamageEvent`.
///
/// Paper builds the event inside the invulnerability-window branches
/// (`paper-server/patches/sources/LivingEntity`,
/// "only call damage event when actuallyHurt will be called"), so the
/// early-outs ahead of it never reach a plugin: a dead victim
/// (`LivingEntity`), fire damage on a fire-resistant victim
///  and the window's `damage <= lastHurt` drop while
/// `damageCooldownTime > 10` (`LivingEntity`, compared on the raw amount: Paper
/// moves the blocking/freeze/helmet adjustments into the event). The damage
/// pipeline (`damage::hurt`) still applies every one of these; this only
/// decides whether the mode/plugin hook runs. A continuous source
/// (suffocation, border, lava) lands once per window, so it reaches the hook
/// once per 10 ticks, not every tick.
pub fn dropped_before_damage_event(
    source: &DamageSource<'_>,
    amount: f32,
    dead: bool,
    fire_resistance: bool,
    damage_cooldown_time: i32,
    last_hurt: f32,
) -> bool {
    dead
        || (fire_resistance && source.is("is_fire"))
        || (damage_cooldown_time > 10 && !source.is("bypasses_cooldown") && amount <= last_hurt)
}

/// `LivingEntity.hurtServer` → `actuallyHurt` for a player victim.
/// `extra_knockback` — an optional explicit push override (explosions) that
/// bypasses the direction math.
pub fn hurt_player(
    server: &mut ServerState,
    eid: i32,
    source: DamageSource<'_>,
    amount: f32,
    extra_knockback: Option<Vec3>,
) {
    hurt_player_full(server, eid, source, amount, extra_knockback, None);
}

/// `hurt_player` + attacker eid attribution — the mode's
/// `EntityDamageByEntityEvent` arm + `die`'s killer resolution read it.
/// Returns the vanilla `hurtServer` boolean (`HurtResult.success`): `false` when the hit was
/// refused outright (creative/spectator, dead, unloaded client, gamerule, a vetoed damage
/// event) or swallowed by the invulnerability window or a shield.
pub fn hurt_player_with_attacker(
    server: &mut ServerState,
    eid: i32,
    source: DamageSource<'_>,
    amount: f32,
    extra_knockback: Option<Vec3>,
    attacker: Option<i32>,
) -> bool {
    hurt_player_full(server, eid, source, amount, extra_knockback, attacker).is_some_and(|r| r.success)
}

/// Whether `source` is a player melee attack whose held weapon supplies
/// armor-effectiveness / Breach components (`CombatRules.getDamageAfterAbsorb`).
#[inline]
pub fn is_melee_weapon_source(source: &DamageSource<'_>) -> bool {
    source.ty.is_type("minecraft:player_attack")
        || source.ty.is_type("minecraft:mace_smash")
        || source.ty.is_type("minecraft:spear")
}

/// Whether `amount` is a valid positive finite damage value for `hurt_player_full`.
#[inline]
pub fn is_valid_player_damage(amount: f32) -> bool {
    amount.is_finite() && amount > 0.0
}

/// `source.getWeaponItem()` for a melee hit (`Player.getWeaponItem`, `Player`): the attacker's selected
/// stack, whose components `CombatRules.getDamageAfterAbsorb` reads for Breach (`CombatRules`). Only the
/// melee sources (`player_attack`, `mace_smash`, `spear`) take the attacker's own weapon here.
pub fn melee_weapon_components(
    server: &ServerState,
    source: &DamageSource<'_>,
    attacker: Option<i32>,
) -> Option<mc_nbt::Compound> {
    if !is_melee_weapon_source(source) {
        return None;
    }
    let p = server.players().players.get(&attacker?)?;
    let stack = p.inventory.slots[36 + p.inventory.selected as usize].0.clone()?;
    Some(crate::combat::weapon_components(&server.core().enchantments, &stack))
}

pub fn hurt_player_full(
    server: &mut ServerState,
    eid: i32,
    source: DamageSource<'_>,
    amount: f32,
    extra_knockback: Option<Vec3>,
    attacker: Option<i32>,
) -> Option<HurtResult> {
    hurt_player_with_swing(server, eid, source, amount, extra_knockback, attacker, None)
}

pub(crate) fn hurt_player_with_swing(
    server: &mut ServerState,
    eid: i32,
    source: DamageSource<'_>,
    amount: f32,
    extra_knockback: Option<Vec3>,
    attacker: Option<i32>,
    swing: Option<(bool, f32)>,
) -> Option<HurtResult> {
    // Creative/spectator invulnerability (`isInvulnerableTo` subset —
    // `GameMode.isCreative` ignores everything but void/kill).
    let (gamemode, dead, client_loaded) = {
        let p = server.players().players.get(&eid)?;
        (p.gamemode, p.dead, p.has_client_loaded())
    };
    // `LivingEntity.hurtServer` (`LivingEntity`): dead/dying
    // entities reject damage entirely. Without this gate an already-dead
    // body in survival mode kept absorbing environment damage (border,
    // lava, fire) and re-ran `die` — a second `on_death_ctx` per corpse
    // (observed: DIAG-death fired twice, duplicating stats/chests).
    if dead {
        return None;
    }
    // `Player.hurtServer` (`Player`): `abilities.invulnerable` (set
    // for creative AND spectator by `GameType.updatePlayerAbilities`) refuses
    // every source that lacks `BYPASSES_INVULNERABILITY`, so a spectator still
    // takes `/kill` (`generic_kill`) and void damage, exactly like vanilla.
    // `ServerPlayer.isInvulnerableTo` (`ServerPlayer`):
    // `super || (changingDimension && !ENDER_PEARL) || !hasClientLoaded()`.
    // `hasClientLoaded` is a separate OR — `DamageTypeTags.BYPASSES_INVULNERABILITY`
    // only skips `Entity.permanentlyInvulnerable` in `isInvulnerableToBase`
    // (`Entity`), so `/kill` (generic_kill) and void are
    // also ignored until the client has loaded (or the 60-tick fallback).
    if !client_loaded {
        return None;
    }
    // `Player.hurtServer` (Player): the difficulty scaling of a source that scales (mob melee, mob
    // projectiles), then `damage == 0 ? false : super.hurtServer` (Player). `hurt` itself does not scale.
    let amount = damage::scale_player_damage(amount, &source, difficulty_damage(server));
    if !is_valid_player_damage(amount) {
        return None;
    }
    let abilities_invulnerable = gamemode == beichen_player::GAMEMODE_CREATIVE
        || gamemode == beichen_player::GAMEMODE_SPECTATOR;
    let bypasses_creative = source.ty.is("bypasses_invulnerability")
        || source.ty.is("is_void")
        || source.ty.is_type("minecraft:generic_kill");
    if abilities_invulnerable && !bypasses_creative {
        return None;
    }

    // Resolve player attribution before the PvP and friendly-fire gates so
    // any player-caused damage honors `gamerules::rules::PVP` and team rules.
    let mut source = source;
    if let Some(att) = attacker {
        if server.players().players.contains_key(&att) {
            source.causing_is_player = true;
        }
    }

    // Gamerule gates (`Player.hurtServer` uses `getGameRules().getBoolean`):
    // fall damage, fire damage, drowning damage, pvp.
    let ty = source.ty.name;
    // `ServerPlayer.hurtServer` (`ServerPlayer`) refuses any source whose causing entity is a player, arrows
    // owned by one included, while the level's PvP flag is off (`ServerLevel.isPvpAllowed`, `ServerLevel`).
    let pvp_refused = source.causing_is_player && !gamerules::get_bool(&server.core().gamerules, gamerules::rules::PVP);
    let rule_off = pvp_refused || match ty.strip_prefix("minecraft:").unwrap_or(ty) {
        "fall" => !gamerules::get_bool(&server.core().gamerules, gamerules::rules::FALL_DAMAGE),
        "in_fire" | "on_fire" | "lava" | "hot_floor" | "campfire" => {
            !gamerules::get_bool(&server.core().gamerules, gamerules::rules::FIRE_DAMAGE)
        }
        "drown" => !gamerules::get_bool(&server.core().gamerules, gamerules::rules::DROWNING_DAMAGE),
        "freeze" => !gamerules::get_bool(&server.core().gamerules, "freeze_damage"),
        _ => false,
    };
    if rule_off {
        return None;
    }
    // `Player.canHarmPlayer` (`Player`): a player-targeted hit
    // from a teammate is refused outright while that team has friendly fire
    // off. Vanilla reaches it through `ServerPlayer.hurtServer`'s
    // `canHarmPlayer` arm for direct PvP; the port routes arrows and spear
    // stabs through `Scoreboard::can_harm` already, so the melee/damage path
    // is the one place left.
    if source.causing_is_player {
        if let Some(att) = attacker {
            let pair = server
                .players().players
                .get(&att)
                .map(|a| a.identity.name.clone())
                .zip(server.players().players.get(&eid).map(|v| v.identity.name.clone()));
            if let Some((a, v)) = pair {
                if !server.players().scoreboard.can_harm(&a, &v) {
                    return None;
                }
            }
        }
    }
    // GameMode `EntityDamageEvent` hook — after creative/gamerule gates,
    // before the armor pipeline consumes `amount` (Meetups strips PvP
    // during grace, cancels lobby damage, counts duel damage). Paper fires it
    // only for a hit `hurtServer` will apply ([`dropped_before_damage_event`]).
    // Masked: `DamageInfo` is only built when the mode overrides
    // `on_damage_ctx` (default = allow).
    let mut amount = amount;
    let reaches_event = {
        let p = server.players().players.get(&eid)?;
        !dropped_before_damage_event(
            &source,
            amount,
            false,
            p.effects.contains_key(&effect_id("minecraft:fire_resistance")),
            p.damage_cooldown_time,
            p.last_hurt,
        )
    };
    let damage_info = |amount| beichen_state::hooks::DamageInfo {
        victim: eid,
        attacker,
        cause: ty,
        // A melee swing names the attacker directly, not a separate entity.
        direct_entity_type: source.direct_type_name,
        direct_eid: source.direct_eid,
        amount,
    };
    if reaches_event && server.listens(beichen_state::hooks::EventKind::DamageCtx) {
        let mut g = server.take_game_slot();
        let mut allowed = true;
        let mut info = damage_info(amount);
        if let Some(g) = g.as_mut() {
            allowed = g.on_damage_ctx(server.as_host_ops_mut(), &mut info);
        } else {
            tracing::warn!("damage with game mode checked out — mode hook skipped (victim eid {eid}, cause {ty})");
        }
        let _ = server.swap_game_slot(g);
        if !allowed {
            return None;
        }
        // `event.setDamage` — mode/scenario edits feed the armor pipeline.
        amount = info.amount.max(0.0);
    }
    // Re-read health and dead state after `on_damage_ctx` (matching `absorption`
    // below) so hook-side heals, partial damage, or kills are preserved and never
    // clobbered by a stale pre-hook snapshot.
    let (mut health, dead_after_hook) = {
        let p = server.players().players.get(&eid)?;
        (p.health.max(0.0), p.dead)
    };
    if dead_after_hook {
        return None;
    }
    // `LivingEntity.hurtServer` (LivingEntity): a sleeper wakes once the
    // hurt is past its early-outs (invulnerable, dead, fire resistance on fire), before
    // the damage is computed. The stand-up moves the body, so re-read its place.
    if server.players().players.get(&eid)?.sleeping_pos.is_some() {
        server.stop_sleeping(eid);
    }
    let (pos, yaw) = {
        let p = server.players().players.get(&eid)?;
        (p.pos, p.y_rot)
    };
    // Build `HurtInput` — armor pieces carry their component compounds so
    // enchantment protection / thorns resolve. The guard boxes the per-slot
    // `minecraft:enchantments`-shaped compounds the pipeline reads; it must
    // outlive the `armor_pieces` borrow (both live until `damage::hurt`).
    let reg_arc = server.core().enchantments.clone();
    let guard = armor_piece_guard(&reg_arc, server.players().players.get(&eid)?);
    let armor_pieces = armor_pieces_for(server.players().players.get(&eid)?, &guard);
    // Blocking item: the stack in `use_item_stack` while a use is active
    // (`LivingEntity.getItemBlockingWith` — the used item iff it has
    // `blocks_attacks`; `blockElapsed` = `getTicksUsingItem`).
    let (is_using_item, block_elapsed, mut blocks_attacks) = {
        let p = server.players().players.get(&eid)?;
        let (using, elapsed, stack) = match &p.use_item_stack {
            Some(s) => (true, (p.use_item_duration - p.use_item_remaining).max(0), Some(s)),
            None => (false, 0, None),
        };
        let ba = stack.and_then(|s| {
            if s.patch.removed().contains(&mc_data::components::BLOCKS_ATTACKS) {
                return None;
            }
            beichen_menu::defaults::for_item(s.item)
                .patch
                .get("minecraft:blocks_attacks")
                .and_then(damage::parse_blocks_attacks)
        });
        let max_ms = server.core().knobs.beichen.combat.shield_lag_compensation_max_ms;
        let elapsed = if max_ms > 0 {
            elapsed + (p.keepalive.latency.max(0) / 2).min(max_ms) / 50
        } else {
            elapsed
        };
        (using, elapsed, ba)
    };
    let victim = server.entity_knobs(eid);
    if victim.base != beichen_paper::KnobBase::Vanilla {
        if let Some(b) = &mut blocks_attacks {
            b.block_delay_seconds = victim.paper_world.shield_blocking_delay as f32 / 20.0;
        }
    }
    let absorption = server.players().players.get(&eid).map(|p| p.absorption).unwrap_or(0.0);
    let damage_cooldown = server.players().players.get(&eid).map(|p| p.damage_cooldown_time).unwrap_or(0);
    let last_hurt = server.players().players.get(&eid).map(|p| p.last_hurt).unwrap_or(0.0);
    let (armor, toughness) = {
        let p = server.players_mut().players.get_mut(&eid)?;
        (
            p.attributes.value("armor") as f32,
            p.attributes.value("armor_toughness") as f32,
        )
    };
    let resistance_amplifier = server
        .players().players
        .get(&eid)
        .and_then(|p| p.effects.get(&effect_id("minecraft:resistance")))
        .map(|i| i.amplifier);
    let fire_resistance = server
        .players().players
        .get(&eid)
        .map(|p| p.effects.contains_key(&effect_id("minecraft:fire_resistance")))
        .unwrap_or(false);
    let mut rng = McRand(server.game_rng());
    let melee_weapon = melee_weapon_components(server, &source, attacker);
    let mut input = HurtInput {
        damage: amount,
        source: source.clone(),
        invulnerable: false,
        dead: health <= 0.0,
        fire_resistance,
        sleeping: false,
        damage_cooldown_time: damage_cooldown,
        last_hurt,
        armor,
        armor_toughness: toughness,
        absorption,
        resistance_amplifier,
        freeze_hurts_extra: false,
        helmet_present: armor_pieces[5].components.is_some(),
        is_using_item,
        block_elapsed_ticks: block_elapsed,
        blocks_attacks,
        armor_pieces: &armor_pieces,
        attacker_weapon_components: melee_weapon.as_ref(),
        // `Witch.getDamageAfterMagicAbsorb` is mob-only state; players are
        // never witch-resistant and a self-inflicted source still zeroes.
        self_inflicted: false,
        witch_resistant: false,
        victim_pos: (pos.x, pos.y, pos.z),
        victim_yaw_deg: yaw,
        difficulty: difficulty_damage(server),
        is_player: true,
        source_is_creative_player: source.causing_is_player,
        // Paper `LivingEntity` #28 — shield disable only within
        // `Mth.square(200.0)` of the attacker; vanilla never gates. Field
        // added by the K2 rules worker (crates/rules `damage::HurtInput`).
        victim_attacker_dist_sq: if server.core().knobs.base != beichen_paper::KnobBase::Vanilla {
            source
                .effective_source_position()
                .map(|(sx, sy, sz)| (sx - pos.x).powi(2) + (sy - pos.y).powi(2) + (sz - pos.z).powi(2))
                .unwrap_or(f64::INFINITY)
        } else {
            f64::INFINITY
        },
        enchantments: &reg_arc,
        rand: &mut rng,
        armor_absorb_max: armor_absorb_max(server),
    };
    let result = damage::hurt(&mut input);

    // `resolvePlayerResponsibleForDamage` (LivingEntity —
    // immediately after the invulnerability-window else, inside
    // `hurtServer`): record the attacking player for `die`'s killer
    // resolution. Only hits that reached that point mark —
    // window-swallowed hits and vetoed damage never do.
    if result.resolve_responsible {
        // `EntityDamageByEntityEvent` at MONITOR with `ignoreCancelled`
        // (`CombatSwapTelemetry.onPvpHit`, 2.3.99-B): a
        // player-vs-player hit marks both sides' PvP window. Java's
        // `event.getDamager() instanceof Player` is the *direct* entity, so a
        // bow/trident shot (damager = the projectile) never opens the window —
        // only the melee damages do (`player_attack`, `mace_smash`, `spear`,
        // the three the `combat.rs`/`spear.rs` paths build with the attacker
        // as both causing and direct entity). Masked on `CombatTelemetry`.
        let melee = matches!(
            ty,
            "minecraft:player_attack" | "minecraft:mace_smash" | "minecraft:spear"
        );
        if melee
            && server.listens(beichen_state::hooks::EventKind::CombatTelemetry)
            && let Some(att) = attacker
            && server.players().players.contains_key(&att)
            && server.players().players.contains_key(&eid)
        {
            let mut g = server.take_game_slot();
            if let Some(g) = g.as_mut() {
                g.on_pvp_hit(server.as_host_ops_mut(), att, eid);
            }
            let _ = server.swap_game_slot(g);
        }
        if let Some(att) = attacker {
            if server.players().players.contains_key(&att) {
                let tick = server.core().tick_count;
                server.players_mut().last_attacker.insert(eid, (att, tick));
            }
        }
        // `resolveMobResponsibleForDamage` (`LivingEntity`): any living attacker, unless
        // the source is `#no_anger`, becomes `lastHurtByMob` (`setLastHurtByMob`).
        if let Some(att) = attacker {
            if !source.is("no_anger") && (server.players().players.contains_key(&att) || server.entity_of(att).is_some()) {
                // `setLastHurtByMob` stamps `lastHurtByMobTimestamp = this.tickCount` (`LivingEntity`), the
                // victim's own count, which the expiry in `tick_player` compares against.
                if let Some(p) = server.players_mut().players.get_mut(&eid) {
                    let tick = p.tick_count;
                    p.last_hurt_by_mob = Some((att, tick));
                }
            }
        }
    }

    // `hurtServer` commits the invulnerability window + `lastHurt` on every
    // hit that passed the early-outs — fully blocked hits included.
    // Only set `velocity_sync` when knockback/impulse actually changes `p.delta`
    // below (`new_delta.is_some()` or `blocked_by_item`): zero-knockback ticks
    // (`on_fire`, `in_fire`, `lava`, `hot_floor`, `drown`, `starve`, `poison`,
    // `wither`) must NOT push stale/downward `p.delta` via `SetEntityMotion`,
    // which otherwise cancels client jumps and traps players in lava.
    {
        let p = server.players_mut().players.get_mut(&eid)?;
        p.damage_cooldown_time = result.damage_cooldown_time_written;
        p.last_hurt = result.last_hurt_written;
        if result.mark_hurt {
            p.hurt_marked = true;
        }
    }

    // `applyItemBlocking` tail (LivingEntity → 1307-1313):
    // `hurtBlockingItem` durability + `blockUsingItem` (defender knockback →
    // `Player.blockUsingItem` shield disable) ran inside `hurt` upstream of
    // the damage check — they fire even when the hit was fully blocked or
    // rejected by the invulnerability window.
    //
    // `hurtBlockingItem` is NOT part of the `blockUsingItem` branch: vanilla runs
    // it for every hit `getItemBlockingWith()` accepted, projectiles included
    // (`LivingEntity`), while the disrupt branch is gated on
    // `!source.is(IS_PROJECTILE) && directEntity instanceof LivingEntity`. Tying
    // both to `shield_disarmed_check` is what left an arrow-blocked shield at
    // full durability (playtest row 32).
    // `applyItemBlocking` returns 0 before touching the item when `damage <= 0`
    // (`LivingEntity`); otherwise `getItemBlockingWith` gates it.
    let mut disabled = false;
    let before_push = if server.services.replay.runs.is_empty() {
        None
    } else {
        server.players().players.get(&eid).map(|p| p.delta)
    };
    if let Some(ba) = input.blocks_attacks.as_ref().filter(|_| {
        input.damage > 0.0
            && mc_rules::damage::is_blocking(
                input.is_using_item,
                input.block_elapsed_ticks,
                input.blocks_attacks.as_ref(),
                &source,
            )
    }) {
        // `player.awardStat(Stats.ITEM_USED.get(item))` — unconditional, before
        // the damage check (`BlocksAttacks`).
        if let Some(item) = server
            .players().players
            .get(&eid)
            .and_then(|p| p.inventory.slots[used_flat_slot(p)].0.as_ref())
            .map(|s| s.item.name())
        {
            server.award_item_used(eid, &item);
        }
        // `itemDamage.apply(damageBlocked)` onto the using item (shield durability).
        let n = mc_rules::attack::shield_durability_cost(ba, result.blocked);
        if n > 0 {
            hurt_used_item(server, eid, n);
        }
        if result.shield_disarmed_check {
            blocked_by_item(server, eid, attacker, ba, result.fully_blocked, &mut disabled);
        }
    }

    // Post-hit 0.4 knockback — `hurtServer`'s `!NO_KNOCKBACK` block
    // (LivingEntity) fires on fully-blocked hits too.
    if result.apply_knockback {
        // `LivingEntity.knockback(0.4, ...)` (`LivingEntity`): the power is scaled by the victim's
        // knockback resistance (a full netherite set takes 0.24, not 0.4) and a zero direction rerolls.
        let (on_ground, delta, kb_res) = {
            let p = server.players_mut().players.get_mut(&eid)?;
            (p.on_ground, p.delta, p.attributes.value("knockback_resistance"))
        };
        let new_delta = if let Some(kb) = extra_knockback {
            // Explicit override (explosions): `scale(0.5) - kb`, `y = min(0.4, y/2 + 0.4)` on ground.
            Some((
                delta.x * 0.5 - kb.x,
                if on_ground { (delta.y * 0.5 + 0.4).min(0.4) } else { delta.y },
                delta.z * 0.5 - kb.z,
            ))
        } else {
            result.knockback_dir.filter(|_| 0.4 * (1.0 - kb_res) > 0.0).map(|(dx, dz)| {
                damage::knockback_velocity(
                    0.4,
                    dx,
                    dz,
                    kb_res,
                    on_ground,
                    (delta.x, delta.y, delta.z),
                    &mut McRand(server.game_rng()),
                )
            })
        };
        if let Some((x, y, z)) = new_delta {
            let p = server.players_mut().players.get_mut(&eid)?;
            p.delta = Vec3::new(x, y, z);
            p.hurt_marked = true;
            p.velocity_sync = true;
            // `LivingEntity.knockback` (LivingEntity) sets `needsSync`. The tracker pass then sends the victim's
            // delta to its viewers when it differs from `lastSentMovement` (ServerEntity), ahead of the
            // velocity tail (ServerEntity). Melee restores the pre-hit delta, so the diff is often empty.
            if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
                tr.needs_sync = true;
            }
        }
    }

    if let Some(before) = before_push {
        let velocity = server.players().players.get(&eid).map(|p| p.delta)
            .filter(|v| v.x != before.x || v.y != before.y || v.z != before.z)
            .map(|v| [v.x, v.y, v.z]);
        beichen_state::replay::FidelityState::combat(
            server, eid, attacker, &source, amount, &result, swing, disabled, velocity,
        );
    }

    // Record PvP / combat hits & shield blocks for active 3D replays (zero-cost when idle).
    if result.took_full_damage && (result.dealt > 0.0 || result.blocked > 0.0 || result.fully_blocked) {
        let is_crit = swing.is_some_and(|s| s.0);
        server.replay_record_damage(
            eid,
            attacker,
            result.dealt,
            is_crit,
            result.blocked > 0.0 || result.fully_blocked,
        );
    }

    // `tookFullDamage` broadcast (LivingEntity): blocked hits
    // play `blocks_attacks.block_sound` (`onBlocked`), unblocked hits send
    // `broadcastDamageEvent` (the directional hurt packet).
    if result.took_full_damage {
        if result.blocked_sound {
            if let Some(snd) = input
                .blocks_attacks
                .as_ref()
                .and_then(|ba| ba.block_sound.as_ref())
            {
                let pitch = 0.8 + server.game_rng().next_f32() * 0.4;
                server.broadcast_actor_sound(server.player_level(eid), &snd.clone(), pos, SoundSource::Players, 1.0, pitch, Some(eid));
            }
        } else {
            // `ClientboundDamageEventPacket` carries the separate causing and direct entities
            // (`ClientboundDamageEventPacket`).
            // A one-entity damage source, such as an ownerless fireball, uses that entity for both.
            let direct = source.direct_eid;
            let causing = direct.and(attacker).or_else(|| direct.filter(|_| source.is_direct()));
            server.broadcast_damage_event(
                eid,
                &source.ty,
                causing,
                direct,
                source.source_position.map(|(x, y, z)| Vec3::new(x, y, z)),
            );
        }
    }

    // `LivingEntity.actuallyHurt` → `combatTracker.recordDamage(source, dmg)` (`LivingEntity`):
    // only a hit whose damage is still nonzero after armor, effects and absorption lands in the tracker (the
    // fall location and fall distance are read from the victim at this moment, `CombatTracker`). A hit
    // Resistance 255 zeroes leaves no entry and no combat state. The combat enter packet is emitted on the
    // `inCombat` edge (`LivingEntity.onEnterCombat`).
    if result.dealt != 0.0 {
        use crate::combat_tracker_support::{entity_name_of, fall_location_of, held_custom_item_of, record_combat_damage};
        use mc_rules::combat_tracker::{CombatEntryOwned, EntityName};
        // `CombatEntry.source` (`CombatTracker`): the causing entity (`getEntity`), and the direct
        // entity only when there is no causing one (`getLocalizedDeathMessage` reads it then, `DamageSource`).
        // Its uuid is not carried by the damage source, so the hover uses the nil uuid.
        if let Some((fall_location, fall_distance)) = fall_location_of(server, eid) {
            let causing = attacker.and_then(|a| entity_name_of(server, a));
            let direct = match (&causing, source.direct_type_name) {
                (None, Some(ty)) => Some(EntityName {
                    type_id: ty.to_string(),
                    uuid: uuid::Uuid::nil(),
                    name: mc_protocol::text::Text::translatable(format!("entity.{}", ty.replace(':', "."))),
                    player_name: None,
                }),
                _ => None,
            };
            let causing_item = attacker.and_then(|a| held_custom_item_of(server, a));
            let causing_living = causing.is_some();
            let entry = CombatEntryOwned::record(
                &source,
                result.dealt,
                fall_location,
                fall_distance,
                causing,
                direct,
                causing_item,
                causing_living,
            );
            record_combat_damage(server, eid, entry);
        }
    }
    // `lastDamageSource` / `lastDamageStamp` (`LivingEntity`): only a hit that
    // counts as a success stamps the source.
    if result.success {
        let game_time = server.level(server.player_level(eid)).world_ticks.game_time();
        let no_wolf = source.is("no_wolf_retaliation");
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.last_damage = Some((game_time, no_wolf));
        }
    }
    // `LivingEntity.hurtServer`'s success tail (`LivingEntity`): every active effect's `onMobHurt`.
    if result.success {
        trigger_on_mob_hurt(server, eid);
    }
    if !result.success {
        // The trigger pair fires on fully-blocked hits too (`LivingEntity
        // .hurtServer` runs it before computing `success`).
        hurt_triggers(server, eid, &source, amount, &result, attacker);
        return Some(result);
    }

    // Damage feedback: `LivingEntity.dealDefaultKnockback` ends with
    // `if (!blocked) this.indicateDamage(xd, zd)` (`LivingEntity`).
    // `LivingEntity.indicateDamage` is EMPTY — the only override
    // is `ServerPlayer.indicateDamage` (`ServerPlayer`), which
    // sends `ClientboundHurtAnimationPacket(this)` to that player's OWN
    // connection. `EntityEvent.KINETIC_HIT` (2) is a legacy byte with no
    // server-side sender in 26.2, so broadcasting it was wrong twice over: the
    // wrong packet, and to the wrong audience (the packet_diff `pvpdeath` row
    // read `entityStatus 2` against vanilla's `3`).
    // `dealDefaultKnockback` (`LivingEntity`) runs only when the hit is not `no_knockback` and not
    // fully blocked, and its `indicateDamage` only when the hit was not blocked. A `no_knockback`
    // hit (explosion) still marks hurt for the velocity tail, but sends no hurt animation.
    if result.apply_knockback && !result.was_blocked {
        // `ServerPlayer.indicateDamage` sends it on the player's OWN connection
        // (`this.connection.send`, `ServerPlayer`) — no tracker
        // broadcast. The yaw is `getHurtDir()`: 0 when no source direction was
        // recorded, which is the case for a `/kill`.
        // The port keeps no `hurtDir` (vanilla's `getHurtDir()` is set from the
        // knockback vector); with no recorded direction vanilla sends 0, and the
        // client's flinch is direction-agnostic for our purposes. A directional
        // flinch needs the knockback vector plumbed through, which is a separate
        // change from the packet/audience bug this fixes.
        if let Some(p) = server.players().players.get(&eid) {
            p.conn.send(wp::HurtAnimation::ID, &wp::HurtAnimation { id: eid, yaw: 0.0 });
        }
    }
    // NOTE: this replaces the old `broadcast_entity_event(…, KINETIC_HIT)` call.
    // `EntityEvent.KINETIC_HIT` (2) has no plain-hurt sender in vanilla — it is
    // the SPEAR's (`KineticWeapon`) — so neither the packet nor its
    // audience was right; the player's own `hurt_animation` is.
    // Sound — `DamageEffects`/`SoundEvent` per damage type (`hurt` default:
    // `entity.player.hurt`); vanilla plays it on `tookFullDamage` and not
    // dead (`playHurtSound` — the death sound is the death branch's).
    let sound = match ty.strip_prefix("minecraft:").unwrap_or(ty) {
        "drown" => "minecraft:entity.player.hurt_drown",
        "on_fire" | "in_fire" | "lava" | "hot_floor" | "campfire" => {
            "minecraft:entity.player.hurt_on_fire"
        }
        "freeze" => "minecraft:entity.player.hurt_freeze",
        "sweet_berry_bush" | "cactus" | "pointed_dripstone" | "stalagmite" => {
            "minecraft:entity.player.hurt_sweet_berry_bush"
        }
        _ => "minecraft:entity.player.hurt",
    };
    // `LivingEntity.playHurtSound` → `makeSound` → `this.playSound(sound,
    // getSoundVolume(), getVoicePitch())`; `Player.playSound`
    // (`Player`) is `level().playSound(this, …)`: `except = this`
    // (the player's own client plays it from its own damage event) with
    // `Player.getSoundSource()` = `SoundSource.PLAYERS` = 7
    // (`Player`). We broadcast to everyone with source 3
    // (WEATHER), so the victim heard their own hurt and everyone heard it on
    // the weather slider. `playHurtSound` runs only on `tookFullDamage` and
    // only when the blow did not kill (the death branch plays the death sound
    // instead, `LivingEntity`).
    // Refresh live health/dead after `on_pvp_hit` / `trigger_on_mob_hurt` so
    // hurt sound, committed health write, and `DamageReceipt.dealt` reflect
    // the exact post-hook health.
    {
        let p = server.players().players.get(&eid)?;
        if p.dead {
            return Some(result);
        }
        health = p.health.max(0.0);
    }
    if result.took_full_damage && health - result.dealt > 0.0 {
        server.broadcast_sound_except(server.player_level(eid), eid, sound, pos, SoundSource::Players, 1.0, 1.0);
    }
    // `playSecondaryHurtSound` (`LivingEntity`, the call sites): a thorns hit that took full
    // damage plays `THORNS_HIT` at the victim from the `PLAYERS` source for a player, alive or dead.
    if result.took_full_damage && ty.strip_prefix("minecraft:").unwrap_or(ty) == "thorns" {
        server.broadcast_actor_sound(server.player_level(eid), "minecraft:enchant.thorns.hit", pos, SoundSource::Players, 1.0, 1.0, Some(eid));
    }

    // Armor durability (`hurtArmor`/`doHurtEquipment` — armor_damage
    // entries damage each piece's `damage` component; skip when the piece
    // can't be hurt).
    apply_armor_damage(server, eid, &result);

    // Apply health + absorption split.
    let new_health = health - result.dealt;
    let new_absorption = (absorption - result.absorbed.max(0.0)).max(0.0);
    // Test diagnostic: record the committed hit before the borrow above is
    // needed for the game event. Read by `Server::player_damage_log()`.
    record_player_damage(
        server,
        PlayerDamageEvent {
            player: eid,
            damage_type: ty.to_string(),
            attacker,
            direct_type: source.direct.as_ref().and_then(|d| d.entity_type_name).map(str::to_string),
            dealt: result.dealt,
            after_shield: result.after_shield,
            pos,
            source_pos: source.effective_source_position().map(|(x, y, z)| Vec3::new(x, y, z)),
        },
    );
    {
        let p = server.players_mut().players.get_mut(&eid)?;
        p.absorption = new_absorption;
        p.health = new_health.max(0.0);
        p.meta_dirty = true;
        // The `update_health` packet is NOT sent here: `ServerPlayer.doTick`
        // sends it at the END of the tick, after `foodData.tick`
        // (`ServerPlayer` vs), so the snapshot the client
        // sees already includes the food drain this hit caused. `tick_player`'s
        // tail calls `sync_health_if_changed`. (The same gate also stops a hit
        // the invulnerability window absorbed from repeating an unchanged
        // snapshot.)
        p.sync_meta_absorption();
    }
    // Do not infer this at the next tick: a heal, second hit, death or disconnect
    // can all intervene. Report the exact committed deltas, never raw damage.
    if server.listens(beichen_state::hooks::EventKind::DamageCommitted) {
        let dealt = (health - new_health.max(0.0)).max(0.0);
        let absorbed = (absorption - new_absorption).max(0.0);
        if dealt > 0.0 || absorbed > 0.0 {
            let mut slot = server.take_game_slot();
            if let Some(g) = slot.as_mut() {
                g.on_damage_committed(server.as_host_ops_mut(), &damage_info(amount), dealt, absorbed);
            }
            let _ = server.swap_game_slot(slot);
        }
    }
    // `Player.actuallyHurt` (Player): `if (dmg != 0.0F) causeFoodExhaustion(source.getFoodExhaustion())`,
    // with `dmg` after armor, resistance and absorption. Per-damage-type exhaustion (lava 0.1, cactus 0.1, most
    // types 0.0); no-op in creative/spectator (gated by `cause_exhaustion` on gamemode).
    if result.dealt != 0.0 {
        cause_exhaustion(server, eid, source.ty.exhaustion);
    }

    // `death message` + drops when health hits 0 — `Player.die`. A
    // `death_protection` item in either hand runs first and cancels the death
    // (`LivingEntity.checkTotemDeathProtection`, `LivingEntity`).
    if new_health <= 0.0 {
        if !check_totem_death_protection(server, eid, &source) {
            die(server, eid, &source);
        }
    }
    // `LivingEntity.hurtServer` trigger pair, after death/totem.
    hurt_triggers(server, eid, &source, amount, &result, attacker);
    Some(result)
}

/// `LivingEntity.hurtServer`'s advancement triggers (`LivingEntity`):
/// the hurt player's `ENTITY_HURT_PLAYER` and the causing player's
/// `PLAYER_HURT_ENTITY` with the hurt player as the victim. `original` is the
/// damage the source carried, `actual` the value after item blocking
/// (`result.after_shield`), `blocked` the `damageBlocked > 0` flag.
pub(super) fn hurt_triggers(
    server: &mut ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    original: f32,
    result: &HurtResult,
    attacker: Option<i32>,
) {
    server.adv_hurt_entity(
        eid,
        mc_advancements::TriggerKind::EntityHurtPlayer,
        None,
        source,
        original,
        result.after_shield,
        result.was_blocked,
    );
    if let Some(att) = attacker
        && server.players().players.contains_key(&att)
    {
        // `source.getEntity() instanceof ServerPlayer` — the caller's attacker
        // attribution IS the causing entity.
        server.adv_hurt_entity(
            att,
            mc_advancements::TriggerKind::PlayerHurtEntity,
            Some(eid),
            source,
            original,
            result.after_shield,
            result.was_blocked,
        );
    }
}

/// `LivingEntity.checkTotemDeathProtection` (`LivingEntity`):
/// a `death_protection` component on the main-hand (then off-hand) item
/// consumes one, fires `USED_TOTEM`, sets health to 1, applies the component's
/// death effects (`clear_all_effects`, then `apply_effects` for the totem) and
/// broadcasts entity event 35. Returns true when the death was prevented.
///
/// The `Stats.ITEM_USED` line is awarded by the caller (`LivingEntity`,
/// see the `award_item_used` call below); the `protectionItem.causeUseVibration`
/// sculk event is not modelled (GameEvent `ITEM_INTERACT_FINISH` vibrations
/// have no pipeline at this call site).
pub(super) fn check_totem_death_protection(server: &mut ServerState, eid: i32, source: &DamageSource<'_>) -> bool {
    // `killingDamage.is(DamageTypeTags.BYPASSES_INVULNERABILITY)`.
    if source.ty.is("bypasses_invulnerability") {
        return false;
    }
    // `for (InteractionHand hand : InteractionHand.values())` — main hand,
    // then off hand (`InteractionHand.values()` order).
    let main_slot = match server.players().players.get(&eid) {
        Some(p) => 36 + p.inventory.selected as usize,
        None => return false,
    };
    let mut found: Option<(usize, ItemStack, Vec<mc_rules::consumables::ConsumeEffect>)> = None;
    for slot in [main_slot, 45] {
        let Some(p) = server.players().players.get(&eid) else { return false };
        let Some(stack) = p.inventory.slots.get(slot).and_then(|s| s.0.clone()) else { continue };
        let effects = effective_death_protection(&stack);
        if let Some(effects) = effects {
            found = Some((slot, stack, effects));
            break;
        }
    }
    let Some((slot, protection_item, effects)) = found else { return false };
    // `itemStack.shrink(1)`.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        if let Some(s) = &mut p.inventory.slots[slot].0 {
            s.count -= 1;
            if s.count <= 0 {
                p.inventory.slots[slot].0 = None;
            }
        }
        p.inventory.dirty.insert(slot);
    }
    // `LivingEntity`: `player.awardStat(Stats.ITEM_USED.get(
    // protectionItem.getItem()))` before the death protection applies.
    server.award_item_used(
        eid,
        &protection_item.item.name().to_string(),
    );
    server.adv_used_totem(eid, &protection_item);
    // `this.setHealth(1.0F)` — `LivingEntity.setHealth` sends no packet;
    // `ServerPlayer.doTick`'s gate (`ServerPlayer`) is the only
    // `ClientboundSetHealthPacket` sender, so the client learns the 1.0 at
    // the end of this tick.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.health = 1.0;
        p.meta_dirty = true;
    }
    // `protection.applyEffects(protectionItem, this)` — `DeathProtection.applyEffects`
    // (`DeathProtection`): the component's list, each `ConsumeEffect.apply` in order.
    let mut target = crate::consume::PlayerConsumer { server, eid };
    mc_rules::consumables::apply_consume_effects(&effects, &mut target);
    // `this.level().broadcastEntityEvent(this, (byte)35)`.
    server.broadcast_entity_event(eid, 35);
    true
}

/// The effective `death_protection` list of a stack: the stack patch's
/// component when present, else the item default's SNBT compound.
pub fn effective_death_protection(stack: &ItemStack) -> Option<Vec<mc_rules::consumables::ConsumeEffect>> {
    if let Some(mc_protocol::item::DataComponent::DeathProtection(list)) =
        stack.patch.get(mc_data::components::DEATH_PROTECTION)
    {
        return Some(list.iter().filter_map(beichen_state::entity_util::wire_consume_effect).collect());
    }
    if stack.patch.removed().contains(&mc_data::components::DEATH_PROTECTION) {
        return None;
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get_compound("minecraft:death_protection")
        .map(mc_rules::consumables::parse_death_protection)
}

/// `Player.causeFoodExhaustion` (Player): no-op for
/// creative/spectator (vanilla gates on `abilities.invulnerable`, which
/// creative sets), else `foodData.addExhaustion`. Exhaustion only drains
/// food/saturation via the `FoodData.tick` quantum in `tick_player`.
pub fn cause_exhaustion(server: &mut ServerState, eid: i32, amount: f32) {
    if amount <= 0.0 {
        return;
    }
    if let Some(p) = server.players.players.get_mut(&eid) {
        if p.gamemode == beichen_player::GAMEMODE_CREATIVE
            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
        {
            return;
        }
        p.food_data.add_exhaustion(amount);
    }
}

/// `LivingEntity.blockUsingItem` + `blockedByItem` (LivingEntity:
/// 1381-1388) + `Player.blockUsingItem`'s disable (Player).
/// Runs when `applyItemBlocking` resolved a block against a living direct
/// attacker: unless the hit was fully blocked, the defender gets a 0.5
/// knockback *away* from the attacker (a ravager attacker replaces it, see
/// `Ravager.blockedByItem`); then a weapon with
/// `disable_blocking_for_seconds` puts the blocking item on cooldown and
/// stops its use (`item.shield.break` sound).
pub(super) fn blocked_by_item(
    server: &mut ServerState,
    victim_eid: i32,
    attacker: Option<i32>,
    blocking_ba: &damage::BlocksAttacks,
    fully_blocked: bool,
    disabled: &mut bool,
) {
    // `blockedByItem` is virtual on the ATTACKER. The base
    // (`LivingEntity`) knocks the defender back 0.5 unless the
    // hit was fully blocked; `Ravager`, `Hoglin` and
    // `Zoglin` override it without calling super, so those
    // attackers replace the knockback entirely (a baby hoglin/zoglin does
    // nothing at all).
    enum Override {
        Ravager,
        ThrowTarget,
        Nothing,
    }
    let over = attacker.and_then(|a| match server.entity_of(a).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(m)) => match m.variant {
            beichen_player::entity::living::MobVariant::Ravager { .. } => Some(Override::Ravager),
            // `Hoglin.isAdult()` is the `AgeableMob` baby flag: `age < 0`.
            beichen_player::entity::living::MobVariant::Hoglin { .. } => {
                Some(if m.age >= 0 { Override::ThrowTarget } else { Override::Nothing })
            }
            beichen_player::entity::living::MobVariant::Zoglin { baby, .. } => {
                Some(if baby { Override::Nothing } else { Override::ThrowTarget })
            }
            _ => None,
        },
        _ => None,
    });
    match (over, attacker) {
        (Some(Override::Ravager), Some(a)) => server.ravager_blocked_by_item(a, victim_eid),
        (Some(Override::ThrowTarget), Some(a)) => {
            server.hoglin_blocked_by_item_throw(a, victim_eid)
        }
        (Some(_), _) => {}
        (None, _) if !fully_blocked => {
            // `LivingEntity.blockedByItem` (`LivingEntity`) pushes the defender from any living attacker.
            let attacker_pos = attacker.and_then(|a| {
                server.players().players.get(&a).map(|p| p.pos).or_else(|| server.entity_of(a).map(|e| e.pos))
            });
            if let Some(ap) = attacker_pos {
                let Some(v) = server.players_mut().players.get_mut(&victim_eid) else { return };
                let (vx, vz) = (v.pos.x - ap.x, v.pos.z - ap.z);
                let on_ground = v.on_ground;
                let delta = v.delta;
                let kb_res = v.attributes.value("knockback_resistance");
                let (dx, dy, dz) = damage::knockback_velocity(
                    0.5,
                    vx,
                    vz,
                    kb_res,
                    on_ground,
                    (delta.x, delta.y, delta.z),
                    &mut McRand(server.game_rng()),
                );
                let p = server.players_mut().players.get_mut(&victim_eid).unwrap();
                p.delta = Vec3::new(dx, dy, dz);
                p.hurt_marked = true;
                p.velocity_sync = true;
                // `LivingEntity.knockback` sets `needsSync` (LivingEntity): viewers get the push.
                if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&victim_eid) {
                    tr.needs_sync = true;
                }
            }
        }
        (None, _) => {}
    }

    // `Player.blockUsingItem` — the attacker's *active* item's
    // `weapon.disable_blocking_for_seconds` disables the blocking item
    // (`weaponItem == getActiveItem()` — false while the attacker is
    // offhand-using, true otherwise incl. not-using).
    let Some(att_eid) = attacker else { return };
    let weapon_stack = if let Some(p) = server.players().players.get(&att_eid) {
        if p.use_item_stack.is_some() && p.use_item_hand == 1 {
            None
        } else {
            p.inventory.main_hand().0.as_ref()
        }
    } else if let Some(e) = server.entity_of(att_eid) {
        match &e.data {
            EntData::Mob(mob) => {
                let s = &mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
                (!s.is_empty()).then_some(s)
            }
            _ => return,
        }
    } else {
        return;
    };
    let disable_seconds = weapon_stack
        .and_then(|s| {
            crate::combat::weapon_components(&server.core().enchantments, s)
                .get("minecraft:weapon")
                .and_then(damage::parse_weapon)
        })
        .map(|w| w.disable_blocking_for_seconds)
        .unwrap_or(0.0);
    if disable_seconds <= 0.0 {
        return;
    }
    let ticks = damage::disable_blocking_ticks(blocking_ba, disable_seconds);
    if ticks <= 0 {
        return;
    }
    // `PlayerShieldDisableEvent` at MONITOR (`CombatSwapTelemetry.onShieldDisable`,
    // 2.3.99-B). Paper fires the event inside `BlocksAttacks.disable`
    // BEFORE the cooldown write and `stopUsingItem`, so the victim still reads
    // as raising the shield (`getActiveItemUsedTime` is the record's
    // `target_shield_ticks`); the hook sits at the same point. Masked on
    // `CombatTelemetry`; observation only, nothing here can cancel.
    if server.listens(beichen_state::hooks::EventKind::CombatTelemetry)
        && server.players().players.contains_key(&att_eid)
        && server.players().players.contains_key(&victim_eid)
    {
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.on_shield_disarm(server.as_host_ops_mut(), att_eid, victim_eid);
        }
        let _ = server.swap_game_slot(g);
    }
    // `BlocksAttacks.disable` — cooldown on the *blocking* stack's cooldown
    // group (`ItemCooldowns.getCooldownGroup`), `stopUsingItem`, then the
    // `disabled_sound` (`item.shield.break`).
    let blocking = server
        .players().players
        .get(&victim_eid)
        .and_then(|p| p.use_item_stack.clone());
    if let Some(stack) = blocking {
        let group = server
            .players().players
            .get(&victim_eid)
            .map(|p| beichen_state::entity_util::cooldown_group_for_stack(p, &stack))
            .unwrap_or_else(|| stack.item.name().to_string());
        server.add_item_cooldown(victim_eid, group, ticks);
        *disabled = true;
    }
    stop_using_item(server, victim_eid);
    server.bedrock_on_shield_disabled(victim_eid, ticks);
    if let Some(snd) = &blocking_ba.disable_sound {
        let pitch = 0.8 + server.game_rng().next_f32() * 0.4;
        let pos = server.players().players.get(&victim_eid).map(|p| p.pos).unwrap_or_default();
        server.broadcast_actor_sound(server.player_level(victim_eid), snd, pos, SoundSource::Players, 0.8, pitch, Some(victim_eid));
    }
}

/// `Mth.clamp(value, 0.0F, max)` for health (`Mth`):
/// `value < min ? min : Math.min(value, max)`, the shape `LivingEntity.setHealth`
/// (`LivingEntity`) uses. `f32::clamp` PANICS when `max < 0.0` or
/// `max` is NaN, and `max_health` reaches here from an attribute map: with Purpur
/// `clamp-attributes: false` (`RangedAttribute`) a modifier can drive it
/// below zero, and a NaN base used to arrive through the Spigot cap.
#[inline]
pub(super) fn clamp_health(value: f32, max: f32) -> f32 {
    if value < 0.0 {
        0.0
    } else {
        value.min(max)
    }
}

/// `LivingEntity.setHealth` (`LivingEntity`): writes the raw
/// value and the health metadata. It sends no `set_health` itself; the client's
/// snapshot is `ServerPlayer.doTick`'s gated send at the end of the tick
/// (`ServerPlayer`), the only `ClientboundSetHealthPacket` sender.
/// Deaths still route through `die`.
pub fn set_health(server: &mut ServerState, eid: i32, health: f32) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.health = clamp_health(health, p.attributes.value("max_health") as f32);
    p.meta_dirty = true;
}

/// `LivingEntity.heal` (`LivingEntity`):
/// a zero-health player cannot be healed by a lingering effect.
///
/// `EntityRegainHealthEvent` (`LivingEntity`, Paper
/// `LivingEntity` #20) fires first; a mode that returns `false`
/// drops the heal entirely (UHC regen nerfs). Masked: a mode that does not
/// list [`EventKind::RegainHealth`] never pays for the call.
pub fn heal_player(server: &mut ServerState, eid: i32, amount: f32) {
    let listens = server.listens(beichen_state::hooks::EventKind::RegainHealth);
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    if p.health <= 0.0 {
        return;
    }
    let p = if listens {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_regain_health(server.as_host_ops_mut(), eid, amount))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return;
        }
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        p
    } else {
        p
    };
    let max = p.attributes.value("max_health") as f32;
    let before = p.health;
    p.health = clamp_health(p.health + amount, max);
    p.meta_dirty = true;
    let gained = p.health - before;
    if gained > 0.0 {
        beichen_state::replay::FidelityState::heal(server, eid, gained);
    }
    // `LivingEntity.heal` → `setHealth` (`LivingEntity`) sends
    // nothing: the gated `set_health` at the end of `tick_player` carries the
    // new value. An eager send here shipped a packet for a heal that changed
    // nothing (`instant_health` at full health) and a second one for the same
    // tick's snapshot.
}

/// `Player.causeExtraKnockback`'s direct `connection.send` (Player) and the `MaceItem` pushes
/// (MaceItem, 128): the motion goes to the player alone, never to its viewers.
pub fn send_motion(server: &mut ServerState, eid: i32) {
    beichen_state::replay::FidelityState::motion(server, eid);
    let delta = server.players().players.get(&eid).map(|p| p.delta).unwrap_or_default();
    server.ac_on_player_velocity(eid, delta);
    let mut body = Vec::with_capacity(16);
    wp::SetEntityMotion { id: eid, movement: delta }.encode(&mut body);
    let threshold = server.play_threshold();
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send_frame(&beichen_net::frame_one(wp::SetEntityMotion::ID, &body, threshold));
    }
}

/// `Entity.push` (`Entity`) → `needsSync`: the impulse goes
/// to the TRACKING players only — `ServerEntity.sendChanges` sends the
/// `needsSync` motion with `sendToTrackingPlayers` (`ServerEntity`),
/// because the entity's own client already applied its predicted push (a
/// riptide release runs client-side too), unlike `hurtMarked`'s velocity tail (`ServerEntity`).
pub fn send_push_motion(server: &mut ServerState, eid: i32) {
    let delta = server.players().players.get(&eid).map(|p| p.delta).unwrap_or_default();
    server.ac_on_player_velocity(eid, delta);
    let mut body = Vec::with_capacity(16);
    wp::SetEntityMotion { id: eid, movement: delta }.encode(&mut body);
    server.send_entity_packet_to_trackers(
        eid,
        wp::SetEntityMotion::ID,
        Bytes::from(body),
        false,
    );
}

/// Per-call armor component boxes — built once per `hurt` so `ArmorPiece`
/// refs stay valid. Index = `EquipmentSlot::VALUES` order
/// (mainhand, offhand, feet, legs, chest, head, body); index 0 and 6 stay
/// `None` for players (weapon hand carries no armor components here, body
pub struct ArmorPiecesGuard {
    boxes: [Option<Box<Compound>>; 7],
}

pub fn armor_piece_guard(
    reg: &mc_rules::enchant::Enchantments,
    p: &beichen_player::Player,
) -> ArmorPiecesGuard {
    let mk = |flat: usize| -> Option<Box<Compound>> {
        let s = p.inventory.slots.get(flat)?.0.as_ref()?;
        Some(Box::new(stack_components(reg, s)))
    };
    ArmorPiecesGuard { boxes: [None, mk(45), mk(8), mk(7), mk(6), mk(5), None] }
}

/// `armor_piece_guard` + slot plumbing → the `ArmorPiece` array
/// `damage::hurt`/`attack::player_attack` borrow (same loop as
/// `hurt_player_full`; callers in `combat.rs` reuse it).
pub fn armor_pieces_for<'a>(p: &beichen_player::Player, guard: &'a ArmorPiecesGuard) -> [ArmorPiece<'a>; 7] {
    let mut armor_pieces = [
        ArmorPiece::empty(EquipmentSlot::Mainhand),
        ArmorPiece::empty(EquipmentSlot::Offhand),
        ArmorPiece::empty(EquipmentSlot::Feet),
        ArmorPiece::empty(EquipmentSlot::Legs),
        ArmorPiece::empty(EquipmentSlot::Chest),
        ArmorPiece::empty(EquipmentSlot::Head),
        ArmorPiece::empty(EquipmentSlot::Body),
    ];
    for (i, b) in guard.boxes.iter().enumerate() {
        if let Some(c) = b {
            armor_pieces[i].components = Some(c);
            let flat = [0, 45, 8, 7, 6, 5][i];
            if let Some(s) = p.inventory.slots.get(flat).and_then(|s| s.0.as_ref()) {
                armor_pieces[i].is_damageable = beichen_menu::is_damageable(s);
                // `doHurtEquipment`'s `equippable.damageOnHurt()` gate
                // (`LivingEntity`): horse armour is built with
                // `damage_on_hurt: false` (`Item`) and never wears.
                armor_pieces[i].equippable_damage_on_hurt =
                    beichen_menu::equippable_damage_on_hurt(s);
                armor_pieces[i].can_be_hurt = true;
            }
        }
    }
    armor_pieces
}

/// Fast zero-allocation check for whether `stack` carries any enchantment entry
/// (`minecraft:enchantments` or `minecraft:stored_enchantments` on books).
#[inline]
pub fn stack_has_enchantments(stack: &ItemStack) -> bool {
    if stack.patch.added().is_empty() {
        return false;
    }
    if let Some(DataComponent::Enchantments(l)) = stack.patch.get(mc_data::components::ENCHANTMENTS) {
        if !l.is_empty() {
            return true;
        }
    }
    if stack.item.name() == "minecraft:enchanted_book"
        && let Some(DataComponent::Enchantments(l)) =
            stack.patch.get(mc_data::components::STORED_ENCHANTMENTS)
    {
        return !l.is_empty();
    }
    false
}

/// Merge an item's default components + patch into one `Compound` keyed by
/// `minecraft:<component>` — what `mc_rules` reads for enchant protection.
/// Only the enchant-relevant `minecraft:enchantments` compound is built;
/// other components are invisible to the damage pipeline (safe: it treats
/// missing as absent).
pub fn stack_components(reg: &mc_rules::enchant::Enchantments, stack: &ItemStack) -> Compound {
    let mut c = Compound::new();
    if stack.patch.added().is_empty() {
        return c;
    }
    let slice: Option<&[(i32, i32)]> =
        if let Some(DataComponent::Enchantments(l)) = stack.patch.get(mc_data::components::ENCHANTMENTS) {
            Some(l.as_slice())
        } else if stack.item.name() == "minecraft:enchanted_book"
            && let Some(DataComponent::Enchantments(l)) =
                stack.patch.get(mc_data::components::STORED_ENCHANTMENTS)
        {
            Some(l.as_slice())
        } else {
            None
        };
    if let Some(list) = slice
        && !list.is_empty()
    {
        let mut m = Compound::new();
        for &(entry_id, lvl) in list {
            if entry_id < 0 {
                continue;
            }
            if let Some(n) = reg.name_of(entry_id) {
                m.insert(n.to_string(), Tag::Int(lvl));
            }
        }
        c.insert("minecraft:enchantments".to_string(), Tag::Compound(m));
    }
    c
}

/// `ItemStack.forEachModifier(slot, …)` enchantment pass (`ItemStack`,
/// `EnchantmentHelper`): the `minecraft:attributes` entries one worn
/// stack adds to `slot`. Players (`reconcile_attributes`) and mobs
/// (`mobs::mob_equipment_attributes`) apply the same list with the same ids.
pub fn stack_enchant_attribute_modifiers(
    server: &ServerState,
    stack: &ItemStack,
    slot: EquipmentSlot,
) -> Vec<attributes::EnchantAttributeModifier> {
    if !stack_has_enchantments(stack) {
        return Vec::new();
    }
    let comps = stack_components(&server.core().enchantments, stack);
    let mut out = Vec::new();
    attributes::collect_enchant_attribute_modifiers(&server.core().enchantments, &comps, slot, &mut out);
    out
}

/// `EquipmentSlotGroup` wire value → vanilla serialized name
/// (`EquipmentSlotGroup.name` — the `slot` string in `attribute_modifiers`
/// entries).
pub(super) fn slot_group_name(slot: mc_protocol::item::EquipmentSlotGroup) -> &'static str {
    slot.name()
}
/// `minecraft:attribute_modifiers` component → `mc_rules` `ItemModifier`s.
/// Patch entries win; when absent, the item's default components are parsed
/// (`attributes::parse_attribute_modifiers` reads the SNBT `type/id/amount/
/// operation/slot` list). The wire id is the plain `minecraft:attribute`
/// entry id (`Attribute.STREAM_CODEC` = holderRegistry — no +1).
pub fn stack_attribute_modifiers(stack: &ItemStack) -> Vec<attributes::ItemModifier> {
    let mut out = Vec::new();
    if let Some(DataComponent::AttributeModifiers(mods)) = stack.patch.get(mc_data::components::ATTRIBUTE_MODIFIERS) {
        for e in mods {
            let Some(name) = mc_data::registry::entry_name("minecraft:attribute", e.attribute) else {
                continue;
            };
            let Some(op) = attributes::ModifierOp::from_name(match e.operation {
                0 => "add_value",
                1 => "add_multiplied_base",
                2 => "add_multiplied_total",
                _ => continue,
            }) else { continue };
            out.push(attributes::ItemModifier {
                attribute: name.to_string(),
                modifier_id: e.modifier_id.to_string(),
                amount: e.amount,
                operation: op,
                slot_group: Some(slot_group_name(e.slot).to_string()),
            });
        }
        return out;
    }
    if stack.patch.removed().contains(&mc_data::components::ATTRIBUTE_MODIFIERS) {
        return out;
    }
    if let Some(tag) = beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:attribute_modifiers")
    {
        for m in attributes::parse_attribute_modifiers(tag) {
            out.push(m);
        }
    }
    out
}

/// `LivingEntity.doHurtEquipment` (`LivingEntity`) for a player: each armour piece `hurtAndBreak`s the
/// amount `HurtResult` carries, in the order the armour step emitted them (FEET, LEGS, CHEST, HEAD). The rolls and
/// the break are `mc_rules::durability`. Creative players take nothing (`hasInfiniteMaterials`). A hit piece runs
/// `ITEM_DURABILITY_CHANGED` with its unclamped new damage (`ItemStack.applyDamage`, `ItemStack`); a broken
/// piece is cleared, broadcasts its equipment-break event (`LivingEntity`) and awards
/// `Stats.ITEM_BROKEN` (`ServerPlayer`).
pub(super) fn apply_armor_damage(server: &mut ServerState, eid: i32, result: &HurtResult) {
    use mc_rules::durability::{self, Wearer};
    if result.armor_damage_len == 0 {
        return;
    }
    let creative = server.players().players.get(&eid).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    for (slot, amount) in result.armor_damage.iter().take(result.armor_damage_len) {
        let flat = match slot {
            EquipmentSlot::Feet => 8,
            EquipmentSlot::Legs => 7,
            EquipmentSlot::Chest => 6,
            EquipmentSlot::Head => 5,
            _ => continue,
        };
        let Some((before, comps, item_id, item_name)) = server
            .players().players
            .get(&eid)
            .and_then(|p| p.inventory.slots[flat].0.as_ref())
            .map(|s| (s.clone(), stack_components(&server.core().enchantments, s), s.item.0 as u32, s.item.name().to_string()))
        else {
            continue;
        };
        let stack = durability::Durability {
            damage: beichen_menu::damage(&before),
            max_damage: beichen_menu::max_damage(&before),
            count: before.count,
        };
        let wearer = Wearer {
            item_id,
            item_name: &item_name,
            enchantments: &comps,
            damageable: beichen_menu::is_damageable(&before),
            infinite_materials: creative,
        };
        let mut rng = McRand(server.game_rng());
        let out = durability::hurt_and_break(&server.core().enchantments, stack, wearer, *amount, &mut rng);
        write_worn_piece(server, eid, flat, *slot, &before, &out);
    }
}

/// Writes one worn piece's `hurtAndBreak` outcome back to its inventory slot `flat` (`ItemStack`): the
/// `ITEM_DURABILITY_CHANGED` trigger for the unclamped damage, the slot write (a broken piece leaves the slot), and on a
/// break the slot's entity event and `ITEM_BROKEN` (`LivingEntity`, `ServerPlayer`). The
/// caller has drawn the amount (armour `doHurtEquipment`, or the thorns walk's `ChangeItemDamage`).
pub fn write_worn_piece(
    server: &mut ServerState,
    eid: i32,
    flat: usize,
    slot: EquipmentSlot,
    before: &mc_protocol::item::ItemStack,
    out: &durability::HurtOutcome,
) {
    let Some(trigger) = out.trigger_damage else { return };
    let item_name = before.item.name().to_string();
    // `PlayerItemDamageEvent` (`ItemStack.hurtAndBreak`): armour
    // (`doHurtEquipment`) and thorns (`ChangeItemDamage`) wear respect a
    // cancel exactly like held/shield wear (`hurt_flat_slot`). The outcome
    // is already rolled, so the gate only drops the write — the processed
    // amount (`trigger - before`) is read back, never re-rolled (no double
    // wear, no double Unbreaking roll). A zero outcome returned above, so
    // unbreakable pieces still never reach the event.
    let processed = trigger - beichen_menu::damage(before);
    if !item_damage_allowed(server, eid, &item_name, processed) {
        return;
    }
    if server.adv_listening(eid, mc_advancements::TriggerKind::ItemDurabilityChanged) {
        server.adv_item_durability_changed(eid, before, trigger);
    }
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if out.broke {
            p.inventory.slots[flat] = Slot(None);
            p.equipment_dirty = true;
        } else if let Some(s) = p.inventory.slots[flat].0.as_mut() {
            s.patch.set(mc_data::components::DAMAGE, DataComponent::Int(out.stack.damage));
            p.inventory.dirty.insert(flat);
        }
    }
    if out.broke {
        server.broadcast_entity_event(eid, durability::equipment_break_event(slot));
        server.award_item_broken(eid, &item_name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_damage_rejects_zero_negative_and_non_finite() {
        assert!(!is_valid_player_damage(0.0));
        assert!(!is_valid_player_damage(-0.0));
        assert!(!is_valid_player_damage(-4.0));
        assert!(!is_valid_player_damage(f32::NAN));
        assert!(!is_valid_player_damage(f32::INFINITY));
        assert!(!is_valid_player_damage(f32::NEG_INFINITY));
        assert!(is_valid_player_damage(0.5));
        assert!(is_valid_player_damage(20.0));
    }

    #[test]
    fn melee_weapon_source_includes_spear() {
        let sword = mk_simple_source("minecraft:player_attack");
        let mace = mk_simple_source("minecraft:mace_smash");
        let spear = mk_simple_source("minecraft:spear");
        let arrow = mk_simple_source("minecraft:arrow");
        assert!(is_melee_weapon_source(&sword));
        assert!(is_melee_weapon_source(&mace));
        assert!(is_melee_weapon_source(&spear));
        assert!(!is_melee_weapon_source(&arrow));
    }
}
