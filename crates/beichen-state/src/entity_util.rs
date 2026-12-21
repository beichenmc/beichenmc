//! Pure stateless entity, fluid, item-component, world-query, and local-coord
//! leaf helpers shared across `beichen-combat`, `beichen-gameplay-world`,
//! `beichen-mobs`, `beichen-commands`, and `beichen-server`.
//!
//! Zero dependency on `beichen-server`, `mc-ai`, or `beichen-plugin-host`.

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity, PhysicsWorld};
use beichen_player::{Player, shared_flags};
use beichen_world::World;
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::BlockGetter;
use mc_protocol::Encode;
use mc_protocol::item::{DataComponent, ItemStack};

use crate::level::Level;
use crate::misc_state::SoundSource;

/// Vanilla player standing eye height (`Player.DEFAULT_EYE_HEIGHT`).
pub const EYE_HEIGHT: f64 = 1.62;

/// `BundleItem.MAX_USE_DURATION` (`BundleItem`).
pub const BUNDLE_USE_DURATION: i32 = 200;

/// `BrushItem.USE_DURATION` (`BrushItem`).
pub const BRUSH_USE_DURATION: i32 = 200;

/// `BASE_TICKS_REQUIRED_TO_FREEZE` (`Entity`).
pub const BASE_TICKS_REQUIRED_TO_FREEZE: i32 = 140;

/// Floor a `Vec3` into its containing `BlockPos` (`BlockPos.containing`).
#[inline]
pub fn block_pos_of(v: Vec3) -> BlockPos {
    BlockPos::new(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32)
}

/// `BlockPos` → center `Vec3` (`BlockPos.getCenter`).
#[inline]
pub fn block_center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}

/// Flat inventory slot for `hand` (0 = main/selected, 1 = offhand).
#[inline]
pub fn hand_slot(p: &Player, hand: u8) -> usize {
    if hand == 1 {
        45
    } else {
        36 + p.inventory.selected as usize
    }
}

/// Whether `name` is the brush item (`BrushItem`).
#[inline]
pub fn is_brush(name: &str) -> bool {
    name == "minecraft:brush"
}

/// `LivingEntity.isFallFlying()` for a player.
#[inline]
pub fn player_is_fall_flying(p: &Player) -> bool {
    p.shared_flag_bits & shared_flags::FALL_FLYING != 0
}

/// Bounding box for a non-player entity kind centered on `pos`.
#[inline]
pub fn entity_aabb_of(kind: EntityKind, pos: Vec3) -> Aabb {
    let (w, h) = kind.dims();
    Aabb::new(
        pos.x - w as f64 / 2.0,
        pos.y - h as f64 / 2.0,
        pos.z - w as f64 / 2.0,
        pos.x + w as f64 / 2.0,
        pos.y + h as f64 / 2.0,
        pos.z + w as f64 / 2.0,
    )
}

/// `FluidState.is(FluidTags.WATER)` fluid-type predicate (`mc-data` id 1 in 26.4).
#[inline]
pub fn is_water_fluid(fluid_type: u16) -> bool {
    fluid_type == 1
}

/// `FluidState.is(FluidTags.WATER)` for a block state (flowing, source, or waterlogged).
#[inline]
pub fn is_water_state(state: BlockState) -> bool {
    let p = state.physics();
    p.waterlogged || is_water_fluid(p.fluid_type)
}

/// Same lower two-block water query as `fluid_state`, returning `(in_water, water_height, feet_state)`.
pub fn sample_mob_fluids<G: BlockGetter>(world: &G, feet: Vec3, width: f32) -> (bool, f32, BlockState) {
    let hw = width as f64 * 0.5;
    let x0 = (feet.x - hw).floor() as i32;
    let x1 = (feet.x + hw - 1.0e-7).floor() as i32;
    let z0 = (feet.z - hw).floor() as i32;
    let z1 = (feet.z + hw - 1.0e-7).floor() as i32;
    let y0 = feet.y.floor() as i32;
    let center = BlockPos::new(feet.x.floor() as i32, y0, feet.z.floor() as i32);
    let feet_state = world.block_state(center);
    let mut in_water = false;
    let mut height = 0.0f64;
    for x in x0..=x1 {
        for z in z0..=z1 {
            let pos = BlockPos::new(x, y0, z);
            let lower = if pos == center { feet_state } else { world.block_state(pos) };
            let upper = world.block_state(BlockPos::new(x, y0 + 1, z));
            for (dy, st) in [lower, upper].into_iter().enumerate() {
                if !is_water_state(st) {
                    continue;
                }
                in_water = true;
                let phys = st.physics();
                let depth = if !phys.has_fluid {
                    0.0
                } else {
                    let above = if dy == 0 {
                        upper
                    } else {
                        world.block_state(BlockPos::new(x, y0 + 2, z))
                    }
                    .physics();
                    if above.has_fluid && mc_physics::same_fluid_family(above.fluid_type, phys.fluid_type) {
                        1.0
                    } else {
                        f64::from((phys.fluid_amount as f32 / 9.0).clamp(0.0, 1.0))
                    }
                };
                height = height.max(y0 as f64 + dy as f64 + depth);
            }
        }
    }
    (in_water, (height - feet.y).max(0.0) as f32, feet_state)
}

/// Lower two-block water probe `(in_water, water_height)` for a `World`.
#[inline]
pub fn fluid_state(world: &World, feet: Vec3, width: f32) -> (bool, f32) {
    let (in_water, height, _) = sample_mob_fluids(&PhysicsWorld { world }, feet, width);
    (in_water, height)
}

/// `Level.canSeeSky(pos)` — heightmap check (`MOTION_BLOCKING <= pos.y`).
pub fn can_see_sky_of(world: &World, pos: BlockPos) -> bool {
    match world.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4)) {
        Some(lc) => {
            let hm = mc_world::heightmap::HeightmapKind::MotionBlocking as usize;
            lc.chunk.heightmaps[hm].first_available((pos.x & 15) as usize, (pos.z & 15) as usize) <= pos.y
        }
        None => false,
    }
}

/// `Level.getLightEngine().getLayerListener(layer).getLightValue(pos)`.
pub fn light_at_of(world: &World, pos: BlockPos, sky: bool) -> i32 {
    if sky {
        beichen_world::blocks::misc::sky_light_of(world, pos)
    } else {
        beichen_world::blocks::misc::block_light_of(world, pos)
    }
}

/// `Entity.isInWaterOrRain` for a player.
#[inline]
pub fn player_in_water_or_rain_in(world: &World, weather_rain: bool, pos: Vec3) -> bool {
    let (in_water, _) = fluid_state(world, pos, 0.6);
    in_water || (weather_rain && can_see_sky_of(world, block_pos_of(pos)))
}

