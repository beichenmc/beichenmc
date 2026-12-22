//! OWNER: melee/combat (`attack`, `interact`, `swing` serverbound packets).
//!
//! Vanilla anchors (26.1.2 reference):
//! - `ServerGamePacketListenerImpl.handleAttack` (`ServerGamePacketListenerImpl`)
//!   — `isWithinAttackRange(mainHand, targetBounds, 3.0)`, invalid-target
//!   disconnect, `Player.attack`.
//! - `Player.attack` (`Player`) → `mc_rules::attack::player_attack`
//!   + `health::hurt_player_full` (which runs `damage::hurt` + hooks + the
//!   health/knockback/event tail).
//! - `Player.causeExtraKnockback` (`Player`),
//!   `doSweepAttack` (`Player`), `blockUsingItem` shield
//!   disable (`Player`), `resetAttackStrengthTicker`.

use bytes::Bytes;
use mc_data::math::{Aabb, Vec3};
use mc_physics::AabbExt;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::attack::{self, AttackerInput, VictimInput, WeaponInput};
use mc_rules::attributes::EquipmentSlot;
use mc_rules::damage;
use mc_rules::damage::DamageSource;
use mc_rules::enchant::{EnchantTarget, EntityQuery, PostAttackOutcome};

use beichen_player::entity::store::{EntData, EntityKind};
use crate::{health, mace};
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_state::misc_state::SoundSource;

/// Standing player hitbox (0.6 × 1.8) for box tests.
const PLAYER_HALF_W: f64 = 0.3;
const PLAYER_HEIGHT: f64 = 1.8;
/// `AttackRange.defaultFor` (`AttackRange`): `maxReach` is the
/// attacker's `entity_interaction_range` attribute (3.0 default), and the
/// record's `hitbox_margin` defaults to **0.3** (`AttackRange`), not
/// the 0.0 this comment used to claim.
const ATTACK_HITBOX_MARGIN: f64 = 0.3;
/// The `handleAttack` extra buffer (`ServerGamePacketListenerImpl`
/// passes `3.0`), added on top of the margin inside `isInRange`
/// (`AttackRange`).
const ATTACK_RANGE_BUFFER: f64 = 3.0;

/// `Player` attacker snapshot — read once so the melee branches (player and
/// mob victims) share identical inputs.
struct Attacker {
    /// The attacker's level: `handleAttack` resolves the target in this level only
    /// (`ServerGamePacketListenerImpl`).
    level: beichen_state::level::LevelId,
    pos: Vec3,
    yaw: f32,
    gamemode: i32,
    loaded: bool,
    dead: bool,
    delta: Vec3,
    on_ground: bool,
    /// `Entity.onClimbable()` for the attacker (`canCriticalAttack`, `Player`).
    on_climbable: bool,
    /// `Entity.isInWater()` for the attacker (`canCriticalAttack`).
    in_water: bool,
    /// `Entity.isPassenger()` for the attacker (`canCriticalAttack`).
    passenger: bool,
    sprinting: bool,
    fall_distance: f64,
    strength_ticks: i32,
    /// `getUseItem() != null → hand` (weapon_is_active gate).
    active_slot: Option<u8>,
    damage: f32,
    speed: f64,
    sweep_ratio: f32,
    knockback_attr: f32,
    range: f64,
    /// `Player.getEyePosition()` — pose-aware eye height
    /// (`Entity.getEyeHeight(pose)`, `Avatar.POSE_DIMENSIONS`); the attack
    /// range gate measures from the eye (`Player`).
    eye_h: f64,
    move_speed: f64,
    weapon: Option<mc_protocol::item::ItemStack>,
    blinded: bool,
    /// `Player.isAutoSpinAttack()` (living-flag bit 4, `Player`)
    /// — while the riptide spin runs, `attack`'s base damage is
    /// `autoSpinAttackDmg` instead of the ATTACK_DAMAGE attribute
    /// (`Player`).
    auto_spin_attack: bool,
    /// `LivingEntity.autoSpinAttackDmg` — the precomputed spin damage
    /// (8.0F from `TridentItem`, `Player`).
    auto_spin_attack_dmg: f32,
    /// `Entity.isFallFlying()` (elytra) — `MaceItem.canSmashAttack` and the
    /// attacker's `is_fall_flying` entity predicate.
    fall_flying: bool,
    /// `EntityFlagsPredicate.isFlying` = `isFallFlying() || abilities.flying`
    /// (`EntityFlagsPredicate`); the port's `is_flying` carries the
    /// abilities flag.
    flying: bool,
}

/// `AABB.distanceToSqr(eyePos)` (`AABB`) — squared
/// distance from `eye` to a feet-pos entity box (`Server.players[].pos` is feet, like vanilla
/// `Entity.position`; non-player `EntityStore.pos` is the physics center — callers pass the feet
/// conversion for those).
fn aabb_distance_to_sqr(eye: Vec3, feet: Vec3, half_w: f64, height: f64) -> f64 {
    mc_data::math::Aabb::new(
        feet.x - half_w,
        feet.y,
        feet.z - half_w,
        feet.x + half_w,
        feet.y + height,
        feet.z + half_w,
    )
    .distance_to_sqr(eye)
}

/// Components compound for the attack pipeline — `enchantments` +
/// `weapon`/`blocks_attacks` from defaults and the patch.
/// (`mc_rules` readers consume the SNBT patch shape.)
pub fn weapon_components(
    reg: &mc_rules::enchant::Enchantments,
    stack: &mc_protocol::item::ItemStack,
) -> mc_nbt::Compound {
    let mut c = health::stack_components(reg, stack);
    let defaults = beichen_menu::defaults::for_item(stack.item);
    for (key, comp_id) in [
        ("minecraft:weapon", mc_data::components::WEAPON),
        ("minecraft:blocks_attacks", mc_data::components::BLOCKS_ATTACKS),
    ] {
        if stack.patch.removed().contains(&comp_id) {
            continue;
        }
        if let Some(t) = defaults.patch.get(key) {
            if !c.contains_key(key) {
                c.insert(key.to_string(), t.clone());
            }
        }
    }
    if let Some(mc_protocol::item::DataComponent::Weapon {
        item_damage_per_attack,
        disable_blocking_for_seconds,
    }) = stack.patch.get(mc_data::components::WEAPON)
    {
        let mut m = mc_nbt::Compound::new();
        m.insert(
            "item_damage_per_attack".to_string(),
            mc_nbt::Tag::Int(*item_damage_per_attack),
        );
        m.insert(
            "disable_blocking_for_seconds".to_string(),
            mc_nbt::Tag::Float(*disable_blocking_for_seconds),
        );
        c.insert("minecraft:weapon".to_string(), mc_nbt::Tag::Compound(m));
    }
    c
}


/// Weapon components compound + the `WeaponInput` view over it (shared by the
/// player- and mob-victim attack branches).
struct WeaponGuard {
    comp: Option<mc_nbt::Compound>,
}

impl WeaponGuard {
    fn new(reg: &mc_rules::enchant::Enchantments, att: &Attacker) -> Self {
        Self {
            comp: att.weapon.as_ref().map(|s| weapon_components(reg, s)),
        }
    }

    fn input<'a>(&'a self, att: &'a Attacker) -> WeaponInput<'a> {
        match (&self.comp, &att.weapon) {
            (Some(c), Some(ws)) => WeaponInput {
                components: Some(c),
                weapon: c.get("minecraft:weapon").and_then(damage::parse_weapon),
                item_name: Some(ws.item.name()),
                item_id: Some(ws.item.0 as u32),
                has_weapon_component: c.get("minecraft:weapon").is_some(),
            },
            _ => WeaponInput {
                components: None,
                weapon: None,
                item_name: None,
                item_id: None,
                has_weapon_component: false,
            },
        }
    }
}

/// The entity a post-attack outcome's `affected` side resolves to (`Enchantment.doPostAttack`, `Enchantment`).
fn post_attack_target(attacker: i32, victim: i32, target: EnchantTarget) -> i32 {
    match target {
        EnchantTarget::Victim | EnchantTarget::DamagingEntity => victim,
        EnchantTarget::Attacker => attacker,
    }
}

/// Where an entity's post-attack effect runs: its feet (`target.position()`, `Enchantment`).
fn entity_feet(server: &ServerState, eid: i32) -> Vec3 {
    server
        .players().players
        .get(&eid)
        .map(|p| p.pos)
        .or_else(|| server.entity_of(eid).map(|e| e.feet_pos()))
        .unwrap_or_default()
}

/// Apply every resolved `doPostAttack` outcome to its target (`Enchantment.doPostAttack`, `Enchantment`):
/// `affected` picks the attacker or the victim, and the effect runs at that entity's position.
fn apply_entity_outcomes(server: &mut ServerState, attacker: i32, victim: i32, outcomes: &[PostAttackOutcome]) {
    for out in outcomes {
        let eid = post_attack_target(attacker, victim, out.target);
        let pos = entity_feet(server, eid);
        crate::enchant_effects::apply(server, eid, Some(attacker), &out.effect, pos);
    }
}

/// `Player.attack`'s `doPostAttackEffectsWithItemSource` (`EnchantmentHelper`), run once the hit has landed:
/// the victim's armour first (thorns, [`apply_victim_post_attack`]), then the attacker's mainhand weapon's outcomes
/// (fire aspect, wind burst, bane, channeling), in vanilla's order.
pub fn apply_post_attack(
    server: &mut ServerState,
    attacker: i32,
    victim: i32,
    weapon_outcomes: &[PostAttackOutcome],
    damage: mc_rules::enchant::DamageQuery,
) {
    apply_victim_post_attack(server, attacker, victim, damage);
    apply_entity_outcomes(server, attacker, victim, weapon_outcomes);
}

/// One worn armour piece as the victim's post-attack walk reads it: owned, so the walk can borrow it.
struct WornPiece {
    slot: EquipmentSlot,
    /// The inventory slot the piece lives in (players only).
    flat: usize,
    comps: mc_nbt::Compound,
    item_id: u32,
    item_name: String,
    stack: mc_rules::durability::Durability,
    damageable: bool,
}

/// `EnchantmentHelper.doPostAttackEffectsWithItemSourceOnBreak`'s victim half (`EnchantmentHelper`) against
/// the victim's armour now (`enchant::victim_post_attack_effects`): thorns' chance roll and `DamageEntity` hurt the
/// attacker with an owner of the victim, and its `ChangeItemDamage` wears the victim's own piece (`hurtAndBreak` with the
/// victim as owner, `ChangeItemDamage`). Mobs' armour has no durability in this port, so it takes no wear.
fn apply_victim_post_attack(server: &mut ServerState, attacker: i32, victim: i32, damage: mc_rules::enchant::DamageQuery) {
    use mc_rules::durability::Durability;
    // Fast skip when the victim wears zero enchanted armor pieces (common case in PvP/PvE):
    // post-attack victim effects (Thorns, etc.) only come from enchantments on worn armor.
    if let Some(p) = server.players().players.get(&victim) {
        let any_enchanted = [8usize, 7, 6, 5].into_iter().any(|flat| {
            p.inventory.slots[flat]
                .0
                .as_ref()
                .is_some_and(health::stack_has_enchantments)
        });
        if !any_enchanted {
            return;
        }
    } else if let Some(e) = server.entity_of(victim) {
        if let EntData::Mob(m) = &e.data {
            if m.living.equipment.is_unallocated()
                || ![
                    beichen_player::entity::living::SLOT_FEET,
                    beichen_player::entity::living::SLOT_LEGS,
                    beichen_player::entity::living::SLOT_CHEST,
                    beichen_player::entity::living::SLOT_HEAD,
                    beichen_player::entity::living::SLOT_BODY,
                ]
                .into_iter()
                .any(|slot| health::stack_has_enchantments(&m.living.equipment[slot]))
            {
                return;
            }
        }
    }
    let victim_query = server.entity_query(victim).unwrap_or(EntityQuery {
        is_player: server.players().players.contains_key(&victim),
        ..Default::default()
    });
    let creative = server.players().players.get(&victim).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    let mut worn: [Option<WornPiece>; 5] = [None, None, None, None, None];
    let mut worn_len = 0usize;
    if let Some(p) = server.players().players.get(&victim) {
        for (slot, flat) in [
            (EquipmentSlot::Feet, 8usize),
            (EquipmentSlot::Legs, 7),
            (EquipmentSlot::Chest, 6),
            (EquipmentSlot::Head, 5),
        ] {
            let Some(s) = p.inventory.slots[flat].0.as_ref() else { continue };
            if !health::stack_has_enchantments(s) {
                continue;
            }
            let max_damage = beichen_menu::max_damage(s);
            worn[worn_len] = Some(WornPiece {
                slot,
                flat,
                comps: health::stack_components(&server.core().enchantments, s),
                item_id: s.item.0 as u32,
                item_name: s.item.name().to_string(),
                stack: Durability { damage: beichen_menu::damage(s), max_damage, count: s.count },
                damageable: beichen_menu::is_damageable(s),
            });
            worn_len += 1;
        }
    } else {
        for (slot, comps) in crate::enchant_effects::equipment_components(server, victim) {
            if !matches!(
                slot,
                EquipmentSlot::Feet | EquipmentSlot::Legs | EquipmentSlot::Chest | EquipmentSlot::Head | EquipmentSlot::Body
            ) {
                continue;
            }
            if comps.is_empty() || worn_len >= worn.len() {
                continue;
            }
            worn[worn_len] = Some(WornPiece {
                slot,
                flat: 0,
                comps,
                item_id: 0,
                item_name: String::new(),
                stack: Durability { damage: 0, max_damage: 0, count: 1 },
                damageable: false,
            });
            worn_len += 1;
        }
    }
    if worn_len == 0 {
        return;
    }
    let mut pieces: Vec<mc_rules::enchant::VictimPiece<'_>> = Vec::with_capacity(worn_len);
    for w in worn[..worn_len].iter().flatten() {
        pieces.push(mc_rules::enchant::VictimPiece {
            slot: w.slot,
            components: &w.comps,
            item_id: w.item_id,
            item_name: &w.item_name,
            damageable: w.damageable,
            stack: w.stack,
        });
    }
    // Vanilla draws the chance and Unbreaking rolls from the level's RNG and `DamageEntity`'s amount from the
    // damaged entity's own random; the port has no per-entity random, so the amount takes its own draw from the game RNG.
    let mut level_rng = health::McRand(server.game_rng());
    let mut entity_rng = health::McRand(server.game_rng());
    let steps = mc_rules::enchant::victim_post_attack_effects(
        &server.core().enchantments,
        &mut pieces,
        creative,
        victim_query,
        damage,
        &mut level_rng,
        &mut entity_rng,
    );
    for step in steps {
        match step {
            mc_rules::enchant::PostAttackStep::Damage { target, amount, damage_type } => {
                let eid = post_attack_target(attacker, victim, target);
                crate::enchant_effects::hurt_by_enchantment(server, eid, Some(victim), &damage_type, amount);
            }
            mc_rules::enchant::PostAttackStep::Wear { slot, outcome } => {
                let Some(w) = worn[..worn_len].iter().flatten().find(|w| w.slot == slot) else { continue };
                let before = server.players().players.get(&victim).and_then(|p| p.inventory.slots[w.flat].0.clone());
                if let Some(before) = before {
                    health::write_worn_piece(server, victim, w.flat, slot, &before, &outcome);
                }
            }
            mc_rules::enchant::PostAttackStep::Other(out) => {
                let eid = post_attack_target(attacker, victim, out.target);
                let pos = entity_feet(server, eid);
                crate::enchant_effects::apply(server, eid, Some(attacker), &out.effect, pos);
            }
        }
    }
}

