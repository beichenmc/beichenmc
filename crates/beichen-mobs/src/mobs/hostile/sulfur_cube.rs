//! Sulfur cube — `minecraft:sulfur_cube`
//! (`SulfurCube`, 26.2).
//!
//! The `AbstractCubeMob` body (size, jump, split-on-death, attack glue) lives
//! in [`super::cubemob`]; this file holds the sulfur cube's own hooks:
//! archetype-driven stats (`SulfurCubeArchetype`, the
//! `minecraft:sulfur_cube_archetype` synced registry),
//! `Bucketable`/`Shearable` interactions, the item-eating goals
//! (`SulfurCubeTemptGoal`/`SulfurCubeSearchForItemsGoal` in `mc-ai`), the
//! `sulfur_cube_content` component wiring and the `sulfur_cube_hot` contact
//! damage.
//!
//! The swallowed item rides `living.equipment[SLOT_BODY]`
//! (`hasBodyItem`, `SulfurCube`); every equipment change
//! re-applies the matching archetypes (`collectEquipmentChanges`,
//! `SulfurCube`).
//!
//! Explosive archetype: `explosionData` is derived from the body item
//! ([`explosion_data`], the last matching archetype with an explosion, the
//! `collectEquipmentChanges` result); the fuse path is [`pre_tick`]
//! (`tickFuse` + `primeWhenOnPoweredPosition`), [`prime_time`] and
//! [`hurt_override`] (`hurtServer`'s fire/explosion priming).
//! Documented omissions:
//! - `triggerOnDeathMobEffects` (`LivingEntity`): no port seam for
//!   `MobEffect.onMobRemoved` (the creeper blast omits it too).
//! - `playerPush`'s `applyContactDamage` (`SulfurCube`) is not
//!   repeated by [`player_push_step`]: [`contact_damage_step`]'s overlap
//!   pass already damages the same players.
//! - `canBePickedFromInside()`'s projectile gate
//!   (`Entity`) and the `SulfurCubeBlockDispenseItemBehavior`
//!   dispenser path.
//! - `getBreedOffspring` (breeding) and the `sulfur_cube_content` tooltip
//!   line (`ItemStack`, item tooltip path).

use mc_data::item::Item;
use mc_data::math::Vec3;
use mc_nbt::{snbt, Tag};
use mc_protocol::item::ItemStack;
use mc_rules::attributes::{self, AttributeModifier, ModifierOp};
use mc_rules::damage::DamageSource;
use beichen_world::{LevelAccess as _, LevelId};

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use crate::entities;
use beichen_combat::health;
use crate::mobs::interact::InteractionResult;
use crate::mobs::{cubemob, interact};
use beichen_gameplay_world::WorldOps as _;

/// `Vec3.add`/`Vec3.subtract` (`Vec3`) — the math type is field-only.
fn vadd(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

fn vsub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

// ---------------------------------------------------------------------------
// `SulfurCubeArchetype` (`SulfurCubeArchetype`)
// ---------------------------------------------------------------------------

/// `FloatProvider` (`FloatProviders.codec`) — the SNBT is a bare float
/// (`FloatProvider.constant`) or a `{type: uniform, min, max}` compound.
#[derive(Clone, Copy, Debug)]
pub enum FloatProvider {
    Constant(f32),
    Uniform { min: f32, max: f32 },
}

impl FloatProvider {
    /// `FloatProvider.sample(RandomSource)` (`FloatProvider`).
    pub fn sample(self, rng: &mut mc_random::GameRng) -> f32 {
        match self {
            Self::Constant(v) => v,
            Self::Uniform { min, max } => min + rng.next_f32() * (max - min),
        }
    }

    fn parse(tag: &Tag) -> Option<Self> {
        if let Some(v) = tag.as_f64() {
            return Some(Self::Constant(v as f32));
        }
        let c = tag.as_compound()?;
        let min = c.get("min")?.as_f64()? as f32;
        let max = c.get("max")?.as_f64()? as f32;
        Some(Self::Uniform { min, max })
    }
}

/// `SulfurCubeArchetype.ContactDamage` (`SulfurCubeArchetype`).
#[derive(Clone, Debug)]
pub struct ContactDamage {
    pub damage_type: String,
    pub amount: FloatProvider,
    pub attribute_to_source: bool,
}

/// `SulfurCubeArchetype.ExplosionData` (`SulfurCubeArchetype`).
#[derive(Clone, Copy, Debug)]
pub struct ExplosionData {
    pub power: i32,
    pub causes_fire: bool,
    pub fuse: i32,
}

/// `SulfurCubeArchetype.KnockbackModifiers` (`SulfurCubeArchetype`).
#[derive(Clone, Copy, Debug)]
pub struct KnockbackModifiers {
    pub horizontal_power: f32,
    pub vertical_power: f32,
}

/// `SulfurCubeArchetype.SoundSettings` (`SulfurCubeArchetype`).
#[derive(Clone, Debug)]
pub struct SoundSettings {
    pub hit_sound: String,
    pub push_sound: String,
    pub push_sound_impulse_threshold: f32,
    pub push_sound_cooldown: f32,
}

/// `SulfurCubeArchetype.AttributeEntry` (`SulfurCubeArchetype`).
#[derive(Clone, Debug)]
pub struct AttributeEntry {
    pub attribute: String,
    pub id: String,
    pub amount: f64,
    pub operation: ModifierOp,
}

/// A `minecraft:sulfur_cube_archetype` registry entry
/// (`SulfurCubeArchetype.DIRECT_CODEC`, `SulfurCubeArchetype`).
#[derive(Clone, Debug)]
pub struct SulfurCubeArchetype {
    /// Registry id, e.g. `minecraft:hot`.
    pub name: String,
    /// `items` — the `#minecraft:sulfur_cube_archetype/<name>` item tag
    /// (every generated entry is a tag reference).
    pub items_tag: String,
    pub attribute_modifiers: Vec<AttributeEntry>,
    pub buoyant: bool,
    pub explosion: Option<ExplosionData>,
    pub contact_damage: Option<ContactDamage>,
    pub knockback_modifiers: KnockbackModifiers,
    pub sound_settings: SoundSettings,
}

/// `SulfurCubeArchetype.DEFAULT_KNOCKBACK_MODIFIERS`
/// (`SulfurCubeArchetype`).
const DEFAULT_KNOCKBACK: KnockbackModifiers = KnockbackModifiers {
    horizontal_power: 0.33,
    vertical_power: 0.06,
};

/// `SulfurCubeArchetype.DEFAULT_SOUND_SETTINGS`
/// (`SulfurCubeArchetype`: `regular` hit/push, 0.2 / 0.5).
fn default_sound_settings() -> SoundSettings {
    SoundSettings {
        hit_sound: "minecraft:entity.sulfur_cube.regular.hit".to_string(),
        push_sound: "minecraft:entity.sulfur_cube.regular.push".to_string(),
        push_sound_impulse_threshold: 0.2,
        push_sound_cooldown: 0.5,
    }
}

/// Lazily-parsed `minecraft:sulfur_cube_archetype` synced registry
/// (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`).
static ARCHETYPES: std::sync::LazyLock<Vec<SulfurCubeArchetype>> =
    std::sync::LazyLock::new(|| {
        let Some(reg) = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:sulfur_cube_archetype")
        else {
            return Vec::new();
        };
        reg.entries
            .iter()
            .zip(reg.data.iter())
            .filter_map(|(name, data)| parse_archetype(name, data))
            .collect()
    });

fn parse_archetype(name: &str, snbt_data: &str) -> Option<SulfurCubeArchetype> {
    let Tag::Compound(c) = snbt::parse(snbt_data).ok()? else { return None };
    // `RegistryCodecs.homogeneousList(Registries.ITEM)` — the generated
    // entries carry `#minecraft:sulfur_cube_archetype/<name>`.
    let items = c.get_str("items").unwrap_or("");
    let items_tag = items.strip_prefix('#').unwrap_or(items).to_string();
    let mut attribute_modifiers = Vec::new();
    if let Some(list) = c.get("attribute_modifiers").and_then(Tag::as_list) {
        for i in 0..list.0.len() {
            let Some(e) = list.get_compound(i) else { continue };
            let Some(attribute) = e.get_str("attribute") else { continue };
            let Some(id) = e.get_str("id") else { continue };
            let Some(amount) = e.get("amount").and_then(Tag::as_f64) else { continue };
            let operation = e
                .get_str("operation")
                .and_then(ModifierOp::from_name)
                .unwrap_or(ModifierOp::AddValue);
            attribute_modifiers.push(AttributeEntry {
                attribute: attribute.to_string(),
                id: id.to_string(),
                amount,
                operation,
            });
        }
    }
    let buoyant = c.get("buoyant").and_then(Tag::as_f64).unwrap_or(0.0) != 0.0;
    let explosion = c.get_compound("explosion").map(|e| ExplosionData {
        power: e.get_int("power").unwrap_or(0),
        causes_fire: e.get("causes_fire").and_then(Tag::as_f64).unwrap_or(0.0) != 0.0,
        fuse: e.get_int("fuse").unwrap_or(0),
    });
    let contact_damage = c.get_compound("contact_damage").map(|d| ContactDamage {
        damage_type: d.get_str("damage_type").unwrap_or("minecraft:generic").to_string(),
        amount: d
            .get("amount")
            .and_then(FloatProvider::parse)
            .unwrap_or(FloatProvider::Constant(0.0)),
        attribute_to_source: d
            .get("attribute_to_source")
            .and_then(Tag::as_f64)
            .unwrap_or(0.0)
            != 0.0,
    });
    let knockback_modifiers = c
        .get_compound("knockback_modifiers")
        .map(|k| KnockbackModifiers {
            horizontal_power: k.get_float("horizontal_power").unwrap_or(0.33),
            vertical_power: k.get_float("vertical_power").unwrap_or(0.06),
        })
        .unwrap_or(DEFAULT_KNOCKBACK);
    let sound_settings = c
        .get_compound("sound_settings")
        .map(|s| SoundSettings {
            hit_sound: s
                .get_str("hit_sound")
                .unwrap_or("minecraft:entity.sulfur_cube.regular.hit")
                .to_string(),
            push_sound: s
                .get_str("push_sound")
                .unwrap_or("minecraft:entity.sulfur_cube.regular.push")
                .to_string(),
            push_sound_impulse_threshold: s
                .get_float("push_sound_impulse_threshold")
                .unwrap_or(0.2),
            push_sound_cooldown: s.get_float("push_sound_cooldown").unwrap_or(0.5),
        })
        .unwrap_or_else(default_sound_settings);
    Some(SulfurCubeArchetype {
        name: name.to_string(),
        items_tag,
        attribute_modifiers,
        buoyant,
        explosion,
        contact_damage,
        knockback_modifiers,
        sound_settings,
    })
}

/// `minecraft:sulfur_cube_archetype`, decoded once.
pub fn archetypes() -> &'static [SulfurCubeArchetype] {
    &ARCHETYPES
}