/// `LivingEntity.onClimbable` (`LivingEntity`) minus `lastClimbablePos`.
pub fn living_on_climbable(
    world: &World,
    feet: BlockPos,
    spectator: bool,
    fall_flying: bool,
) -> bool {
    use beichen_world::blocks::prop;
    if spectator {
        return false;
    }
    let state = world.block_state(feet);
    if fall_flying && state.block().is_in_tag("minecraft:can_glide_through") {
        return false;
    }
    if state.block().is_in_tag("minecraft:climbable") {
        return true;
    }
    if state.block().name().ends_with("trapdoor") && prop(state, "open") == Some("true") {
        let below = world.block_state(BlockPos::new(feet.x, feet.y - 1, feet.z));
        return below.block().name() == "minecraft:ladder"
            && prop(below, "facing") == prop(state, "facing");
    }
    false
}

/// `Entity.canFreeze` (`Entity`).
pub fn entity_can_freeze(type_name: &str) -> bool {
    let id = mc_data::registry::protocol_id("minecraft:entity_type", type_name).unwrap_or(0) as u16;
    !mc_data::tags::contains("minecraft:entity_type", "immune_to_freezing", id)
}

/// Whether any worn armor or body-armor slot holds a `minecraft:freeze_immune_wearables` item
/// (e.g. leather armor or leather horse armor in `SLOT_BODY`).
pub fn has_freeze_immune_wearable(equipment: &[ItemStack; 8]) -> bool {
    use beichen_player::entity::living::{SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS};
    for idx in [SLOT_FEET, SLOT_LEGS, SLOT_CHEST, SLOT_HEAD, SLOT_BODY] {
        let stack = &equipment[idx];
        if !stack.is_empty()
            && mc_data::tags::item_contains("minecraft:freeze_immune_wearables", stack.item.0)
        {
            return true;
        }
    }
    false
}

/// On the expiry tick Vanilla still adds one, then thaws by two. Mob
/// environment ticks precede duration decrement, unlike player ticks.
#[inline]
pub fn mob_freezing_step(
    ticks: i32,
    powder: bool,
    can_freeze: bool,
    age: i32,
    effect: Option<&mc_rules::effects::MobEffectInstance>,
) -> (i32, bool) {
    if let Some(inst) = effect.filter(|inst| can_freeze && inst.duration != 0) {
        let persists = inst.duration != 1
            || inst.hidden.iter().any(|next| next.is_infinite() || next.duration > 1);
        freezing_step((ticks + 1).min(BASE_TICKS_REQUIRED_TO_FREEZE), powder || persists, true, age)
    } else {
        freezing_step(ticks, powder, can_freeze, age)
    }
}

/// `LivingEntity.aiStep` freezing math (`LivingEntity`).
pub fn freezing_step(
    ticks_frozen: i32,
    in_powder_snow: bool,
    can_freeze: bool,
    tick_count: i32,
) -> (i32, bool) {
    let mut ticks = ticks_frozen;
    if !in_powder_snow || !can_freeze {
        ticks = (ticks - 2).max(0);
    }
    let hurt = tick_count % 40 == 0 && ticks >= BASE_TICKS_REQUIRED_TO_FREEZE && can_freeze;
    (ticks, hurt)
}

/// `Entity.handleOnAboveBubbleColumn` y-motion rewrite (`Entity`).
#[inline]
pub fn above_bubble_column_y(y: f64, drag_down: bool) -> f64 {
    if drag_down {
        (y - 0.03).max(-0.9)
    } else {
        (y + 0.1).min(1.8)
    }
}

/// `Entity.handleOnInsideBubbleColumn` y-motion rewrite (`Entity`).
#[inline]
pub fn inside_bubble_column_y(y: f64, drag_down: bool) -> f64 {
    if drag_down {
        (y - 0.03).max(-0.3)
    } else {
        (y + 0.06).min(0.7)
    }
}

/// Pure `Entity.getSoundSource()` on a store entity without borrowing `Server`.
pub fn entity_sound_source_of(e: &NonPlayerEntity) -> SoundSource {
    match &e.data {
        EntData::Item { .. } | EntData::Orb { .. } => SoundSource::Ambient,
        EntData::Lightning { .. } => SoundSource::Weather,
        EntData::Dragon(_) => SoundSource::Hostile,
        EntData::Mob(mob) => {
            if matches!(mob.variant, MobVariant::Rabbit { variant: 99, .. }) {
                SoundSource::Hostile
            } else {
                SoundSource::of_entity_type(mob.type_name())
            }
        }
        _ => SoundSource::Neutral,
    }
}

/// `SulfurCube.isPrimed()` predicate on `MobData`.
#[inline]
pub fn is_primed_sulfur_cube(mob: &MobData) -> bool {
    match &mob.variant {
        MobVariant::SulfurCube { fuse, .. } => *fuse >= 0,
        _ => false,
    }
}

/// `LivingEntity.knockback` payload passed between combat and mob knockback handlers.
#[derive(Clone, Copy, Debug)]
pub struct KnockbackHit {
    /// `power` before the victim's knockback resistance.
    pub power: f64,
    /// `(xd, zd)`: the attacker-to-victim direction (`None` when there is none).
    pub dir: Option<(f64, f64)>,
    /// `source.getEntity()`: the attacker, `None` for environmental hits.
    pub attacker: Option<i32>,
    /// `damage`: the amount that reached the knockback step.
    pub damage: f32,
    /// `comesFromEffect`: `true` only for extra-knockback enchant/effect pushes.
    pub comes_from_effect: bool,
}

/// `BlockUtil.clampedPackDifferenceInPosition` (`util/BlockUtil`).
pub fn clamped_pack_difference_in_position(from: BlockPos, to: BlockPos, radius: i32) -> i32 {
    let r = radius.clamp(0, 127);
    let dx = (to.x - from.x).clamp(-127, 127);
    let dy = (to.y - from.y).clamp(-127, 127);
    let dz = (to.z - from.z).clamp(-127, 127);
    ((dx + r) & 0xFF) << 16 | ((dy + r) & 0xFF) << 8 | ((dz + r) & 0xFF)
}