/// Cooldown group key shared across all spear tiers for the lunge enchant nerf.
pub(crate) const LUNGE_COOLDOWN_GROUP: &str = "minecraft:lunge";

/// All 7 spear item IDs that display the lunge cooldown sweep on clients.
pub(crate) const LUNGE_SPEAR_IDS: [&str; 7] = [
    "minecraft:wooden_spear",
    "minecraft:stone_spear",
    "minecraft:copper_spear",
    "minecraft:iron_spear",
    "minecraft:golden_spear",
    "minecraft:diamond_spear",
    "minecraft:netherite_spear",
];

/// `Player.postPiercingAttack` (`Player`, `LivingEntity`)
/// → `EnchantmentHelper.doPostPiercingAttackEffects` (`EnchantmentHelper`):
/// the mainhand weapon's `post_piercing_attack` effects (lunge) apply to the user
/// (`Enchantment.doPostPiercingAttack`, `Enchantment`). Runs after
/// every non-deflected `Player.attack`, landed or not.
pub fn post_piercing_attack(server: &mut ServerState, player_id: i32) {
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    let Some(user) = server.entity_query(player_id) else { return };
    let weapon = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.inventory.slots[36 + p.inventory.selected as usize].0.clone());
    let Some(weapon) = weapon else { return };
    let comps = weapon_components(reg, &weapon);
    let mut rng = health::McRand(server.game_rng());
    let outcomes = mc_rules::enchant::post_piercing_attack_effects(reg, &comps, user, &mut rng);
    if outcomes.is_empty() {
        return;
    }
    let lunge_level = reg.level_on(&comps, LUNGE_COOLDOWN_GROUP, EquipmentSlot::Mainhand);
    if server
        .players()
        .players
        .get(&player_id)
        .is_some_and(|p| p.item_cooldowns.get(LUNGE_COOLDOWN_GROUP).copied().unwrap_or(0) > 0)
    {
        return;
    }
    let cooldown_ticks = {
        let mut g = server.take_game_slot();
        let cd = g
            .as_mut()
            .map(|g| g.on_lunge_cooldown(server.as_host_ops_mut(), player_id, lunge_level))
            .unwrap_or(0);
        let _ = server.swap_game_slot(g);
        cd
    };
    apply_entity_outcomes(server, player_id, player_id, &outcomes);
    if cooldown_ticks > 0 {
        use beichen_player::conn::ConnExt as _;
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.item_cooldowns
                .insert(LUNGE_COOLDOWN_GROUP.to_string(), cooldown_ticks);
            for spear_id in LUNGE_SPEAR_IDS {
                p.conn.send_shared(
                    wp::Cooldown::ID,
                    beichen_state::entity_util::cooldown_packet(spear_id, cooldown_ticks),
                );
            }
        }
    }
}

/// `damageSources().playerAttack(attacker)` — `causing`/`direct` = the
/// attacking player (drives `death.attack.player` + the pvp gamerule). Both
/// carry the attacker's fall/flight state, the view `direct_attacker` and
/// `attacker` entity predicates read (wind burst's `fall_distance min 1.5`
/// and `is_flying false`, `wind_burst.json`). `victim` is the hit target: its
/// position is the damage context's `LootContextParams.ORIGIN`
/// (`Enchantment.damageContext`, `Enchantment`), so the weapon's
/// post-attack conditions see the world weather/sky there (channeling's
/// lightning needs a thunderstorm).
fn player_attack_source(att: &Attacker, victim: i32, server: &ServerState) -> DamageSource<'static> {
    // `getItemDamageSource` (`MaceItem`): a smashing mace's hit is `mace_smash`.
    let smash = wields_mace(att) && mc_rules::projectile::can_smash_attack(att.fall_distance, att.fall_flying);
    let mut src = health::mk_simple_source(if smash { "minecraft:mace_smash" } else { "minecraft:player_attack" });
    // `DamageSources.playerAttack` (`DamageSources`) sets no raw position; the
    // direct entity (the attacker) supplies `getSourcePosition()` (`DamageSource`).
    src.direct_position = Some((att.pos.x, att.pos.y, att.pos.z));
    src.is_direct = Some(true);
    src.causing_is_player = true;
    let attacker = EntityQuery {
        entity_type_name: Some("minecraft:player"),
        is_player: true,
        fall_distance: att.fall_distance,
        is_fall_flying: att.fall_flying,
        flying: att.flying,
        on_ground: att.on_ground,
        sprinting: att.sprinting,
        ..Default::default()
    };
    src.causing = Some(attacker);
    src.direct = Some(attacker);
    src.location = victim_location(server, victim);
    src
}

/// Whether the attacker's weapon is a mace — the item whose `hurtEnemy`, `postHurtEnemy`
/// and `getItemDamageSource` run the smash (`MaceItem`).
fn wields_mace(att: &Attacker) -> bool {
    att.weapon.as_ref().is_some_and(|s| s.item.name() == "minecraft:mace")
}

/// The enchant damage context's `ORIGIN` for one victim entity — its feet
/// position's weather/sky view (`Enchantment`).
pub fn victim_location(server: &ServerState, victim: i32) -> Option<mc_rules::enchant::LocationQuery> {
    let (pos, level) = server
        .players().players
        .get(&victim)
        .map(|p| (p.pos, p.level))
        .or_else(|| server.entity_of(victim).map(|e| (e.feet_pos(), e.level)))?;
    Some(crate::enchant_effects::location_query(server, level, pos))
}

/// The `Player` attacker snapshot — read once so every attack path (the
/// packet layer, the mob/player branches, the riptide spin touch) shares
/// identical inputs. While the auto spin runs, the weapon and the base
/// damage come from the spin state: `Player.getWeaponItem` returns
/// `autoSpinAttackItemStack` (`Player`) and `attack` reads
/// `autoSpinAttackDmg`.
fn attacker_snapshot(server: &mut ServerState, player_id: i32) -> Option<Attacker> {
    // `canCriticalAttack` reads `onClimbable()` and `isInWater()` (`Player`); both are only read once a
    // fall could crit, so the probes run for a falling attacker alone.
    let (on_climbable, in_water) = match server.players().players.get(&player_id) {
        Some(q) if !q.on_ground && q.fall_distance > 0.0 => {
            let feet = mc_data::math::BlockPos::new(
                q.pos.x.floor() as i32,
                q.pos.y.floor() as i32,
                q.pos.z.floor() as i32,
            );
            let spectator = q.gamemode == beichen_player::GAMEMODE_SPECTATOR;
            let fall_flying = beichen_state::entity_util::player_is_fall_flying(q);
            let world = &server.level(q.level).world;
            (
                beichen_state::entity_util::living_on_climbable(world, feet, spectator, fall_flying),
                server.player_is_in_water(player_id),
            )
        }
        _ => (false, false),
    };
    // Mutable reads: `AttributeMap.value` mutates.
    let p = server.players_mut().players.get_mut(&player_id)?;
    let fall_flying = p.pose == beichen_player::pose::FALL_FLYING;
    let spin = p.auto_spin_attack_ticks > 0;
    let held = || p.inventory.slots[36 + p.inventory.selected as usize].0.clone();
    let weapon = if spin {
        p.auto_spin_attack_stack.clone().or_else(held)
    } else {
        held()
    };
    let slow_falling = {
        static SLOW_FALLING_ID: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
        let id = *SLOW_FALLING_ID.get_or_init(|| health::effect_id("minecraft:slow_falling"));
        !p.effects.is_empty() && p.effects.contains_key(&id)
    };
    let effective_fall_distance = if slow_falling { 0.0 } else { p.fall_distance };
    Some(Attacker {
        level: p.level,
        pos: p.pos,
        yaw: p.y_rot,
        gamemode: p.gamemode,
        // `ServerGamePacketListenerImpl.hasClientLoaded()` is DERIVED:
        // `!waitingForRespawn && clientLoadedTimeoutTimer <= 0`. Reading the
        // raw `client_loaded` latch instead made every client that never sent
        // `player_loaded` unable to attack, even after the 60-tick
        // `tickClientLoadTimeout` fallback (the Azalea bot does exactly that
        // when its chunk view lags; `kb_diff` saw 3-in-10 silent misses).
        loaded: p.has_client_loaded(),
        dead: p.dead,
        delta: p.delta,
        on_ground: p.on_ground,
        on_climbable,
        in_water,
        passenger: p.vehicle.is_some(),
        sprinting: p.is_sprinting(),
        fall_distance: effective_fall_distance,
        strength_ticks: p.attack_strength_ticks,
        active_slot: p.use_item_stack.is_some().then_some(p.use_item_hand),
        damage: p.attributes.value("attack_damage") as f32,
        speed: p.attributes.value("attack_speed"),
        sweep_ratio: p.attributes.value("sweeping_damage_ratio") as f32,
        knockback_attr: p.attributes.value("attack_knockback") as f32,
        range: p.attributes.value("entity_interaction_range") as f64,
        eye_h: p.eye_height(),
        move_speed: p.attributes.value("movement_speed") as f64,
        weapon,
        blinded: p.effects.contains_key(&health::effect_id("minecraft:blindness")),
        auto_spin_attack: spin,
        auto_spin_attack_dmg: p.auto_spin_attack_dmg,
        fall_flying,
        flying: fall_flying || p.is_flying,
    })
}

/// The target's feet-box view shared by the range gate and the damage
/// paths: Player `pos` is feet (vanilla `Entity.position`); non-player
/// store `pos` is the physics CENTER — converted to feet.
fn target_view(server: &ServerState, target: i32) -> Option<(Vec3, f64, f64, bool)> {
    if let Some(t) = server.players().players.get(&target) {
        let s = t.scale();
        return Some((t.pos, PLAYER_HALF_W * s, PLAYER_HEIGHT * s, true));
    }
    let e = server.entity_of(target)?;
    let (w, h) = e.kind.dims();
    Some((e.feet_pos(), w as f64 / 2.0, h as f64, false))
}

/// The level `target` lives in: a player's own `level`, or the level a non-player
/// entity is tracked in (`entity_of` resolves through the tracker).
fn target_level(server: &ServerState, target: i32) -> Option<beichen_state::level::LevelId> {
    if let Some(t) = server.players().players.get(&target) {
        return Some(t.level);
    }
    server.entity_of(target).map(|e| e.level)
}