/// `SulfurCube.matchingArchetypes(stack)` (`SulfurCube`) as a
/// callback walk — no intermediate Vec (the per-tick contact-damage pass
/// uses this).
pub fn for_each_matching_archetype(item: Item, mut f: impl FnMut(&'static SulfurCubeArchetype)) {
    for a in archetypes() {
        let t = a.items_tag.strip_prefix("minecraft:").unwrap_or(&a.items_tag);
        if mc_data::tags::contains("minecraft:item", t, item.0) {
            f(a);
        }
    }
}

/// `SulfurCube.matchingArchetypes(stack)` (`SulfurCube`): every
/// archetype whose `items` holder-set contains the stack's item.
pub fn matching_archetypes(item: Item) -> Vec<&'static SulfurCubeArchetype> {
    archetypes()
        .iter()
        .filter(|a| {
            a.items_tag
                .strip_prefix("minecraft:")
                .map(|t| mc_data::tags::contains("minecraft:item", t, item.0))
                .unwrap_or(false)
                || mc_data::tags::contains("minecraft:item", &a.items_tag, item.0)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Item predicates
// ---------------------------------------------------------------------------

/// `SulfurCube.isSwallowableItem` (`SulfurCube`): the
/// `#sulfur_cube_swallowable` item tag.
pub fn is_swallowable(item: Item) -> bool {
    mc_data::tags::contains("minecraft:item", "sulfur_cube_swallowable", item.0)
}

/// `SulfurCube.isFood` (`SulfurCube`): the `#sulfur_cube_food`
/// item tag (babies only).
pub fn is_food(item: Item) -> bool {
    mc_data::tags::contains("minecraft:item", "sulfur_cube_food", item.0)
}

/// `SulfurCube.hasBodyItem()` (`SulfurCube`).
pub fn has_body_item(mob: &MobData) -> bool {
    !mob.living.equipment[SLOT_BODY].is_empty()
}

/// `SulfurCube.isPrimed()` (`SulfurCube`): `fuse >= 0`.
pub fn is_primed(mob: &MobData) -> bool {
    match &mob.variant {
        MobVariant::SulfurCube { fuse, .. } => *fuse >= 0,
        _ => false,
    }
}

/// `SulfurCube.explosionData` (`SulfurCube`): the explosion of the
/// last matching archetype that carries one (`explosionData = archetype.explosion()`
/// in registry order). Empty when the BODY slot is empty.
pub fn explosion_data(mob: &MobData) -> Option<ExplosionData> {
    if !has_body_item(mob) {
        return None;
    }
    let mut data = None;
    for_each_matching_archetype(mob.living.equipment[SLOT_BODY].item, |a| {
        if let Some(ex) = a.explosion {
            data = Some(ex);
        }
    });
    data
}

/// `SulfurCube.canExplode()` (`SulfurCube`): an explosion is
/// configured, the cube is alive and it is not primed yet.
pub fn can_explode(mob: &MobData) -> bool {
    explosion_data(mob).is_some() && !mob.living.is_dead_or_dying() && !is_primed(mob)
}

/// `PrimedTnt.getRandomShortFuse` (`PrimedTnt`).
fn random_short_fuse(fuse: i32, rng: &mut mc_random::GameRng) -> i32 {
    rng.next_int((fuse / 4).max(1)) + fuse / 8
}

/// `SulfurCube.tick` (`SulfurCube`): `tickFuse`, then
/// `primeWhenOnPoweredPosition`, both ahead of `super.tick()`.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((fuse, explosion, level, feet, height)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::SulfurCube { fuse, .. } = mob.variant else { return };
        Some((fuse, explosion_data(mob), e.level, e.feet_pos(), mob.dims().1))
    }) else {
        return;
    };
    // `tickFuse` (`SulfurCube`): `if (fuse > 0) fuse--`.
    let fuse = if fuse > 0 { fuse - 1 } else { fuse };
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::SulfurCube { fuse: f, .. } = &mut mob.variant {
                *f = fuse;
            }
        }
    }
    // `if (!explosionData.isEmpty() && fuse == 0)` (`SulfurCube`).
    if let Some(ex) = explosion.filter(|_| fuse == 0) {
        detonate(server, eid, level, feet, height, ex);
        return;
    }
    // `primeWhenOnPoweredPosition` (`SulfurCube`).
    let powered = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        can_explode(mob)
    };
    if powered {
        let here = mc_data::math::BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        if beichen_world::blocks::redstone::best_own_or_neighbour_signal(
            &server.level_ctx(level),
            here,
        ) != 0
        {
            prime_time(server, eid, false);
        }
    }
}

/// The `tickFuse` detonation (`SulfurCube`): `dropLeash()`,
/// `dead = true`, `level.explode(...)` at `getY(0.0625)` with the
/// `MOB_GRIEFING ? TNT : NONE` interaction, `triggerOnDeathMobEffects` (not
/// modelled, module docs) and `discard()`.
fn detonate(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, feet: Vec3, height: f32, ex: ExplosionData) {
    beichen_gameplay_world::leash::drop_leash(server, eid, true);
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.living.dead = true;
        }
    }
    if beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLODES,
    ) {
        let mob_griefing = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::MOB_GRIEFING,
        );
        let drop_decay = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::TNT_EXPLOSION_DROP_DECAY,
        );
        let interaction = mc_rules::explosion::block_interaction(
            mc_rules::explosion::ExplosionInteraction::Mob { mob_griefing },
            drop_decay,
        );
        let center = Vec3::new(feet.x, feet.y + height as f64 * 0.0625, feet.z);
        entities::explode_at_owned(
            server,
            level,
            center,
            ex.power as f32,
            "minecraft:explosion",
            interaction,
            Some(eid),
            Some(eid),
            ex.causes_fire,
        );
    }
    crate::mobs::discard_mob(server, eid);
}

/// `SulfurCube.primeTime(imminent)` (`SulfurCube`). Returns
/// whether the fuse was lit.
pub fn prime_time(server: &mut beichen_state::ServerState, eid: i32, imminent: bool) -> bool {
    let Some((level, feet, explosion)) = ({
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        if !can_explode(mob) {
            return false;
        }
        explosion_data(mob).map(|ex| (e.level, e.feet_pos(), ex))
    }) else {
        return false;
    };
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLODES,
    ) {
        return false;
    }
    // `imminent ? PrimedTnt.getRandomShortFuse(fuse, getRandom()) : fuse`.
    let fuse_time = if imminent {
        let Some(rng) = server.entity_random(eid) else { return false };
        random_short_fuse(explosion.fuse, rng)
    } else {
        explosion.fuse
    };
    if let Some(e) = server.entity_of_mut(eid) {
        // `setPermanentlyInvulnerable(true)` (`SulfurCube`).
        e.permanently_invulnerable = true;
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::SulfurCube { fuse, max_fuse, .. } = &mut mob.variant {
                *fuse = fuse_time;
                *max_fuse = fuse_time;
            }
        }
        // `entityData.set(MAX_FUSE, fuseTime)`: index 19 (`AbstractCubeMob.ID_SIZE`
        // is 18; `SulfurCube` defines `MAX_FUSE` first, `SulfurCube`).
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            19,
            mc_protocol::metadata::EntityDataValue::Int(fuse_time),
        ));
    }
    // `makeSound(TNT_PRIMED)` (`SulfurCube`).
    let pitch = crate::mobs::voice_pitch(server, eid);
    let volume = crate::mobs::mob_sound_volume(server, eid);
    entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.tnt.primed",
        feet,
        cubemob::CubeKind::SulfurCube.sound_source(),
        volume,
        pitch,
    );
    // `gameEvent(GameEvent.PRIME_FUSE)` (`SulfurCube`).
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::PRIME_FUSE,
        feet,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    true
}