/// `LivingEntity.randomTeleport` landing search (`LivingEntity`).
#[allow(clippy::too_many_arguments)]
pub fn random_teleport_landing_in(
    level: &Level,
    xx: f64,
    yy: f64,
    zz: f64,
    width: f64,
    height: f64,
    avoidance_tag: Option<&str>,
) -> Option<Vec3> {
    let (cx, cz) = level.border.clamp_xz_to_bounds(xx, zz);
    let clamped = Vec3::new(cx, yy, cz);
    let world = &level.world;
    let mut y = clamped.y;
    let mut pos = BlockPos::new(clamped.x.floor() as i32, y.floor() as i32, clamped.z.floor() as i32);
    if world.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4)).is_none() {
        return None;
    }
    let mut landed: Option<BlockPos> = None;
    while pos.y > world.range.min_y {
        pos = BlockPos::new(pos.x, pos.y - 1, pos.z);
        if world.block_state(pos).is_in_tag("minecraft:entities_can_teleport_to") {
            landed = Some(pos);
            break;
        }
        y -= 1.0;
    }
    let landing = landed?;
    if avoidance_tag.is_some_and(|tag| world.block_state(landing).is_in_tag(tag)) {
        return None;
    }
    let half = Vec3::new(width / 2.0, 0.0, width / 2.0);
    let aabb = Aabb::new(
        clamped.x - half.x,
        y,
        clamped.z - half.z,
        clamped.x + half.x,
        y + height,
        clamped.z + half.z,
    );
    let getter = PhysicsWorld { world };
    let blocked = mc_physics::collides_with_anything_new(aabb, aabb, &getter, &[], None);
    let liquid = mc_physics::is_in_water(aabb, &getter) || mc_physics::is_in_lava(aabb, &getter);
    if blocked || liquid {
        return None;
    }
    if let Some(tag) = avoidance_tag {
        for bx in (aabb.min_x.floor() as i32)..=(aabb.max_x.floor() as i32) {
            for by in (aabb.min_y.floor() as i32)..=(aabb.max_y.floor() as i32) {
                for bz in (aabb.min_z.floor() as i32)..=(aabb.max_z.floor() as i32) {
                    if world.block_state(BlockPos::new(bx, by, bz)).is_in_tag(tag) {
                        return None;
                    }
                }
            }
        }
    }
    Some(Vec3::new(clamped.x, y, clamped.z))
}

/// `ClientboundCooldownPacket(group, ticks)` body.
pub fn cooldown_packet(group: &str, ticks: i32) -> Bytes {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(16);
    wp::Cooldown {
        group: group.parse().unwrap_or_else(|_| "minecraft:bow".parse().unwrap()),
        duration_ticks: ticks,
    }
    .encode(&mut body);
    Bytes::from(body)
}

/// Cooldown group key for an `ItemStack` (`UseCooldown.getCooldownGroup`).
pub fn cooldown_group_for_stack(_p: &Player, stack: &ItemStack) -> String {
    stack
        .patch
        .get(mc_data::components::USE_COOLDOWN)
        .and_then(|c| match c {
            DataComponent::UseCooldown { cooldown_group, .. } => {
                cooldown_group.as_ref().map(|g| g.to_string())
            }
            _ => None,
        })
        .or_else(|| {
            beichen_menu::defaults::for_item(stack.item)
                .patch
                .get("minecraft:use_cooldown")
                .and_then(|t| t.as_compound())
                .and_then(|c| c.get("cooldown_group"))
                .and_then(|t| t.as_str().map(|s| s.to_string()))
        })
        .unwrap_or_else(|| stack.item.name().to_string())
}

/// `InstrumentItem` lookup from component patch or item defaults.
pub fn instrument_of(stack: &ItemStack) -> Option<&'static mc_rules::consumables::Instrument> {
    if let Some(DataComponent::Instrument(id)) = stack.patch.get(mc_data::components::INSTRUMENT) {
        return mc_rules::consumables::instrument_by_id(*id);
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:instrument")
        .and_then(|t| t.as_str())
        .and_then(mc_rules::consumables::instrument_by_name)
}

/// Effective consumable view of a stack (item defaults + component patch overrides).
pub fn consumables_parse(stack: &ItemStack) -> mc_rules::consumables::ConsumableItem {
    let mut ci = mc_rules::consumables::item_components(stack.item).clone();
    if let Some(DataComponent::Food { nutrition, saturation, can_always_eat }) =
        stack.patch.get(mc_data::components::FOOD)
    {
        ci.food = Some(mc_rules::consumables::FoodComponent {
            nutrition: *nutrition,
            saturation: *saturation,
            can_always_eat: *can_always_eat,
        });
    }
    if let Some(DataComponent::Consumable(c)) = stack.patch.get(mc_data::components::CONSUMABLE) {
        ci.consumable = Some(wire_consumable(c));
    }
    if let Some(DataComponent::PotionContents(pc)) = stack.patch.get(mc_data::components::POTION_CONTENTS) {
        ci.potion_contents = Some(wire_potion_contents(pc));
    }
    if let Some(DataComponent::Float(v)) = stack.patch.get(mc_data::components::POTION_DURATION_SCALE) {
        ci.potion_duration_scale = *v;
    }
    if let Some(DataComponent::UseCooldown { seconds, cooldown_group }) =
        stack.patch.get(mc_data::components::USE_COOLDOWN)
    {
        ci.use_cooldown_seconds = Some(*seconds);
        let _ = cooldown_group;
    }
    if let Some(DataComponent::UseRemainder(t)) = stack.patch.get(mc_data::components::USE_REMAINDER) {
        if (t.item as usize) < mc_data::item::Item::count() && t.item > 0 {
            let it = mc_data::item::Item(t.item as u16);
            ci.use_remainder = Some(it.name().to_string());
        }
    }
    if let Some(DataComponent::Int(v)) = stack.patch.get(mc_data::components::OMINOUS_BOTTLE_AMPLIFIER) {
        ci.ominous_bottle_amplifier = Some(*v);
    }
    if let Some(DataComponent::SuspiciousStewEffects(effects)) =
        stack.patch.get(mc_data::components::SUSPICIOUS_STEW_EFFECTS)
    {
        ci.suspicious_stew_effects = wire_suspicious_stew_effects(effects);
    }
    ci
}

/// Wire `DataComponent::SuspiciousStewEffects` entries
/// `(mob_effect_protocol_id, duration_ticks)` into amplifier-0
/// [`mc_rules::effects::MobEffectInstance`]s matching `SuspiciousStewEffects`.
///
/// Duration is passed through verbatim to match vanilla's `Codec.INT` entry
/// schema (and `mc_rules::consumables::parse_stew_effects`): `-1` is the
/// intentional `INFINITE_DURATION` sentinel, while `0` or values `< -1` fail
/// `has_remaining_duration()` and expire immediately on the first tick.
pub fn wire_suspicious_stew_effects(
    entries: &[(i32, i32)],
) -> Vec<mc_rules::effects::MobEffectInstance> {
    let mut out = Vec::with_capacity(entries.len());
    for &(effect_id, duration) in entries {
        let Ok(id) = u16::try_from(effect_id) else { continue };
        let Some(eff) = mc_rules::effects::MobEffect::from_id(id) else { continue };
        out.push(mc_rules::effects::MobEffectInstance::with_details(
            eff, duration, 0, false, true, true,
        ));
    }
    out
}