/// `handleAttack` (the PACKET layer, `ServerGamePacketListenerImpl`):
/// the loaded/spectator gate, the part resolve, the range gate, the
/// invalid-target disconnect and the `EntityAttackEvent` gate, then
/// `Player.attack`'s core.
pub fn handle_attack(server: &mut ServerState, player_id: i32, target: i32) {
    // Equipment → attributes first: `getAttributeValue` must see the held
    // weapon (`refresh_attributes` rebuilds the map from inventory slots;
    // callers on other paths may not have run it this tick).
    health::refresh_attributes(server, player_id);
    health::refresh_attributes(server, target);

    let Some(att) = attacker_snapshot(server, player_id) else { return };
    if att.gamemode == beichen_player::GAMEMODE_SPECTATOR {
        if att.loaded && !att.dead {
            crate::spectator::handle_spectator_action(server, player_id, Some(target));
        }
        return;
    }
    if !att.loaded || att.dead {
        return;
    }

    // `if (!mainHandItem.has(DataComponents.PIERCING_WEAPON))`
    // (`ServerGamePacketListenerImpl`): a spear never runs
    // `Player.attack` from the attack packet — its damage comes from STAB
    // (`PiercingWeapon.attack`) and the charge (`KineticWeapon.damageEntities`).
    // Also honor `Player.cannotAttackWithItem(mainHandItem, 5)` for any weapon
    // with `minecraft:minimum_attack_charge`.
    if let Some(weapon) = &att.weapon {
        if crate::spear::is_piercing_weapon(weapon) {
            return;
        }
        let min_charge = crate::spear::minimum_attack_charge(weapon);
        if mc_rules::spear::cannot_attack_with_item(
            min_charge,
            att.strength_ticks,
            5,
            mc_rules::spear::attack_strength_delay(att.speed),
        ) {
            return;
        }
    }

    // `EnderDragonPart` hit ids are not in the entity store; resolve them to
    // the parent dragon before the range gate (`ServerLevel.getEntity`
    // dragonParts fallback, `ServerLevel`;
    // `EnderDragonPart.hurtServer` forwards to the dragon,
    // `EnderDragonPart`).
    let (target, dragon_part) = match server.dragon_part_owner(target) {
        Some((dragon, idx)) => (dragon, Some(idx)),
        None => (target, None),
    };

    // `level.getEntityOrPart(packet.entityId())` (`ServerGamePacketListenerImpl`)
    // resolves the target in the attacker's own level only: an id from another
    // dimension is not found and the packet does nothing (no damage, no deflection,
    // no event). Before this gate a player in the Nether hit an entity that shared
    // its xyz in the Overworld.
    if target_level(server, target) != Some(att.level) {
        return;
    }

    // A discarded entity is no longer attackable. `level.getEntityOrPart(packet.entityId())`
    // (`ServerGamePacketListenerImpl`, `ServerLevel`) reads the level's
    // live lookup, and `Entity.setRemoved` (`Entity`) takes the entity out of it in
    // the same call: `levelCallback.onRemove` → `PersistentEntitySectionManager.Callback.onRemove`
    //  → `stopTracking` → `EntityLookup.remove` drops the id
    // from `byId`. So a second `ServerboundAttackPacket` for a target the first packet discarded
    // resolves no target at all — it cannot deal damage, play a cue or fire an event. Here every
    // queued packet runs in the Phase-1 event pump, before the Phase-6 dead-entity sweep, so the
    // target is still in our store with `removed` set (vanilla's equivalent is "not found").
    // Without this gate a 10-packet burst on one chest boat destroyed it ten times: ten boat items
    // and ten copies of its container.
    if server.entity_of(target).is_some_and(|e| e.removed) {
        return;
    }

    // --- Target view + range gate (`isWithinAttackRange`). ---
    let Some((tgt_pos, half_w, height, tgt_is_player)) = target_view(server, target) else {
        return;
    };
    let eye = Vec3::new(att.pos.x, att.pos.y + att.eye_h, att.pos.z);
    // Vanilla `AttackRange.isInRange` (`AttackRange`) compares
    // `sqrt(distanceToSqr) <= effectiveMaxRange + margin + buffer` with a
    // strict `distance >= minReach` lower bound — inclusive on the max edge.
    // `isInRange` (`AttackRange`):
    // `minReach - hitboxMargin - extraBuffer` .. `maxReach + hitboxMargin +
    // extraBuffer`.
    let max_range = att.range + ATTACK_HITBOX_MARGIN + ATTACK_RANGE_BUFFER;
    let mut dist_sqr = aabb_distance_to_sqr(eye, tgt_pos, half_w, height);
    // A struck dragon part (outstretched head/wing/tail) is gated on its own box: the
    // root box alone falsely rejects hits that land on a far-reaching part.
    if let Some(idx) = dragon_part {
        if let Some(pb) = server.entity_of(target).and_then(|e| match &e.data {
            EntData::Dragon(d) => d.parts.get(idx as usize).copied(),
            _ => None,
        }) {
            let feet = Vec3::new(pb.center.x, pb.center.y - f64::from(pb.height) / 2.0, pb.center.z);
            dist_sqr = dist_sqr.min(aabb_distance_to_sqr(eye, feet, f64::from(pb.half_width), f64::from(pb.height)));
        }
    }
    if dist_sqr > max_range * max_range {
        return;
    }
    // Invalid targets (`handleAttack` disconnects).
    if target == player_id {
        return;
    }
    if let Some(e) = server.entity_of(target) {
        if matches!(e.kind, EntityKind::Item | EntityKind::ExperienceOrb) {
            server.disconnect_player(player_id, mc_protocol::text::Text::literal("Attempting to attack an invalid entity"));
            return;
        }
    }

    // GameMode `EntityAttackEvent` gate.
    let allowed = if server.listens(beichen_state::hooks::EventKind::Attack) {
        let mut g = server.take_game_slot();
        let a = g
            .as_mut()
            .map(|g| g.on_attack(server.as_host_ops_mut(), player_id, target))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        a
    } else {
        true
    };
    if !allowed {
        return;
    }

    attack_core(server, player_id, target, &att, tgt_pos, tgt_is_player, dragon_part);
}

/// The sweep knockback direction `(sin(yRot), -cos(yRot))` (`Player.doSweepAttack`, `Player`), read
/// through the `Mth` tables at the attacker's float yaw product.
fn sweep_knockback_dir(yaw_deg: f32) -> (f64, f64) {
    let yaw = yaw_deg * 0.017_453_292_f32;
    (
        f64::from(mc_rules::mth::sin(f64::from(yaw))),
        -f64::from(mc_rules::mth::cos(f64::from(yaw))),
    )
}

/// `LivingEntity.knockback(power, xd, zd, …)` (`LivingEntity`) on a player victim, for a unit
/// direction `(xd, zd)`: the power scaled by knockback resistance, then `delta = delta/2 - dir·power` with the
/// ground lift `y = min(0.4, dy/2 + power)`. `needsSync` (`LivingEntity`) reaches the viewers through the
/// tracker. The victim's own motion packet is the caller's `hurt_marked`/`velocity_sync`, already set by the hurt.
fn knockback_player(server: &mut ServerState, eid: i32, power: f64, dir: (f64, f64)) {
    let resistance = server.knockback_resistance(eid);
    let power = power * (1.0 - resistance);
    if power <= 0.0 {
        return;
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let (dx, dz) = (dir.0 * power, dir.1 * power);
    let y = if p.on_ground {
        (p.delta.y / 2.0 + power).min(0.4)
    } else {
        p.delta.y
    };
    p.delta = Vec3::new(p.delta.x / 2.0 - dx, y, p.delta.z / 2.0 - dz);
    p.hurt_marked = true;
    p.velocity_sync = true;
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.needs_sync = true;
    }
}

/// The bounding box of a living sweep target: a player's hitbox, or a store entity's dimensions box at its centre
/// (`Entity.getBoundingBox`). `None` when the id names no entity.
fn living_box(server: &ServerState, eid: i32) -> Option<Aabb> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(health::player_hitbox(p.pos));
    }
    let e = server.entity_of(eid)?;
    Some(beichen_state::entity_util::entity_aabb_of(e.kind, e.pos))
}

/// `Player.doSweepAttack`'s victim query (`Player`): every `LivingEntity` of the attacker's level whose
/// bounding box meets the target's box inflated by `(1.0, 0.25, 1.0)` (`getEntitiesOfClass` over
/// `entity.getBoundingBox().inflate(...)`, `EntityGetter`, `EntitySection`). The attacker, the
/// primary target, the attacker's allies (`isAlliedTo`), marker armor stands and spectators (`NO_SPECTATORS`) are out,
/// and so is any whose feet are 3 blocks or more from the attacker (`distanceToSqr(nearby) < 9.0`, `Player`).
/// The victims are read live from the store, not from the per-tick mob snapshot: a sweep must see an entity spawned
/// earlier in the same tick (the snapshot is rebuilt once per tick and would miss it). Players come first, then the
/// level's entities in store order; no candidate list is built.
fn sweep_victims(server: &mut ServerState, attacker: i32, target: i32, attacker_feet: Vec3, level: beichen_state::level::LevelId) -> Vec<i32> {
    let Some(target_box) = living_box(server, target) else {
        return Vec::new();
    };
    sweep_victims_around(server, attacker, target, target_box, attacker_feet, level)
}

/// [`sweep_victims`] around a `target_box` the caller read before the hit: the primary target may be gone from the store
/// by the time the sweep runs (an exploded end crystal, a broken armor stand), while vanilla still reads its box.
fn sweep_victims_around(
    server: &mut ServerState,
    attacker: i32,
    target: i32,
    target_box: Aabb,
    attacker_feet: Vec3,
    level: beichen_state::level::LevelId,
) -> Vec<i32> {
    let search = target_box.inflated(1.0, 0.25, 1.0);
    // Spatial broad-phase for non-player entities (preserves exact store iteration order).
    let nearby_eids = server
        .level_mut(level)
        .entities
        .nearby_entity_eids_in_order(search);
    let server = &*server;
    // `!this.isAlliedTo(nearby)` (`Player`), resolved per candidate (`mobs::ally::sweep_allied`).
    let allied = |eid: i32| server.sweep_allied(attacker, eid);
    let near = |feet: Vec3| {
        let (dx, dy, dz) = (attacker_feet.x - feet.x, attacker_feet.y - feet.y, attacker_feet.z - feet.z);
        dx * dx + dy * dy + dz * dz < 9.0
    };
    let mut out = Vec::new();
    for (&eid, p) in &server.players().players {
        if eid == attacker
            || eid == target
            || p.level != level
            || p.dead
            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
            || !health::player_hitbox(p.pos).intersects(&search)
            || !near(p.pos)
            || allied(eid)
        {
            continue;
        }
        out.push(eid);
    }
    for eid in nearby_eids {
        if eid == attacker || eid == target {
            continue;
        }
        let Some(e) = server.entity_of(eid) else { continue };
        let living = match &e.data {
            EntData::Mob(m) => !m.living.is_dead_or_dying(),
            // A marker stand is not a LivingEntity victim (`Player`).
            EntData::ArmorStand { marker, .. } => !*marker,
            _ => false,
        };
        if e.removed
            || e.level != level
            || !living
            || !beichen_state::entity_util::entity_aabb_of(e.kind, e.pos).intersects(&search)
            || !near(e.feet_pos())
            || allied(eid)
        {
            continue;
        }
        out.push(eid);
    }
    out
}

/// `nearby.hurtServer(serverLevel, damageSource, enchantedDamage)` (`Player`) for one swept victim: a player
/// through the player hurt path, a mob through `hurt_mob`, an armor stand through its own hurt. Returns whether the hit
/// landed, which gates the sweep's knockback.
fn sweep_hurt(server: &mut ServerState, attacker: i32, victim: i32, att: &Attacker, amount: f32) -> bool {
    let src = player_attack_source(att, victim, server);
    if server.players().players.contains_key(&victim) {
        health::hurt_player_full(server, victim, src, amount, None, Some(attacker)).is_some_and(|r| r.success)
    } else if matches!(server.entity_of(victim).map(|e| &e.data), Some(EntData::ArmorStand { .. })) {
        server.hurt_armor_stand(victim, &src, Some(attacker))
    } else {
        server.hurt_mob(victim, &src, amount, Some(attacker))
    }
}

/// `nearby.knockback(0.4, sin(yRot), -cos(yRot), damageSource, enchantedDamage)` (`Player`) after a landed
/// sweep hit: the five-argument overload (`comesFromEffect = false`) on a mob or armor stand (a `LivingEntity` with no
/// knockback resistance, `ArmorStand`), the motion of a player.
fn sweep_knockback(server: &mut ServerState, attacker: i32, victim: i32, att: &Attacker, damage: f32) {
    if server.players().players.contains_key(&victim) {
        knockback_player(server, victim, 0.4, sweep_knockback_dir(att.yaw));
    } else if let Some(resistance) = match server.entity_of(victim).map(|e| &e.data) {
        Some(EntData::Mob(_)) => Some(server.knockback_resistance(victim)),
        Some(EntData::ArmorStand { .. }) => Some(0.0),
        _ => None,
    } {
        let hit = beichen_state::entity_util::KnockbackHit {
            power: 0.4,
            dir: Some(sweep_knockback_dir(att.yaw)),
            attacker: Some(attacker),
            damage,
            comes_from_effect: false,
        };
        let mut kb_rng = server.game_rng();
        server.knockback_mob(victim, &hit, resistance, &mut kb_rng);
    }
}