/// `SulfurCube.hurtServer` (`SulfurCube`), which runs ahead of
/// `LivingEntity.hurtServer`. A cube with a body item primes on fire damage (or
/// a burning arrow) with the long fuse, or on explosion damage with the short
/// one; a `#sulfur_cube_with_block_immune_to` hit takes `dealDefaultKnockback`
/// and is absorbed. `Some(true)` is the vanilla `return true`; `None` falls
/// through to the shared pipeline.
pub fn hurt_override(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    amount: f32,
    attacker: Option<i32>,
) -> Option<bool> {
    let (has_body, explodable) = {
        let Some(e) = server.entity_of(eid) else { return None };
        let EntData::Mob(mob) = &e.data else { return None };
        (has_body_item(mob), can_explode(mob))
    };
    if !has_body {
        return None;
    }
    if explodable {
        // `sourceEntity instanceof AbstractArrow projectile && projectile.isOnFire()`.
        let burning_arrow = source.direct.as_ref().is_some_and(|d| {
            matches!(d.entity_type_name, Some("minecraft:arrow" | "minecraft:spectral_arrow"))
                && d.on_fire
        });
        if source.is("is_fire") || burning_arrow {
            prime_time(server, eid, false);
        } else if source.is("is_explosion") {
            prime_time(server, eid, true);
        }
    }
    if source.is("sulfur_cube_with_block_immune_to") {
        if !source.is("no_knockback") {
            deal_default_knockback(server, eid, source, amount, attacker);
        }
        return Some(true);
    }
    None
}

/// `LivingEntity.dealDefaultKnockback(source, damage, true)`
/// (`LivingEntity`): the direction is the negated projectile
/// velocity, else the source position delta (both re-normalised by
/// `knockback`); the 0.4 push goes through [`super::knockback_mob`], so a cube
/// with a body item and an attacker takes its own override first.
fn deal_default_knockback(
    server: &mut beichen_state::ServerState,
    eid: i32,
    source: &DamageSource<'_>,
    amount: f32,
    attacker: Option<i32>,
) {
    let Some((victim_x, victim_z, resistance)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        Some((
            e.pos.x,
            e.pos.z,
            mob.living.attributes.value_now("knockback_resistance"),
        ))
    }) else {
        return;
    };
    let dir = if let Some((vx, vz)) = source.direct_projectile_velocity {
        let len = (vx * vx + vz * vz).sqrt();
        if len > 1e-6 { (-vx / len, -vz / len) } else { (0.0, 0.0) }
    } else if let Some((sx, _sy, sz)) = source.effective_source_position() {
        let (dx, dz) = (sx - victim_x, sz - victim_z);
        let len = (dx * dx + dz * dz).sqrt();
        if len > 1e-6 { (dx / len, dz / len) } else { (0.0, 0.0) }
    } else {
        (0.0, 0.0)
    };
    let hit = crate::mobs::KnockbackHit {
        power: 0.4000000059604645,
        dir: Some(dir),
        attacker,
        damage: amount,
        comes_from_effect: false,
    };
    let mut rng = server.game_rng();
    crate::mobs::knockback_mob(server, eid, &hit, resistance, &mut rng);
}

// ---------------------------------------------------------------------------
// Goals / tick hooks
// ---------------------------------------------------------------------------

/// `AbstractCubeMob.registerGoals` (`AbstractCubeMob`) +
/// `SulfurCube.addBehaviourGoals` (`SulfurCube`: tempt 2,
/// search-for-items 3); `SulfurCube.addTargetingGoals` is empty.
pub fn register_goals(_name: &str, mob: &mut MobData) {
    cubemob::register_base_goals(mob);
    let goals = &mut mob.ai.goals;
    goals.add_goal(2, Box::new(mc_ai::goals::SulfurCubeTemptGoal::new()));
    goals.add_goal(3, Box::new(mc_ai::goals::SulfurCubeSearchForItemsGoal::new()));
    cubemob::sort_goals(mob);
}

/// `SulfurCube.customServerAiStep` (`SulfurCube`): the
/// `pickupTimer` and `pushSoundCooldown` countdowns. The look-control body flag
/// (`SulfurCubeLookControl`, `SulfurCube`) is refreshed here too.
pub fn custom_server_ai_step(mob: &mut MobData) {
    if let MobVariant::SulfurCube { pickup_timer, push_sound_cooldown, .. } = &mut mob.variant {
        if *pickup_timer > 0 {
            *pickup_timer -= 1;
        }
        if *push_sound_cooldown > 0 {
            *push_sound_cooldown -= 1;
        }
    }
    mob.ai.controls.look_control.collapse_body_yaw = has_body_item(mob);
}

/// `AbstractCubeMob.tick`'s landing pass via [`cubemob::post_tick`], plus the
/// contact-damage pass (`Entity.doPush`/`Player.playerTouch` →
/// `applyContactDamage`, `SulfurCube`) — the port has no
/// entity-push seam, so the scan runs per tick over the overlapping entities
/// (the vanilla pushes fire on collision) — and the bump push
/// ([`player_push_step`]).
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    cubemob::post_tick(server, eid);
    contact_damage_step(server, eid);
    player_push_step(server, eid);
}

/// `AbstractCubeMob.remove`'s split (`AbstractCubeMob` +
/// `SulfurCube.getSplitCount`/`setUpSplitCube`) — shared split semantics in
/// [`cubemob::on_remove`].
pub fn on_remove(server: &mut beichen_state::ServerState, eid: i32) {
    cubemob::on_remove(server, eid);
}

/// `AbstractCubeMob.CubeMobMoveControl.tick` with
/// `SulfurCube.SulfurCubeMobMoveControl`'s `hasBodyItem` gate
/// (`SulfurCube`) — shared in [`cubemob::move_control_step`].
pub fn move_control_step(server: &mut beichen_state::ServerState, eid: i32) {
    cubemob::move_control_step(server, eid);
}

/// `AbstractCubeMob.setSize` + `SulfurCube.setSize`
/// (`SulfurCube`) — shared in [`cubemob::set_size`].
pub fn set_size(server: &mut beichen_state::ServerState, eid: i32, size: i32) {
    cubemob::set_size(server, eid, size);
}

// ---------------------------------------------------------------------------
// Contact damage (`applyContactDamage`, `SulfurCube`)
// ---------------------------------------------------------------------------