fn wire_consumable(c: &mc_protocol::item::Consumable) -> mc_rules::consumables::Consumable {
    mc_rules::consumables::Consumable {
        consume_seconds: c.consume_seconds,
        animation: use_animation_from_id(c.animation),
        sound: sound_name(&c.sound),
        has_consume_particles: c.has_consume_particles,
        on_consume_effects: c.effects.iter().filter_map(wire_consume_effect).collect(),
    }
}

/// Wire `protocol::item::ConsumeEffect` → rules `ConsumeEffect`.
pub fn wire_consume_effect(
    e: &mc_protocol::item::ConsumeEffect,
) -> Option<mc_rules::consumables::ConsumeEffect> {
    use mc_protocol::item::ConsumeEffect as W;
    use mc_rules::consumables::ConsumeEffect as R;
    Some(match e {
        W::ApplyEffects { effects, probability } => R::ApplyEffects {
            effects: effects.iter().filter_map(wire_effect_instance).collect(),
            probability: *probability,
        },
        W::RemoveEffects(set) => R::RemoveEffects {
            effects: holder_set_names(set),
        },
        W::ClearAll => R::ClearAllEffects,
        W::TeleportRandomly {
            diameter,
            directional_particles,
        } => R::TeleportRandomly {
            diameter: *diameter,
            directional_particles: *directional_particles,
        },
        W::PlaySound(s) => R::PlaySound { sound: sound_name(s) },
    })
}

fn wire_effect_instance(
    w: &mc_protocol::item::MobEffectInstance,
) -> Option<mc_rules::effects::MobEffectInstance> {
    let id = w.effect as u16;
    let eff = mc_rules::effects::MobEffect::from_id(id)?;
    Some(mc_rules::effects::MobEffectInstance::with_details(
        eff,
        w.duration,
        w.amplifier,
        w.ambient,
        w.show_particles,
        w.show_icon,
    ))
}

/// Wire `PotionContents` → rules `PotionContents`.
pub fn wire_potion_contents(
    pc: &mc_protocol::item::PotionContents,
) -> mc_rules::consumables::PotionContents {
    mc_rules::consumables::PotionContents {
        potion: pc.potion.and_then(|id| {
            mc_data::registry::entry_name("minecraft:potion", id).map(|s| s.to_string())
        }),
        custom_color: pc.custom_color,
        custom_effects: pc.custom_effects.iter().filter_map(wire_effect_instance).collect(),
        custom_name: pc.custom_name.clone(),
    }
}

fn holder_set_names(set: &mc_protocol::item::HolderSet) -> Vec<String> {
    match set {
        mc_protocol::item::HolderSet::Direct(ids) => ids
            .iter()
            .filter_map(|id| mc_data::registry::entry_name("minecraft:mob_effect", *id))
            .map(|s| s.to_string())
            .collect(),
        mc_protocol::item::HolderSet::NamedTag(tag) => {
            let name = tag.to_string();
            mc_data::tags::sorted("minecraft:mob_effect", &name)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| mc_data::registry::entry_name("minecraft:mob_effect", *id as i32))
                        .map(|s| s.to_string())
                        .collect()
                })
                .unwrap_or_default()
        }
    }
}

fn use_animation_from_id(id: i32) -> mc_rules::consumables::UseAnimation {
    use mc_rules::consumables::UseAnimation as A;
    match id {
        0 => A::None,
        2 => A::Drink,
        3 => A::Block,
        4 => A::Bow,
        5 => A::Trident,
        6 => A::Crossbow,
        7 => A::Spyglass,
        8 => A::TootHorn,
        9 => A::Brush,
        10 => A::Bundle,
        11 => A::Spear,
        _ => A::Eat,
    }
}

fn sound_name(s: &mc_protocol::item::SoundEvent) -> String {
    match s {
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1)
                .unwrap_or("minecraft:entity.generic.eat")
                .to_string()
        }
        mc_protocol::item::SoundEvent::Direct { name, .. } => name.to_string(),
    }
}

/// `LocalCoordinates` triple: `(left, up, forwards)` against the source rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalCoord {
    pub left: f64,
    pub up: f64,
    pub forwards: f64,
}

/// `LocalCoordinates.apply` (`LocalCoordinates`): rotate a local `(left, up, forwards)`
/// offset into world space using the source `(xRot, yRot)` through `Mth` sine tables.
pub fn apply_local_rotation(x_rot: f32, y_rot: f32, l: LocalCoord) -> (f64, f64, f64) {
    let deg = 0.017_453_292_f32;
    let y_cos = mc_rules::mth::cos(f64::from((y_rot + 90.0) * deg));
    let y_sin = mc_rules::mth::sin(f64::from((y_rot + 90.0) * deg));
    let x_cos = mc_rules::mth::cos(f64::from(-x_rot * deg));
    let x_sin = mc_rules::mth::sin(f64::from(-x_rot * deg));
    let x_cos_up = mc_rules::mth::cos(f64::from((-x_rot + 90.0) * deg));
    let x_sin_up = mc_rules::mth::sin(f64::from((-x_rot + 90.0) * deg));
    let (fx, fy, fz) = (
        y_cos as f64 * x_cos as f64,
        x_sin as f64,
        y_sin as f64 * x_cos as f64,
    );
    let (ux, uy, uz) = (
        y_cos as f64 * x_cos_up as f64,
        x_sin_up as f64,
        y_sin as f64 * x_cos_up as f64,
    );
    let (lx, ly, lz) = (
        -(fy * uz - fz * uy),
        -(fz * ux - fx * uz),
        -(fx * uy - fy * ux),
    );
    let xa = fx * l.forwards + ux * l.up + lx * l.left;
    let ya = fy * l.forwards + uy * l.up + ly * l.left;
    let za = fz * l.forwards + uz * l.up + lz * l.left;
    (xa, ya, za)
}

/// `LocalCoordinates.getPosition(source)`.
pub fn local_position(x_rot: f32, y_rot: f32, src: (f64, f64, f64), l: LocalCoord) -> (f64, f64, f64) {
    let (dx, dy, dz) = apply_local_rotation(x_rot, y_rot, l);
    (src.0 + dx, src.1 + dy, src.2 + dz)
}

/// One scattered inventory drop drawn from a dying player (`Inventory.dropAll`).
#[derive(Debug, Clone, Copy)]
pub struct InventoryDrop {
    pub origin: Vec3,
    pub vel: Vec3,
}