/// The `Player.attack` core (`Player`) behind `handleAttack`'s
/// packet gates — and behind the riptide spin touch, which reaches it from
/// `checkAutoSpinAttack → doAutoAttackOnTouch → attack`
/// (`LivingEntity`, `Player`) with the swept
/// box as its range: the packet layer's range gate, invalid-target
/// disconnect and `EntityAttackEvent` never run for a touch.
fn attack_core(
    server: &mut ServerState,
    player_id: i32,
    target: i32,
    att: &Attacker,
    tgt_pos: Vec3,
    tgt_is_player: bool,
    dragon_part: Option<u8>,
) {
    if !tgt_is_player {
        // `Player.attack` → `Player.deflectProjectile` (`Player`): a
        // `#redirectable_projectile` target (`redirectable_projectile.json`: the
        // ghast's `LargeFireball`, a `WindCharge`, a `BreezeWindCharge`) is
        // deflected along the attacker's look and re-owned instead of taking
        // damage, with the nodamage cue. A refused deflection (a fresh wind
        // charge, `WindCharge`) falls through to the normal attack.
        let redirectable = server.is_redirectable_projectile(target);
        if redirectable
            && server.deflect_projectile_aim(target, Some(player_id))
        {
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                p.attack_strength_ticks = 0;
            }
            // `playSound(PLAYER_ATTACK_NODAMAGE)` — default volume
            // and pitch, PLAYER sound source.
            server.broadcast_sound(
                att.level,
                "minecraft:entity.player.attack.nodamage",
                att.pos,
                SoundSource::Players,
                1.0,
                1.0,
            );
            return;
        }
        // A living mob runs the full `Player.attack` pipeline (damage,
        // knockback, enchantments, sweep); the remaining non-player kinds
        // keep the arrow-only melee path.
        if server.entity_of(target).map(|e| e.kind.is_mob()).unwrap_or(false) {
            melee_hit_mob(server, player_id, target, att);
        } else if server
            .entity_of(target)
            .map(|e| matches!(e.data, EntData::Boat(_) | EntData::Minecart(_) | EntData::MinecartTnt { .. }))
            .unwrap_or(false)
        {
            // `VehicleEntity.hurtServer` (`VehicleEntity`) — the
            // boat/cart takes `damage*10` accumulated damage and breaks past
            // 40 (`AbstractBoat.animateHurt` doubles the float damage first).
            melee_hit_vehicle(server, player_id, target, att);
        } else if server
            .entity_of(target)
            .map(|e| e.kind == EntityKind::EnderDragon)
            .unwrap_or(false)
        {
            melee_hit_dragon(server, player_id, target, dragon_part, att, tgt_pos);
        } else if server
            .entity_of(target)
            .map(|e| matches!(e.data, EntData::Interaction { .. }))
            .unwrap_or(false)
        {
            // `Interaction.skipAttackInteraction` (`Interaction`):
            // the attack is recorded (uuid + game time) and `hurtServer`
            // returns false — no damage, the response flag only colors the
            // client's swing feedback.
            server.interaction_record_attack(target, player_id);
        } else if server
            .entity_of(target)
            .map(|e| matches!(e.data, EntData::ItemFrame { .. }))
            .unwrap_or(false)
        {
            // `ItemFrame.hurtServer` (`ItemFrame`): a
            // player's melee hit is not an explosion, so a framed item
            // drops the item and an empty frame breaks outright.
            let level = server.entity_of(target).map(|e| e.level).unwrap_or(beichen_state::level::LevelId::OVERWORLD);
            server.frame_hurt(level, target, Some(player_id), false);
        } else if server
            .entity_of(target)
            .map(|e| matches!(e.data, EntData::Painting { .. }))
            .unwrap_or(false)
        {
            // `BlockAttachedEntity.hurtServer` (`BlockAttachedEntity`):
            // a player's melee hit breaks the painting and drops its item (none
            // in creative).
            let level = server.entity_of(target).map(|e| e.level).unwrap_or(beichen_state::level::LevelId::OVERWORLD);
            server.painting_hurt(level, target, Some(player_id));
        } else if server
            .entity_of(target)
            .map(|e| matches!(e.data, EntData::ArmorStand { .. }))
            .unwrap_or(false)
        {
            melee_hit_armor_stand(server, player_id, target, att);
        } else if server
            .entity_of(target)
            .map(|e| matches!(e.data, EntData::Cushion { .. }))
            .unwrap_or(false)
        {
            // `BlockAttachedEntity.skipAttackInteraction` (`BlockAttachedEntity`)
            // → `hurtOrSimulate(playerAttack)` → `Cushion.hurtServer` (`Cushion`):
            // any hand breaks it; the `mayBuild` gate lives in `cushion::hurt`.
            // `player_attack` is not in `#minecraft:bypasses_invulnerability`.
            server.cushion_hurt(target, Some(player_id), false);
        } else if server
            .entity_of(target)
            .map(|e| e.kind == EntityKind::EndCrystal)
            .unwrap_or(false)
        {
            melee_hit_crystal(server, player_id, target, att);
        } else if server
            .entity_of(target)
            .map(|e| e.kind == EntityKind::ShulkerBullet)
            .unwrap_or(false)
        {
            melee_hit_shulker_bullet(server, player_id, target, att);
        } else {
            melee_hit_entity(server, target);
        }
        post_piercing_attack(server, player_id);
        return;
    }

    let shield_delay = {
        let victim = server.entity_knobs(target);
        (victim.base != beichen_paper::KnobBase::Vanilla).then_some(victim.paper_world.shield_blocking_delay)
    };
    let shield_compensation_max_ms = server.core().knobs.beichen.combat.shield_lag_compensation_max_ms;

    // --- `Player.attack` inputs --------------------------------------------------
    let mut rng = health::McRand(server.game_rng());
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let weapon_input = weapon_guard.input(att);

    // Victim snapshot (armor pieces borrow the guard + player slots).
    let (
        v_pos,
        v_yaw,
        v_health,
        v_absorption,
        v_dead,
        v_delta,
        v_on_ground,
        v_hurt_marked,
        v_using,
        v_elapsed,
        v_block_stack,
        v_resistance,
        v_fire_res,
        v_armor,
        v_tough,
        v_kb_res,
    ) = {
        let Some(v) = server.players_mut().players.get_mut(&target) else { return };
        (
            v.pos,
            v.y_rot,
            v.health,
            v.absorption,
            v.dead,
            v.delta,
            v.on_ground,
            v.hurt_marked,
            v.use_item_stack.is_some(),
            (v.use_item_duration - v.use_item_remaining).max(0)
                + if shield_compensation_max_ms > 0 {
                    (v.keepalive.latency.max(0) / 2).min(shield_compensation_max_ms) / 50
                } else {
                    0
                },
            v.use_item_stack.clone(),
            v.effects
                .get(&health::effect_id("minecraft:resistance"))
                .map(|i| i.amplifier),
            v.effects.contains_key(&health::effect_id("minecraft:fire_resistance")),
            v.attributes.value("armor") as f32,
            v.attributes.value("armor_toughness") as f32,
            v.attributes.value("knockback_resistance") as f32,
        )
    };
    let block_comp = v_block_stack
        .as_ref()
        .map(|s| weapon_components(&server.core().enchantments, s));
    let blocks_attacks = block_comp
        .as_ref()
        .and_then(|c| c.get("minecraft:blocks_attacks"))
        .and_then(damage::parse_blocks_attacks);
    // Paper removed the world `shield-blocking-delay` knob in 26.1.2
    // (`RemovedConfigurations`); Meetups still ships 5 ticks. When
    // not vanilla, override `BlocksAttacks.blockDelayTicks`
    // (`LivingEntity`).
    let mut blocks_attacks = blocks_attacks;
    if let Some(delay) = shield_delay {
        if let Some(ref mut ba) = blocks_attacks {
            ba.block_delay_seconds = delay as f32 / 20.0;
        }
    }

    let mut victim = VictimInput {
        query: EntityQuery {
            entity_type_name: Some("minecraft:player"),
            is_player: true,
            fall_distance: 0.0,
            is_fall_flying: false,
            ..Default::default()
        },
        is_living: true,
        health: v_health,
        velocity: (v_delta.x, v_delta.y, v_delta.z),
        armor_value: v_armor,
        armor_toughness: v_tough,
        knockback_resistance: v_kb_res,
        absorption: v_absorption,
        resistance_amplifier: v_resistance,
        dead: v_dead,
        invulnerable: false,
        fire_resistance: v_fire_res,
        sleeping: false,
        is_using_item: v_using,
        block_elapsed_ticks: v_elapsed,
        blocks_attacks: blocks_attacks.clone(),
        weapon_is_active: v_using && blocks_attacks.is_some(),
        hurt_marked: v_hurt_marked,
        position: (v_pos.x, v_pos.y, v_pos.z),
        yaw_deg: v_yaw,
        // Paper `LivingEntity` #28: the shield only disables
        // within `Mth.square(200.0)` of the direct entity. Vanilla knobs
        // never gate.
        victim_attacker_dist_sq: if server.core().knobs.base != beichen_paper::KnobBase::Vanilla {
            (att.pos.x - v_pos.x).powi(2)
                + (att.pos.y - v_pos.y).powi(2)
                + (att.pos.z - v_pos.z).powi(2)
        } else {
            f64::INFINITY
        },
    };
    let attacker = AttackerInput {
        attack_damage: att.damage,
        attack_speed: att.speed,
        sweeping_damage_ratio: att.sweep_ratio,
        attack_knockback: att.knockback_attr,
        attack_strength_ticks: att.strength_ticks,
        sprinting: att.sprinting,
        on_ground: att.on_ground,
        on_climbable: att.on_climbable,
        in_water: att.in_water,
        blinded: att.blinded,
        passenger: att.passenger,
        fall_distance: att.fall_distance,
        fall_flying: att.fall_flying,
        auto_spin_attack: att.auto_spin_attack,
        auto_spin_attack_dmg: att.auto_spin_attack_dmg,
        velocity: (att.delta.x, att.delta.y, att.delta.z),
        yaw_deg: att.yaw,
        known_movement_sq: att.delta.x * att.delta.x + att.delta.z * att.delta.z,
        movement_speed: att.move_speed,
        active_item_slot: att.active_slot.map(|h| {
            if h == 1 {
                mc_rules::attributes::EquipmentSlot::Offhand
            } else {
                mc_rules::attributes::EquipmentSlot::Mainhand
            }
        }),
        // `getSecondsToDisableBlocking` gate — the weapon item is the
        // attacker's active item iff the attacker isn't using another hand.
        weapon_is_active: att.active_slot.map(|h| h == 0).unwrap_or(true),
    };

    // One `Arc` clone (refcount bump) so the registry borrow outlives the
    // `&mut server` calls after the attack.
    let reg_arc = server.core().enchantments.clone();
    let source = player_attack_source(att, target, server);
    let attack = attack::player_attack(
        &attacker,
        &victim,
        &weapon_input,
        &source,
        &reg_arc,
        &mut rng,
    );
    // The player's own melee source does not scale with difficulty (`scalesWithDifficulty` is false for a player
    // attacker), so the total is the attack's; `hurt_player_full` applies the scaling for the sources that do.
    let total = attack.total_damage;

    // `Player.attack` resets via `onAttack → resetOnlyAttackStrengthTicker`
    // (`Player`): this is the attack's own reset. `handle_punch`
    // resets separately for the swing packet (`ServerGamePacketListenerImpl`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    // `Player.attack` (`Player`): the sprint cue plays before `hurtOrSimulate`, hit or miss.
    play_knockback_cue(server, att.level, att.pos, attack.knockback_attack);

    let hurt_res = if attack.hit && total > 0.0 {
        health::hurt_player_with_swing(
            server, target, source.clone(), total, None, Some(player_id),
            Some((attack.critical, attack.attack_strength)),
        )
    } else {
        None
    };
    if hurt_res.is_none() {
        beichen_state::replay::FidelityState::missed(server, player_id, target, attack.attack_strength);
    }
    let Some(hurt) = hurt_res.filter(|r| r.success) else {
        server.broadcast_sound(
            att.level,
            "minecraft:entity.player.attack.nodamage",
            att.pos,
            SoundSource::Players,
            1.0,
            1.0,
        );
        post_piercing_attack(server, player_id);
        return;
    };

    // `EntityDamageByEntityEvent` at MONITOR with `ignoreCancelled`
    // (`CustomItemManager.onPlayerDamageEntity`, `api/items/
    // CustomItemManager`) — the attacker's main-hand plugin item
    // reads `event.isCritical()` after the hit landed.
    melee_hit_hook(server, player_id, target, attack.critical, hurt.dealt);

    // `Player.attack` (Player): a landed hit costs 0.1 exhaustion
    // (`FoodConstants.EXHAUSTION_ATTACK`).
    health::cause_exhaustion(server, player_id, 0.1);

    // `Player.damageStatsAndHearts` (`Player`): the health the
    // victim actually lost, its `DAMAGE_DEALT` stat, and — when that loss is
    // over 2.0 — a DAMAGE_INDICATOR burst of `(int)(actualDamage * 0.5)`
    // particles at `entity.getY(0.5)` with spread (0.1, 0, 0.1) and speed 0.2.
    //
    // `send_particles_at` already limits to same-level players within 32
    // blocks — vanilla's `ServerLevel.sendParticles` rule — so the burst goes
    // to tracking players only and fires once per hit (rule 11).
    {
        let after = server.players().players.get(&target).map(|p| p.health).unwrap_or(0.0);
        let actual_damage = v_health - after;
        if actual_damage > 2.0 {
            let count = (actual_damage * 0.5) as i32;
            let level = server.player_level(player_id);
            server.send_particles_at(
                level,
                Vec3::new(tgt_pos.x, tgt_pos.y + 0.5, tgt_pos.z),
                mc_protocol::metadata::ParticleOptions::named(
                    "minecraft:damage_indicator",
                    mc_protocol::metadata::ParticleData::None,
                ),
                count,
                Vec3::new(0.1, 0.0, 0.1),
                0.2,
                false,
                Some(player_id),
            );
        }
    }

    // --- Post-hit tail (`Player.attack` 961-1005) -------------------------------

    // `causeExtraKnockback` (`Player`) — enchant + sprint-0.5
    // folds its `knockback()` ONTO the delta `hurtServer` already knocked
    // (the extra fold reads the CURRENT deltaMovement —
    // `LivingEntity.knockback`, LivingEntity); attacker
    // momentum ×0.6 horizontal.
    if attack.knockback_amount > 0.0 {
        // Feed `cause_extra_knockback` the POST-`hurt` delta so the extra
        // fold composes on it exactly as vanilla's chained `knockback()`.
        if let Some(p) = server.players().players.get(&target) {
            victim.velocity = (p.delta.x, p.delta.y, p.delta.z);
        }
        let (ax, ay, az, vx, vy, vz) = attack::cause_extra_knockback(
            attack.knockback_amount,
            att.yaw,
            (att.delta.x, att.delta.y, att.delta.z),
            &mut victim,
            v_kb_res,
            v_on_ground,
            &mut rng,
        );
        if let Some(p) = server.players_mut().players.get_mut(&target) {
            let next = Vec3::new(vx, vy, vz);
            if next.x != p.delta.x || next.y != p.delta.y || next.z != p.delta.z {
                p.delta = next;
                p.hurt_marked = true;
                p.velocity_sync = true;
            }
        }
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.delta.x = ax;
            p.delta.y = ay;
            p.delta.z = az;
        }
        // `causeExtraKnockback` clears sprint only inside `knockbackAmount > 0` (`Player`): a weak
        // sprinting hit keeps it, and the next swing's `canCriticalAttack` (`Player`) reads that.
        // `set_sprinting` also drops the movement_speed modifier (`LivingEntity.setSprinting`).
        if att.sprinting {
            crate::health::set_sprinting(server, player_id, false);
        }
    }
    // `Player.causeExtraKnockback` tail (Player) — runs for
    // EVERY landed player hit (`knockbackAmount == 0` included) while
    // `hurtMarked` is set: the motion packet goes to the victim alone (`connection.send`, Player),
    // `hurtMarked` clears so the tracker pass's velocity tail never resends it, and the victim's server delta
    // is restored to the pre-hit `oldMovement` (captured before `hurtOrSimulate`, Player — the
    // knockback lives in the packet only).
    if server.players().players.get(&target).is_some_and(|p| p.velocity_sync) {
        health::send_motion(server, target);
        if let Some(p) = server.players_mut().players.get_mut(&target) {
            p.velocity_sync = false;
            p.hurt_marked = false;
            p.delta = v_delta;
        }
    }

    // `doSweepAttack` (`Player`): every living entity in the box around the target takes
    // `sweep_damage` and the 0.4 knockback, players and mobs alike (`sweep_victims`).
    if attack.sweep && attack.sweep_damage > 0.0 {
        for eid in sweep_victims(server, player_id, target, att.pos, att.level) {
            if sweep_hurt(server, player_id, eid, att, attack.sweep_damage) {
                sweep_knockback(server, player_id, eid, att, attack.sweep_damage);
            }
        }
        server.broadcast_sound(
            att.level,
            "minecraft:entity.player.attack.sweep",
            att.pos,
            SoundSource::Players,
            1.0,
            1.0,
        );
        // `ServerLevel.sendParticles(ParticleTypes.SWEEP_ATTACK, getX() + dx,
        // getY(0.5), getZ() + dz, 0, dx, 0.0, dz, 0.0)`
        // (`Player.doSweepAttack`, `Player`): ONE particle, count
        // 0, placed one unit along the attacker's facing, with the facing vector
        // as the spread. `LevelParticles` already limits itself to players
        // within 32 blocks on the same level, which is vanilla's
        // `ServerLevel.sendParticles` rule, so the sweep burst goes to tracking
        // players only and exactly once per hit (rule 11).
        let level = server.player_level(player_id);
        // `Player`: `-Mth.sin(getYRot() * 0.017453292F)` and `Mth.cos(...)`, the float product through the table.
        let yaw_rad = att.yaw * 0.017_453_292_f32;
        let dx = -f64::from(mc_rules::mth::sin(f64::from(yaw_rad)));
        let dz = f64::from(mc_rules::mth::cos(f64::from(yaw_rad)));
        server.send_particles_at(
            level,
            Vec3::new(att.pos.x + dx, att.pos.y + 0.5, att.pos.z + dz),
            mc_protocol::metadata::ParticleOptions::named("minecraft:sweep_attack", mc_protocol::metadata::ParticleData::None),
            0,
            Vec3::new(dx, 0.0, dz),
            0.0,
            false,
            Some(player_id),
        );
    }
    // `attackVisualEffects` (`Player`): the crit or strong/weak sound and the crit animations come
    // BEFORE `itemAttackInteraction`, so a mace smash's sound and the post-attack effects follow them.
    attack_visual_effects(server, att.level, target, att.pos, attack.critical, attack.sweep, attack.full_strength, attack.magic_boost);

    // Weapon durability (`hurtEnemy`/`postHurtEnemy` → `itemDamagePerAttack`).
    if attack.weapon_durability_damage > 0 {
        health::hurt_held_item(server, player_id, attack.weapon_durability_damage);
    }

    // `itemAttackInteraction` (`Player`): a mace smash's `hurtEnemy` runs before
    // the post-attack effects, which still read the smash's fall distance.
    if wields_mace(att) {
        mace::hurt_enemy(server, player_id, target);
    }
    // `doPostAttackEffectsWithItemSource` — every evaluated
    // `EnchantmentEntityEffect` (fire aspect, thorns, bane, wind burst,
    // channeling, ...).
    apply_post_attack(server, player_id, target, &attack.post_attack, source.query());
    // `postHurtEnemy` (`Player`): the smash resets the fall after them.
    if wields_mace(att) {
        mace::post_hurt_enemy(server, player_id);
    }

    // `Player.attack` ends with `postPiercingAttack()` (`Player`).
    post_piercing_attack(server, player_id);
}