/// `SulfurCube.doPush`/`playerTouch` → `applyContactDamage(entity)` for every
/// entity whose box overlaps the cube's (the vanilla pushes fire during
/// `Entity.push` collision resolution). Mobs and players are narrowed by their
/// respective cell indexes; keep the port's existing filters and victim caps.
fn contact_damage_step(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, lo, hi, body_item) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let body_item = mob.living.equipment[SLOT_BODY].item;
        if mob.living.equipment[SLOT_BODY].is_empty() {
            return;
        }
        let mut any = false;
        for_each_matching_archetype(body_item, |a| any |= a.contact_damage.is_some());
        if !any {
            return;
        }
        let (w, h) = mob.dims();
        let half = Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0);
        (e.level, vsub(e.pos, half), vadd(e.pos, half), body_item)
    };
    // Store mobs via the cell index.
    let mut mob_victims = [0i32; 32];
    let mut n = 0usize;
    crate::mobs::visit_store_mobs_in_box(server, level, lo, hi, |other| {
        if other != eid && n < mob_victims.len() {
            mob_victims[n] = other;
            n += 1;
        }
    });
    let mut victims: [i32; 64] = [0; 64];
    let mut v = 0usize;
    for &other in &mob_victims[..n] {
        let overlap = match server.entity_of(other) {
            Some(o) if !o.removed => {
                let (w, h) = match &o.data {
                    EntData::Mob(m) if !m.living.dead && m.living.health > 0.0 => m.dims(),
                    _ => (0.25, 0.25),
                };
                let half = Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0);
                let (ol, oh) = (vsub(o.pos, half), vadd(o.pos, half));
                ol.x < hi.x && oh.x > lo.x && ol.y < hi.y && oh.y > lo.y && ol.z < hi.z && oh.z > lo.z
            }
            _ => false,
        };
        if overlap && v < victims.len() {
            victims[v] = other;
            v += 1;
        }
    }
    // Players are not in the store. `playerPush` (`SulfurCube`) is the player's contact: the horizontal
    // distance from the cube's feet to the player is under 1.3, the player's feet are not above the cube's top, and its
    // top is above the cube's bottom. `Player.aiStep` (`Player`)
    // drives that touch from a same-level query.
    let (cube_feet, cube_h) = match server.entity_of(eid) {
        Some(e) => {
            let (_, h) = match &e.data {
                EntData::Mob(m) => m.dims(),
                _ => (0.0, 0.0),
            };
            (e.feet_pos(), f64::from(h))
        }
        None => return,
    };
    let cube_top = cube_feet.y + cube_h;
    let mut p = 0usize;
    crate::mobs::find_nearby_player(
        server, level,
        (cube_feet.x - 1.3, cube_feet.z - 1.3),
        (cube_feet.x + 1.3, cube_feet.z + 1.3),
        |player, _| {
            let (dx, dz) = (player.pos.x - cube_feet.x, player.pos.z - cube_feet.z);
            let player_top = player.pos.y + 1.8;
            let reached = (dx * dx + dz * dz).sqrt() < 1.2999999523162842
                && player.pos.y <= cube_top
                && player_top > cube_feet.y;
            if reached {
                victims[v.min(victims.len() - 1)] = player.eid;
                v += 1;
                p += 1;
            }
            (p == 16).then_some(())
        },
    );
    for &victim in &victims[..v.min(victims.len())] {
        for_each_matching_archetype(body_item, |a| {
            if let Some(damage) = &a.contact_damage {
                apply_contact_damage(server, eid, victim, damage);
            }
        });
    }
}

/// `SulfurCube.playerPush(Player)` (`SulfurCube`) for each player
/// whose box overlaps the cube this tick (`playerTouch`, `SulfurCube`,
/// runs on that collision). The contact damage is the overlap pass in
/// [`contact_damage_step`], so it is not repeated here.
fn player_push_step(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, lo, hi, pos, cube_h, on_ground, body_item) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if !has_body_item(mob) {
            return;
        }
        let (w, h) = mob.dims();
        let half = Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0);
        (e.level, vsub(e.pos, half), vadd(e.pos, half), e.feet_pos(), h as f64, e.on_ground, mob.living.equipment[SLOT_BODY].item)
    };
    // Query by feet with room for the half-width of any player pose.
    let mut pushers = [0i32; 16];
    let mut n = 0usize;
    crate::mobs::find_nearby_player(
        server, level, (lo.x - 0.301, lo.z - 0.301), (hi.x + 0.301, hi.z + 0.301),
        |player, _| {
            let b = beichen_player::movement::player_box(player.pose, player.pos);
            let overlap = b.min_x < hi.x
                && b.max_x > lo.x
                && b.min_y < hi.y
                && b.max_y > lo.y
                && b.min_z < hi.z
                && b.max_z > lo.z;
            if overlap {
                pushers[n] = player.eid;
                n += 1;
            }
            (n == pushers.len()).then_some(())
        },
    );
    for &pusher in &pushers[..n] {
        player_push(server, eid, pusher, pos, cube_h, on_ground, body_item);
    }
}

/// One pusher's share of `SulfurCube.playerPush`: the root vehicle when the
/// player rides something (`SulfurCube`), the sync flag, and
/// the push sound with its cooldown.
fn player_push(
    server: &mut beichen_state::ServerState,
    cube: i32,
    player: i32,
    cube_pos: Vec3,
    cube_h: f64,
    on_ground: bool,
    body_item: Item,
) {
    let root = beichen_gameplay_world::vehicle::root_vehicle(server, player);
    let passenger = root != player;
    let (pusher_pos, pusher_h) = if let Some(p) = server.players().players.get(&root) {
        let b = beichen_player::movement::player_box(p.pose, p.pos);
        (p.pos, b.max_y - b.min_y)
    } else if let Some(r) = server.entity_of(root) {
        (r.feet_pos(), f64::from(r.kind.dims().1))
    } else {
        return;
    };
    let Some(known) = server.players().players.get(&player).map(|p| p.last_known_speed) else {
        return;
    };
    let resistance = crate::mobs::golem::knockback_resistance(server, cube);
    let Some(vel) = player_push_velocity(
        cube_pos,
        cube_h,
        on_ground,
        resistance,
        pusher_pos,
        pusher_h,
        passenger,
        known,
    ) else {
        return;
    };
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&cube) {
        tr.needs_sync = true;
    }
    // `soundSettings = DEFAULT_SOUND_SETTINGS`, then each matching archetype overwrites it, so the last match wins
    // (`SulfurCube`).
    let mut sound: SoundSettings = default_sound_settings();
    for_each_matching_archetype(body_item, |a| sound = a.sound_settings.clone());
    let speed_sq = vel.x * vel.x + vel.y * vel.y + vel.z * vel.z;
    let mut push_sound: Option<String> = None;
    if let Some(e) = server.entity_of_mut(cube) {
        e.vel = vadd(e.vel, vel);
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::SulfurCube { push_sound_cooldown, .. } = &mut mob.variant {
                let t = sound.push_sound_impulse_threshold;
                if speed_sq > f64::from(t * t) && *push_sound_cooldown <= 0 {
                    // `pushSoundCooldown = (int)(pushSoundCooldown() * 20.0F)`.
                    *push_sound_cooldown = (sound.push_sound_cooldown * 20.0f32) as i32;
                    push_sound = Some(sound.push_sound.clone());
                }
            }
        }
    }
    if let Some(name) = push_sound {
        crate::mobs::interact::play_mob_sound_default(server, cube, &name);
    }
}

/// `SulfurCube.playerPush`'s range gate and push impulse (`SulfurCube`).
/// `None` when the pusher is outside the bump box; otherwise the
/// velocity added to the cube. `passenger` picks the 0.16 scale.
/// `cube_pos` and `pusher_pos` are feet positions: vanilla compares `pusher.getY()` with the cube's `getY()` and
/// `getY() + getBbHeight()` (`SulfurCube`), so the gate sees the cube's bottom and top, not its centre.
pub fn player_push_velocity(
    cube_pos: Vec3,
    cube_h: f64,
    cube_on_ground: bool,
    knockback_resistance: f64,
    pusher_pos: Vec3,
    pusher_h: f64,
    passenger: bool,
    known_speed: Vec3,
) -> Option<Vec3> {
    let cube_to_pusher = vsub(cube_pos, pusher_pos);
    let horiz = (cube_to_pusher.x * cube_to_pusher.x + cube_to_pusher.z * cube_to_pusher.z).sqrt();
    let cube_top = cube_pos.y + cube_h;
    let pusher_top = pusher_pos.y + pusher_h;
    if !(horiz < 1.2999999523162842 && pusher_pos.y <= cube_top && pusher_top > cube_pos.y) {
        return None;
    }
    let knockback = (1.0 - knockback_resistance).max(0.0);
    // Vanilla `Vec3.normalize()` returns zero below length 1e-4.
    let (nx, nz) = if horiz < 1.0e-4 {
        (0.0, 0.0)
    } else {
        (cube_to_pusher.x / horiz, cube_to_pusher.z / horiz)
    };
    let scale = f64::from(if passenger { 0.16f32 } else { 0.3f32 });
    let known_len = (known_speed.x * known_speed.x
        + known_speed.y * known_speed.y
        + known_speed.z * known_speed.z)
        .sqrt();
    let player_speed = (known_len * 2.0 * scale).clamp(0.0, 0.5);
    let push_y = if cube_on_ground { knockback * 0.30000001192092896 } else { 0.0 };
    Some(Vec3::new(
        nx * knockback * player_speed,
        push_y * player_speed,
        nz * knockback * player_speed,
    ))
}