/// Vanilla scattered drop velocity (`Player.drop(stack, true, false)`).
pub fn random_drop_velocity(rng: &mut mc_random::GameRng) -> Vec3 {
    let pow = rng.next_f32() * 0.5;
    let dir = rng.next_f32() * 6.2831855;
    let (sin, cos) = (mc_rules::mth::sin(f64::from(dir)), mc_rules::mth::cos(f64::from(dir)));
    Vec3::new(f64::from(-sin * pow), 0.200_000_002_980_232_24, f64::from(cos * pow))
}

/// Draws one scattered stack's spawn point from the player (see [`InventoryDrop`]).
pub fn inventory_drop(p: &mut Player) -> InventoryDrop {
    let eye_y = p.pos.y + beichen_player::pose_eye_height(p.pose);
    InventoryDrop {
        origin: Vec3::new(p.pos.x, eye_y - 0.3, p.pos.z),
        vel: random_drop_velocity(&mut p.random),
    }
}

// ---------------------------------------------------------------------------
// Interaction result, dyes, activation buckets, and pure mob/world leaf queries
// ---------------------------------------------------------------------------

/// `InteractionResult` (`InteractionResult` constants, `consumesAction`,
/// `Success.consumesAction`). The one shape for every `useOn`/`interact`/`useItemOn`
/// result. `Success` covers `SUCCESS`, `SUCCESS_SERVER` and `CONSUME`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InteractionResult {
    /// `SUCCESS`.
    Success,
    /// `SUCCESS_SERVER`.
    SuccessServer,
    /// `CONSUME`.
    Consume,
    /// `FAIL` — the click is refused; the action is not consumed.
    Fail,
    /// `PASS`.
    Pass,
    /// `TRY_WITH_EMPTY_HAND` — a block's `useItemOn` defers to its `useWithoutItem`.
    TryWithEmptyHand,
}

impl InteractionResult {
    /// `InteractionResult.consumesAction()`: only the `Success` family consumes.
    #[inline]
    pub fn consumes_action(self) -> bool {
        matches!(
            self,
            InteractionResult::Success | InteractionResult::SuccessServer | InteractionResult::Consume
        )
    }
}

const DYE_NAMES: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

/// `DyeColor.byId(id).getName()`.
#[inline]
pub fn dye_name(id: u8) -> &'static str {
    DYE_NAMES[(id & 15) as usize]
}

/// `minecraft:<color>_dye` → `DyeColor` ordinal `0..16`.
#[inline]
pub fn dye_index(item: &str) -> Option<u8> {
    let short = item.strip_prefix("minecraft:")?.strip_suffix("_dye")?;
    DYE_NAMES.iter().position(|n| *n == short).map(|i| i as u8)
}

/// `ActivationRange.ActivationType` bucket for EAR and tracking range lookup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActivationType {
    Water,
    FlyingMonster,
    Villager,
    Monster,
    Animal,
    Raider,
    Misc,
}

/// `ActivationRange.ActivationType.activationTypeFor(entityType)` by registry name.
pub fn activation_type_for_type(entity_type: &str) -> ActivationType {
    use ActivationType::*;
    match entity_type {
        "minecraft:cod"
        | "minecraft:dolphin"
        | "minecraft:glow_squid"
        | "minecraft:nautilus"
        | "minecraft:pufferfish"
        | "minecraft:salmon"
        | "minecraft:squid"
        | "minecraft:tadpole"
        | "minecraft:tropical_fish"
        | "minecraft:zombie_nautilus" => Water,
        "minecraft:villager" => Villager,
        "minecraft:ghast" | "minecraft:phantom" => FlyingMonster,
        "minecraft:evoker"
        | "minecraft:illusioner"
        | "minecraft:pillager"
        | "minecraft:ravager"
        | "minecraft:vindicator"
        | "minecraft:witch" => Raider,
        "minecraft:ender_dragon"
        | "minecraft:blaze"
        | "minecraft:bogged"
        | "minecraft:breeze"
        | "minecraft:cave_spider"
        | "minecraft:creaking"
        | "minecraft:creeper"
        | "minecraft:drowned"
        | "minecraft:elder_guardian"
        | "minecraft:enderman"
        | "minecraft:endermite"
        | "minecraft:giant"
        | "minecraft:guardian"
        | "minecraft:hoglin"
        | "minecraft:husk"
        | "minecraft:magma_cube"
        | "minecraft:parched"
        | "minecraft:piglin"
        | "minecraft:piglin_brute"
        | "minecraft:shulker"
        | "minecraft:silverfish"
        | "minecraft:skeleton"
        | "minecraft:slime"
        | "minecraft:spider"
        | "minecraft:stray"
        | "minecraft:vex"
        | "minecraft:warden"
        | "minecraft:wither"
        | "minecraft:wither_skeleton"
        | "minecraft:zoglin"
        | "minecraft:zombie"
        | "minecraft:frostbite"
        | "minecraft:zombie_villager"
        | "minecraft:zombified_piglin" => Monster,
        "minecraft:allay"
        | "minecraft:armadillo"
        | "minecraft:axolotl"
        | "minecraft:bat"
        | "minecraft:bee"
        | "minecraft:camel"
        | "minecraft:camel_husk"
        | "minecraft:cat"
        | "minecraft:chicken"
        | "minecraft:copper_golem"
        | "minecraft:cow"
        | "minecraft:donkey"
        | "minecraft:fox"
        | "minecraft:frog"
        | "minecraft:goat"
        | "minecraft:happy_ghast"
        | "minecraft:horse"
        | "minecraft:iron_golem"
        | "minecraft:llama"
        | "minecraft:mooshroom"
        | "minecraft:mule"
        | "minecraft:ocelot"
        | "minecraft:panda"
        | "minecraft:parrot"
        | "minecraft:pig"
        | "minecraft:polar_bear"
        | "minecraft:rabbit"
        | "minecraft:sheep"
        | "minecraft:skeleton_horse"
        | "minecraft:sniffer"
        | "minecraft:snow_golem"
        | "minecraft:strider"
        | "minecraft:sulfur_cube"
        | "minecraft:trader_llama"
        | "minecraft:turtle"
        | "minecraft:wandering_trader"
        | "minecraft:wolf"
        | "minecraft:zombie_horse" => Animal,
        _ => Misc,
    }
}

/// `ActivationType` bucket for a modelled mob.
#[inline]
pub fn activation_type_for(mob: &MobData) -> ActivationType {
    activation_type_for_type(mob.type_name())
}