/// `Player.attack`'s sprint cue (`Player`): a sprint full-strength swing plays `attack.knockback`
/// before `hurtOrSimulate`, whether or not the victim takes the damage. `knockback_attack` already carries the
/// `baseDamage > 0 || magicBoost > 0` gate of `Player.attack` (`rules::attack::player_attack`).
fn play_knockback_cue(server: &mut ServerState, level: beichen_state::level::LevelId, pos: Vec3, knockback_attack: bool) {
    if knockback_attack {
        server.broadcast_sound(level, "minecraft:entity.player.attack.knockback", pos, SoundSource::Players, 1.0, 1.0);
    }
}

/// `Player.attackVisualEffects` (`Player`) after a landed hit, for any victim: a crit plays
/// `attack.crit`; a hit that is neither a crit nor a sweep plays `attack.strong` at full strength or `attack.weak`.
/// A crit sends the crit animation and an enchantment-boosted hit the magic one (`ServerPlayer.crit`/`magicCrit`,
/// `ServerPlayer`). The sweep sound is `doSweepAttack`'s and is played by the caller; the sprint cue
/// is [`play_knockback_cue`], played before the hurt.
fn attack_visual_effects(
    server: &mut ServerState,
    level: beichen_state::level::LevelId,
    target: i32,
    pos: Vec3,
    critical: bool,
    sweep: bool,
    full_strength: bool,
    magic_boost: f32,
) {
    let sound = if critical {
        Some("minecraft:entity.player.attack.crit")
    } else if sweep {
        None
    } else if full_strength {
        Some("minecraft:entity.player.attack.strong")
    } else {
        Some("minecraft:entity.player.attack.weak")
    };
    if let Some(s) = sound {
        server.broadcast_sound(level, s, pos, SoundSource::Players, 1.0, 1.0);
    }
    if critical {
        crit_animate(server, target, wp::Animate::CRITICAL_HIT);
    }
    if magic_boost > 0.0 {
        crit_animate(server, target, wp::Animate::MAGIC_CRITICAL_HIT);
    }
}

/// `ServerPlayer.crit`/`magicCrit` (`ServerPlayer`): 
/// `ClientboundAnimatePacket(entity, CRITICAL_HIT|MAGIC_CRITICAL_HIT)` to the
/// entity's viewers and to the ATTACKER (its own client skips the animation it
/// predicted, but tracks the id, so vanilla sends it either way). 26.3
/// renumbered the actions: 1 = CRITICAL_HIT, 2 = MAGIC_CRITICAL_HIT
/// (`ClientboundAnimatePacket`).
fn crit_animate(server: &mut ServerState, victim: i32, action: u8) {
    let mut body = Vec::with_capacity(8);
    mc_protocol::Encode::encode(&wp::Animate { id: victim, action }, &mut body);
    server.send_entity_packet_to_trackers(
        victim,
        wp::Animate::ID,
        Bytes::from(body),
        true,
    );
}

/// `Player.startAutoSpinAttack` (`Player`): arm the countdown
/// with its precomputed damage and the spin weapon, drop shoulder entities
/// (the port has none), and set the stored living-flags bit 4
/// (`setLivingEntityFlag(4, true)`), which the next metadata flush
/// diffs against its shadow.
pub fn start_auto_spin_attack(
    server: &mut ServerState,
    eid: i32,
    ticks: i32,
    dmg: f32,
    stack: mc_protocol::item::ItemStack,
) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.auto_spin_attack_ticks = ticks;
        p.auto_spin_attack_dmg = dmg;
        p.auto_spin_attack_stack = Some(stack);
        // `beforeTravelBox` for the sweeps starts at the arm point
        // (`LivingEntity`).
        p.auto_spin_prev_pos = p.pos;
        p.set_living_entity_flag(4, true);
    }
}

/// `LivingEntity.aiStep`'s spin-attack block (`LivingEntity`)
/// + `checkAutoSpinAttack`: while armed, count down and sweep
/// the union of the previous tick's box (`beforeTravelBox`) and the current
/// one; the first `LivingEntity` in the box takes `doAutoAttackOnTouch` →
/// `attack` (`Player`), which stops the spin
///  and bounces the attacker by `scale(-0.2)`. Only an
/// EMPTY sweep box with `horizontalCollision` stops the spin
/// once the count reaches 0 the flag clears and the
/// damage and weapon drop.
pub fn tick_auto_spin_attack(server: &mut ServerState, player_id: i32) {
    let (mut ticks, prev, pos, horizontal_collision, level) = {
        let Some(p) = server.players().players.get(&player_id) else { return };
        (
            p.auto_spin_attack_ticks,
            p.auto_spin_prev_pos,
            p.pos,
            p.horizontal_collision,
            p.level,
        )
    };
    if ticks <= 0 {
        return;
    }
    ticks -= 1;
    // `AABB minmax = old.minmax(current)`.
    let old = health::player_hitbox(prev);
    let cur = health::player_hitbox(pos);
    let sweep = Aabb::new(
        old.min_x.min(cur.min_x),
        old.min_y.min(cur.min_y),
        old.min_z.min(cur.min_z),
        old.max_x.max(cur.max_x),
        old.max_y.max(cur.max_y),
        old.max_z.max(cur.max_z),
    );
    // `level.getEntities(this, minmax)`: every entity but the
    // attacker — the store pool first, then players (the port's two pools;
    // vanilla iterates one list). `any` mirrors `!entities.isEmpty()` and
    // `touch` is the first LivingEntity.
    let (any, touch): (bool, Option<i32>) = {
        let lvl = server.level(level);
        let mut any = false;
        let mut touch = None;
        for e in lvl.entities.iter() {
            if e.removed || e.eid == player_id {
                continue;
            }
            if !beichen_state::entity_util::entity_aabb_of(e.kind, e.pos).intersects(&sweep) {
                continue;
            }
            any = true;
            if touch.is_none() && e.kind.is_living() {
                touch = Some(e.eid);
            }
        }
        for (pid, p) in server.players().players.iter() {
            if *pid == player_id || p.level != level {
                continue;
            }
            if !health::player_hitbox(p.pos).intersects(&sweep) {
                continue;
            }
            any = true;
            if touch.is_none() {
                touch = Some(*pid);
            }
        }
        (any, touch)
    };
    if let Some(target) = touch {
        // `doAutoAttackOnTouch(livingEntity)` → `Player.attack` (
        // `Player`), then the spin stops.
        spin_attack_touch(server, player_id, target);
        ticks = 0;
        // `setDeltaMovement(getDeltaMovement().scale(-0.2))` —
        // the client runs the same bounce locally, so vanilla sends no
        // packet here (neither `needsSync` nor `hurtMarked` is set).
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.delta = Vec3::new(p.delta.x * -0.2, p.delta.y * -0.2, p.delta.z * -0.2);
        }
    } else if !any && horizontal_collision {
        // `} else if (this.horizontalCollision) { autoSpinAttackTicks = 0; }`
        //  — only the EMPTY box takes the collision stop.
        ticks = 0;
    }
    // `if (!isClientSide && autoSpinAttackTicks <= 0)`.
    let ended = ticks <= 0;
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.auto_spin_attack_ticks = ticks;
        p.auto_spin_prev_pos = pos;
        if ended {
            // `setLivingEntityFlag(4, false)` then the damage and
            // weapon drop — stored data, diffed by the flush.
            p.set_living_entity_flag(4, false);
            p.auto_spin_attack_dmg = 0.0;
            p.auto_spin_attack_stack = None;
        }
    }
}

/// `doAutoAttackOnTouch` → `Player.attack` (`Player`) from
/// the spin sweep: the packet layer's gates (range, invalid-target,
/// `EntityAttackEvent`) never run for a touch — vanilla reaches `attack`
/// straight from `checkAutoSpinAttack`.
fn spin_attack_touch(server: &mut ServerState, player_id: i32, target: i32) {
    // `getAttributeValue` must see fresh equipment — `handleAttack`'s head
    // (`ServerGamePacketListenerImpl`).
    health::refresh_attributes(server, player_id);
    health::refresh_attributes(server, target);
    let Some(att) = attacker_snapshot(server, player_id) else { return };
    let Some((tgt_pos, _, _, tgt_is_player)) = target_view(server, target) else { return };
    // No `level.getEntityOrPart` resolve: a swept-box target is a
    // store entity or a player, never a dragon part.
    attack_core(server, player_id, target, &att, tgt_pos, tgt_is_player, None);
}