/// `SulfurCube.applyContactDamage(entity)` (`SulfurCube`): one
/// `hurtServer` per archetype contact-damage entry, with the damage source
/// `!attributeToSource && !(entity instanceof Player) ? null : this`
/// (`SulfurCube`, 26.3), and amount `damage.amount().sample(random)`.
fn apply_contact_damage(
    server: &mut beichen_state::ServerState,
    eid: i32,
    victim: i32,
    damage: &ContactDamage,
) {
    let amount = {
        let mut rng = server.game_rng();
        damage.amount.sample(&mut rng)
    };
    if amount <= 0.0 {
        return;
    }
    let ty = mc_rules::damage::damage_type(&damage.damage_type)
        .or_else(|| mc_rules::damage::damage_type("minecraft:generic"))
        .unwrap();
    // `Entity damageSource = !damage.attributeToSource() && !(entity
    // instanceof Player) ? null : this` (`SulfurCube`, 26.3): the
    // cube is the damage source when the archetype attributes it, and ALSO
    // whenever the victim is a player — a player victim always sees the cube
    // as its attacker (so the death message and knockback attribute), even for
    // an unattributed damage type like `hot`.
    let victims_player = server.players().players.contains_key(&victim);
    let attributed = damage.attribute_to_source || victims_player;
    let src_pos = server.entity_of(eid).map(|e| e.pos).unwrap_or(Vec3::ZERO);
    let source = mc_rules::damage::DamageSource {
        ty,
        causing: None,
        direct: None,
        source_position: Some((src_pos.x, src_pos.y, src_pos.z)),
        direct_position: None,
        is_direct: Some(false),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: attributed,
        causing_is_player: false,
        direct_eid: if attributed { Some(eid) } else { None },
        direct_type_name: None,
        location: None,
    };
    if victims_player {
        let attacker = if attributed { Some(eid) } else { None };
        health::hurt_player_with_attacker(server, victim, source, amount, None, attacker);
    } else {
        let attacker = if attributed { Some(eid) } else { None };
        crate::mobs::hurt_mob(server, victim, &source, amount, attacker);
    }
}

// ---------------------------------------------------------------------------
// Archetype state (the `collectEquipmentChanges` bookkeeping,
// `SulfurCube`)
// ---------------------------------------------------------------------------

/// `SulfurCube.collectEquipmentChanges`' archetype half
/// (`SulfurCube`): on a BODY-slot change the previous item's
/// attribute modifiers are removed and the new item's are applied
/// (`addOrUpdateTransientModifier`/`removeModifier`).
///
/// Called after every write to `equipment[SLOT_BODY]`.
pub fn apply_archetypes(server: &mut beichen_state::ServerState, eid: i32) {
    // The previous item's modifiers are removed by id below: every archetype
    // modifier id is unique (`<archetype>_<op>_<attribute>`), so remove-then-
    // add across the *union* of old and new tags is not needed — the caller
    // passes the previous item's ids via `remove_archetype_modifiers`.
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let item = mob.living.equipment[SLOT_BODY].item;
    let empty = mob.living.equipment[SLOT_BODY].is_empty();
    if empty {
        return;
    }
    for a in matching_archetypes(item) {
        for entry in &a.attribute_modifiers {
            let Some(def) = attributes::by_name(entry.attribute.trim_start_matches("minecraft:")) else {
                continue;
            };
            let m = AttributeModifier {
                id: entry.id.clone(),
                amount: entry.amount,
                operation: entry.operation,
            };
            mob.living
                .attributes
                .ensure(def)
                .add_or_update_transient_modifier(m);
        }
    }
}

/// Remove every archetype modifier of `item`'s archetypes
/// (`attr.removeModifier`, `SulfurCube`).
pub fn remove_archetype_modifiers(server: &mut beichen_state::ServerState, eid: i32, item: Item) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    for a in matching_archetypes(item) {
        for entry in &a.attribute_modifiers {
            let Some(def) = attributes::by_name(entry.attribute.trim_start_matches("minecraft:")) else {
                continue;
            };
            mob.living
                .attributes
                .ensure(def)
                .remove_modifier(&entry.id);
        }
    }
}

/// `SulfurCube.setSulfurCubeContent` (`SulfurCube`) —
/// `setItemSlotAndDropWhenKilled(BODY, content.absorbedBlockItemStack().create())`,
/// the `sulfur_cube_content` implicit-component write (bucket release and
/// `applyImplicitComponents`, `SulfurCube`).
pub fn set_sulfur_cube_content(
    server: &mut beichen_state::ServerState,
    eid: i32,
    template: &mc_protocol::item::ItemStackTemplate,
) {
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        // `setItemSlotAndDropWhenKilled(BODY, ..)` (`SulfurCube`).
        mob.living.drop_chances[SLOT_BODY] = 2.0;
        mob.living.equipment[SLOT_BODY] = ItemStack {
            item: Item(template.item as u16),
            count: template.count.max(1),
            patch: template.patch.clone(),
        };
    }
    apply_archetypes(server, eid);
    crate::mobs::broadcast_mob_equipment(server, eid);
}

// ---------------------------------------------------------------------------
// Shearing (`Shearable`, `SulfurCube`)
// ---------------------------------------------------------------------------

/// `SulfurCube.readyForShearing` (`SulfurCube`).
pub fn ready_for_shearing(mob: &MobData) -> bool {
    has_body_item(mob)
}

/// `SulfurCube.shear` (`SulfurCube`): drop the body item at the
/// passenger attachment offset, play the eject sound and set
/// `pickupTimer = 100`.
pub fn shear(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, item, drop_pos) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let stack = mob.living.equipment[SLOT_BODY].clone();
        if stack.is_empty() {
            return;
        }
        mob.living.equipment[SLOT_BODY] = ItemStack { item: Item::AIR, count: 0, patch: Default::default() };
        if let MobVariant::SulfurCube { pickup_timer, .. } = &mut mob.variant {
            *pickup_timer = 100;
        }
        // `getAttachments().getAverage(EntityAttachment.PASSENGER)` —
        // `AbstractCubeMob.getPassengerAttachmentPoint`
        // (`AbstractCubeMob`): `(0, height - 0.015625 * size, 0)`
        // above the feet.
        let (w, h) = mob.dims();
        let size = cubemob::size_of(mob).unwrap_or(1) as f64;
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        let _ = w;
        (e.level, stack, vadd(feet, Vec3::new(0.0, h as f64 - 0.015625 * size, 0.0)))
    };
    remove_archetype_modifiers(server, eid, item.item);
    // `SulfurCube.shear` → `spawnAtLocation(level, stack, equipmentSpawnOffset)` (`SulfurCube`):
    // the passenger point, default pickup delay, no scatter.
    entities::spawn_item_ctor(server, level, drop_pos, 10, item);
    interact::play_mob_sound_default(server, eid, "minecraft:entity.sulfur_cube.eject");
    // The BODY slot changed — broadcast the equipment swap.
    crate::mobs::broadcast_mob_equipment(server, eid);
}

// ---------------------------------------------------------------------------
// Interactions (`SulfurCube.mobInteract`, `SulfurCube`)
// ---------------------------------------------------------------------------

/// `SulfurCube.mobInteract` (`SulfurCube`): baby feeding
/// (`isFood` + `canAgeUp`), then shears (`readyForShearing`), then a
/// swallowable held item (`equipItem`), else `Bucketable.bucketMobPickup`
/// (the empty-bucket capture is `interact::try_bucket`, dispatched before
/// this method runs). The flint-and-steel/fire-charge priming arm is inert
/// (module docs) and falls through to `PASS`.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let stack = interact::held_stack(server, player_id, hand);
    let is_baby = interact::mob_ref(server, eid).is_some_and(|m| m.age < 0);
    if is_baby {
        // `isFood(heldItem) && canAgeUp()` — `ageUp(getSpeedUpSecondsWhenFeeding(-age), true)`.
        if is_food(stack.item)
            && interact::mob_ref(server, eid).is_some_and(|m| m.age < 0 && !m.age_locked)
        {
            let age = interact::mob_ref(server, eid).map(|m| m.age).unwrap_or(0);
            // `AgeableMob.getSpeedUpSecondsWhenFeeding(-age)`
            // (`AgeableMob`): `(int)(-age / 20 * 0.1F)`.
            let seconds = (-age / 20) as f32 * 0.1;
            interact::use_player_item(server, player_id, hand);
            if let Some(mob) = interact::mob_mut(server, eid) {
                // `ageUp(seconds, true)` (`AgeableMob`).
                let mut new_age = mob.age + (seconds as i32) * 20;
                if new_age > 0 {
                    new_age = 0;
                }
                mob.age = new_age;
            }
            interact::push_age_meta(server, eid, false);
            interact::play_mob_sound_default(server, eid, "minecraft:entity.small_sulfur_cube.eat");
            return InteractionResult::Success;
        }
        return InteractionResult::Pass;
    }
    if is_primed(interact::mob_ref(server, eid).unwrap()) {
        return InteractionResult::Pass;
    }
    if stack.item.name() == "minecraft:shears" && ready_for_shearing(interact::mob_ref(server, eid).unwrap()) {
        // `SulfurCube.mobInteract`'s shears branch (`SulfurCube`): the sheared BODY
        // stack is captured before the shear.
        let sheared = interact::mob_ref(server, eid)
            .map(|m| m.living.equipment[SLOT_BODY].clone())
            .unwrap_or(ItemStack { item: Item::AIR, count: 0, patch: Default::default() });
        shear(server, eid);
        beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 1);
        beichen_gameplay_world::advancements::player_sheared_equipment(server, player_id, &sheared, eid);
        return InteractionResult::Success;
    }
    if is_swallowable(stack.item) {
        // `SulfurCube.equipItem` (`SulfurCube`).
        if equip_item(server, eid, &stack) {
            interact::use_player_item(server, player_id, hand);
            return InteractionResult::SuccessServer;
        }
        return InteractionResult::Pass;
    }
    InteractionResult::Pass
}