/// `Entity.calculateViewVector(xRot, yRot)` through `Mth` sine tables.
pub fn view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let real_x_rot = x_rot * 0.017453292_f32;
    let real_y_rot = -y_rot * 0.017453292_f32;
    let y_cos = mc_rules::mth::cos(f64::from(real_y_rot));
    let y_sin = mc_rules::mth::sin(f64::from(real_y_rot));
    let x_cos = mc_rules::mth::cos(f64::from(real_x_rot));
    let x_sin = mc_rules::mth::sin(f64::from(real_x_rot));
    Vec3::new(
        (y_sin * x_cos) as f64,
        -x_sin as f64,
        (y_cos * x_cos) as f64,
    )
}

/// `Projectile.canHitEntity` / `Entity.isPickable` for a non-player store entry.
pub fn can_be_hit_by_projectile(e: &NonPlayerEntity) -> bool {
    if e.removed {
        return false;
    }
    match &e.data {
        EntData::Mob(mob) => !mob.living.dead,
        EntData::ArmorStand { .. } => true,
        EntData::Crystal(_) => true,
        EntData::Dragon(d) => !d.dead,
        EntData::Arrow { in_ground, .. } => !in_ground,
        EntData::Trident { in_ground, .. } => !in_ground,
        EntData::LargeFireball { .. } => true,
        EntData::Painting { .. } | EntData::ItemFrame { .. } => true,
        _ => false,
    }
}

/// Axis-aligned bounding box of a non-player store entry (respecting live mob dims).
pub fn store_box(e: &NonPlayerEntity) -> Aabb {
    let (w, h) = match &e.data {
        EntData::Mob(mob) => mob.dims(),
        _ => e.kind.dims(),
    };
    let (w2, h2) = (w as f64 / 2.0, h as f64 / 2.0);
    Aabb::new(
        e.pos.x - w2,
        e.pos.y - h2,
        e.pos.z - w2,
        e.pos.x + w2,
        e.pos.y + h2,
        e.pos.z + w2,
    )
}

/// Whether `entity_type` is allowed under `peaceful` difficulty.
#[inline]
pub fn entity_can_spawn(entity_type: &str, peaceful: bool) -> bool {
    mc_data::entity::EntityType::from_name(entity_type)
        .map(|t| t.record().allowed_in_peaceful)
        .unwrap_or(true)
        || !peaceful
}

/// `PotionContents.is(tag)` against `minecraft:potion` tags.
pub fn potion_in_tag(contents: &mc_rules::consumables::PotionContents, tag: &str) -> bool {
    if !contents.custom_effects.is_empty() {
        return false;
    }
    match contents
        .potion
        .as_deref()
        .and_then(|p| mc_data::registry::protocol_id("minecraft:potion", p))
    {
        Some(id) => mc_data::tags::contains(
            "minecraft:potion",
            tag,
            id.clamp(0, u16::MAX as i32) as u16,
        ),
        None => false,
    }
}

/// `LivingEntity.isSensitiveToWater` for a store entity.
#[inline]
pub fn is_sensitive_to_water_entity(e: &NonPlayerEntity) -> bool {
    matches!(
        &e.data,
        EntData::Mob(mob)
            if matches!(
                mob.variant,
                MobVariant::Enderman { .. }
                    | MobVariant::Blaze { .. }
                    | MobVariant::Strider { .. }
                    | MobVariant::SnowGolem { .. }
            )
    )
}

/// `Spider.onClimbable` override.
#[inline]
pub fn spider_on_climbable(mob: &MobData) -> Option<bool> {
    match &mob.variant {
        MobVariant::Spider { climbing } | MobVariant::CaveSpider { climbing } => Some(*climbing),
        _ => None,
    }
}

/// `HappyGhast.isOnStillTimeout`.
#[inline]
pub fn happy_ghast_is_on_still_timeout(mob: &MobData) -> bool {
    match mob.variant {
        MobVariant::HappyGhast { stays_still, still_timeout, .. } => {
            stays_still || still_timeout > 0
        }
        _ => false,
    }
}

/// `Camel` pose transition windows (`Camel`).
pub const CAMEL_SIT_TRANSITION: i64 = 40;
pub const CAMEL_STAND_TRANSITION: i64 = 52;

#[inline]
pub fn camel_state_of(e: &NonPlayerEntity) -> Option<(bool, i64, i32)> {
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Camel { dashing, last_pose_change_tick, dash_cooldown, .. }
            | MobVariant::CamelHusk { dashing, last_pose_change_tick, dash_cooldown, .. } => {
                Some((dashing, last_pose_change_tick, dash_cooldown))
            }
            _ => None,
        },
        _ => None,
    }
}

#[inline]
pub fn camel_is_sitting(last_pose_change_tick: i64) -> bool {
    last_pose_change_tick < 0
}

#[inline]
pub fn camel_pose_time(game_time: i64, last_pose_change_tick: i64) -> i64 {
    game_time - last_pose_change_tick.abs()
}

#[inline]
pub fn camel_in_pose_transition(game_time: i64, last_pose_change_tick: i64) -> bool {
    let sitting = camel_is_sitting(last_pose_change_tick);
    camel_pose_time(game_time, last_pose_change_tick)
        < if sitting { CAMEL_SIT_TRANSITION } else { CAMEL_STAND_TRANSITION }
}

/// `AbstractHorse.isTamed` on `MobData` (`Camel` is always tamed).
#[inline]
pub fn horse_variant_is_tamed(m: &MobData) -> bool {
    match &m.variant {
        MobVariant::Horse { tame, .. }
        | MobVariant::Donkey { tame, .. }
        | MobVariant::Mule { tame, .. }
        | MobVariant::SkeletonHorse { tame, .. }
        | MobVariant::ZombieHorse { tame, .. }
        | MobVariant::Llama { tame, .. }
        | MobVariant::TraderLlama { tame, .. } => *tame,
        MobVariant::Camel { .. } | MobVariant::CamelHusk { .. } => true,
        _ => false,
    }
}

#[inline]
pub fn horse_mount_inventory_columns_of(m: &MobData) -> i32 {
    match &m.variant {
        MobVariant::Donkey { chested, .. } | MobVariant::Mule { chested, .. } => {
            if *chested { 5 } else { 0 }
        }
        MobVariant::Llama { chested, strength, .. }
        | MobVariant::TraderLlama { chested, strength, .. } => {
            if *chested { *strength } else { 0 }
        }
        _ => 0,
    }
}

#[inline]
pub fn horse_mount_inventory_items_of(m: &MobData) -> Option<&[ItemStack]> {
    match &m.variant {
        MobVariant::Donkey { items, .. }
        | MobVariant::Mule { items, .. }
        | MobVariant::Llama { items, .. }
        | MobVariant::TraderLlama { items, .. } => Some(items),
        _ => None,
    }
}