/// `Player.attack` (`Player`) with a mob victim: the same
/// weapon/enchant pipeline as the player branch, but the damage lands through
/// `gameplay::mobs::hurt_mob` (`LivingEntity.hurtServer` for a store mob) and
/// the post-hit knockback writes the mob's velocity.
fn melee_hit_mob(server: &mut ServerState, player_id: i32, target: i32, att: &Attacker) {
    // --- victim snapshot ---
    let (
        v_pos,
        v_yaw,
        v_health,
        v_absorption,
        v_dead,
        v_delta,
        v_on_ground,
        v_fall_distance,
        v_resistance,
        v_fire_res,
        v_armor,
        v_tough,
        v_kb_res,
        v_type_name,
    ) = {
        let Some(e) = server.entity_of(target) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (_, h) = mob.dims();
        (
            Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z),
            e.y_rot,
            mob.living.health,
            mob.living.absorption,
            mob.living.is_dead_or_dying(),
            e.vel,
            e.on_ground,
            mob.living.fall_distance,
            mob.living
                .effects
                .get(&health::effect_id("minecraft:resistance"))
                .map(|i| i.amplifier),
            mob.living
                .effects
                .contains_key(&health::effect_id("minecraft:fire_resistance")),
            mob.living.attributes.value_now("armor") as f32,
            mob.living.attributes.value_now("armor_toughness") as f32,
            mob.living.attributes.value_now("knockback_resistance") as f32,
            mob.type_name(),
        )
    };
    if v_dead {
        return;
    }
    // `LivingEntity.hurtServer` returns early on `isInvulnerableTo`
    // (`Entity.isInvulnerableToBase`, `Entity`): a permanently or
    // temporarily invulnerable mob (`Entity.isInvulnerable`, `Entity`)
    // takes no melee damage from a non-creative player.
    let v_invulnerable = server.entity_of(target).is_some_and(|e| e.is_invulnerable())
        && att.gamemode != beichen_player::GAMEMODE_CREATIVE;
    let mut victim = VictimInput {
        query: EntityQuery {
            entity_type_name: Some(v_type_name),
            is_player: false,
            fall_distance: v_fall_distance,
            is_fall_flying: false,
            ..Default::default()
        },
        is_living: true,
        health: v_health,
        velocity: (v_delta.x, v_delta.y, v_delta.z),
        armor_value: v_armor,
        armor_toughness: v_tough,
        knockback_resistance: v_kb_res,
        absorption: v_absorption,
        resistance_amplifier: v_resistance,
        dead: v_dead,
        invulnerable: v_invulnerable,
        fire_resistance: v_fire_res,
        sleeping: false,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        weapon_is_active: false,
        hurt_marked: false,
        position: (v_pos.x, v_pos.y, v_pos.z),
        yaw_deg: v_yaw,
        // Paper `LivingEntity` #28 (mobs never block, but the
        // distance is filled for consistency with the player path).
        victim_attacker_dist_sq: if server.core().knobs.base != beichen_paper::KnobBase::Vanilla {
            (att.pos.x - v_pos.x).powi(2)
                + (att.pos.y - v_pos.y).powi(2)
                + (att.pos.z - v_pos.z).powi(2)
        } else {
            f64::INFINITY
        },
    };
    let attacker = AttackerInput {
        attack_damage: att.damage,
        attack_speed: att.speed,
        sweeping_damage_ratio: att.sweep_ratio,
        attack_knockback: att.knockback_attr,
        attack_strength_ticks: att.strength_ticks,
        sprinting: att.sprinting,
        on_ground: att.on_ground,
        on_climbable: att.on_climbable,
        in_water: att.in_water,
        blinded: att.blinded,
        passenger: att.passenger,
        fall_distance: att.fall_distance,
        fall_flying: att.fall_flying,
        auto_spin_attack: att.auto_spin_attack,
        auto_spin_attack_dmg: att.auto_spin_attack_dmg,
        velocity: (att.delta.x, att.delta.y, att.delta.z),
        yaw_deg: att.yaw,
        known_movement_sq: att.delta.x * att.delta.x + att.delta.z * att.delta.z,
        movement_speed: att.move_speed,
        active_item_slot: att.active_slot.map(|h| {
            if h == 1 {
                mc_rules::attributes::EquipmentSlot::Offhand
            } else {
                mc_rules::attributes::EquipmentSlot::Mainhand
            }
        }),
        weapon_is_active: att.active_slot.map(|h| h == 0).unwrap_or(true),
    };

    let source = player_attack_source(att, target, server);
    let mut rng = health::McRand(server.game_rng());
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let attack = attack::player_attack(
        &attacker,
        &victim,
        &weapon_guard.input(att),
        &source,
        &server.core().enchantments,
        &mut rng,
    );

    // `Player.attack` resets via `onAttack → resetOnlyAttackStrengthTicker`.
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }

    // `Player.attack` (`Player`): the sprint cue plays before `hurtOrSimulate`, hit or miss.
    play_knockback_cue(server, att.level, att.pos, attack.knockback_attack);
    // Mobs are not difficulty-scaled (`Player.hurtServer` only).
    let dealt = if attack.hit && attack.total_damage > 0.0 {
        server.hurt_mob_dealt(target, &source, attack.total_damage, Some(player_id))
    } else {
        None
    };
    let Some(dealt) = dealt else {
        server.broadcast_sound(
            att.level,
            "minecraft:entity.player.attack.nodamage",
            att.pos,
            SoundSource::Players,
            1.0,
            1.0,
        );
        return;
    };
    // `Player.attack` → `setLastHurtMob(target)` (`Player`, after the hurt, `wasHurt`).
    server.set_last_hurt_mob(player_id, target);

    // The same `EntityDamageByEntityEvent` ↔ `onAttackEntity` seam as the
    // player-victim path (`CustomItemManager`); the ported items
    // gate on `entity instanceof LivingEntity`, which a mob always is.
    melee_hit_hook(server, player_id, target, attack.critical, dealt);

    // `Player.attack` (`Player`): a landed hit costs 0.1 exhaustion.
    health::cause_exhaustion(server, player_id, 0.1);

    // `Player.damageStatsAndHearts` (`Player`) for a MOB victim:
    // when the hit cost the victim more than 2.0 health, one DAMAGE_INDICATOR
    // burst of `(int)(actualDamage * 0.5)` particles at `entity.getY(0.5)`,
    // spread (0.1, 0, 0.1), speed 0.2. This lives in `Player.attack`, so it
    // applies to every victim kind — the player-victim branch (`attack_core`)
    // already had it, and the mob branch was the gap the `melee` packet_diff
    // scenario reported as a missing `world_particles`.
    {
        let after = server
            .entity_of(target)
            .and_then(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => Some(m.living.health),
                _ => None,
            })
            .unwrap_or(v_health);
        let actual_damage = v_health - after;
        if actual_damage > 2.0 {
            let count = (actual_damage * 0.5) as i32;
            let level = server.entity_level(target);
            server.send_particles_at(
                level,
                Vec3::new(v_pos.x, v_pos.y + 0.5, v_pos.z),
                mc_protocol::metadata::ParticleOptions::named(
                    "minecraft:damage_indicator",
                    mc_protocol::metadata::ParticleData::None,
                ),
                count,
                Vec3::new(0.1, 0.0, 0.1),
                0.2,
                false,
                Some(player_id),
            );
        }
    }

    if attack.knockback_amount > 0.0 {
        // `causeExtraKnockback` (`Player`), the melee pass with
        // `comesFromEffect = true` (`Player`). A mob victim takes
        // `LivingEntity.knockback` through `knockback_mob`, which runs the sulfur
        // override first when the cube has a body item (`SulfurCube`).
        // Player and non-living victims keep the rules-side push.
        let victim_is_mob = matches!(
            server.entity_of(target).map(|e| &e.data),
            Some(beichen_player::entity::store::EntData::Mob(_))
        );
        if victim_is_mob {
            // `Player`: knockback direction `(Mth.sin(yRot * 0.017453292F), -Mth.cos(...))`.
            let yaw = att.yaw * 0.017_453_292_f32;
            let hit = beichen_state::entity_util::KnockbackHit {
                power: attack.knockback_amount as f64,
                dir: Some((
                    f64::from(mc_rules::mth::sin(f64::from(yaw))),
                    -f64::from(mc_rules::mth::cos(f64::from(yaw))),
                )),
                attacker: Some(player_id),
                damage: attack.total_damage,
                comes_from_effect: true,
            };
            let mut kb_rng = server.game_rng();
            server.knockback_mob(target, &hit, v_kb_res as f64, &mut kb_rng);
            // `setDeltaMovement(multiply(0.6, 1.0, 0.6))` (`Player`).
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                p.delta = Vec3::new(att.delta.x * 0.6, att.delta.y, att.delta.z * 0.6);
            }
        } else {
            let (ax, ay, az, vx, vy, vz) = attack::cause_extra_knockback(
                attack.knockback_amount,
                att.yaw,
                (att.delta.x, att.delta.y, att.delta.z),
                &mut victim,
                v_kb_res,
                v_on_ground,
                &mut rng,
            );
            if let Some(e) = server.entity_of_mut(target) {
                e.vel = Vec3::new(vx, vy, vz);
            }
            server.players_mut().tracker.mark_dirty(target);
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                p.delta = Vec3::new(ax, ay, az);
            }
        }
        if att.sprinting {
            // `Player.attack` → `this.setSprinting(false)` (`Player`),
            // which also drops the movement_speed modifier (`Player`
            // is `LivingEntity.setSprinting`).
            crate::health::set_sprinting(server, player_id, false);
        }
    }

    // `doSweepAttack` (`Player`): every living entity in the box around the target takes
    // `sweep_damage` and the 0.4 knockback, players and mobs alike (`sweep_victims`).
    if attack.sweep && attack.sweep_damage > 0.0 {
        for eid in sweep_victims(server, player_id, target, att.pos, att.level) {
            if sweep_hurt(server, player_id, eid, att, attack.sweep_damage) {
                sweep_knockback(server, player_id, eid, att, attack.sweep_damage);
            }
        }
        server.broadcast_sound(
            att.level,
            "minecraft:entity.player.attack.sweep",
            att.pos,
            SoundSource::Players,
            1.0,
            1.0,
        );
        // `ServerLevel.sendParticles(ParticleTypes.SWEEP_ATTACK, getX() + dx,
        // getY(0.5), getZ() + dz, 0, dx, 0.0, dz, 0.0)`
        // (`Player.doSweepAttack`, `Player`): ONE particle, count
        // 0, one unit along the attacker's facing with that vector as the spread.
        // `ServerLevel.sendParticles` limits to same-level players within 32
        // blocks, which `send_particles_at` already applies, so this is one
        // packet per sweep (rule 11). The player-victim branch had it; the mob
        // branch sent the sound and no particle, which the `melee` scenario's
        // sweep step reported as a missing `world_particles`.
        let level = server.entity_level(target);
        // `Player`: sweep offset from `-Mth.sin`/`Mth.cos` of the float yaw product, read through the table.
        let yaw_rad = att.yaw * 0.017_453_292_f32;
        let dx = -f64::from(mc_rules::mth::sin(f64::from(yaw_rad)));
        let dz = f64::from(mc_rules::mth::cos(f64::from(yaw_rad)));
        server.send_particles_at(
            level,
            Vec3::new(att.pos.x + dx, att.pos.y + 0.5, att.pos.z + dz),
            mc_protocol::metadata::ParticleOptions::named(
                "minecraft:sweep_attack",
                mc_protocol::metadata::ParticleData::None,
            ),
            0,
            Vec3::new(dx, 0.0, dz),
            0.0,
            false,
            Some(player_id),
        );
    }

    // `attackVisualEffects` (`Player`): the crit or strong/weak sound and the crit animations come
    // BEFORE `itemAttackInteraction`, so a mace smash's sound follows them.
    attack_visual_effects(server, att.level, target, att.pos, attack.critical, attack.sweep, attack.full_strength, attack.magic_boost);

    // Weapon durability (`hurtEnemy`/`postHurtEnemy`).
    if attack.weapon_durability_damage > 0 {
        health::hurt_held_item(server, player_id, attack.weapon_durability_damage);
    }

    // `itemAttackInteraction` (`Player`): a mace smash's `hurtEnemy` runs before
    // the post-attack effects, which still read the smash's fall distance.
    if wields_mace(att) {
        mace::hurt_enemy(server, player_id, target);
    }
    // `doPostAttackEffectsWithItemSource` — all evaluated entity effects.
    apply_post_attack(server, player_id, target, &attack.post_attack, source.query());
    // `postHurtEnemy` (`Player`): the smash resets the fall after them.
    if wields_mace(att) {
        mace::post_hurt_enemy(server, player_id);
    }
}

/// The landed-melee seam for `GameMode::on_melee_hit` — the attacker's
/// main-hand `onAttackEntity` (`CustomItemManager.onPlayerDamageEntity`,
/// `api/items/CustomItemManager`). Masked on
/// [`beichen_state::hooks::EventKind::Attack`], the same bit the pre-hit
/// `EntityAttackEvent` gate uses.
fn melee_hit_hook(server: &mut ServerState, player_id: i32, target: i32, critical: bool, final_damage: f32) {
    if !server.listens(beichen_state::hooks::EventKind::Attack) {
        return;
    }
    let mut g = server.take_game_slot();
    if let Some(g) = g.as_mut() {
        g.on_melee_hit(server.as_host_ops_mut(), player_id, target, critical, final_damage);
    }
    let _ = server.swap_game_slot(g);
}