/// `SulfurCube.equipItem(heldItem)` (`SulfurCube`): adults only;
/// same-item swaps are refused; the old body item is dropped at the passenger
/// attachment offset before the new one takes the BODY slot, then the absorb
/// sound plays.
pub fn equip_item(server: &mut beichen_state::ServerState, eid: i32, held: &ItemStack) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    if mob.age < 0 {
        return false;
    }
    let current = mob.living.equipment[SLOT_BODY].clone();
    if !current.is_empty() && current.item == held.item {
        return false;
    }
    let level = e.level;
    let (w, h) = mob.dims();
    let size = cubemob::size_of(mob).unwrap_or(1) as f64;
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    let _ = w;
    let drop_pos = vadd(feet, Vec3::new(0.0, h as f64 - 0.015625 * size, 0.0));
    if !current.is_empty() {
        remove_archetype_modifiers(server, eid, current.item);
        // `SulfurCube`: `spawnAtLocation(serverLevel, BODY, equipmentSpawnOffset)`.
        entities::spawn_item_ctor(server, level, drop_pos, 10, current);
    }
    {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let EntData::Mob(mob) = &mut e.data else { return false };
        // `setItemSlotAndDropWhenKilled(BODY, ..)` (`SulfurCube`).
        mob.living.drop_chances[SLOT_BODY] = 2.0;
        mob.living.equipment[SLOT_BODY] = ItemStack {
            item: held.item,
            count: 1,
            patch: held.patch.clone(),
        };
    }
    apply_archetypes(server, eid);
    crate::mobs::broadcast_mob_equipment(server, eid);
    interact::play_mob_sound_default(server, eid, "minecraft:entity.sulfur_cube.absorb");
    true
}

// ---------------------------------------------------------------------------
// Item pickup (`SulfurCube.pickUpItem`, `SulfurCube`)
// ---------------------------------------------------------------------------

/// `Mob.wantsToPickUp` → `SulfurCube.canHoldItem` (`SulfurCube`):
/// empty BODY slot, swallowable, not a baby.
pub fn wants_to_pick_up(mob: &MobData, item: Item) -> bool {
    !has_body_item(mob) && mob.age >= 0 && is_swallowable(item)
}

/// `SulfurCube.pickUpItem` (`SulfurCube`): needs `canHoldItem` and `pickupTimer <= 0`, then
/// `onItemPickup`, `setItemSlot(BODY, stack.split(1))`, the absorb sound, `setGuaranteedDrop(BODY)` and
/// `take(entity, 1)`.
pub fn pick_up_item(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    let Some((item, full)) = server.entity_of(item_eid).and_then(|e| match &e.data {
        EntData::Item { stack, .. } => Some((stack.clone(), stack.count)),
        _ => None,
    }) else {
        return;
    };
    if full <= 0 {
        return;
    }
    // `canHoldItem(itemStack) && this.pickupTimer <= 0` (`SulfurCube`): the shear's 100-tick lockout
    //  gates the pickup itself, not only the search goal.
    if matches!(
        interact::mob_ref(server, eid).map(|m| &m.variant),
        Some(MobVariant::SulfurCube { pickup_timer, .. }) if *pickup_timer > 0
    ) {
        return;
    }
    if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
        return;
    }
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        if mob.living.equipment[SLOT_BODY].is_empty() && mob.age >= 0 {
            // `setGuaranteedDrop(BODY)` (`SulfurCube`).
            mob.living.drop_chances[SLOT_BODY] = 2.0;
            mob.living.equipment[SLOT_BODY] = ItemStack {
                item: item.item,
                count: 1,
                patch: item.patch.clone(),
            };
        } else {
            return;
        }
    }
    apply_archetypes(server, eid);
    crate::mobs::broadcast_mob_equipment(server, eid);
    interact::play_mob_sound_default(server, eid, "minecraft:entity.sulfur_cube.absorb");
    // `SulfurCube.pickUpItem` — `this.onItemPickup(entity)` runs before the split, so the
    // trigger sees the whole stack.
    let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
    beichen_gameplay_world::advancements::item_picked_up(server, eid, &item, thrower);
    // `this.take(entity, 1)` — one item leaves the entity.
    if full <= 1 {
        crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
    } else if let Some(e) = server.entity_of_mut(item_eid) {
        if let EntData::Item { stack, .. } = &mut e.data {
            stack.count = full - 1;
        }
    }
}

/// `SulfurCube.knockback`'s body-item branch (`SulfurCube`). With an
/// attacker and a body item, the push bends toward the attacker's aim; otherwise
/// it returns `false` and the caller runs `LivingEntity.knockback`.
pub fn knockback(server: &mut beichen_state::ServerState, eid: i32, hit: &crate::mobs::KnockbackHit, resistance: f64) -> bool {
    let Some(attacker) = hit.attacker else { return false };
    let Some(aim) = attacker_aim(server, attacker) else { return false };
    let Some(cube) = cube_knockback_state(server, eid) else { return false };
    let (dir_x, dir_z) = hit.dir.unwrap_or((0.0, 0.0));
    // `newAngle` (`SulfurCube`).
    let (xd, zd) = horizontal_hit_angle_scale(1.6, (dir_x as f32, dir_z as f32), aim.eye, aim.look, cube.center);
    // `newPower` (`SulfurCube`).
    let (h, v) = vertical_hit_angle_power_transfer(
        0.5,
        cube.horizontal_power,
        cube.vertical_power,
        aim.eye,
        aim.look,
        cube.center,
        cube.height,
    );
    let (h, v) = vertical_position_angle_power_rotation(
        0.8,
        h,
        v,
        cube.horizontal_power,
        cube.vertical_power,
        aim.feet,
        cube.feet,
    );
    // `powerMultiplier` and the resistance scale (`SulfurCube`).
    let mult = power_multiplier(hit.damage, hit.power, hit.comes_from_effect);
    let kbr = (1.0 - resistance) as f32;
    let [dvx, dvy, dvz] = override_velocity_delta(xd, zd, h, v, mult, kbr);
    // `setDeltaMovement(dm.x - hk.x, dm.y + v * 1.2, dm.z - hk.z)` (`SulfurCube`).
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel.x += dvx;
        e.vel.y += dvy;
        e.vel.z += dvz;
    }
    server.players_mut().tracker.mark_dirty(eid);
    // `playSound(hitSound.value())` (`SulfurCube`); `Entity.playSound` defaults to 1.0/1.0 (`Entity`).
    crate::mobs::interact::play_mob_sound_default(server, eid, &cube.hit_sound);
    true
}

/// The velocity change of `SulfurCube.knockback`'s body-item branch
/// (`SulfurCube`). `horizontalPower` takes `0.4F`; both powers take
/// `powerMultiplier * (1 - resistance)` and clamp to ±128. The
/// horizontal part bends toward `(xd, zd)`. The caller adds the result
/// to the cube's velocity, matching `setDeltaMovement(dm.x - hk.x, dm.y + v * 1.2,
/// dm.z - hk.z)`.
pub fn override_velocity_delta(xd: f32, zd: f32, h: f32, v: f32, mult: f32, kbr: f32) -> [f64; 3] {
    // `horizontalPower *= 0.4F`, then the ±128 clamp (`SulfurCube`).
    let h = (h * mult * kbr * 0.4).clamp(-128.0, 128.0);
    let v = (v * mult * kbr).clamp(-128.0, 128.0);
    // `horizontalKnockback = Vec3(xd, 0, zd).normalize().scale(h)` (`SulfurCube`).
    let hk = normalize3([xd as f64, 0.0, zd as f64]);
    [-(hk[0] * h as f64), v as f64 * 1.2, -(hk[2] * h as f64)]
}

/// The sulfur cube's knockback inputs read off the store.
struct CubeKnockback {
    /// `knockbackModifier`: the last matching archetype wins (`applyArchetypes`).
    horizontal_power: f32,
    vertical_power: f32,
    /// `soundSettings.hitSound()` from the same archetype.
    hit_sound: String,
    /// `getBoundingBox().getCenter()`; the store keeps the box centre in `pos`.
    center: [f64; 3],
    /// `position()`: the feet.
    feet: [f64; 3],
    /// `getBbHeight()`.
    height: f32,
}

/// Reads the cube's knockback inputs, or `None` when its body slot is empty.
fn cube_knockback_state(server: &beichen_state::ServerState, eid: i32) -> Option<CubeKnockback> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    if !has_body_item(mob) {
        return None;
    }
    let item = mob.living.equipment[SLOT_BODY].item;
    let (horizontal_power, vertical_power, hit_sound) = match matching_archetypes(item).last() {
        Some(a) => (
            a.knockback_modifiers.horizontal_power,
            a.knockback_modifiers.vertical_power,
            a.sound_settings.hit_sound.clone(),
        ),
        None => (
            DEFAULT_KNOCKBACK.horizontal_power,
            DEFAULT_KNOCKBACK.vertical_power,
            default_sound_settings().hit_sound,
        ),
    };
    let feet = crate::mobs::interact::feet_pos(server, eid).map(|v| [v.x, v.y, v.z])?;
    Some(CubeKnockback {
        horizontal_power,
        vertical_power,
        hit_sound,
        center: [e.pos.x, e.pos.y, e.pos.z],
        feet,
        height: mob.dims().1,
    })
}