#[inline]
pub fn horse_mount_inventory_items_mut_of(m: &mut MobData) -> Option<&mut Vec<ItemStack>> {
    match &mut m.variant {
        MobVariant::Donkey { items, .. }
        | MobVariant::Mule { items, .. }
        | MobVariant::Llama { items, .. }
        | MobVariant::TraderLlama { items, .. } => Some(items),
        _ => None,
    }
}

/// `SulfurCube.isSwallowableItem`: `#sulfur_cube_swallowable` item tag.
#[inline]
pub fn sulfur_cube_is_swallowable(item: mc_data::item::Item) -> bool {
    mc_data::tags::contains("minecraft:item", "sulfur_cube_swallowable", item.0)
}

/// `MobBucketItem` empty sound key by bucket item name.
#[inline]
pub fn water_bucket_empty_sound(bucket: &str) -> &'static str {
    match bucket {
        "minecraft:axolotl_bucket" => "minecraft:item.bucket.empty_axolotl",
        "minecraft:tadpole_bucket" => "minecraft:item.bucket.empty_tadpole",
        "minecraft:sulfur_cube_bucket" => "minecraft:item.bucket.empty_sulfur_cube",
        _ => "minecraft:item.bucket.empty_fish",
    }
}

/// Pure `mc_loot::EntityInfo` view for an online player.
pub fn player_entity_info_of(p: &Player) -> mc_loot::EntityInfo<'static> {
    mc_loot::EntityInfo {
        type_name: Some("minecraft:player"),
        is_living: true,
        xp_level: p.xp_level,
        spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        pos: Some([p.pos.x, p.pos.y, p.pos.z]),
        ..Default::default()
    }
}

/// Pure `mc_loot::EntityInfo` view for a store mob.
pub fn mob_entity_info_of(e: &NonPlayerEntity) -> Option<mc_loot::EntityInfo<'static>> {
    let EntData::Mob(mob) = &e.data else {
        return None;
    };
    let (_, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    Some(mc_loot::EntityInfo {
        type_name: Some(mob.type_name()),
        is_living: true,
        pos: Some([feet.x, feet.y, feet.z]),
        flags: mc_loot::EntityFlagsState {
            is_baby: mob.variant.is_baby(),
            ..Default::default()
        },
        equipment: mc_loot::EntityEquipment::default(),
        slime_size: match mob.variant {
            MobVariant::Slime { size, .. }
            | MobVariant::MagmaCube { size, .. }
            | MobVariant::SulfurCube { size, .. } => Some(size),
            _ => None,
        },
        sheared: match mob.variant {
            MobVariant::Sheep { sheared, .. } => Some(sheared),
            _ => None,
        },
        ..Default::default()
    })
}

/// `EntityType.getSpawnAABB(x, y, z)` for `type_id` at feet `(x, y, z)`.
pub fn spawn_aabb(type_id: u16, x: f64, y: f64, z: f64) -> Aabb {
    let rec = mc_data::entity::EntityType(type_id).record();
    let half_w = rec.width as f64 / 2.0;
    Aabb::new(
        x - half_w,
        y,
        z - half_w,
        x + half_w,
        y + rec.height as f64,
        z + half_w,
    )
}

/// `!box_collides(box_, world)`.
#[inline]
pub fn no_collision_in_world(world: &World, box_: Aabb) -> bool {
    !mc_physics::box_collides(box_, &PhysicsWorld { world }, &[], None)
}

/// All block collision boxes intersecting `area` in `world`.
#[inline]
pub fn block_collision_boxes_in_world(world: &World, area: Aabb) -> Vec<Aabb> {
    mc_physics::collide::block_collision_boxes(area, &PhysicsWorld { world })
}

/// `ChunkAccess.getNoiseBiome(qx, qy, qz)` falling back to plains.
pub fn chunk_noise_biome(chunk: &mc_world::Chunk, qx: i32, qy: i32, qz: i32) -> u16 {
    let section_y = qy << 2;
    match chunk
        .section_index(section_y)
        .and_then(|i| chunk.sections.get(i))
        .and_then(|s| s.as_ref())
    {
        Some(section) => section.biomes.get(
            ((qx & 3) * 4) as usize,
            ((qy & 3) * 4) as usize,
            ((qz & 3) * 4) as usize,
        ),
        None => mc_data::synced::biome_id("minecraft:plains").expect("plains biome"),
    }
}

/// Stored chunk biome at `pos` (plains when unloaded).
pub fn biome_at_world(world: &World, pos: BlockPos) -> u16 {
    world
        .biome_at(pos)
        .unwrap_or_else(|| mc_data::synced::biome_id("minecraft:plains").expect("plains biome"))
}

/// `Holder.is(tag)` against `minecraft:worldgen/biome` tags at `pos`.
pub fn biome_is_world(world: &World, pos: BlockPos, tag: &str) -> bool {
    let biome = biome_at_world(world, pos);
    mc_data::tags::sorted("minecraft:worldgen/biome", tag)
        .map(|ids| ids.binary_search(&biome).is_ok())
        .unwrap_or(false)
}

/// `BaseSpawner` saved `Pos` list tag extraction.
pub fn read_spawn_pos(nbt: &mc_nbt::Compound) -> Option<Vec3> {
    let list = match nbt.get("Pos") {
        Some(mc_nbt::Tag::List(l)) => l,
        _ => return None,
    };
    let mut it = list.iter();
    let x = it.next()?.as_f64()?;
    let y = it.next()?.as_f64()?;
    let z = it.next()?.as_f64()?;
    Some(Vec3::new(x, y, z))
}

/// Pure `isRainingAt` against a bare `&World`.
pub fn is_raining_at_world(world: &World, raining: bool, pos: BlockPos, sea_level: i32) -> bool {
    if !raining || !can_see_sky_of(world, pos) {
        return false;
    }
    let Some(biome) = world.biome_at(pos) else {
        return false;
    };
    let Some(climate) = mc_worldgen::biome_source::biome_climates().get(biome as usize) else {
        return false;
    };
    climate.has_precipitation
        && !mc_worldgen::feature::climate::cold_enough_to_snow(biome, pos.x, pos.y, pos.z, sea_level)
}

/// `Entity.isInRain` for a store mob (feet or head cell in rain).
pub fn mob_in_rain_in(level: &Level, e: &NonPlayerEntity) -> bool {
    let raining = level.world.weather.raining;
    if !raining {
        return false;
    }
    let sea = level.spec.sea_level;
    let h = match &e.data {
        EntData::Mob(mob) => f64::from(mob.dims().1),
        _ => 0.0,
    };
    let feet_y = e.pos.y - h / 2.0;
    let feet = BlockPos::new(
        e.pos.x.floor() as i32,
        feet_y.floor() as i32,
        e.pos.z.floor() as i32,
    );
    let top = BlockPos::new(feet.x, (feet_y + h).floor() as i32, feet.z);
    is_raining_at_world(&level.world, raining, feet, sea)
        || is_raining_at_world(&level.world, raining, top, sea)
}