/// `Player.attack` with an `EnderDragon` victim. The hit rolls through the
/// same weapon/crit/enchantment pipeline as the mob path, but the landed
/// damage goes through `mobs::dragon::hurt_dragon` — the dragon has no
/// armor, no knockback and its own damage rules (`EnderDragon.hurt`,
/// `EnderDragon`). Part ids were resolved to the parent by
/// `handle_attack`.
fn melee_hit_dragon(
    server: &mut ServerState,
    player_id: i32,
    target: i32,
    part: Option<u8>,
    att: &Attacker,
    _tgt_feet: Vec3,
) {
    // --- victim snapshot (dragon: health + motion only) ---
    let (v_pos, v_health, v_dead, v_delta, _v_on_ground) = {
        let Some(e) = server.entity_of(target) else { return };
        let EntData::Dragon(dragon) = &e.data else { return };
        (e.feet_pos(), dragon.health, dragon.dead, e.vel, e.on_ground)
    };
    if v_dead {
        return;
    }
    let victim = VictimInput {
        query: EntityQuery {
            entity_type_name: Some("minecraft:ender_dragon"),
            is_player: false,
            fall_distance: 0.0,
            is_fall_flying: false,
            ..Default::default()
        },
        is_living: true,
        health: v_health,
        velocity: (v_delta.x, v_delta.y, v_delta.z),
        armor_value: 0.0,
        armor_toughness: 0.0,
        knockback_resistance: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        dead: v_dead,
        invulnerable: false,
        fire_resistance: false,
        sleeping: false,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        weapon_is_active: false,
        hurt_marked: false,
        position: (v_pos.x, v_pos.y, v_pos.z),
        yaw_deg: 0.0,
        victim_attacker_dist_sq: if server.core().knobs.base != beichen_paper::KnobBase::Vanilla {
            (att.pos.x - v_pos.x).powi(2)
                + (att.pos.y - v_pos.y).powi(2)
                + (att.pos.z - v_pos.z).powi(2)
        } else {
            f64::INFINITY
        },
    };
    let attacker = AttackerInput {
        attack_damage: att.damage,
        attack_speed: att.speed,
        sweeping_damage_ratio: att.sweep_ratio,
        attack_knockback: att.knockback_attr,
        attack_strength_ticks: att.strength_ticks,
        sprinting: att.sprinting,
        on_ground: att.on_ground,
        on_climbable: att.on_climbable,
        in_water: att.in_water,
        blinded: att.blinded,
        passenger: att.passenger,
        fall_distance: att.fall_distance,
        fall_flying: att.fall_flying,
        auto_spin_attack: att.auto_spin_attack,
        auto_spin_attack_dmg: att.auto_spin_attack_dmg,
        velocity: (att.delta.x, att.delta.y, att.delta.z),
        yaw_deg: att.yaw,
        known_movement_sq: att.delta.x * att.delta.x + att.delta.z * att.delta.z,
        movement_speed: att.move_speed,
        active_item_slot: att.active_slot.map(|h| {
            if h == 1 {
                mc_rules::attributes::EquipmentSlot::Offhand
            } else {
                mc_rules::attributes::EquipmentSlot::Mainhand
            }
        }),
        weapon_is_active: att.active_slot.map(|h| h == 0).unwrap_or(true),
    };
    let source = player_attack_source(att, target, server);
    let mut rng = health::McRand(server.game_rng());
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let attack = attack::player_attack(
        &attacker,
        &victim,
        &weapon_guard.input(att),
        &source,
        &server.core().enchantments,
        &mut rng,
    );
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    // `Player.attack` (`Player`): the sprint cue plays before `hurtOrSimulate`.
    play_knockback_cue(server, att.level, att.pos, attack.knockback_attack);
    // `Player.attack` → `hurtOrSimulate` (`Player`): the visuals below run only when the dragon took the hit.
    let landed = attack.hit
        && attack.total_damage > 0.0
        && server.hurt_dragon(target, part, &source, attack.total_damage, Some(player_id));
    if landed {
        // `attackVisualEffects` (`Player`): the crit or strong/weak sound and the crit animations come
        // BEFORE `itemAttackInteraction`, so a mace smash's sound follows them.
        attack_visual_effects(server, att.level, target, att.pos, attack.critical, attack.sweep, attack.full_strength, attack.magic_boost);
    }
    // `itemAttackInteraction` (`Player`): a mace smash's `hurtEnemy` runs before
    // the post-attack outcomes, which still read the smash's fall distance.
    if wields_mace(att) {
        mace::hurt_enemy(server, player_id, target);
    }
    // Fire aspect and the rest of the post-attack outcomes; the dragon can
    // burn (`EnderDragon` is not fire-immune to enchantment ignition).
    apply_post_attack(server, player_id, target, &attack.post_attack, source.query());
    if wields_mace(att) {
        mace::post_hurt_enemy(server, player_id);
    }
    if attack.weapon_durability_damage > 0 {
        health::hurt_held_item(server, player_id, attack.weapon_durability_damage);
    }
}

/// `Player.attack` on an `EndCrystal`, a target that is not a `LivingEntity` (`Player`). The attack
/// computes damage, knockback and the sweep like any other, the sprint cue plays before `hurtOrSimulate`
/// and `EndCrystal.hurtServer` destroys the crystal on any accepted hit (`EndCrystal`); the
/// blast, the fight callback and the dragon's crystal reaction ride `hurt_crystal`. A refused hit plays
/// `PLAYER_ATTACK_NODAMAGE`. What a landed hit then does for a non-living target:
/// * `causeExtraKnockback` (`Player`): for `amount > 0` the target is pushed (`Entity.push`, which moves
///   nothing the port ticks) and the attacker is ALWAYS damped by `0.6` and loses its sprint;
/// * `doSweepAttack` runs when `isSweepAttack` holds: nothing in it needs a `LivingEntity`
///   target, it hurts the living entities around the crystal's box;
/// * `attackVisualEffects` (never a crit: `canCriticalAttack` needs a `LivingEntity`);
/// * `setLastHurtMob`, which clears the field for a non-living target (`LivingEntity`);
/// * `itemAttackInteraction`: `hurtEnemy`/`postHurtEnemy` (weapon wear, mace) only for a `LivingEntity`,
///   so none here; the post-attack effects run when the crystal still exists;
/// * `damageStatsAndHearts` is living-only, and `causeFoodExhaustion(0.1)` is charged.
fn melee_hit_crystal(server: &mut ServerState, player_id: i32, target: i32, att: &Attacker) {
    let Some((v_pos, v_vel, v_yaw)) = server.entity_of(target).map(|e| (e.feet_pos(), e.vel, e.y_rot)) else { return };
    // Read before the hit: the crystal explodes and leaves the store, and the sweep still uses its box.
    let target_box = living_box(server, target);
    let victim = bare_victim("minecraft:end_crystal", false, v_pos, v_vel, v_yaw);
    let attacker = attacker_input(att);
    let source = player_attack_source(att, target, server);
    let mut rng = health::McRand(server.game_rng());
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let attack = attack::player_attack(&attacker, &victim, &weapon_guard.input(att), &source, &server.core().enchantments, &mut rng);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    // `baseDamage > 0 || magicBoost > 0` (`Player`): otherwise the swing does nothing at all.
    if !attack.hit {
        return;
    }
    play_knockback_cue(server, att.level, att.pos, attack.knockback_attack);
    if !server.hurt_crystal(target, &source, attack.total_damage, Some(player_id)) {
        server.broadcast_sound(att.level, "minecraft:entity.player.attack.nodamage", att.pos, SoundSource::Players, 1.0, 1.0);
        return;
    }
    if attack.knockback_amount > 0.0 {
        // `setDeltaMovement(getDeltaMovement().multiply(0.6, 1.0, 0.6))` (`Player`) runs after `hurtOrSimulate`,
        // so it damps the live delta, which already holds the blast's push (`ServerExplosion`).
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.delta = Vec3::new(p.delta.x * 0.6, p.delta.y, p.delta.z * 0.6);
        }
        crate::health::set_sprinting(server, player_id, false);
    }
    if attack.sweep && attack.sweep_damage > 0.0 {
        if let Some(b) = target_box {
            do_sweep_attack(server, player_id, target, b, att, attack.sweep_damage);
        }
    }
    // No magic-crit animation: the crystal is already destroyed and its tracker gone.
    attack_visual_effects(server, att.level, target, att.pos, false, attack.sweep, attack.full_strength, 0.0);
    server.set_last_hurt_mob(player_id, target);
    if server.entity_of(target).is_some_and(|e| !e.removed) {
        apply_post_attack(server, player_id, target, &attack.post_attack, source.query());
    }
    health::cause_exhaustion(server, player_id, 0.1);
}

/// `Player.attack` on an `ArmorStand` (`Player`), a `LivingEntity` with no armour, knockback resistance or
/// shield. The attack reaches `hurtOrSimulate` and `ArmorStand.hurtServer` decides the outcome (`ArmorStand`):
/// the first hit only plays the hit sound, and a second hit within 5 ticks breaks the stand. A hit that registers
/// (`wasHurt`) then runs the rest of `Player.attack` as for any living target: `causeExtraKnockback`, `doSweepAttack`,
/// `attackVisualEffects`, `setLastHurtMob`, `itemAttackInteraction` (weapon wear, mace and post-attack effects) and
/// `causeFoodExhaustion(0.1)`; a refused hit plays `PLAYER_ATTACK_NODAMAGE`. The attack strength resets as for every
/// target (`resetAttackStrengthTicker`).
fn melee_hit_armor_stand(server: &mut ServerState, player_id: i32, target: i32, att: &Attacker) {
    let Some((v_pos, v_vel, v_yaw)) = server.entity_of(target).map(|e| (e.feet_pos(), e.vel, e.y_rot)) else { return };
    // Read before the hit: a second punch breaks the stand, and the sweep still uses its box.
    let target_box = living_box(server, target);
    let victim = bare_victim("minecraft:armor_stand", true, v_pos, v_vel, v_yaw);
    let attacker = attacker_input(att);
    let source = player_attack_source(att, target, server);
    let mut rng = health::McRand(server.game_rng());
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let attack = attack::player_attack(&attacker, &victim, &weapon_guard.input(att), &source, &server.core().enchantments, &mut rng);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    // `baseDamage > 0 || magicBoost > 0` (`Player`): otherwise the swing does nothing at all.
    if !attack.hit {
        return;
    }
    play_knockback_cue(server, att.level, att.pos, attack.knockback_attack);
    // `Player.attack` → `setLastHurtMob(target)` runs only after `wasHurt` (`Player`). A stand that
    // refuses the hit (inside the 5-tick break window) is not the player's last hurt mob.
    if !server.hurt_armor_stand(target, &source, Some(player_id)) {
        server.broadcast_sound(att.level, "minecraft:entity.player.attack.nodamage", att.pos, SoundSource::Players, 1.0, 1.0);
        return;
    }
    if attack.knockback_amount > 0.0 {
        // `causeExtraKnockback` (`Player`): `LivingEntity.knockback` on the stand (resistance 0,
        // `ArmorStand`), then the attacker's `×0.6` damping and sprint reset.
        let hit = beichen_state::entity_util::KnockbackHit {
            power: attack.knockback_amount as f64,
            dir: Some(sweep_knockback_dir(att.yaw)),
            attacker: Some(player_id),
            damage: attack.total_damage,
            comes_from_effect: true,
        };
        let mut kb_rng = server.game_rng();
        server.knockback_mob(target, &hit, 0.0, &mut kb_rng);
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.delta = Vec3::new(att.delta.x * 0.6, att.delta.y, att.delta.z * 0.6);
        }
        crate::health::set_sprinting(server, player_id, false);
    }
    if attack.sweep && attack.sweep_damage > 0.0 {
        if let Some(b) = target_box {
            do_sweep_attack(server, player_id, target, b, att, attack.sweep_damage);
        }
    }
    attack_visual_effects(server, att.level, target, att.pos, attack.critical, attack.sweep, attack.full_strength, attack.magic_boost);
    server.set_last_hurt_mob(player_id, target);
    // `itemAttackInteraction` (`Player`): `hurtEnemy` then `postHurtEnemy` wear the weapon for any
    // `LivingEntity` target, and the post-attack effects run against it.
    if attack.weapon_durability_damage > 0 {
        health::hurt_held_item(server, player_id, attack.weapon_durability_damage);
    }
    if wields_mace(att) {
        mace::hurt_enemy(server, player_id, target);
    }
    apply_post_attack(server, player_id, target, &attack.post_attack, source.query());
    if wields_mace(att) {
        mace::post_hurt_enemy(server, player_id);
    }
    // `Player.attack`'s tail (`Player`): a landed hit costs `EXHAUSTION_ATTACK`.
    health::cause_exhaustion(server, player_id, 0.1);
}

/// `Player.doSweepAttack` (`Player`) after a landed hit: every living entity in the box around the
/// target (`target_box`, read before the hit) takes `sweep_damage` and the 0.4 knockback (`sweep_victims_around`), then
/// the sweep sound and ONE `SWEEP_ATTACK` particle, one unit along the attacker's facing (`ServerLevel.sendParticles`
/// limits it to same-level players within 32 blocks).
fn do_sweep_attack(server: &mut ServerState, player_id: i32, target: i32, target_box: Aabb, att: &Attacker, sweep_damage: f32) {
    for eid in sweep_victims_around(server, player_id, target, target_box, att.pos, att.level) {
        if sweep_hurt(server, player_id, eid, att, sweep_damage) {
            sweep_knockback(server, player_id, eid, att, sweep_damage);
        }
    }
    server.broadcast_sound(att.level, "minecraft:entity.player.attack.sweep", att.pos, SoundSource::Players, 1.0, 1.0);
    let level = att.level;
    // `Player`: sweep offset from `-Mth.sin`/`Mth.cos` of the float yaw product, read through the table.
    let yaw_rad = att.yaw * 0.017_453_292_f32;
    let dx = -f64::from(mc_rules::mth::sin(f64::from(yaw_rad)));
    let dz = f64::from(mc_rules::mth::cos(f64::from(yaw_rad)));
    server.send_particles_at(
        level,
        Vec3::new(att.pos.x + dx, att.pos.y + 0.5, att.pos.z + dz),
        mc_protocol::metadata::ParticleOptions::named("minecraft:sweep_attack", mc_protocol::metadata::ParticleData::None),
        0,
        Vec3::new(dx, 0.0, dz),
        0.0,
        false,
        Some(player_id),
    );
}

/// The `AttackerInput` of one `Player.attack` (`Attacker` snapshot → rules input).
fn attacker_input(att: &Attacker) -> AttackerInput {
    AttackerInput {
        attack_damage: att.damage,
        attack_speed: att.speed,
        sweeping_damage_ratio: att.sweep_ratio,
        attack_knockback: att.knockback_attr,
        attack_strength_ticks: att.strength_ticks,
        sprinting: att.sprinting,
        on_ground: att.on_ground,
        on_climbable: att.on_climbable,
        in_water: att.in_water,
        blinded: att.blinded,
        passenger: att.passenger,
        fall_distance: att.fall_distance,
        fall_flying: att.fall_flying,
        auto_spin_attack: att.auto_spin_attack,
        auto_spin_attack_dmg: att.auto_spin_attack_dmg,
        velocity: (att.delta.x, att.delta.y, att.delta.z),
        yaw_deg: att.yaw,
        known_movement_sq: att.delta.x * att.delta.x + att.delta.z * att.delta.z,
        movement_speed: att.move_speed,
        active_item_slot: att.active_slot.map(|h| {
            if h == 1 { EquipmentSlot::Offhand } else { EquipmentSlot::Mainhand }
        }),
        weapon_is_active: att.active_slot.map(|h| h == 0).unwrap_or(true),
    }
}