/// The attacker's `position()`, `getEyePosition()` and `getLookAngle()` (`SulfurCube`).
struct Aim {
    feet: [f64; 3],
    eye: [f64; 3],
    look: [f64; 3],
}

/// Reads a player or mob attacker's aim. Other entity kinds have no modelled eye or look yet.
fn attacker_aim(server: &beichen_state::ServerState, attacker: i32) -> Option<Aim> {
    if let Some(p) = server.players().players.get(&attacker) {
        let feet = [p.pos.x, p.pos.y, p.pos.z];
        let eye = [p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose) as f64, p.pos.z];
        return Some(Aim { feet, eye, look: view_direction(p.x_rot, p.y_rot) });
    }
    let e = server.entity_of(attacker)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let feet = crate::mobs::interact::feet_pos(server, attacker).map(|v| [v.x, v.y, v.z])?;
    let eye = [feet[0], feet[1] + (mob.dims().1 * 0.85) as f64, feet[2]];
    Some(Aim { feet, eye, look: view_direction(e.x_rot, e.y_rot) })
}

/// `Entity.getLookAngle().normalize()` from the rotations (`calculateViewVector`).
fn view_direction(x_rot: f32, y_rot: f32) -> [f64; 3] {
    let v = crate::mobs::dragon::view_vector(x_rot, y_rot);
    normalize3([v.x, v.y, v.z])
}

/// `SulfurCube.knockback`'s `powerMultiplier` (`SulfurCube`): `Mth.sqrt(damage)`,
/// and a quarter of the power when the push comes from an effect.
fn power_multiplier(damage: f32, power: f64, comes_from_effect: bool) -> f32 {
    damage.sqrt() * if comes_from_effect { power as f32 * 0.25 } else { 1.0 }
}