/// `Entity.isInWaterOrRain` for a store mob.
pub fn mob_in_water_or_rain_in(world: &World, weather_rain: bool, e: &NonPlayerEntity) -> bool {
    let EntData::Mob(mob) = &e.data else {
        return false;
    };
    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    fluid_state(world, feet, w).0 || (weather_rain && can_see_sky_of(world, block_pos_of(feet)))
}

/// Live mob targets inside `bb` for splash/lingering potions: `(eid, mob_box, inverted_heal_harm)`.
pub fn potion_mob_targets_in(level: &mut Level, bb: &Aabb) -> Vec<(i32, Aabb, bool)> {
    let eids = level.entities.nearby_entity_eids_in_order(*bb);
    let entities = &level.entities;
    let mut out = Vec::new();
    for eid in eids {
        let Some(e) = entities.by_eid(eid) else {
            continue;
        };
        if e.removed {
            continue;
        }
        let EntData::Mob(mob) = &e.data else {
            continue;
        };
        if mob.living.is_dead_or_dying() {
            continue;
        }
        let (w, h) = mob.dims();
        let (hw, h) = (w as f64 / 2.0, h as f64);
        let feet_y = e.pos.y - h / 2.0;
        let mob_box = Aabb::new(
            e.pos.x - hw,
            feet_y,
            e.pos.z - hw,
            e.pos.x + hw,
            feet_y + h,
            e.pos.z + hw,
        );
        if !bb.intersects(&mob_box) {
            continue;
        }
        let inverted = mc_data::entity::EntityType::from_name(mob.type_name())
            .map(mc_rules::effects::is_inverted_heal_and_harm)
            .unwrap_or(false);
        out.push((e.eid, mob_box, inverted));
    }
    out
}

/// Encode `ClientboundSetEquipmentPacket` body for all 8 equipment slots of an
/// entity (hands, armor, animal body armor and the saddle slot 7).
pub fn encode_set_equipment(eid: i32, equipment: &[ItemStack; 8]) -> Bytes {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE,
    };
    use mc_protocol::item::{EquipmentSlot, Slot};
    use mc_protocol::packets::play_clientbound_world as wp;

    let slots = [
        (EquipmentSlot::MainHand, SLOT_MAINHAND),
        (EquipmentSlot::OffHand, SLOT_OFFHAND),
        (EquipmentSlot::Feet, SLOT_FEET),
        (EquipmentSlot::Legs, SLOT_LEGS),
        (EquipmentSlot::Chest, SLOT_CHEST),
        (EquipmentSlot::Head, SLOT_HEAD),
        (EquipmentSlot::Body, SLOT_BODY),
        (EquipmentSlot::Saddle, SLOT_SADDLE),
    ]
    .into_iter()
    .map(|(slot, idx)| {
        let stack = equipment[idx].clone();
        wp::EquipmentEntry {
            slot,
            stack: if stack.is_empty() { Slot(None) } else { Slot(Some(stack)) },
        }
    })
    .collect();
    let mut body = Vec::with_capacity(64);
    wp::SetEquipment { entity: eid, slots }.encode(&mut body);
    Bytes::from(body)
}

/// Encode `ClientboundSetEquipmentPacket` for an armor stand's 6 valid slots
/// (`MainHand..=Head`), omitting `Body` (6) and `Saddle` (7) which armor stands
/// do not support.
pub fn encode_stand_equipment(eid: i32, equipment: &[ItemStack; 8]) -> Bytes {
    use beichen_player::entity::living::{
        SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND,
    };
    use mc_protocol::item::{EquipmentSlot, Slot};
    use mc_protocol::packets::play_clientbound_world as wp;

    let slots = [
        (EquipmentSlot::MainHand, SLOT_MAINHAND),
        (EquipmentSlot::OffHand, SLOT_OFFHAND),
        (EquipmentSlot::Feet, SLOT_FEET),
        (EquipmentSlot::Legs, SLOT_LEGS),
        (EquipmentSlot::Chest, SLOT_CHEST),
        (EquipmentSlot::Head, SLOT_HEAD),
    ]
    .into_iter()
    .map(|(slot, idx)| {
        let stack = equipment[idx].clone();
        wp::EquipmentEntry {
            slot,
            stack: if stack.is_empty() { Slot(None) } else { Slot(Some(stack)) },
        }
    })
    .collect();
    let mut body = Vec::with_capacity(64);
    wp::SetEquipment { entity: eid, slots }.encode(&mut body);
    Bytes::from(body)
}

#[cfg(test)]
mod set_equipment_tests {
    use super::*;
    use mc_protocol::item::EquipmentSlot;

    #[test]
    fn encode_set_equipment_carries_all_eight_slots_including_saddle() {
        use beichen_player::entity::living::{empty_stack, SLOT_SADDLE};
        let mut equipment: [ItemStack; 8] = std::array::from_fn(|_| empty_stack());
        let saddle = mc_data::item::Item::from_name("minecraft:saddle").expect("saddle item");
        equipment[SLOT_SADDLE] = ItemStack { item: saddle, count: 1, patch: Default::default() };
        let body = encode_set_equipment(42, &equipment);
        let mut r: &[u8] = &body;
        let pkt = <mc_protocol::packets::play_clientbound_world::SetEquipment as mc_protocol::Decode>::decode(&mut r)
            .expect("decodes");
        assert!(r.is_empty(), "trailing bytes");
        assert_eq!(pkt.entity, 42);
        assert_eq!(pkt.slots.len(), 8);
        let last = pkt.slots.last().unwrap();
        assert_eq!(last.slot, EquipmentSlot::Saddle);
        assert_eq!(last.stack.0.as_ref().map(|s| s.item), Some(saddle));
        assert!(pkt.slots[..7].iter().all(|e| e.stack.0.is_none()));
    }

    #[test]
    fn wire_suspicious_stew_effects_preserves_vanilla_duration_semantics() {
        let poison_id = mc_rules::effects::MobEffect::from_name("minecraft:poison")
            .expect("poison")
            .id as i32;
        let out = wire_suspicious_stew_effects(&[
            (poison_id, 240),
            (poison_id, -1), // intentional infinite sentinel
            (poison_id, 0),  // expires immediately on tick_server
            (poison_id, -2), // expires immediately on tick_server
            (-1, 100),       // invalid effect id skipped
        ]);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].duration, 240);
        assert!(out[1].is_infinite());
        assert_eq!(out[2].duration, 0);
        assert_eq!(out[3].duration, -2);
    }
}