/// The `VictimInput` of a target with no armour value, resistance, shield or effects (an armor stand, an end crystal).
fn bare_victim(type_name: &'static str, is_living: bool, pos: Vec3, vel: Vec3, yaw: f32) -> VictimInput<'static> {
    VictimInput {
        query: EntityQuery { entity_type_name: Some(type_name), ..Default::default() },
        is_living,
        health: 20.0,
        velocity: (vel.x, vel.y, vel.z),
        armor_value: 0.0,
        armor_toughness: 0.0,
        knockback_resistance: 0.0,
        absorption: 0.0,
        resistance_amplifier: None,
        dead: false,
        invulnerable: false,
        fire_resistance: false,
        sleeping: false,
        is_using_item: false,
        block_elapsed_ticks: 0,
        blocks_attacks: None,
        weapon_is_active: false,
        hurt_marked: false,
        position: (pos.x, pos.y, pos.z),
        yaw_deg: yaw,
        victim_attacker_dist_sq: f64::INFINITY,
    }
}

/// Melee on a non-player store entity (`Player.attack` on non-living):
/// only arrows are attackable — `hurt` on an arrow kills it (`markHurt` →
/// `EntityEvent` 3 discard-poof).
/// `Player.attack` against a boat/minecart (`VehicleEntity.hurtServer`).
fn melee_hit_vehicle(server: &mut ServerState, player_id: i32, target: i32, att: &Attacker) {
    // The charged attack strength scale (`Player.attack`):
    // `0.2 + scale^2 * 0.8` over the weapon's recharge delay.
    let scale = mc_rules::attack::attack_strength_scale(att.strength_ticks, att.speed);
    let damage = att.damage * (0.2 + scale * scale * 0.8);
    // `Player.attack` sounds (`Player.attack` / `attackVisualEffects`): a
    // vehicle is not a `LivingEntity`, so it can never crit (`canCriticalAttack`),
    // but the sprint knockback cue still plays before `hurtServer` and a landed
    // hit plays `attack.strong` at full charge or `attack.weak` otherwise.
    let full_strength = scale > 0.9;
    let knockback_attack = att.sprinting && full_strength;
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    if att.damage > 0.0 {
        play_knockback_cue(server, att.level, att.pos, knockback_attack);
    }
    let creative = att.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let is_boat = server
        .entity_of(target)
        .map(|e| matches!(e.data, EntData::Boat(_)))
        .unwrap_or(false);
    let hurt = if is_boat {
        server.hurt_boat(target, damage, creative)
    } else {
        server.hurt_minecart(
            target,
            damage,
            creative,
            Some(player_id),
        )
    };
    if att.damage > 0.0 {
        if hurt {
            attack_visual_effects(server, att.level, target, att.pos, false, false, full_strength, 0.0);
        } else {
            server.broadcast_sound(
                att.level,
                "minecraft:entity.player.attack.nodamage",
                att.pos,
                SoundSource::Players,
                1.0,
                1.0,
            );
        }
    }
    // `Player.attack` knockback tail on a landed hit (`causeExtraKnockback`):
    // `getKnockback` includes the weapon's `minecraft:knockback` enchantment
    // (halved), then sprint adds 0.5; the non-living branch pushes
    // `(-sin*kb, 0.1, cos*kb)`, damps the attacker's horizontal motion by 0.6
    // and drops sprint.
    let target_type = server.entity_of(target).map(|e| e.kind.type_name());
    let victim_query = EntityQuery {
        entity_type_name: target_type,
        ..Default::default()
    };
    let source = player_attack_source(att, target, server);
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let att_in = attacker_input(att);
    let mut kb = attack::get_knockback(
        &server.core().enchantments,
        &att_in,
        weapon_guard.comp.as_ref(),
        victim_query,
        source.query(),
    );
    if knockback_attack {
        kb += 0.5;
    }
    if hurt && kb > 0.0 && server.entity_of(target).is_some_and(|e| !e.removed) {
        let rad = att.yaw * 0.017_453_292_f32;
        let sin = f64::from(mc_rules::mth::sin(f64::from(rad)));
        let cos = f64::from(mc_rules::mth::cos(f64::from(rad)));
        if let Some(e) = server.entity_of_mut(target) {
            e.vel = Vec3::new(e.vel.x - sin * f64::from(kb), e.vel.y + 0.1, e.vel.z + cos * f64::from(kb));
        }
        server.players_mut().tracker.mark_dirty(target);
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.delta.x *= 0.6;
            p.delta.z *= 0.6;
        }
        if att.sprinting {
            crate::health::set_sprinting(server, player_id, false);
        }
    }
}

/// Destroy a shulker bullet on any valid damage hit, playing its hurt sound,
/// emitting a `minecraft:crit` particle burst, and posting `ENTITY_DAMAGE`.
pub fn hurt_shulker_bullet(
    server: &mut ServerState,
    target: i32,
    source: &mc_rules::damage::DamageSource<'_>,
    owner: Option<i32>,
) -> bool {
    let (level, pos) = {
        let Some(e) = server.entity_of(target) else { return false };
        if e.removed || e.kind != EntityKind::ShulkerBullet {
            return false;
        }
        let creative_attacker = owner
            .and_then(|o| server.players().players.get(&o))
            .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
        if e.is_invulnerable() && !source.is("bypasses_invulnerability") && !creative_attacker {
            return false;
        }
        (e.level, e.pos)
    };
    if let Some(e) = server.entity_of_mut(target) {
        e.removed = true;
    }
    server.broadcast_sound(
        level,
        "minecraft:entity.shulker_bullet.hurt",
        pos,
        SoundSource::Hostile,
        1.0,
        1.0,
    );
    server.send_particles_at(
        level,
        pos,
        mc_protocol::metadata::ParticleOptions::named(
            "minecraft:crit",
            mc_protocol::metadata::ParticleData::None,
        ),
        2,
        Vec3::new(0.2, 0.2, 0.2),
        0.0,
        false,
        None,
    );
    server.emit_game_event(
        level,
        beichen_world::game_event::GameEvent::ENTITY_DAMAGE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(target)),
    );
    true
}

fn melee_hit_shulker_bullet(server: &mut ServerState, player_id: i32, target: i32, att: &Attacker) {
    let Some((v_pos, v_vel, v_yaw)) = server.entity_of(target).map(|e| (e.feet_pos(), e.vel, e.y_rot)) else { return };
    let target_box = living_box(server, target);
    let victim = bare_victim("minecraft:shulker_bullet", false, v_pos, v_vel, v_yaw);
    let attacker = attacker_input(att);
    let source = player_attack_source(att, target, server);
    let mut rng = health::McRand(server.game_rng());
    let weapon_guard = WeaponGuard::new(&server.core().enchantments, att);
    let attack = attack::player_attack(&attacker, &victim, &weapon_guard.input(att), &source, &server.core().enchantments, &mut rng);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    if !attack.hit {
        return;
    }
    play_knockback_cue(server, att.level, att.pos, attack.knockback_attack);
    if !hurt_shulker_bullet(server, target, &source, Some(player_id)) {
        server.broadcast_sound(att.level, "minecraft:entity.player.attack.nodamage", att.pos, SoundSource::Players, 1.0, 1.0);
        return;
    }
    if attack.knockback_amount > 0.0 {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.delta = Vec3::new(p.delta.x * 0.6, p.delta.y, p.delta.z * 0.6);
        }
        crate::health::set_sprinting(server, player_id, false);
    }
    if attack.sweep && attack.sweep_damage > 0.0 {
        if let Some(b) = target_box {
            do_sweep_attack(server, player_id, target, b, att, attack.sweep_damage);
        }
    }
    attack_visual_effects(server, att.level, target, att.pos, false, attack.sweep, attack.full_strength, 0.0);
    server.set_last_hurt_mob(player_id, target);
    health::cause_exhaustion(server, player_id, 0.1);
}

fn melee_hit_entity(server: &mut ServerState, target: i32) {
    let kill = server
        .entity_of(target)
        .map(|e| matches!(e.kind, EntityKind::Arrow | EntityKind::SpectralArrow))
        .unwrap_or(false);
    if kill {
        if let Some(e) = server.entity_of_mut(target) {
            e.removed = true;
        }
        server.broadcast_entity_event(target, mc_data::entity_event::DEATH);
    }
}

/// `InteractionHand` ordinal for `ClientboundSwingAnimationPacket.hand`: main hand.
pub const MAIN_HAND: u8 = 0;

/// `LivingEntity.swing(hand, animation, sendToSwingingEntity)`
/// (`LivingEntity`): the `ClientboundSwingAnimationPacket`
/// broadcast goes out only when `SwingState.startIfAble` accepts the swing
/// (`LivingEntity`). The duration gating uses
/// `getModifiedSwingDuration` (`LivingEntity`). The broadcast
/// carries the item's unmodified `animation` and `duration`
/// (`ClientboundSwingAnimationPacket(this, hand, animation)`, `SwingAnimation`).
/// `and_self` is `sendToSwingingEntity`: the swinging player also gets the packet
/// (the drop path passes `prediction != PREDICTED`, `LivingEntity`).
/// `PiercingWeapon.attack` swings with the weapon's own animation through
/// `swingAndResetAttackStrength` (`PiercingWeapon`); the 26.3
/// `ServerPlayer` override resets the ticker only when the swing starts
/// (`ServerPlayer`).
/// `hand` is the `InteractionHand` ordinal sent as `ClientboundSwingAnimationPacket.hand`
/// (`LivingEntity.swing(hand, ...)`, `LivingEntity`).
/// Returns whether the swing started; `false` when `startIfAble` refused it.
pub fn swing_animate(
    server: &mut ServerState,
    player_id: i32,
    hand: u8,
    anim: mc_rules::spear::AttackAnimation,
    and_self: bool,
) -> bool {
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    let eid = p.eid;
    let duration = modified_swing_duration(&p.effects, anim.duration);
    if !p.swing_state.start_if_able(duration) {
        return false;
    }
    broadcast_swing(server, eid, hand, anim, and_self);
    true
}

/// `LivingEntity.swing`'s broadcast (`LivingEntity`):
/// `ClientboundSwingAnimationPacket(this, hand, animation)` to the entity's trackers, and to the
/// entity itself when `and_self` (`sendToSwingingEntity`). Players are keyed by entity id
/// (`server.rs` `players.insert(eid, ..)`). Mobs carry no `SwingState` in this port, so they
/// send without the `startIfAble` gate.
pub fn broadcast_swing(
    server: &mut ServerState,
    eid: i32,
    hand: u8,
    anim: mc_rules::spear::AttackAnimation,
    and_self: bool,
) {
    let mut body = Vec::with_capacity(8);
    let packet = wp::SwingAnimation {
        entity_id: eid,
        hand: i32::from(hand),
        animation: anim.kind as i32,
        duration: anim.duration,
    };
    mc_protocol::Encode::encode(&packet, &mut body);
    if server.players().players.contains_key(&eid) {
        beichen_state::replay::actions::swing(server, eid, hand);
        server.broadcast_to_trackers(eid, wp::SwingAnimation::ID, Bytes::from(body), and_self);
    } else {
        server.send_entity_packet_to_trackers(
            eid,
            wp::SwingAnimation::ID,
            Bytes::from(body),
            and_self,
        );
    }
}

/// `LivingEntity.getModifiedSwingDuration` (`LivingEntity`) over
/// `MobEffectUtil.hasDigSpeed` / `getDigSpeedAmplification`
/// (`MobEffectUtil`): haste or conduit power shortens the swing by
/// `1 + amplifier`; mining fatigue lengthens it by `2 * (1 + amplifier)`.
pub fn modified_swing_duration(
    effects: &mc_rules::effects::EffectMap,
    base: i32,
) -> i32 {
    let effect_amp = |name: &str| -> Option<i32> {
        let def = mc_rules::effects::MobEffect::from_name(name)?;
        effects.get(&def.id).map(|e| e.amplifier)
    };
    let haste = effect_amp("minecraft:haste");
    let conduit = effect_amp("minecraft:conduit_power");
    if haste.is_some() || conduit.is_some() {
        base - (1 + mc_rules::effects::dig_speed_amplifier(haste, conduit))
    } else if let Some(amp) = effect_amp("minecraft:mining_fatigue") {
        base + (1 + amp) * 2
    } else {
        base
    }
}

pub fn handle_punch(server: &mut ServerState, player_id: i32) {
    // `ServerGamePacketListenerImpl.handlePunch` (`ServerGamePacketListenerImpl`):
    // the held item's `getAttackAnimation()` picks the swing; the attack-strength reset
    // follows it below. The held stack is cloned for the swing lookup and `custom_data` reads.
    let stack = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.inventory.slots.get(p.inventory.selected_flat()))
        .and_then(|s| s.0.clone());
    let anim = stack.as_ref().map_or(mc_rules::spear::AttackAnimation::DEFAULT, |s| {
        crate::spear::stack_attack_animation(server, s)
    });
    swing_animate(server, player_id, MAIN_HAND, anim, false);
    // `ServerGamePacketListenerImpl.handlePunch` resets the attack-strength
    // ticker after `player.swing(...)`, unconditionally: a refused swing still resets.
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }

    // `PlayerInteractEvent` LEFT_CLICK_AIR — mode hook (witch wand
    // cycle); the held stack is the clone above.
    if let Some(stack) = stack {
        if server.listens(beichen_state::hooks::EventKind::Swing) {
            let mut g = server.take_game_slot();
            if let Some(g) = g.as_mut() {
                g.on_swing(server.as_host_ops_mut(), player_id, &stack);
            }
            let _ = server.swap_game_slot(g);
        }
    }
}