/// `Vec3.normalize` (`Vec3`): the zero vector below length 1e-4.
fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len < 1.0E-4 {
        [0.0; 3]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `Vec2.rotate` (`Vec2`) with the float `Mth.cos`/`Mth.sin` table values.
fn rotate2(v: (f32, f32), angle: f32) -> (f32, f32) {
    let cos = mc_worldgen::mth::cos(angle as f64);
    let sin = mc_worldgen::mth::sin(angle as f64);
    (v.0 * cos - v.1 * sin, v.0 * sin + v.1 * cos)
}

/// `SulfurCube.applyHorizontalHitAngleScale` (`SulfurCube`): rotate the push
/// by the attacker's aim offset from the cube, scaled.
fn horizontal_hit_angle_scale(
    scale: f32,
    original: (f32, f32),
    attacker_eye: [f64; 3],
    aim: [f64; 3],
    target_center: [f64; 3],
) -> (f32, f32) {
    let to_target = normalize3(sub3(target_center, attacker_eye));
    let angle_diff = (aim[0] * to_target[2] - aim[2] * to_target[0])
        .atan2(aim[0] * to_target[0] + aim[2] * to_target[2]) as f32;
    rotate2(original, angle_diff * scale)
}

/// `SulfurCube.applyVerticalHitAnglePowerTransfer` (`SulfurCube`): aiming above
/// or below the cube moves power from horizontal to vertical.
fn vertical_hit_angle_power_transfer(
    scale: f32,
    horizontal: f32,
    vertical: f32,
    attacker_eye: [f64; 3],
    aim: [f64; 3],
    target_center: [f64; 3],
    target_height: f32,
) -> (f32, f32) {
    let half = 0.5 * target_height;
    let top = [target_center[0], target_center[1] + half as f64, target_center[2]];
    let bottom = [target_center[0], target_center[1] - half as f64, target_center[2]];
    let to_top = normalize3(sub3(top, attacker_eye));
    let to_bottom = normalize3(sub3(bottom, attacker_eye));
    let factor = mc_worldgen::mth::clamped_map(aim[1], to_top[1], to_bottom[1], -1.0, 1.0) as f32;
    let mut ratio = (factor * scale).abs();
    if factor < 0.0 {
        ratio = -ratio;
    }
    (horizontal * (1.0 - ratio), vertical * (1.0 + ratio))
}

/// `SulfurCube.applyVerticalPositionAnglePowerRotation` (`SulfurCube`): a target
/// above the attacker rotates the push, then the larger component is capped at its original
/// power.
fn vertical_position_angle_power_rotation(
    scale: f32,
    horizontal: f32,
    vertical: f32,
    original_horizontal: f32,
    original_vertical: f32,
    attacker_feet: [f64; 3],
    target_feet: [f64; 3],
) -> (f32, f32) {
    let d = sub3(target_feet, attacker_feet);
    let horizontal_distance = (d[0] * d[0] + d[2] * d[2]).sqrt();
    let angle = (-d[1]).atan2(horizontal_distance) as f32;
    let mut rotated = rotate2((horizontal, vertical), -angle * scale);
    let h_ratio = if original_horizontal > 0.0 { rotated.0.abs() / original_horizontal } else { 0.0 };
    let v_ratio = if original_vertical > 0.0 { rotated.1.abs() / original_vertical } else { 0.0 };
    let max_ratio = h_ratio.max(v_ratio);
    if max_ratio > 1.0 {
        let inv = 1.0 / max_ratio;
        rotated = (rotated.0 * inv, rotated.1 * inv);
    }
    rotated
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `minecraft:sulfur_cube_archetype` synced registry parses 1:1
    /// (`SulfurCubeArchetype.DIRECT_CODEC`): 12 entries, the `hot` contact
    /// damage is `sulfur_cube_hot` at a constant 1.0, and the item tags
    /// resolve (`#sulfur_cube_swallowable` / `#sulfur_cube_food`).
    #[test]
    fn archetype_registry_parses() {
        let all = archetypes();
        assert_eq!(all.len(), 13, "13 generated archetype entries in 26.4");
        let hot = all.iter().find(|a| a.name == "minecraft:hot").expect("hot");
        let cd = hot.contact_damage.as_ref().expect("hot contact damage");
        assert_eq!(cd.damage_type, "minecraft:sulfur_cube_hot");
        assert!(matches!(cd.amount, FloatProvider::Constant(v) if v == 1.0), "hot amount 1.0");
        assert!(!cd.attribute_to_source, "hot damage is not attributed to the cube");
        assert!(hot.buoyant, "hot is buoyant");
        let magma = Item::from_name("minecraft:magma_block").expect("magma block");
        assert!(is_swallowable(magma), "magma_block is swallowable");
        assert!(
            matching_archetypes(magma).iter().any(|a| a.name == "minecraft:hot"),
            "magma_block maps to the hot archetype"
        );
        let slime_ball = Item::from_name("minecraft:slime_ball").expect("slime ball");
        assert!(is_food(slime_ball), "slime_ball is sulfur cube food");
        // The two tags are disjoint in the generated data: food is not
        // swallowable (`SulfurCube.isFood` vs `isSwallowableItem`).
        assert!(!is_swallowable(slime_ball), "slime_ball is food-only");
        let explosive = all.iter().find(|a| a.name == "minecraft:explosive").expect("explosive");
        let ex = explosive.explosion.as_ref().expect("explosive has explosion data");
        assert_eq!((ex.power, ex.fuse, ex.causes_fire), (3, 120, false), "explosive defaults");
        // Every archetype carries its sound settings + knockback modifiers.
        for a in all {
            assert!(a.sound_settings.hit_sound.contains("sulfur_cube"), "{} hit sound", a.name);
        }
    }

    /// `applyHorizontalHitAngleScale` (`SulfurCube`): an attacker aimed
    /// straight at the cube leaves the push direction unchanged.
    #[test]
    fn horizontal_hit_angle_is_identity_when_aimed_at_the_cube() {
        let (x, z) = horizontal_hit_angle_scale(
            1.6,
            (0.0, 1.0),
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 5.0],
        );
        assert!(x.abs() < 1e-6 && (z - 1.0).abs() < 1e-6, "({x}, {z})");
    }

    /// `applyVerticalHitAnglePowerTransfer` (`SulfurCube`): aim at mid-height
    /// leaves both powers unchanged (factor 0).
    #[test]
    fn vertical_transfer_is_neutral_at_mid_height() {
        let (h, v) = vertical_hit_angle_power_transfer(
            0.5,
            0.3,
            0.4,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, 5.0],
            2.0,
        );
        assert!((h - 0.3).abs() < 1e-6 && (v - 0.4).abs() < 1e-6, "({h}, {v})");
    }

    /// Aim above the cube's top clamps the factor to -1, so the ratio is -0.5: horizontal
    /// grows by 1.5x and vertical halves (`SulfurCube`).
    #[test]
    fn vertical_transfer_clamps_when_aimed_above_the_top() {
        let (h, v) = vertical_hit_angle_power_transfer(
            0.5,
            2.0,
            4.0,
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 5.0],
            2.0,
        );
        assert!((h - 3.0).abs() < 1e-5 && (v - 2.0).abs() < 1e-5, "({h}, {v})");
    }

    /// `applyVerticalPositionAnglePowerRotation` (`SulfurCube`): a level target
    /// gives a zero angle, so the powers are unchanged.
    #[test]
    fn position_rotation_keeps_powers_on_a_level_target() {
        let (h, v) = vertical_position_angle_power_rotation(
            0.8,
            0.3,
            0.4,
            0.3,
            0.4,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 5.0],
        );
        assert!((h - 0.3).abs() < 1e-6 && (v - 0.4).abs() < 1e-6, "({h}, {v})");
    }

    /// A target above the attacker rotates the push upward; the larger component is then
    /// rescaled to its original power.
    #[test]
    fn position_rotation_caps_the_rotated_power_at_the_original() {
        let (h, v) = vertical_position_angle_power_rotation(
            0.8,
            1.0,
            1.0,
            1.0,
            1.0,
            [0.0, 0.0, 0.0],
            [0.0, 5.0, 5.0],
        );
        // Rotated by 0.8 * pi/4 ~ 0.6283: (cos - sin, sin + cos) ~ (0.2212, 1.3968),
        // so the vertical component is rescaled to 1.0 and the horizontal to ~0.1584.
        assert!((v - 1.0).abs() < 1e-3 && (h - 0.1584).abs() < 1e-3, "({h}, {v})");
    }

    /// `Mth.sqrt(damage)`, and a quarter of the power when the push comes from an effect
    /// (`SulfurCube`).
    #[test]
    fn power_multiplier_takes_root_damage_and_the_effect_quarter() {
        assert_eq!(power_multiplier(4.0, 0.4, false), 2.0);
        let effect = power_multiplier(4.0, 0.4, true);
        assert!((effect - 0.2).abs() < 1e-6, "{effect}");
    }

    /// `Vec3.normalize` returns the zero vector below length 1e-4.
    #[test]
    fn normalize_zeroes_a_tiny_vector() {
        assert_eq!(normalize3([0.0, 0.0, 1e-5]), [0.0; 3]);
        let n = normalize3([3.0, 0.0, 4.0]);
        assert!((n[0] - 0.6).abs() < 1e-12 && (n[2] - 0.8).abs() < 1e-12);
    }

    /// `SulfurCube.playerPush` (`SulfurCube`), cube on the ground:
    /// the pusher 1.0 block away gives dir (-1, 0), speed 0.1 * 2 * 0.3 = 0.06,
    /// lift 0.3 * 0.06.
    #[test]
    fn grounded_push_scales_known_speed_by_0_6_and_lifts() {
        let v = player_push_velocity(
            Vec3::new(0.0, 0.0, 0.0),
            1.0,
            true,
            0.0,
            Vec3::new(1.0, 0.0, 0.0),
            1.8,
            false,
            Vec3::new(0.1, 0.0, 0.0),
        )
        .unwrap();
        assert!((v.x + 0.06).abs() < 1e-6);
        assert!((v.y - 0.018).abs() < 1e-6);
        assert!(v.z.abs() < 1e-9);
    }

    /// Beyond the `1.2999999523162842` bump range (`SulfurCube`): no push.
    #[test]
    fn push_is_gated_by_horizontal_distance() {
        let far = player_push_velocity(
            Vec3::new(0.0, 0.0, 0.0),
            1.0,
            true,
            0.0,
            Vec3::new(1.5, 0.0, 0.0),
            1.8,
            false,
            Vec3::new(0.1, 0.0, 0.0),
        );
        assert!(far.is_none());
    }

    /// Feet above the cube's top fail the vertical overlap (`SulfurCube`).
    #[test]
    fn push_is_gated_by_vertical_overlap() {
        let above = player_push_velocity(
            Vec3::new(0.0, 0.0, 0.0),
            1.0,
            true,
            0.0,
            Vec3::new(1.0, 1.5, 0.0),
            1.8,
            false,
            Vec3::new(0.1, 0.0, 0.0),
        );
        assert!(above.is_none());
    }

    /// A crawling pusher (0.6 tall) whose top is below the cube's centre still bumps it: the gate compares the feet
    /// (`SulfurCube`), and the cube's centre is at 1.0 for a 2-tall cube. Passing the centre rejected it.
    #[test]
    fn a_low_pusher_at_the_cube_bottom_bumps_it() {
        let v = player_push_velocity(
            Vec3::new(0.0, 0.0, 0.0),
            2.0,
            true,
            0.0,
            Vec3::new(1.0, 0.0, 0.0),
            0.6,
            false,
            Vec3::new(0.5, 0.0, 0.0),
        );
        assert!(v.is_some(), "the feet-based gate lets the crawling pusher bump the cube");
    }

    /// Speed is clamped to `MAX_PLAYER_PUSH_SPEED` (`SulfurCube`);
    /// a passenger pusher uses the 0.16 scale.
    #[test]
    fn push_speed_is_clamped_and_passenger_scale_is_0_16() {
        let fast = player_push_velocity(
            Vec3::new(0.0, 0.0, 0.0),
            1.0,
            false,
            0.0,
            Vec3::new(1.0, 0.0, 0.0),
            1.8,
            false,
            Vec3::new(10.0, 0.0, 0.0),
        )
        .unwrap();
        assert!((fast.x + 0.5).abs() < 1e-9);
        assert_eq!(fast.y, 0.0);
        let ride = player_push_velocity(
            Vec3::new(0.0, 0.0, 0.0),
            1.0,
            false,
            0.0,
            Vec3::new(1.0, 0.0, 0.0),
            1.8,
            true,
            Vec3::new(0.5, 0.0, 0.0),
        )
        .unwrap();
        // `0.16F` is an f32 constant (`SulfurCube`), so compare at f32 precision.
        assert!((ride.x + 0.16).abs() < 1e-6);
    }

    #[test]
    fn override_delta_scales_horizontal_by_0_4_and_lifts_by_1_2() {
        // `horizontalPower *= 0.4F` (`SulfurCube`) and `dm.y + v * 1.2`.
        let [dx, dy, dz] = override_velocity_delta(1.0, 0.0, 1.0, 0.5, 1.0, 1.0);
        assert!((dx + 0.4).abs() < 1e-6, "x {dx}");
        assert!((dy - 0.6).abs() < 1e-6, "y {dy}");
        assert!(dz.abs() < 1e-12, "z {dz}");
    }

    #[test]
    fn override_delta_follows_the_normalised_bend_direction() {
        // `Vec3(xd, 0, zd).normalize().scale(h)` (`SulfurCube`): (3, 4) -> (0.6, 0.8).
        // h = 10 * 0.4 = 4.0, so the push is (0.6 * 4, 0.8 * 4) = (2.4, 3.2), negated.
        let [dx, dy, dz] = override_velocity_delta(3.0, 4.0, 10.0, 0.0, 1.0, 1.0);
        assert!((dx + 2.4).abs() < 1e-6, "x {dx}");
        assert!(dy.abs() < 1e-12, "y {dy}");
        assert!((dz + 3.2).abs() < 1e-6, "z {dz}");
    }

    #[test]
    fn override_delta_clamps_both_powers_to_128() {
        // `SulfurCube`: h * 0.4 = 400 clamps to 128; v = 1000 clamps to 128.
        let [dx, dy, _] = override_velocity_delta(1.0, 0.0, 1000.0, 1000.0, 1.0, 1.0);
        assert!((dx + 128.0).abs() < 1e-9, "x {dx}");
        assert!((dy - 128.0 * 1.2).abs() < 1e-9, "y {dy}");
    }

    #[test]
    fn override_delta_applies_multiplier_and_resistance_to_both_powers() {
        // h = 2 * 2 * 0.5 * 0.4 = 0.8; v = 1 * 2 * 0.5 = 1.0, lifted by 1.2.
        let [dx, dy, _] = override_velocity_delta(1.0, 0.0, 2.0, 1.0, 2.0, 0.5);
        assert!((dx + 0.8).abs() < 1e-6, "x {dx}");
        assert!((dy - 1.2).abs() < 1e-6, "y {dy}");
    }

    #[test]
    fn override_delta_without_a_bend_direction_only_lifts() {
        // A zero bend vector normalises to zero, so there is no sideways push.
        let [dx, dy, dz] = override_velocity_delta(0.0, 0.0, 5.0, 0.5, 1.0, 1.0);
        assert_eq!(dx, 0.0);
        assert_eq!(dz, 0.0);
        assert!((dy - 0.6).abs() < 1e-9, "y {dy}");
    }
}
