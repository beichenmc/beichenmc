//! Entity NBT codec — the `EntityStorage` deserializer/serializer half:
//! `EntityType.create` + `Entity.load` (entity
//! EntityType:loadEntityRecursive) and `Entity.saveAsPassenger` /
//! `saveWithoutId` (Entity) for the entity kinds this server
//! simulates.
//!
//! Split of responsibilities: the *common* fields (`Entity.saveWithoutId`:
//! `id`, `Pos`, `Motion`, `Rotation`, `fall_distance`, `Fire`, `Air`,
//! `OnGround`, `Invulnerable`, `PortalCooldown`, `UUID`, `CustomName`,
//! `Silent`, `NoGravity`, `Tags`) are handled here for every kind; the
//! `LivingEntity`/`Mob`/type-specific half lives in
//! [`super::living::mob_from_nbt`] / [`super::living::mob_to_nbt`].
//!
//! Anything this module cannot decode faithfully is reported as
//! [`EntityLoad::Opaque`] — the caller keeps the stored compound and writes it
//! back untouched (`EntityStorage` round-trip), so unknown ids never lose data.
//! An item component this build cannot decode does not make the entity opaque:
//! the stack keeps it as an opaque component of its patch
//! (`DataComponentPatch::opaque`) and saves it back.

use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::ItemStack;
use mc_protocol::Text;
use uuid::Uuid;

use super::living::{mob_from_nbt, mob_to_nbt};
use super::store::{
    mob_type_name, DisplayKind, EntData, EntityKind, NonPlayerEntity, PassengerSave, ThrowableKind,
};
use crate::entity::painting_variants;
use beichen_world::blocks::dir;

/// One decoded entity: either a live model, or "keep the stored compound".
pub enum EntityLoad {
    /// `EntityType.create` + `Entity.load` succeeded — the server simulates
    /// this entity.
    Live(Box<LoadedEntity>),
    /// Unknown/unported `id`, or a compound whose modelled fields could not
    /// be decoded faithfully. The caller keeps the raw compound verbatim.
    Opaque,
    /// Vanilla drops the entity on load (an `ItemEntity` whose item stack is
    /// empty, `ItemEntity`) — it must not be written back.
    Discard,
}

/// A rider saved in a vehicle's `Passengers` list (`Entity.addAdditionalSaveData` writes it;
/// `EntityType.loadEntityRecursive` loads it), with the riders it carries itself.
pub struct RiderLoad {
    pub entity: LoadedEntity,
    /// The rider's `Team` key (`Entity`).
    pub team: Option<String>,
    pub riders: Vec<RiderLoad>,
    /// The original compound, retained verbatim if `addEntityUuid` refuses this
    /// rider's live insert. Vanilla still has the attached passenger object and
    /// `Entity.saveWithoutId` writes its `Passengers` entry (`Entity`).
    pub raw: Compound,
}

/// The loadable riders of an entity compound, in list order and recursively. A rider that does not
/// load (`Opaque`, `Discard`) is skipped, as the loader cannot place it.
pub fn riders_from_nbt(tag: &Compound) -> Vec<RiderLoad> {
    let mut out = Vec::new();
    let Some(list) = tag.get_list("Passengers") else {
        return out;
    };
    for entry in list.iter() {
        let Some(c) = entry.as_compound() else { continue };
        if let EntityLoad::Live(e) = entity_from_nbt(c) {
            out.push(RiderLoad {
                entity: *e,
                team: c.get_str("Team").map(str::to_string),
                riders: riders_from_nbt(c),
                raw: c.clone(),
            });
        }
    }
    out
}

/// How many entities a loaded tree of riders adds, the riders' own riders included.
pub fn rider_tree_len(riders: &[RiderLoad]) -> usize {
    riders.iter().map(|r| 1 + rider_tree_len(&r.riders)).sum()
}

/// A live entity minus its runtime identity (eid/level/spawn payload), which
/// the caller assigns.
pub struct LoadedEntity {
    pub uuid: Uuid,
    pub data: EntData,
    /// Physics CENTER position (the `NonPlayerEntity.pos` convention;
    /// vanilla `Pos` is the feet position).
    pub pos: Vec3,
    pub vel: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    /// `Entity.remainingFireTicks` (NBT `Fire`).
    pub fire: i32,
    /// `Entity.ticksFrozen` (NBT `TicksFrozen`, `Entity`).
    pub ticks_frozen: i32,
    pub fall_distance: f64,
    pub custom_name: Option<Text>,
    pub custom_name_visible: bool,
    pub silent: bool,
    pub no_gravity: bool,
    pub glowing: bool,
    pub owner_uuid: Option<Uuid>,
    pub permanently_invulnerable: bool,
    /// `Entity.invulnerableTime` (NBT `invulnerable_time`, `Entity`).
    pub invulnerable_time: i32,
    pub portal_cooldown: i32,
    pub tags: Vec<String>,
    /// `Entity.onGround`-style client flag for the spawn packet; entities
    /// loaded from disk are `on_ground = false` until they tick (vanilla
    /// reads it from NBT, so the saved value is restored).
    pub first_tick: bool,
    /// `AbstractHurtingProjectile.accelerationPower` (NBT `acceleration_power`); read only by
    /// the fireball kinds (`store::NonPlayerEntity::acceleration_power`).
    pub acceleration_power: f64,
}

/// `EntityType.create(input, level, LOAD)` + `Entity.load(input)` for the
/// ported kinds. `EntityStorage.loadEntities` → `loadEntitiesRecursive`.
pub fn entity_from_nbt(tag: &Compound) -> EntityLoad {
    let Some(id) = tag.get_str("id") else {
        return EntityLoad::Opaque;
    };
    let name = if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") };
    // `Entity.load` keeps the pre-created UUID when the field is absent;
    // `EntityType.create` makes a random one. Without a stable UUID the
    // entity cannot be tracked, so generate one.
    let uuid = read_uuid(tag.get("UUID")).unwrap_or_else(Uuid::new_v4);
    // `Entity.load`: defaults (`Entity`).
    let feet = read_vec3(tag.get("Pos")).unwrap_or(Vec3::default());
    let motion = read_vec3(tag.get("Motion")).unwrap_or(Vec3::default());
    let (y_rot, x_rot) = read_rot(tag.get("Rotation")).unwrap_or((0.0, 0.0));
    // `Math.abs(motion.x) > 10.0 ? 0.0 : motion.x` for each axis.
    let clamp = |v: f64| if v.abs() > 10.0 { 0.0 } else { v };
    let vel = Vec3::new(clamp(motion.x), clamp(motion.y), clamp(motion.z));
    let mut common = CommonFields {
        uuid,
        feet,
        vel,
        y_rot,
        x_rot,
        on_ground: get_bool(tag, "OnGround").unwrap_or(false),
        fire: get_num(tag, "Fire").unwrap_or(0.0) as i32,
        ticks_frozen: get_num(tag, "TicksFrozen").unwrap_or(0.0) as i32,
        fall_distance: get_num(tag, "fall_distance").unwrap_or(0.0),
        custom_name: tag.get("CustomName").and_then(|t| Text::from_nbt(t).ok()),
        custom_name_visible: get_bool(tag, "CustomNameVisible").unwrap_or(false),
        silent: get_bool(tag, "Silent").unwrap_or(false),
        no_gravity: get_bool(tag, "NoGravity").unwrap_or(false),
        glowing: get_bool(tag, "Glowing").unwrap_or(false),
        owner_uuid: read_uuid(tag.get("Owner")),
        permanently_invulnerable: get_bool(tag, "Invulnerable").unwrap_or(false),
        invulnerable_time: get_num(tag, "invulnerable_time").unwrap_or(0.0) as i32,
        portal_cooldown: get_num(tag, "PortalCooldown").unwrap_or(0.0) as i32,
        tags: read_tags(tag),
        first_tick: false,
    };

    let data = match name.as_str() {
        "minecraft:item" => {
            // `ItemEntity.readAdditionalSaveData`: a missing/empty `Item`
            // discards the entity on load.
            let Some(item_tag) = tag.get_compound("Item") else {
                return EntityLoad::Discard;
            };
            let Some(stack) = beichen_world::items_nbt::stack_from_nbt(item_tag) else {
                return EntityLoad::Discard;
            };
            if stack.is_empty() {
                return EntityLoad::Discard;
            }
            EntData::Item {
                stack,
                pickup_delay: get_num(tag, "PickupDelay").unwrap_or(0.0) as i32,
                age: get_num(tag, "Age").unwrap_or(0.0) as i32,
                thrower: read_uuid(tag.get("Thrower")),
                target: read_uuid(tag.get("Owner")),
                health: get_num(tag, "Health").unwrap_or(5.0) as i32,
            }
        }
        // `ExperienceOrb.readAdditionalSaveData` (`ExperienceOrb`):
        // `Count` is a positive int, defaulting to 1 when absent.
        "minecraft:experience_orb" => EntData::Orb {
            value: get_num(tag, "Value").unwrap_or(0.0) as i32,
            age: get_num(tag, "Age").unwrap_or(0.0) as i32,
            health: get_num(tag, "Health").unwrap_or(5.0) as i32,
            count: get_num(tag, "Count").unwrap_or(1.0).max(1.0) as i32,
            following_player: None,
        },
        // `BreezeWindCharge` extends `AbstractWindCharge`, not `ThrowableItemProjectile`: it reads no `Item`. Its stack is
        // the empty one the breeze's shot is built with, and `acceleration_power` defaults to 0.1 (AbstractHurtingProjectile).
        "minecraft:breeze_wind_charge" => EntData::Throwable {
            kind: ThrowableKind::BreezeWindCharge,
            owner: None,
            life: 0,
            stack: super::living::empty_stack(),
            accel: get_num(tag, "acceleration_power").unwrap_or(0.1),
        },
        // `ThrowableItemProjectile.readAdditionalSaveData`
        // (`ThrowableItemProjectile`): the `Item` stack, or the
        // projectile's own default item when the key is absent. The owner link
        // is not persisted (the `EntityReference` is dropped on load, as for
        // arrows) and `life` is runtime-only, so both load as their defaults.
        thrown if throwable_kind_of(thrown).is_some() => {
            let kind = throwable_kind_of(thrown).expect("guarded above");
            let stack = match tag.get_compound("Item") {
                Some(item_tag) => match beichen_world::items_nbt::stack_from_nbt(item_tag) {
                    Some(stack) => stack,
                    None => return EntityLoad::Discard,
                },
                None => ItemStack {
                    item: mc_data::item::Item::from_name(thrown).unwrap_or(mc_data::item::Item::AIR),
                    count: 1,
                    patch: Default::default(),
                },
            };
            // `AbstractHurtingProjectile.readAdditionalSaveData` (AbstractHurtingProjectile):
            // `acceleration_power` defaults to 0.1 when the key is absent.
            let accel = get_num(tag, "acceleration_power").unwrap_or(0.1);
            EntData::Throwable { kind, owner: None, life: 0, stack, accel }
        }
        "minecraft:arrow" | "minecraft:spectral_arrow" => {
            let spectral = name.ends_with("spectral_arrow");
            // `AbstractArrow.readAdditionalSaveData` (`AbstractArrow`)
            // reads `item`/`weapon` with `ItemStack.CODEC`. The stacks are kept whole,
            // components this build cannot decode included (`DataComponentPatch::opaque`).
            let held_item = match tag.get_compound("item") {
                Some(c) => match beichen_world::items_nbt::stack_from_nbt(c) {
                    Some(stack) => Some(Box::new(stack)),
                    None => return EntityLoad::Opaque,
                },
                None => None,
            };
            let potion = if spectral {
                None
            } else {
                // `item` carries the tipped-arrow potion contents; a plain
                // arrow's stack has none.
                held_item.as_deref().and_then(|s| match s.patch.get(mc_data::components::POTION_CONTENTS) {
                    Some(mc_protocol::item::DataComponent::PotionContents(pc)) => Some(pc.clone()),
                    _ => None,
                })
            };
            // `Arrow.getPotionDurationScale` reads the pickup stack's
            // `potion_duration_scale` (`Arrow`); the `item`
            // compound below is that stack, so its component comes back with
            // the potion contents (a tipped arrow's 0.125).
            let potion_scale = held_item
                .as_deref()
                .map(|s| match s.patch.get(mc_data::components::POTION_DURATION_SCALE) {
                    Some(mc_protocol::item::DataComponent::Float(v)) => *v,
                    _ => 1.0,
                })
                .unwrap_or(1.0);
            let fired_from_weapon = match tag.get_compound("weapon") {
                Some(c) => match beichen_world::items_nbt::stack_from_nbt(c) {
                    Some(stack) => Some(Box::new(stack)),
                    None => return EntityLoad::Opaque,
                },
                None => None,
            };
            EntData::Arrow {
                base_damage: get_num(tag, "damage").unwrap_or(2.0),
                crit: get_bool(tag, "crit").unwrap_or(false),
                pickup: get_num(tag, "pickup").unwrap_or(0.0) as u8,
                life: get_num(tag, "life").unwrap_or(0.0) as i32,
                in_ground: get_bool(tag, "inGround").unwrap_or(false),
                in_ground_time: get_num(tag, "shake").unwrap_or(0.0) as i32,
                // `AbstractArrow.readAdditionalSaveData` (`AbstractArrow`).
                in_block_state: tag.get("inBlockState").and_then(mc_data::block::block_state_from_tag).map(|s| s.0),
                pierce: get_num(tag, "PierceLevel").unwrap_or(0.0) as u8,
                // Vanilla does not persist the shooter link (the entity
                // reference is dropped on load).
                owner: None,
                spectral,
                potion: potion.map(Box::new),
                potion_scale,
                // `AbstractArrow.readAdditionalSaveData`: `weapon`
                // (`AbstractArrow`).
                fired_from_weapon,
                pickup_item: held_item,
                pierced_killed: Vec::new(),
            }
        }
        "minecraft:trident" => {
            let stack = match tag.get_compound("item") {
                Some(c) => match beichen_world::items_nbt::stack_from_nbt(c) {
                    Some(stack) => stack,
                    None => return EntityLoad::Opaque,
                },
                None => default_trident_stack(),
            };
            // `ThrownTrident.readAdditionalSaveData` (`ThrownTrident`) + the
            // `AbstractArrow` keys; the loyalty comes from the loaded stack.
            // The runtime owner eid stays unresolved on load (as for
            // arrows above); the persisted `Owner` UUID rides in
            // `LoadedEntity.owner_uuid` (the common field) and the loyalty
            // tick resolves it to the owner's runtime id.
            let mut data = EntData::new_trident(stack, None, get_num(tag, "pickup").unwrap_or(0.0) as u8);
            if let EntData::Trident { base_damage, life, dealt, in_ground, .. } = &mut data {
                *base_damage = get_num(tag, "damage").unwrap_or(8.0);
                *life = get_num(tag, "life").unwrap_or(0.0) as i32;
                *dealt = get_bool(tag, "DealtDamage").unwrap_or(false);
                *in_ground = get_bool(tag, "inGround").unwrap_or(false);
            }
            data
        }
        "minecraft:falling_block" => {
            // `readAdditionalSaveData` (FallingBlockEntity): an absent `BlockState` is `DEFAULT_BLOCK_STATE`, sand.
            let state = match tag.get("BlockState") {
                Some(t) => match mc_data::block::block_state_from_tag(t) {
                    Some(s) => s,
                    None => return EntityLoad::Opaque,
                },
                None => mc_data::block::Block::from_name("minecraft:sand").expect("sand is a block").default_state(),
            };
            let hurt_default = state.block().name() == "minecraft:anvil";
            EntData::FallingBlock {
                state: state.0,
                fall_damage_per_dist: get_num(tag, "FallHurtAmount").unwrap_or(0.0) as f32,
                max_damage: get_num(tag, "FallHurtMax").unwrap_or(40.0) as i32,
                drop_item: get_bool(tag, "DropItem").unwrap_or(true),
                hurt_entities: get_bool(tag, "HurtEntities").unwrap_or(hurt_default),
                cancel_drop: get_bool(tag, "CancelDrop").unwrap_or(false),
                fall_distance: 0.0,
                owner: None,
            }
        }
        "minecraft:tnt" => EntData::Tnt {
            fuse: get_num(tag, "fuse").unwrap_or(80.0) as i32,
            owner: None,
        },
        // `FireworkRocketEntity.readAdditionalSaveData` (FireworkRocketEntity): `Life`, `LifeTime`, and the
        // `FireworksItem` stack, which defaults to the rocket item (`getDefaultItem`).
        "minecraft:firework_rocket" => {
            let stack = match tag.get_compound("FireworksItem") {
                Some(c) => match beichen_world::items_nbt::stack_from_nbt(c) {
                    Some(s) => s,
                    _ => return EntityLoad::Opaque,
                },
                None => ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:firework_rocket").unwrap_or(mc_data::item::Item::AIR),
                    count: 1,
                    patch: Default::default(),
                },
            };
            EntData::Firework {
                life: get_num(tag, "Life").unwrap_or(0.0) as i32,
                lifetime: get_num(tag, "LifeTime").unwrap_or(0.0) as i32,
                owner: None,
                attached: None,
                stack,
                shot_at_angle: get_bool(tag, "ShotAtAngle").unwrap_or(false),
            }
         }
        // `ArmorStand.readAdditionalSaveData` (`ArmorStand`): Invisible, Small, ShowArms,
        // DisabledSlots, NoBasePlate, Marker. Each key defaults to its vanilla `getBooleanOr`/`getIntOr` default.
        "minecraft:armor_stand" => EntData::ArmorStand {
            invisible: get_bool(tag, "Invisible").unwrap_or(false),
            marker: get_bool(tag, "Marker").unwrap_or(false),
            no_gravity: get_bool(tag, "NoGravity").unwrap_or(false),
            small: get_bool(tag, "Small").unwrap_or(false),
            show_arms: get_bool(tag, "ShowArms").unwrap_or(false),
            no_base_plate: get_bool(tag, "NoBasePlate").unwrap_or(false),
            disabled_slots: get_num(tag, "DisabledSlots").unwrap_or(0.0) as i32,
            // `LivingEntity.readAdditionalSaveData` (`LivingEntity`):
            // `setHealth(getFloatOr("Health", getMaxHealth()))`, clamped to
            // `[0, max]` (`LivingEntity`); max health is 20.
            // `Codec.FLOAT` accepts NaN/Inf; `Mth.clamp` would propagate NaN.
            health: mc_rules::mth::clamp_finite_f64(
                get_num(tag, "Health").unwrap_or(20.0),
                0.0,
                20.0,
            ) as f32,
            // `LivingEntity.readAdditionalSaveData` (`LivingEntity`): the named `equipment` slots.
            equipment: Box::new(stand_equipment_from(tag)),
            // `ArmorStand.readAdditionalSaveData` (`ArmorStand`):
            // `Pose` via `ArmorStandPose.CODEC`, absent parts
            // keeping `ArmorStandPose.DEFAULT`.
            pose: armor_stand_pose_from(tag),
            last_hit: 0,
            // Shared `LivingEntity` keys this variant does not model (the
            // `attributes` list above all) ride along verbatim.
            saved_extras: unowned_extras(tag, &ARMOR_STAND_OWNED_SAVE_KEYS),
        },
        // `Mannequin.readAdditionalSaveData`
        // (`Mannequin`): the profile
        // (`ResolvableProfile.CODEC`), the inverse
        // `hidden_layers` mask (`LAYERS_CODEC`), the
        // main arm, the validated pose, the
        // `immovable` knob and the description pair.
        "minecraft:mannequin" => {
            let mut m = crate::entity::mannequin::MannequinData::default();
            if let Some(Tag::Compound(pc)) = tag.get("profile") {
                if let Ok(p) = mc_protocol::item::ResolvableProfile::from_nbt_tag(&Tag::Compound(pc.clone())) {
                    m.profile = p;
                }
            }
            // `hidden_layers` is a byte of hidden-part
            // bits (the codec's `xmap` inverse mask).
            m.hidden_layers = match tag.get("hidden_layers") {
                Some(Tag::Byte(b)) => *b,
                _ => 0,
            };
            m.layers = !m.hidden_layers & 0x7f;
            m.main_hand = match tag.get("main_hand") {
                Some(Tag::String(s)) if s == "left" => 0,
                _ => 1,
            };
            m.pose = match tag.get("pose") {
                Some(Tag::String(s)) => match s.as_str() {
                    "standing" => 0,
                    "fall_flying" => 1,
                    "sleeping" => 2,
                    "swimming" => 3,
                    "crouching" => 5,
                    _ => 0,
                },
                _ => 0,
            };
            m.immovable = get_bool(tag, "immovable").unwrap_or(false);
            m.hide_description = get_bool(tag, "hide_description").unwrap_or(false);
            m.raw_description = match tag.get("description") {
                Some(t) => mc_protocol::text::Text::from_nbt(t).unwrap_or_else(|_| {
                    Text::translatable("entity.minecraft.mannequin.label")
                }),
                None => Text::translatable("entity.minecraft.mannequin.label"),
            };
            m.update_description();
            EntData::Mannequin(Box::new(m))
        }
        // `LeashFenceKnotEntity` (`LeashFenceKnotEntity`):
        // `BlockAttachedEntity.addAdditionalSaveData` stores `block_pos`
        // (`BlockAttachedEntity`, an int array via
        // `BlockPos.CODEC`), the fence cell the knot hangs on.
        "minecraft:leash_knot" => EntData::LeashKnot { pos: hanging_cell(tag, common.feet) },
        // `MinecartTNT.readAdditionalSaveData` (`MinecartTNT`): `fuse`, absent is -1.
        "minecraft:tnt_minecart" => {
            // `MinecartTNT.readAdditionalSaveData` (`MinecartTNT`):
            // `super.readAdditionalSaveData` (the shared `AbstractMinecart` state,
            // `AbstractMinecart`) then `fuse`.
            let mut cart = crate::entity::vehicle::MinecartData::tnt();
            minecart_save_data(tag, &mut cart);
            EntData::MinecartTnt {
                cart: Box::new(cart),
                fuse: get_num(tag, "fuse").unwrap_or(-1.0) as i32,
                owner: None,
            }
        }
        // `AreaEffectCloud.readAdditionalSaveData` (`AreaEffectCloud`). The keys that are absent take the
        // field values `EntityType.create` leaves (`duration` -1, `waitTime` 20, `reapplicationDelay` 20, `radiusOnUse`
        // and `radiusPerTick` 0, `durationOnUse` 0; the `DEFAULT_RADIUS` 3 for `Radius`). The effects come from
        // `potion_contents`, as `setPotionContents` derives them.
        "minecraft:area_effect_cloud" => EntData::AreaCloud {
            effects: area_cloud_effects(tag),
            radius: get_num(tag, "Radius").unwrap_or(3.0) as f32,
            duration: get_num(tag, "Duration").unwrap_or(-1.0) as i32,
            age: get_num(tag, "Age").unwrap_or(0.0) as i32,
            owner: None,
            wait_time: get_num(tag, "WaitTime").unwrap_or(20.0) as i32,
            reapplication_delay: get_num(tag, "ReapplicationDelay").unwrap_or(20.0) as i32,
            radius_on_use: get_num(tag, "RadiusOnUse").unwrap_or(0.0) as f32,
            radius_per_tick: get_num(tag, "RadiusPerTick").unwrap_or(0.0) as f32,
            duration_on_use: get_num(tag, "DurationOnUse").unwrap_or(0.0) as i32,
            victims: Vec::new(),
            // `DATA_WAITING` is not saved; the first `serverTick` sets it from
            // `tickCount < waitTime` (`AreaEffectCloud`).
            waiting: false,
            custom_particle: None,
        },
        // `Cushion.readAdditionalSaveData` (`Cushion`): `color`
        // (`DyeColor.CODEC`, an unknown name reads as the default WHITE) and
        // `BlockAttachedEntity`'s `block_pos`.
        "minecraft:cushion" => EntData::Cushion {
            block_pos: hanging_cell(tag, common.feet),
            color: tag.get_str("color").and_then(dye_id_of).unwrap_or(0),
        },
        // `minecraft:fireball` => EntData::LargeFireball { ... },
        // `AbstractMinecart` construction (`AbstractMinecart`)
        // + `readAdditionalSaveData`; the container half is
        // `readChestVehicleSaveData` (`AbstractMinecartContainer`).
        "minecraft:minecart" | "minecraft:chest_minecart" | "minecraft:furnace_minecart"
        | "minecraft:hopper_minecart" | "minecraft:command_block_minecart"
        | "minecraft:spawner_minecart" => {
            let Some(mut cart) = crate::entity::vehicle::MinecartData::new(&name) else {
                return EntityLoad::Opaque;
            };
            minecart_save_data(tag, &mut cart);
            // `MinecartCommandBlock.readAdditionalSaveData`
            //  → `BaseCommandBlock.load`
            // (`BaseCommandBlock`); the synched
            // command/last-output are re-set from the block
            // state after the load (vanilla).
            if let Some(cb) = cart.command_block.as_mut() {
                cb.command = match tag.get("Command") {
                    Some(Tag::String(s)) => s.clone(),
                    _ => String::new(),
                };
                cb.success_count = get_num(tag, "SuccessCount").unwrap_or(0.0) as i32;
                cb.custom_name = tag
                    .get_compound("CustomName")
                    .and_then(|c| mc_protocol::text::Text::from_nbt(&Tag::Compound(c.clone())).ok());
                cb.track_output = get_bool(tag, "TrackOutput").unwrap_or(true);
                if cb.track_output {
                    cb.last_output = tag
                        .get_compound("LastOutput")
                        .and_then(|c| mc_protocol::text::Text::from_nbt(&Tag::Compound(c.clone())).ok());
                } else {
                    cb.last_output = None;
                }
                cb.update_last_execution =
                    get_bool(tag, "UpdateLastExecution").unwrap_or(true);
                cb.last_execution = if cb.update_last_execution {
                    get_num(tag, "LastExecution").unwrap_or(-1.0) as i64
                } else {
                    -1
                };
            }
            // `MinecartSpawner.readAdditionalSaveData`
            //  → `BaseSpawner.load`
            // (`BaseSpawner`).
            if let Some(s) = cart.spawner.as_mut() {
                s.spawner = beichen_world::spawner::Spawner::from_nbt(tag);
            }
            // `HasTicked` restores `AbstractMinecart.firstTick`
            // (`AbstractMinecart`); the port's `first_tick` is
            // set false on load for every entity (the field is re-written on
            // save above so a round-trip keeps the vanilla key).
            EntData::Minecart(Box::new(cart))
        }
        // Boats/rafts: `AbstractBoat` + `AbstractChestBoat` load
        // (`AbstractBoat`, `AbstractChestBoat`, the
        // `EntityType` ternary `OAK_BOAT : OAK_CHEST_BOAT` at
        // `EntityType`).
        _ if name.ends_with("_boat") || name.ends_with("_raft") => {
            let Some(mut boat) = crate::entity::vehicle::BoatData::new(&name) else {
                return EntityLoad::Opaque;
            };
            if boat.is_chest() {
                // `readChestVehicleSaveData` (`ContainerEntity`).
                boat.loot_table = tag.get_str("LootTable").map(str::to_string);
                boat.loot_table_seed = get_num(tag, "LootTableSeed").unwrap_or(0.0) as i64;
                if boat.loot_table.is_none() {
                    boat.items = beichen_world::items_nbt::items_from_be(tag, 27);
                }
            }
            // `AbstractBoat.readAdditionalSaveData` (`AbstractBoat`)
            // — the leash node.
            if let Some(c) = tag.get_compound("leash") {
                boat.leash = Some(crate::entity::leash::leash_from_nbt(c));
            }
            EntData::Boat(Box::new(boat))
        }
        // Every ported living type uses its constructor + load path, matching
        // `EntityType`.
        "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:frostbite"
        | "minecraft:zombie_villager" | "minecraft:zombified_piglin"
        | "minecraft:skeleton" | "minecraft:stray" | "minecraft:bogged"
        | "minecraft:wither_skeleton" | "minecraft:creeper" | "minecraft:slime"
        | "minecraft:spider" | "minecraft:cave_spider" | "minecraft:enderman"
        | "minecraft:magma_cube" | "minecraft:sulfur_cube" | "minecraft:witch"
        | "minecraft:silverfish"
        | "minecraft:endermite" | "minecraft:phantom" | "minecraft:sheep"
        | "minecraft:cow" | "minecraft:mooshroom" | "minecraft:pig"
        | "minecraft:chicken" | "minecraft:rabbit" | "minecraft:wolf"
        | "minecraft:cat" | "minecraft:ocelot" | "minecraft:fox" | "minecraft:parrot"
        | "minecraft:bat" | "minecraft:goat" | "minecraft:frog" | "minecraft:axolotl"
        | "minecraft:armadillo" | "minecraft:turtle" | "minecraft:polar_bear"
        | "minecraft:panda" | "minecraft:squid" | "minecraft:glow_squid"
        | "minecraft:dolphin" | "minecraft:cod" | "minecraft:salmon"
        | "minecraft:tropical_fish" | "minecraft:pufferfish" | "minecraft:blaze"
        | "minecraft:ghast" | "minecraft:happy_ghast" | "minecraft:piglin"
        | "minecraft:piglin_brute" | "minecraft:hoglin" | "minecraft:zoglin"
        | "minecraft:strider"
        | "minecraft:vindicator" | "minecraft:pillager" | "minecraft:evoker"
        | "minecraft:illusioner" | "minecraft:vex" | "minecraft:guardian"
        | "minecraft:elder_guardian" | "minecraft:shulker" | "minecraft:snow_golem"
        | "minecraft:villager" | "minecraft:wandering_trader"
        | "minecraft:horse" | "minecraft:donkey"
        | "minecraft:mule" | "minecraft:skeleton_horse" | "minecraft:zombie_horse"
        | "minecraft:llama" | "minecraft:trader_llama" | "minecraft:camel"
        | "minecraft:iron_golem" | "minecraft:wither" | "minecraft:ravager"
        | "minecraft:warden" | "minecraft:breeze" | "minecraft:bee"
        | "minecraft:allay" | "minecraft:sniffer" | "minecraft:tadpole"
        | "minecraft:creaking" | "minecraft:copper_golem" | "minecraft:camel_husk"
        | "minecraft:parched" | "minecraft:giant" | "minecraft:nautilus"
        | "minecraft:zombie_nautilus" => {
            let Some(mut mob) = mob_from_nbt(&name, tag) else {
                return EntityLoad::Opaque;
            };
            // `Mob.readAdditionalSaveData` + `LivingEntity` half already
            // applied; the common `Entity` fall_distance lands in both
            // places (mob death/knockback read `living.fall_distance`).
            mob.living.fall_distance = common.fall_distance;
            // The store keeps the box centre; the box is the mob's own
            // `EntityDimensions` (baby/size scaling), not the registry default.
            common.feet.y += f64::from(mob.dims().1) / 2.0;
            common.first_tick = false;
            return EntityLoad::Live(Box::new(LoadedEntity {
                uuid: common.uuid,
                data: EntData::Mob(Box::new(mob)),
                pos: common.feet,
                vel: common.vel,
                y_rot: common.y_rot,
                x_rot: common.x_rot,
                on_ground: common.on_ground,
                fire: common.fire,
                ticks_frozen: common.ticks_frozen,
                fall_distance: common.fall_distance,
                custom_name: common.custom_name,
                custom_name_visible: common.custom_name_visible,
                silent: common.silent,
                no_gravity: common.no_gravity,
                glowing: common.glowing,
                owner_uuid: None,
                permanently_invulnerable: common.permanently_invulnerable,
                invulnerable_time: common.invulnerable_time,
                portal_cooldown: common.portal_cooldown,
                tags: common.tags,
                first_tick: common.first_tick,
                acceleration_power: crate::entity::store::INITIAL_ACCELERATION_POWER,
            }));
        }
        // `EvokerFangs.readAdditionalSaveData` (`EvokerFangs`) —
        // `Warmup`; the owner reference is not resolved.
        "minecraft:evoker_fangs" => EntData::EvokerFangs {
            warmup: get_num(tag, "Warmup").unwrap_or(0.0) as i32,
            life: 22,
            sent_spike_event: false,
            owner: None,
        },
        // `ShulkerBullet` has no additional save data of its own; the store
        // keeps the runtime homing state.
        "minecraft:shulker_bullet" => EntData::ShulkerBullet {
            owner: None,
            target: None,
            move_dir: 0xFF,
            flight_steps: 0,
            td_x: 0.0,
            td_y: 0.0,
            td_z: 0.0,
        },
        // `WitherSkull` (transient; `dangerous` persists, the owner does not).
        "minecraft:wither_skull" => EntData::WitherSkull {
            owner: None,
            dangerous: tag.get_bool("dangerous").unwrap_or(false),
        },
        // `FishingHook.addAdditionalSaveData`/`readAdditionalSaveData` are
        // both empty (`FishingHook`): only the common `Entity`
        // fields persist. `luck`/`lureSpeed` are constructor-only, so a
        // loaded hook starts with 0/0 exactly like a plain
        // `new FishingHook(type, level)`.
        // `ItemFrame.readAdditionalSaveData` (`ItemFrame`):
        // `Item` (stack codec), `ItemRotation` (byte), `ItemDropChance`
        // (float), `Facing` (`Direction.LEGACY_ID_CODEC` = 3D data value),
        // `Invisible`, `Fixed` + `BlockAttachedEntity`'s `block_pos`.
        "minecraft:item_frame" | "minecraft:glow_item_frame" => {
            let glow = name == "minecraft:glow_item_frame";
            // `BlockAttachedEntity.readAdditionalSaveData`: a stored
            // `block_pos` is honoured only when it is within 16 blocks of
            // the entity position; otherwise the constructor's cell (the
            // position's block) stands — which is what a `/summon`
            // without `block_pos` relies on.
            let block_pos = hanging_cell(tag, common.feet);
            // `ItemStack.CODEC` on a missing/empty `Item` = EMPTY. The stack is kept whole, opaque
            // components included (`ItemFrame`); `setItem` → `copyWithCount(1)`
            // (`ItemFrame`) makes the count 1.
            let item = match tag.get_compound("Item") {
                Some(c) => match beichen_world::items_nbt::stack_from_nbt(c) {
                    Some(stack) => Some(ItemStack { count: 1, ..stack }),
                    None => return EntityLoad::Opaque,
                },
                None => None,
            };
            EntData::ItemFrame {
                glow,
                block_pos,
                // `ItemFrame.readAdditionalSaveData` (`ItemFrame`): `Facing` is a byte in the 3D legacy id
                // (`Direction.LEGACY_ID_CODEC`, `Direction`), `from3DDataValue` takes it mod 6.
                facing: get_num(tag, "Facing")
                    .map(|v| (v as i32).rem_euclid(6) as u8)
                    .unwrap_or(dir::SOUTH),
                item,
                rotation: get_num(tag, "ItemRotation")
                    .map(|b| (b as i32).rem_euclid(8))
                    .unwrap_or(0),
                invisible: get_bool(tag, "Invisible").unwrap_or(false),
                fixed: get_bool(tag, "Fixed").unwrap_or(false),
                drop_chance: get_num(tag, "ItemDropChance").map(|v| v as f32).unwrap_or(1.0),
            }
        }
        // `Painting.readAdditionalSaveData` (`Painting`):
        // `facing` uses `Direction.LEGACY_ID_CODEC_2D` (south/west/north/east
        // by 2D value) and `VariantUtils` stores the `variant` id string.
        "minecraft:painting" => {
            let block_pos = hanging_cell(tag, common.feet);
            // `Painting.readAdditionalSaveData` (`Painting`): `facing` is a byte in the 2D legacy id
            // (`LEGACY_ID_CODEC_2D`, `Direction`: 0 south, 1 west, 2 north, 3 east), `from2DDataValue` mod 4.
            let facing = match get_num(tag, "facing").map(|v| (v as i32).rem_euclid(4)).unwrap_or(0) {
                1 => dir::WEST,
                2 => dir::NORTH,
                3 => dir::EAST,
                _ => dir::SOUTH,
            };
            EntData::Painting {
                block_pos,
                facing,
                // `VariantUtils.readVariant` — the `variant` resource id
                // (an unknown/missing one keeps the registry's first entry,
                // which is what `Painting`'s constructor default resolves to).
                variant: tag
                    .get_str("variant")
                    .and_then(painting_variants::id_of)
                    .unwrap_or(0),
            }
        }
        // `LightningBolt` has no additional save data: the
        // strike state is runtime-only, so a loaded bolt starts exactly
        // like `new LightningBolt(type, level)`.
        // `LlamaSpit` has no additional save data: only the common
        // `Entity` fields persist (`Projectile` + `LlamaSpit` define no
        // save payload).
        "minecraft:llama_spit" => EntData::LlamaSpit { owner: None, life: 0 },
        // `Marker` has no save data (`Marker`).
        "minecraft:marker" => EntData::Marker,
        // `Display.readAdditionalSaveData` (`Display`) plus the
        // per-subclass payloads (`BlockDisplay`, `ItemDisplay`,
        // `TextDisplay`).
        "minecraft:block_display" | "minecraft:item_display" | "minecraft:text_display" => {
            let (translation, left_rotation, scale, right_rotation) = read_transformation(tag);
            let kind = match name.as_str() {
                "minecraft:block_display" => DisplayKind::Block(
                    tag.get("block_state")
                        .and_then(mc_data::block::block_state_from_tag)
                        .unwrap_or(mc_data::block::BlockState::AIR),
                ),
                "minecraft:item_display" => {
                    let stack = tag
                        .get_compound("item")
                        .and_then(beichen_world::items_nbt::stack_from_nbt);
                    let context = item_display_context_id(tag.get_str("item_display").unwrap_or("none"));
                    DisplayKind::Item(stack, context)
                }
                _ => DisplayKind::Text {
                    text: tag.get("text").and_then(|t| Text::from_nbt(t).ok()),
                    line_width: get_num(tag, "line_width").map(|v| v as i32).unwrap_or(200),
                    background: get_num(tag, "background").map(|v| v as i32).unwrap_or(1073741824),
                    text_opacity: get_num(tag, "text_opacity").map(|v| v as i8).unwrap_or(-1),
                    // `loadFlag` for shadow(1) / see_through(2) /
                    // default_background(4), then the alignment nibble.
                    style_flags: text_style_flags(tag),
                },
            };
            EntData::Display {
                kind: Box::new(kind),
                translation,
                scale,
                right_rotation,
                left_rotation,
                billboard: billboard_id(tag.get_str("billboard").unwrap_or("fixed")),
                brightness: read_brightness(tag.get("brightness")),
                view_range: get_num(tag, "view_range").map(|v| v as f32).unwrap_or(1.0),
                shadow_radius: get_num(tag, "shadow_radius").map(|v| v as f32).unwrap_or(0.0),
                shadow_strength: get_num(tag, "shadow_strength").map(|v| v as f32).unwrap_or(1.0),
                width: get_num(tag, "width").map(|v| v as f32).unwrap_or(0.0),
                height: get_num(tag, "height").map(|v| v as f32).unwrap_or(0.0),
                glow_color: get_num(tag, "glow_color_override").map(|v| v as i32).unwrap_or(-1),
                // `Mth.clamp(teleportDuration, 0, 59)`.
                pos_rot_interpolation_duration: get_num(tag, "teleport_duration")
                    .map(|v| v as i32)
                    .unwrap_or(0)
                    .clamp(0, 59),
                interpolation_start: get_num(tag, "start_interpolation").map(|v| v as i32).unwrap_or(0),
                interpolation_duration: get_num(tag, "interpolation_duration").map(|v| v as i32).unwrap_or(0),
            }
        },
        // `Interaction.readAdditionalSaveData`: width, height,
        // attack / interaction `PlayerAction {player, timestamp}` and
        // response.
        "minecraft:interaction" => EntData::Interaction {
            width: get_num(tag, "width").map(|v| v as f32).unwrap_or(1.0),
            height: get_num(tag, "height").map(|v| v as f32).unwrap_or(1.0),
            response: get_bool(tag, "response").unwrap_or(false),
            attack: read_player_action(tag.get_compound("attack")),
            interaction: read_player_action(tag.get_compound("interaction")),
        },
        // `EyeOfEnder.readAdditionalSaveData`: `Item` only (the
        // flight state is runtime; a loaded eye has no target).
        "minecraft:eye_of_ender" => EntData::EyeOfEnder {
            item: tag
                .get_compound("Item")
                .and_then(beichen_world::items_nbt::stack_from_nbt)
                .or_else(|| {
                    mc_data::item::Item::from_name("minecraft:ender_eye").map(|item| {
                        ItemStack { item, count: 1, patch: Default::default() }
                    })
                }),
            life: 0,
            target: None,
            survive_after_death: true,
        },
        // `OminousItemSpawner.readAdditionalSaveData`:
        // `item` (stack codec) + `spawn_item_after_ticks` (long).
        "minecraft:ominous_item_spawner" => EntData::OminousItemSpawner {
            item: tag
                .get_compound("item")
                .and_then(beichen_world::items_nbt::stack_from_nbt),
            spawn_item_after_ticks: tag.get_long("spawn_item_after_ticks").unwrap_or(0),
        },
        "minecraft:lightning_bolt" => EntData::Lightning {
            life: 2,
            visual_only: false,
            flashes: 1,
            seed: 0,
            cause: None,
            hit_entities: Vec::new(),
            blocks_set_on_fire: 0,
        },
        "minecraft:fishing_bobber" => EntData::FishingBobber {
            luck: 0,
            lure_speed: 0,
            life: 0,
            nibble: 0,
            time_until_lured: 0,
            time_until_hooked: 0,
            fish_angle: 0.0,
            open_water: true,
            out_of_water_time: 0,
            biting: false,
            state: crate::entity::store::FishHookState::Flying,
            hooked_in: None,
        },
        "minecraft:end_crystal" => EntData::Crystal(Box::new(crate::entity::crystal::CrystalData {
            beam_target: tag.get("beam_target").and_then(block_pos_from_tag),
            // `readAdditionalSaveData`: `getBooleanOr("ShowBottom", true)`
            // (`EndCrystal`).
            show_bottom: get_bool(tag, "ShowBottom").unwrap_or(true),
            saved_extras: unowned_extras(tag, &CRYSTAL_OWNED_SAVE_KEYS),
        })),
        // `EnderDragon.addAdditionalSaveData` (`EnderDragon`):
        // `DragonPhase`, `DragonDeathTime`, `sitting_damage_received` +
        // the `LivingEntity` health. The part entity ids are
        // re-reserved by the server's `add_loaded_entity` (parts are never
        // serialized — `EnderDragonPart.shouldBeSaved` false).
        "minecraft:ender_dragon" => EntData::Dragon(Box::new(crate::entity::dragon::DragonData {
            health: get_num(tag, "Health").unwrap_or(200.0) as f32,
            // `EnderDragon.defineSynchedData` defaults DATA_PHASE to
            // HOVERING (id 10) for a plain `/summon`; the fight's
            // `createNewDragon` overrides it to HOLDING_PATTERN.
            phase: get_num(tag, "DragonPhase").unwrap_or(10.0) as u8,
            // `readAdditionalSaveData` (`EnderDragon`):
            // `DragonDeathTime` (int, default 0) + `sitting_damage_received`
            // (float, default 0.0) — the sitting-phase damage accumulator.
            death_time: get_num(tag, "DragonDeathTime").unwrap_or(0.0) as i32,
            sitting_damage: get_num(tag, "sitting_damage_received").unwrap_or(0.0) as f32,
            // `Mob.readAdditionalSaveData` (`Mob`): `NoAI`.
            no_ai: get_bool(tag, "NoAI").unwrap_or(false),
            // Shared `LivingEntity`/`Mob` keys the dragon does not model
            // (`PersistenceRequired`, `attributes`, …) ride along verbatim.
            saved_extras: unowned_extras(tag, &DRAGON_OWNED_SAVE_KEYS),
            ..crate::entity::dragon::DragonData::default()
        })),
        // `DragonFireball` has no additional save data of its own.
        "minecraft:dragon_fireball" => EntData::DragonFireball { owner: None, life: 0 },
        // Same convention as the dragon fireball: the hurting-projectile
        // flight state rides the common motion; `Owner` is not resolved.
        "minecraft:small_fireball" => EntData::SmallFireball { owner: None, life: 0 },
        // `LargeFireball.readAdditionalSaveData` (`LargeFireball`):
        // `ExplosionPower` (byte, default 1).
        "minecraft:fireball" => EntData::LargeFireball {
            owner: None,
            explosion_power: get_num(tag, "ExplosionPower").unwrap_or(1.0) as i32,
            biden_blast: None,
        },
        _ => return EntityLoad::Opaque,
    };

    // Non-living kinds: `Pos` is the entity position; the store keeps the
    // physics center (feet + half height — `NonPlayerEntity::feet_pos`).
    let half_y = mc_physics::Kinematics::default_half_extents(&name).y;
    common.feet.y += half_y;
    // Block-attached entities re-derive their position from the attached
    // cell (`BlockAttachedEntity.readAdditionalSaveData` sets `pos` and
    // `recalculateBoundingBox` does `setPosRaw(center)`,
    // `BlockAttachedEntity`, `HangingEntity`), so
    // the saved `Pos` is ignored for them.
    if let Some(info) = crate::entity::hanging::HangingInfo::of(&data) {
        common.feet = crate::entity::hanging::center_of(
            &crate::entity::hanging::box_of_info(&info),
        );
    }
    common.first_tick = false;
    EntityLoad::Live(Box::new(LoadedEntity {
        uuid: common.uuid,
        data,
        pos: common.feet,
        vel: common.vel,
        y_rot: common.y_rot,
        x_rot: common.x_rot,
        on_ground: common.on_ground,
        fire: common.fire,
        ticks_frozen: common.ticks_frozen,
        fall_distance: common.fall_distance,
        custom_name: common.custom_name,
        custom_name_visible: common.custom_name_visible,
        silent: common.silent,
        no_gravity: common.no_gravity,
        glowing: common.glowing,
        owner_uuid: common.owner_uuid,
        permanently_invulnerable: common.permanently_invulnerable,
        invulnerable_time: common.invulnerable_time,
        portal_cooldown: common.portal_cooldown,
        tags: common.tags,
        first_tick: common.first_tick,
        // `AbstractHurtingProjectile.readAdditionalSaveData`: default 0.1.
        acceleration_power: get_num(tag, "acceleration_power")
            .unwrap_or(crate::entity::store::INITIAL_ACCELERATION_POWER),
    }))
}

/// Keys the common half of [`entity_to_nbt`] writes for every kind, plus
/// the tree writer's `Passengers` and the `LoadedEntity` runtime fields
/// [`entity_from_nbt`] reads for every kind (`Owner`, `acceleration_power`).
/// A preserved-extras capture must never carry them: the common writer runs
/// before the variant arm, and `entity_tree_to_nbt` overwrites `Passengers`
/// only while riders exist, so a stale copy would clobber live runtime
/// state or resurrect dead passengers.
const COMMON_SAVE_KEYS: [&str; 22] = [
    "id",
    "Pos",
    "Motion",
    "Rotation",
    "fall_distance",
    "Fire",
    "TicksFrozen",
    "Air",
    "OnGround",
    "Invulnerable",
    "invulnerable_time",
    "PortalCooldown",
    "UUID",
    "CustomName",
    "CustomNameVisible",
    "Silent",
    "NoGravity",
    "Glowing",
    "Tags",
    "Owner",
    "acceleration_power",
    "Passengers",
];

const CRYSTAL_OWNED_SAVE_KEYS: [&str; 2] = ["beam_target", "ShowBottom"];

/// Save keys the dragon arm owns (`EnderDragon` + its typed `NoAI`).
const DRAGON_OWNED_SAVE_KEYS: [&str; 5] =
    ["Health", "DragonPhase", "DragonDeathTime", "sitting_damage_received", "NoAI"];

/// Save keys the armor-stand arm owns (`ArmorStand` + `LivingEntity`
/// `Health`/`equipment`), legacy `HandItems`/`ArmorItems` included: they
/// load into `equipment`, so retaining them would resurrect cleared gear.
const ARMOR_STAND_OWNED_SAVE_KEYS: [&str; 11] = [
    "Invisible",
    "Small",
    "ShowArms",
    "DisabledSlots",
    "NoBasePlate",
    "Marker",
    "Health",
    "equipment",
    "Pose",
    "HandItems",
    "ArmorItems",
];

/// The unowned remainder of a loaded compound — every key neither the
/// common writer nor `owned` claims — kept verbatim for the save half
/// (the `MobData::saved_extras` pattern). `None` when nothing is left.
fn unowned_extras(tag: &Compound, owned: &[&str]) -> Option<Box<Compound>> {
    let mut extras = Compound::new();
    for (key, value) in tag.iter() {
        if !COMMON_SAVE_KEYS.contains(&key) && !owned.contains(&key) {
            extras.insert(key, value.clone());
        }
    }
    if extras.is_empty() {
        None
    } else {
        Some(Box::new(extras))
    }
}

/// Write preserved extras back. The filter runs again so a stale common,
/// passenger, or owned key can never clobber the live fields written
/// around this call; the variant arm's own writes land after it and win.
fn emit_saved_extras(tag: &mut Compound, extras: Option<&Compound>, owned: &[&str]) {
    let Some(extras) = extras else { return };
    for (key, value) in extras.iter() {
        if !COMMON_SAVE_KEYS.contains(&key) && !owned.contains(&key) {
            tag.insert(key, value.clone());
        }
    }
}

/// `Entity.saveWithoutId`'s `Passengers` (`Entity`): the entity's record, then each passenger that
/// serializes (`saveAsPassenger`), recursively. `lookup` resolves a passenger id to its live entity; an id it cannot
/// resolve (a player, which has no encode id, or a removed entity) is left out. A passenger whose UUID insert was
/// refused stays attached in vanilla and is written from its retained raw compound; newly mounted live passengers
/// that were not in the loaded order are appended.
pub fn entity_tree_to_nbt<'a>(e: &NonPlayerEntity, lookup: &dyn Fn(i32) -> Option<&'a NonPlayerEntity>) -> Compound {
    let mut tag = entity_to_nbt(e);
    let mut riders: Vec<Tag> = Vec::with_capacity(e.passenger_save_order.len().max(e.passengers.len()));
    let mut written = Vec::new();
    for entry in &e.passenger_save_order {
        match entry {
            PassengerSave::Live(id) if e.passengers.contains(id) => {
                if let Some(child) = lookup(*id) {
                    riders.push(Tag::Compound(entity_tree_to_nbt(child, lookup)));
                    written.push(*id);
                }
            }
            PassengerSave::Raw(raw) => riders.push(Tag::Compound(raw.clone())),
            PassengerSave::Live(_) => {}
        }
    }
    for &id in &e.passengers {
        if !written.contains(&id)
            && let Some(child) = lookup(id)
        {
            riders.push(Tag::Compound(entity_tree_to_nbt(child, lookup)));
        }
    }
    if !riders.is_empty() {
        tag.insert("Passengers", Tag::List(List::from_vec(riders)));
    }
    tag
}

/// `Entity.saveAsPassenger` + `saveWithoutId` for one live entity.
pub fn entity_to_nbt(e: &NonPlayerEntity) -> Compound {
    let mut tag = Compound::new();
    tag.put_str("id", e.kind.type_name());
    let feet = e.feet_pos();
    tag.insert("Pos", vec3_tag(feet));
    tag.insert("Motion", vec3_tag(e.vel));
    tag.insert("Rotation", rot_tag(e.y_rot, e.x_rot));
    tag.put_double("fall_distance", e.fall_distance as f64);
    tag.put_short("Fire", e.remaining_fire_ticks as i16);
    if e.ticks_frozen > 0 {
        tag.put_int("TicksFrozen", e.ticks_frozen);
    }
    tag.put_short("Air", air_supply_of(e) as i16);
    tag.put_bool("OnGround", e.on_ground);
    tag.put_bool("Invulnerable", e.permanently_invulnerable);
    // `Entity.addAdditionalSaveData` (`Entity`): written only while > 0.
    if e.invulnerable_time > 0 {
        tag.put_int("invulnerable_time", e.invulnerable_time);
    }
    tag.put_int("PortalCooldown", e.portal_cooldown);
    tag.insert("UUID", uuid_tag(e.uuid));
    if let Some(name) = &e.custom_name {
        tag.insert("CustomName", name.to_nbt());
    }
    if e.custom_name_visible {
        tag.put_bool("CustomNameVisible", true);
    }
    if e.silent {
        tag.put_bool("Silent", true);
    }
    if e.no_gravity {
        tag.put_bool("NoGravity", true);
    }
    if e.glowing {
        tag.put_bool("Glowing", true);
    }
    if !e.tags.is_empty() {
        tag.put_list(
            "Tags",
            List::from_vec(e.tags.iter().map(|t| Tag::String(t.clone())).collect()),
        );
    }
    match &e.data {
        // `AbstractBoat.addAdditionalSaveData` = leash data only
        // (`AbstractBoat`); chest boats add the container
        // (`AbstractChestBoat` → `addChestVehicleSaveData`).
        EntData::Boat(boat) => {
            // `AbstractBoat.addAdditionalSaveData` = leash data only
            // (`AbstractBoat`).
            if let Some(data) = &boat.leash {
                if let Some(t) = crate::entity::leash::leash_to_nbt(data, None) {
                    tag.insert("leash", t);
                }
            }
            if boat.is_chest() {
                // `addChestVehicleSaveData` (`ContainerEntity`):
                // the pending table (with its non-zero seed) OR the items.
                if let Some(table) = &boat.loot_table {
                    tag.put_str("LootTable", table.clone());
                    if boat.loot_table_seed != 0 {
                        tag.put_long("LootTableSeed", boat.loot_table_seed);
                    }
                } else {
                    tag.put_list(
                        "Items",
                        beichen_world::items_nbt::items_to_be(&boat.items),
                    );
                }
            }
        }
        // `AbstractMinecart.addAdditionalSaveData` +
        // `AbstractMinecartContainer` chest-vehicle data.
        EntData::Minecart(cart) => {
            if let Some(state) = cart.display_block.and_then(mc_data::block::BlockState::from_id) {
                tag.insert("DisplayState", mc_data::block::block_state_to_tag(state));
            }
            if cart.display_offset != cart.kind.default_display_offset() {
                tag.put_int("DisplayOffset", cart.display_offset);
            }
            // Vanilla stores `firstTick` itself under `HasTicked`
            // (`AbstractMinecart`).
            tag.put_bool("HasTicked", e.first_tick);
            tag.put_bool("FlippedRotation", cart.flipped);
            if cart.is_container() {
                // `addChestVehicleSaveData` (`ContainerEntity`).
                if let Some(table) = &cart.loot_table {
                    tag.put_str("LootTable", table.clone());
                    if cart.loot_table_seed != 0 {
                        tag.put_long("LootTableSeed", cart.loot_table_seed);
                    }
                } else {
                    tag.put_list(
                        "Items",
                        beichen_world::items_nbt::items_to_be(&cart.items),
                    );
                }
            }
            if cart.kind.is_furnace() {
                tag.put_double("PushX", cart.push_x);
                tag.put_double("PushZ", cart.push_z);
                tag.put_short("Fuel", cart.fuel as i16);
            }
            if matches!(cart.kind, crate::entity::vehicle::MinecartKind::Hopper) {
                tag.put_bool("Enabled", cart.enabled);
            }
            // `MinecartCommandBlock.addAdditionalSaveData`
            //  → `BaseCommandBlock.save`
            // (`BaseCommandBlock`).
            if let Some(cb) = cart.command_block.as_ref() {
                tag.put_str("Command", cb.command.clone());
                tag.put_int("SuccessCount", cb.success_count);
                if let Some(name) = &cb.custom_name {
                    tag.insert("CustomName", name.to_nbt());
                }
                tag.put_bool("TrackOutput", cb.track_output);
                if cb.track_output {
                    if let Some(out) = &cb.last_output {
                        tag.insert("LastOutput", out.to_nbt());
                    }
                }
                tag.put_bool("UpdateLastExecution", cb.update_last_execution);
                if cb.update_last_execution && cb.last_execution != -1 {
                    tag.put_long("LastExecution", cb.last_execution);
                }
            }
            // `MinecartSpawner.addAdditionalSaveData`
            //  → `BaseSpawner.save`
            // (`BaseSpawner`).
            if let Some(s) = cart.spawner.as_ref() {
                s.spawner.to_nbt(&mut tag);
            }
        }
        EntData::Item { stack, pickup_delay, age, thrower, target, health } => {
            tag.put_short("Health", *health as i16);
            tag.put_short("Age", *age as i16);
            tag.put_short("PickupDelay", *pickup_delay as i16);
            if let Some(t) = thrower {
                tag.insert("Thrower", uuid_tag(*t));
            }
            if let Some(t) = target {
                tag.insert("Owner", uuid_tag(*t));
            }
            if !stack.is_empty() {
                tag.insert("Item", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)));
            }
        }
        EntData::Orb { value, age, health, count, .. } => {
            tag.put_short("Health", *health as i16);
            tag.put_short("Age", *age as i16);
            tag.put_short("Value", *value as i16);
            tag.put_int("Count", *count);
        }
        EntData::Arrow { base_damage, crit, pickup, life, in_ground, in_ground_time, pierce, potion, potion_scale, fired_from_weapon, in_block_state, pickup_item, .. } => {
            tag.put_short("life", *life as i16);
            tag.put_byte("shake", *in_ground_time as i8);
            tag.put_bool("inGround", *in_ground);
            // `storeNullable("inBlockState", BlockState.CODEC, lastState)` (`AbstractArrow`).
            if let Some(id) = in_block_state {
                tag.insert("inBlockState", mc_data::block::block_state_to_tag(mc_data::block::BlockState(*id)));
            }
            tag.put_byte("pickup", *pickup as i8);
            tag.put_double("damage", *base_damage);
            tag.put_bool("crit", *crit);
            tag.put_byte("PierceLevel", *pierce as i8);
            if let Some(item) = pickup_item {
                tag.insert("item", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(item)));
            } else if let Some(p) = potion {
                let mut stack = tipped_arrow_stack(p);
                if (*potion_scale - 1.0).abs() > f32::EPSILON {
                    stack.patch.set(mc_data::components::POTION_DURATION_SCALE,
                        mc_protocol::item::DataComponent::Float(*potion_scale),
                    );
                }
                tag.insert("item", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(&stack)));
            }
            // `output.storeNullable("weapon", ItemStack.CODEC, firedFromWeapon)`
            // (`AbstractArrow`).
            if let Some(w) = fired_from_weapon {
                tag.insert("weapon", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(w)));
            }
        }
        EntData::Trident { base_damage, pickup, life, dealt, in_ground, stack, .. } => {
            tag.put_short("life", *life as i16);
            tag.put_byte("pickup", *pickup as i8);
            tag.put_double("damage", *base_damage);
            tag.put_bool("crit", false);
            tag.put_byte("PierceLevel", 0);
            tag.put_bool("inGround", *in_ground);
            tag.put_bool("DealtDamage", *dealt);
            // `Projectile.addAdditionalSaveData` (`Projectile`): the owner
            // UUID, so a chunk reload keeps the loyalty return's owner
            // (the `Throwable` arm above writes the same key).
            if let Some(owner_uuid) = e.owner_uuid.as_deref() {
                tag.insert("Owner", uuid_tag(*owner_uuid));
            }
            // `output.store("item", ItemStack.CODEC, this.pickupItemStack)` (`AbstractArrow`).
            tag.insert("item", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)));
        }
        EntData::FallingBlock {
            state,
            fall_damage_per_dist,
            max_damage,
            drop_item,
            hurt_entities,
            cancel_drop,
            fall_distance,
            ..
        } => {
            tag.insert(
                "BlockState",
                mc_data::block::block_state_to_tag(mc_data::block::BlockState(*state)),
            );
            // `FallingBlockEntity.Time` (its own tick counter) is not modelled
            // — omitted, so a reader defaults it to 0 exactly like a fresh
            // one; the `Entity` fall distance is written above.
            let _ = fall_distance;
            tag.put_bool("DropItem", *drop_item);
            tag.put_bool("HurtEntities", *hurt_entities);
            tag.put_bool("CancelDrop", *cancel_drop);
            tag.put_float("FallHurtAmount", *fall_damage_per_dist);
            tag.put_int("FallHurtMax", *max_damage);
        }
        EntData::Tnt { fuse, .. } => {
            tag.put_short("fuse", *fuse as i16);
            let state = mc_data::block::Block::from_name("minecraft:tnt")
                .map(|b| b.default_state())
                .unwrap_or(mc_data::block::BlockState::AIR);
            tag.insert("block_state", mc_data::block::block_state_to_tag(state));
        }
        EntData::Mob(mob) => {
            mob_to_nbt(mob, &mut tag);
            // The skeleton tracker runs before movement. On the tick it
            // leaves powder, the saved affliction already reads -1, but
            // the conversion countdown is cancelled by the next prologue.
            if matches!(mob.variant, super::living::MobVariant::Skeleton)
                && !e.is_in_powder_snow && mob.affliction_time >= 0
            {
                tag.put_int("FreezingTime", -1);
            }
        }
        EntData::Dragon(dragon) => {
            // Unowned shared `LivingEntity`/`Mob` keys first; the dragon's
            // own writes below land after them and win.
            emit_saved_extras(&mut tag, dragon.saved_extras.as_deref(), &DRAGON_OWNED_SAVE_KEYS);
            // `EnderDragon.addAdditionalSaveData` (`EnderDragon`).
            tag.put_int("DragonPhase", dragon.phase as i32);
            tag.put_int("DragonDeathTime", dragon.death_time);
            tag.put_float("sitting_damage_received", dragon.sitting_damage);
            tag.put_float("Health", dragon.health);
            // `Mob.addAdditionalSaveData` (`Mob`): `NoAI` only while set.
            if dragon.no_ai {
                tag.put_bool("NoAI", true);
            }
        }
        EntData::Crystal(crystal) => {
            // `EndCrystal.addAdditionalSaveData` (`EndCrystal`):
            // `beam_target` (nullable) + `ShowBottom` (always written).
            if let Some(t) = crystal.beam_target {
                tag.insert("beam_target", block_pos_to_tag(t));
            }
            tag.put_bool("ShowBottom", crystal.show_bottom);
            emit_saved_extras(&mut tag, crystal.saved_extras.as_deref(), &CRYSTAL_OWNED_SAVE_KEYS);
        }
        EntData::DragonFireball { .. } | EntData::SmallFireball { .. } => {
            // `AbstractHurtingProjectile.addAdditionalSaveData`.
            tag.put_double("acceleration_power", e.acceleration_power);
        }
        // `LargeFireball.addAdditionalSaveData`
        // (`LargeFireball`).
        EntData::LargeFireball { explosion_power, .. } => {
            tag.put_byte("ExplosionPower", *explosion_power as i8);
            tag.put_double("acceleration_power", e.acceleration_power);
        }
        // `EvokerFangs.addAdditionalSaveData` (`EvokerFangs`):
        // `Warmup`; the owner is an `EntityReference` UUID the port does not
        // persist (documented omission in `living.rs`).
        EntData::EvokerFangs { warmup, .. } => {
            tag.put_int("Warmup", *warmup);
        }
        // `ShulkerBullet` persists nothing of its own (`Projectile`'s
        // `Owner` is not resolved on load here).
        EntData::ShulkerBullet { .. } => {}
        // `WitherSkull` persists `dangerous`; the owner reference is not
        // resolved on load (same treatment as `Projectile`'s `Owner`).
        EntData::WitherSkull { dangerous, .. } => {
            if *dangerous {
                tag.put_bool("dangerous", true);
            }
            tag.put_double("acceleration_power", e.acceleration_power);
        }
        // `FishingHook.saveWithoutId` = `Projectile`/`Entity` only: no
        // additional save data (`FishingHook`).
        EntData::FishingBobber { .. } => {}
        // Kinds without a stored form (the caller does not reach here in
        // practice: they are only spawned at runtime).
        EntData::Throwable { stack, kind, accel, .. } => {
            tag.insert("Item", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)));
            if let Some(owner_uuid) = e.owner_uuid.as_deref() {
                tag.insert("Owner", uuid_tag(*owner_uuid));
            }
            // `AbstractHurtingProjectile.addAdditionalSaveData` (AbstractHurtingProjectile).
            if matches!(kind, ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge) {
                tag.put_double("acceleration_power", *accel);
            }
        }
        EntData::Firework { stack, shot_at_angle, .. } => {
            tag.insert("FireworksItem", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)));
            tag.insert("ShotAtAngle", Tag::Byte(i8::from(*shot_at_angle)));
        }
        EntData::MinecartTnt { fuse, .. } => {
            tag.put_int("fuse", *fuse);
        }
        EntData::AreaCloud { .. } => {}
        EntData::ArmorStand { invisible, marker, no_gravity, small, show_arms, no_base_plate, disabled_slots, health, last_hit: _, equipment, pose, saved_extras } => {
            // Unowned shared `LivingEntity` keys first; the stand's own
            // writes below land after them and win.
            emit_saved_extras(&mut tag, saved_extras.as_deref(), &ARMOR_STAND_OWNED_SAVE_KEYS);
            // `ArmorStand.addAdditionalSaveData` (`ArmorStand`): Invisible, Small, ShowArms,
            // DisabledSlots, NoBasePlate and the `Pose` compound are always written; Marker only
            // while set.
            tag.put_bool("Invisible", *invisible);
            tag.put_bool("Small", *small);
            tag.put_bool("ShowArms", *show_arms);
            tag.put_int("DisabledSlots", *disabled_slots);
            tag.put_bool("NoBasePlate", *no_base_plate);
            if *marker {
                tag.put_bool("Marker", true);
            }
            if *no_gravity {
                tag.put_bool("NoGravity", true);
            }
            // `LivingEntity.addAdditionalSaveData` (`LivingEntity`):
            // `putFloat("Health", getHealth())`.
            tag.put_float("Health", *health);
            // `LivingEntity`: `equipment` holds the non-empty slots by name.
            let mut equip = mc_nbt::Compound::new();
            for (i, stack) in equipment.iter().enumerate() {
                if stack.is_empty() {
                    continue;
                }
                if let Some(name) = super::living::equipment_slot_name(i) {
                    equip.insert(name, Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)));
                }
            }
            if !equip.is_empty() {
                tag.insert("equipment", Tag::Compound(equip));
            }
            // The pose codec omits body parts still at their default rotation.
            let mut pose_tag = mc_nbt::Compound::new();
            for (slot, key) in ARMOR_STAND_POSE_KEYS.into_iter().enumerate() {
                if pose[slot] != crate::entity::store::ARMOR_STAND_DEFAULT_POSE[slot] {
                    pose_tag.insert(key, Tag::List(float_list(pose[slot])));
                }
            }
            tag.insert("Pose", Tag::Compound(pose_tag));
        }
        // `LightningBolt.addAdditionalSaveData` writes nothing
        // (`LightningBolt`).
        EntData::Lightning { .. } => {}
        // `LlamaSpit` writes nothing either.
        EntData::LlamaSpit { .. } => {}
        // `Marker` has no additional save data.
        EntData::Marker => {}
        EntData::Display {
            kind,
            translation,
            scale,
            right_rotation,
            left_rotation,
            billboard,
            brightness,
            view_range,
            shadow_radius,
            shadow_strength,
            width,
            height,
            glow_color,
            pos_rot_interpolation_duration,
            interpolation_start,
            interpolation_duration,
        } => {
            // `Display.addAdditionalSaveData` (`Display`).
            let mut t = Compound::new();
            t.put_list("translation", float_list(*translation));
            t.put_list("left_rotation", float_list(*left_rotation));
            t.put_list("scale", float_list(*scale));
            t.put_list("right_rotation", float_list(*right_rotation));
            tag.put_compound("transformation", t);
            tag.put_str("billboard", billboard_name(*billboard));
            tag.put_int("interpolation_duration", *interpolation_duration);
            tag.put_int("teleport_duration", *pos_rot_interpolation_duration);
            if *interpolation_start != 0 {
                tag.put_int("start_interpolation", *interpolation_start);
            }
            tag.put_float("view_range", *view_range);
            tag.put_float("shadow_radius", *shadow_radius);
            tag.put_float("shadow_strength", *shadow_strength);
            tag.put_float("width", *width);
            tag.put_float("height", *height);
            tag.put_int("glow_color_override", *glow_color);
            if *brightness >= 0 {
                let mut b = Compound::new();
                // `Brightness.pack(block, sky)` = `block << 4 | sky`.
                b.put_int("block", *brightness >> 4);
                b.put_int("sky", *brightness & 15);
                tag.put_compound("brightness", b);
            }
            match &**kind {
                DisplayKind::Block(state) => {
                    // `BlockDisplay` stores the `block_state` codec.
                    tag.insert("block_state", mc_data::block::block_state_to_tag(*state));
                }
                DisplayKind::Item(stack, context) => {
                    if let Some(stack) = stack {
                        tag.put_compound("item", beichen_world::items_nbt::stack_to_nbt(stack));
                    }
                    if *context != 0 {
                        tag.put_str("item_display", item_display_context_name(*context));
                    }
                }
                DisplayKind::Text {
                    text,
                    line_width,
                    background,
                    text_opacity,
                    style_flags,
                } => {
                    if let Some(text) = text {
                        tag.insert("text", text.to_nbt());
                    }
                    tag.put_int("line_width", *line_width);
                    tag.put_int("background", *background);
                    tag.put_byte("text_opacity", *text_opacity);
                    // The style flags + alignment round-trip.
                    tag.put_byte("shadow", i8::from(*style_flags & 1 != 0));
                    tag.put_byte("see_through", i8::from(*style_flags & 2 != 0));
                    tag.put_byte("default_background", i8::from(*style_flags & 4 != 0));
                    let align = (*style_flags >> 3) & 3;
                    if align != 0 {
                        tag.put_str(
                            "alignment",
                            match align {
                                1 => "left",
                                2 => "right",
                                _ => "center",
                            },
                        );
                    }
                }
            }
        }
        EntData::Interaction { width, height, response, attack, interaction } => {
            // `Interaction.addAdditionalSaveData`.
            tag.put_float("width", *width);
            tag.put_float("height", *height);
            if let Some((player, ts)) = attack {
                let mut c = Compound::new();
                c.put_int_array("player", uuid_words(player));
                c.put_long("timestamp", *ts);
                tag.put_compound("attack", c);
            }
            if let Some((player, ts)) = interaction {
                let mut c = Compound::new();
                c.put_int_array("player", uuid_words(player));
                c.put_long("timestamp", *ts);
                tag.put_compound("interaction", c);
            }
            if *response {
                tag.put_bool("response", true);
            }
        }
        EntData::EyeOfEnder { item, .. } => {
            // `EyeOfEnder.addAdditionalSaveData`: `Item`.
            if let Some(stack) = item {
                tag.put_compound("Item", beichen_world::items_nbt::stack_to_nbt(stack));
            }
        }
        EntData::OminousItemSpawner { item, spawn_item_after_ticks } => {
            // `OminousItemSpawner.addAdditionalSaveData`.
            if let Some(stack) = item {
                tag.put_compound("item", beichen_world::items_nbt::stack_to_nbt(stack));
            }
            tag.put_long("spawn_item_after_ticks", *spawn_item_after_ticks);
        }
        EntData::Cushion { block_pos, color } => {
            // `Cushion.addAdditionalSaveData` (`Cushion`): `color`
            // as `DyeColor.CODEC`; `block_pos` as `BlockAttachedEntity` writes it.
            tag.put_str("color", dye_name(*color));
            tag.put_int_array("block_pos", vec![block_pos.x, block_pos.y, block_pos.z]);
        }
        EntData::LeashKnot { pos } => {
            // `BlockAttachedEntity.addAdditionalSaveData`
            // (`BlockAttachedEntity`): `block_pos` int array.
            tag.put_int_array("block_pos", vec![pos.x, pos.y, pos.z]);
        }
        EntData::ItemFrame {
            block_pos,
            facing,
            item,
            rotation,
            invisible,
            fixed,
            drop_chance,
            ..
        } => {
            // `ItemFrame.addAdditionalSaveData` (`ItemFrame`).
            if let Some(stack) = item {
                tag.put_compound("Item", beichen_world::items_nbt::stack_to_nbt(stack));
            }
            tag.put_byte("ItemRotation", *rotation as i8);
            tag.put_float("ItemDropChance", *drop_chance);
            // `ItemFrame.addAdditionalSaveData` (`ItemFrame`): the 3D legacy id as a byte.
            tag.put_byte("Facing", *facing as i8);
            tag.put_bool("Invisible", *invisible);
            if *fixed {
                tag.put_bool("Fixed", true);
            }
            tag.put_int_array("block_pos", vec![block_pos.x, block_pos.y, block_pos.z]);
        }
        EntData::Painting { block_pos, facing, variant } => {
            // `Painting.addAdditionalSaveData` (`Painting`).
            // `Painting.addAdditionalSaveData` (`Painting`): `facing` as the 2D legacy byte.
            let two_d = match *facing {
                dir::WEST => 1,
                dir::NORTH => 2,
                dir::EAST => 3,
                _ => 0,
            };
            tag.put_byte("facing", two_d);
            // `VariantUtils.writeVariant` — the `variant` resource id.
            if let Some((id, _, _, _)) = painting_variants::PAINTING_VARIANTS.get(*variant as usize) {
                tag.put_str("variant", *id);
            }
            tag.put_int_array("block_pos", vec![block_pos.x, block_pos.y, block_pos.z]);
        }
        // `Mannequin.addAdditionalSaveData`
        // (`Mannequin`): the
        // profile, the inverse `hidden_layers`
        // mask, the main arm, the validated
        // pose, the `immovable` knob and the
        // description pair (a non-default
        // description is stored; a hidden one
        // stores `hide_description` instead).
        EntData::Mannequin(m) => {
            tag.insert("profile", m.profile.to_nbt());
            tag.put_byte("hidden_layers", m.hidden_layers);
            tag.put_str(
                "main_hand",
                if m.main_hand == 0 { "left" } else { "right" },
            );
            tag.put_str(
                "pose",
                match m.pose {
                    1 => "fall_flying",
                    2 => "sleeping",
                    3 => "swimming",
                    5 => "crouching",
                    _ => "standing",
                },
            );
            if m.immovable {
                tag.put_bool("immovable", true);
            }
            if m.hide_description {
                tag.put_bool("hide_description", true);
            } else if m.raw_description
                != Text::translatable("entity.minecraft.mannequin.label")
            {
                tag.insert("description", m.raw_description.to_nbt());
            }
        }
    }
    tag
}

/// `Transformation.EXTENDED_CODEC` (`Transformation`): four float
/// lists; a missing/short one falls back to the identity value.
fn read_transformation(
    tag: &Compound,
) -> ([f32; 3], [f32; 4], [f32; 3], [f32; 4]) {
    let f3 = |key: &str, default: [f32; 3]| {
        let Some(Tag::List(list)) = tag.get(key) else { return default };
        let mut out = default;
        for (i, t) in list.iter().take(3).enumerate() {
            if let Some(v) = t.as_f64().map(|v| v as f32) {
                out[i] = v;
            }
        }
        out
    };
    let f4 = |key: &str, default: [f32; 4]| {
        let Some(Tag::List(list)) = tag.get(key) else { return default };
        let mut out = default;
        for (i, t) in list.iter().take(4).enumerate() {
            if let Some(v) = t.as_f64().map(|v| v as f32) {
                out[i] = v;
            }
        }
        out
    };
    let translation = f3("translation", [0.0, 0.0, 0.0]);
    let scale = f3("scale", [1.0, 1.0, 1.0]);
    let left_rotation = f4("left_rotation", [0.0, 0.0, 0.0, 1.0]);
    let right_rotation = f4("right_rotation", [0.0, 0.0, 0.0, 1.0]);
    // The transformation is nested under `transformation` when saved.
    if let Some(t) = tag.get_compound("transformation") {
        let inner = |c: &Compound| {
            (
                f3_from(c, "translation", translation),
                f4_from(c, "left_rotation", left_rotation),
                f3_from(c, "scale", scale),
                f4_from(c, "right_rotation", right_rotation),
            )
        };
        return inner(t);
    }
    (translation, left_rotation, scale, right_rotation)
}

fn f3_from(c: &Compound, key: &str, default: [f32; 3]) -> [f32; 3] {
    let Some(Tag::List(list)) = c.get(key) else { return default };
    let mut out = default;
    for (i, t) in list.iter().take(3).enumerate() {
        if let Some(v) = t.as_f64().map(|v| v as f32) {
            out[i] = v;
        }
    }
    out
}

fn f4_from(c: &Compound, key: &str, default: [f32; 4]) -> [f32; 4] {
    let Some(Tag::List(list)) = c.get(key) else { return default };
    let mut out = default;
    for (i, t) in list.iter().take(4).enumerate() {
        if let Some(v) = t.as_f64().map(|v| v as f32) {
            out[i] = v;
        }
    }
    out
}

/// `AbstractMinecart.readAdditionalSaveData` (`AbstractMinecart`)
/// for every cart shape: the display block/offset, `FlippedRotation`, the
/// container half (`readChestVehicleSaveData`, `ContainerEntity`)
/// and the furnace push/fuel. `MinecartTNT` reads the very same keys
/// (`MinecartTNT` calls `super`), so both variants share this.
fn minecart_save_data(tag: &Compound, cart: &mut crate::entity::vehicle::MinecartData) {
    cart.display_block = tag
        .get("DisplayState")
        .and_then(mc_data::block::block_state_from_tag)
        .map(|s| s.0);
    cart.display_offset =
        get_num(tag, "DisplayOffset").unwrap_or(cart.kind.default_display_offset() as f64) as i32;
    cart.flipped = get_bool(tag, "FlippedRotation").unwrap_or(false);
    if cart.is_container() {
        // `readChestVehicleSaveData` (`ContainerEntity`):
        // clear the stacks, read the pending table + seed, and only
        // read `Items` when no table is pending (a looted container
        // stores its items, an unopened one stores the table).
        let size = cart.kind.container_size();
        cart.loot_table = tag.get_str("LootTable").map(str::to_string);
        cart.loot_table_seed = get_num(tag, "LootTableSeed").unwrap_or(0.0) as i64;
        if cart.loot_table.is_none() {
            cart.items = beichen_world::items_nbt::items_from_be(tag, size);
        }
    }
    if cart.kind.is_furnace() {
        cart.push_x = get_num(tag, "PushX").unwrap_or(0.0);
        cart.push_z = get_num(tag, "PushZ").unwrap_or(0.0);
        cart.fuel = get_num(tag, "Fuel").unwrap_or(0.0) as i32;
    }
    if matches!(cart.kind, crate::entity::vehicle::MinecartKind::Hopper) {
        cart.enabled = get_bool(tag, "Enabled").unwrap_or(true);
    }
}

/// The `ArmorStandPose` codec's keys in `BodyPart` order
/// (`ArmorStand`).
const ARMOR_STAND_POSE_KEYS: [&str; 6] =
    ["Head", "Body", "LeftArm", "RightArm", "LeftLeg", "RightLeg"];

/// `Rotations(float x, float y, float z)` (`Rotations`): each
/// component is reduced `% 360` and a non-finite one reads 0, so the wire
/// floats are canonical before they are stored.
fn rotations(parts: [f32; 3]) -> [f32; 3] {
    parts.map(|v| if v.is_finite() { v % 360.0 } else { 0.0 })
}

/// `ArmorStand.ArmorStandPose.CODEC` (`ArmorStand`): a compound
/// whose `Head`/`Body`/`LeftArm`/`RightArm`/`LeftLeg`/`RightLeg` keys are
/// `Codec.FLOAT.listOf()` triples (`Rotations`), each absent part
/// keeping its `ArmorStandPose.DEFAULT` value.
fn armor_stand_pose_from(tag: &Compound) -> [[f32; 3]; 6] {
    let mut pose = crate::entity::store::ARMOR_STAND_DEFAULT_POSE;
    let Some(p) = tag.get_compound("Pose") else { return pose };
    for (slot, key) in ARMOR_STAND_POSE_KEYS.into_iter().enumerate() {
        let Some(list) = p.get_list(key) else { continue };
        // `Codec.FLOAT.listOf()` + `Util.fixedSize(…, 3)`: a list that is not
        // exactly three floats fails the decode and leaves the default.
        if list.len() != 3 {
            continue;
        }
        let mut parts = [0.0f32; 3];
        let mut ok = true;
        for (i, out) in parts.iter_mut().enumerate() {
            match list.get(i).and_then(|t| t.as_f64()) {
                Some(v) => *out = v as f32,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            pose[slot] = rotations(parts);
        }
    }
    pose
}

/// A `Codec.FLOAT.listOf()` value.
fn float_list<const N: usize>(v: [f32; N]) -> List {
    List::from_vec(v.iter().map(|f| Tag::Float(*f)).collect())
}

/// `Display.BillboardConstraints` ids (`Display`).
fn billboard_id(name: &str) -> u8 {
    match name {
        "vertical" => 1,
        "horizontal" => 2,
        "center" => 3,
        _ => 0,
    }
}

fn billboard_name(id: u8) -> &'static str {
    match id {
        1 => "vertical",
        2 => "horizontal",
        3 => "center",
        _ => "fixed",
    }
}

/// `ItemDisplayContext.BY_ID` name ↔ id (`ItemDisplayContext`).
fn item_display_context_id(name: &str) -> u8 {
    match name {
        "thirdperson_lefthand" => 1,
        "thirdperson_righthand" => 2,
        "firstperson_lefthand" => 3,
        "firstperson_righthand" => 4,
        "head" => 5,
        "gui" => 6,
        "ground" => 7,
        "fixed" => 8,
        _ => 0,
    }
}

fn item_display_context_name(id: u8) -> &'static str {
    match id {
        1 => "thirdperson_lefthand",
        2 => "thirdperson_righthand",
        3 => "firstperson_lefthand",
        4 => "firstperson_righthand",
        5 => "head",
        6 => "gui",
        7 => "ground",
        8 => "fixed",
        _ => "none",
    }
}

/// `Display`'s `brightness` codec (`{block, sky}`) → the packed int
/// (`Brightness.pack` = `block << 4 | sky`).
fn read_brightness(tag: Option<&Tag>) -> i32 {
    let Some(Tag::Compound(c)) = tag else { return -1 };
    let block = c.get_int("block").unwrap_or(-1);
    let sky = c.get_int("sky").unwrap_or(-1);
    if block < 0 && sky < 0 {
        return -1;
    }
    (block.max(0) << 4) | sky.max(0)
}

/// `TextDisplay.loadFlag` for shadow(1) / see_through(2) /
/// default_background(4) plus the alignment bits.
fn text_style_flags(tag: &Compound) -> i8 {
    let mut flags: i8 = 0;
    if get_bool(tag, "shadow").unwrap_or(true) {
        flags |= 1;
    }
    if get_bool(tag, "see_through").unwrap_or(false) {
        flags |= 2;
    }
    if get_bool(tag, "default_background").unwrap_or(false) {
        flags |= 4;
    }
    let align = match tag.get_str("alignment").unwrap_or("center") {
        "left" => 1,
        "right" => 2,
        _ => 0,
    };
    flags | (align << 3)
}

/// `Interaction.PlayerAction.CODEC` (`Interaction`):
/// `{player: uuid, timestamp: long}`.
fn read_player_action(c: Option<&Compound>) -> Option<(Uuid, i64)> {
    let c = c?;
    let player = read_uuid(c.get("player"))?;
    Some((player, c.get_long("timestamp").unwrap_or(0)))
}

/// `UUIDUtil.CODEC` — the four big-endian ints of the uuid.
fn uuid_words(uuid: &Uuid) -> Vec<i32> {
    let v = uuid.as_u128();
    vec![
        (v >> 96) as u32 as i32,
        (v >> 64) as u32 as i32,
        (v >> 32) as u32 as i32,
        v as u32 as i32,
    ]
}
/// `AreaEffectCloud.setPotionContents(input.read("potion_contents", PotionContents.CODEC))` (`AreaEffectCloud`):
/// the root `potion_contents` compound is the same codec as the `minecraft:potion_contents` component, so it is read through a
/// stack carrying that component; the effects are `PotionContents.forEachEffect`'s (`consumables::potion_contents_effects`).
/// Absent or unreadable is no effects (`PotionContents.EMPTY`).
fn area_cloud_effects(tag: &Compound) -> Vec<mc_rules::effects::MobEffectInstance> {
    let Some(pc) = tag.get_compound("potion_contents") else {
        return Vec::new();
    };
    let mut comps = Compound::new();
    comps.insert("minecraft:potion_contents", Tag::Compound(pc.clone()));
    let mut stack = Compound::new();
    stack.put_str("id", "minecraft:potion");
    stack.insert("components", Tag::Compound(comps));
    let Some(s) = beichen_world::items_nbt::stack_from_nbt(&stack) else {
        return Vec::new();
    };
    let Some(mc_protocol::item::DataComponent::PotionContents(contents)) = s.patch.get(mc_data::components::POTION_CONTENTS) else {
        return Vec::new();
    };
    // The conversion `server/src/gameplay/items.rs` (`wire_potion_contents`, `wire_effect_instance`) makes: the potion id is a
    // `minecraft:potion` entry, and each custom effect is a `MobEffect.STREAM_CODEC` id (holderRegistry, no +1).
    let rules = mc_rules::consumables::PotionContents {
        potion: contents.potion.and_then(|id| mc_data::registry::entry_name("minecraft:potion", id).map(str::to_string)),
        custom_color: contents.custom_color,
        custom_effects: contents
            .custom_effects
            .iter()
            .filter_map(|w| {
                let eff = mc_rules::effects::MobEffect::from_id(w.effect as u16)?;
                Some(mc_rules::effects::MobEffectInstance::with_details(eff, w.duration, w.amplifier, w.ambient, w.show_particles, w.show_icon))
            })
            .collect(),
        custom_name: contents.custom_name.clone(),
    };
    mc_rules::consumables::potion_contents_effects(&rules)
}

/// `BlockAttachedEntity.readAdditionalSaveData`: the stored
/// `block_pos` when it is within 16 blocks of the entity position, else
/// the position's own block (`BlockPos.containing`, which vanilla leaves
/// in place because the constructor already set it).
fn hanging_cell(tag: &Compound, feet: Vec3) -> BlockPos {
    if let Some(arr) = tag.get_int_array("block_pos") {
        if arr.len() == 3 {
            let stored = BlockPos::new(arr[0], arr[1], arr[2]);
            let dx = stored.x as f64 + 0.5 - feet.x;
            let dy = stored.y as f64 + 0.5 - feet.y;
            let dz = stored.z as f64 + 0.5 - feet.z;
            // `storedPos.closerThan(this.blockPosition(), 16.0)`.
            if dx * dx + dy * dy + dz * dz < 16.0 * 16.0 {
                return stored;
            }
        }
    }
    BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    )
}

/// `DyeColor` serialized names in id order (`DyeColor`, `DyeColor.CODEC`).
const DYE_NAMES: [&str; 16] = [
    "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray",
    "light_gray", "cyan", "purple", "blue", "brown", "green", "red", "black",
];

/// `DyeColor.getSerializedName` for a `DyeColor` id (`& 15`, ids are 0..=15).
fn dye_name(id: u8) -> &'static str {
    DYE_NAMES[(id & 15) as usize]
}

/// `DyeColor.CODEC` decode: a serialized name to its `DyeColor` id.
fn dye_id_of(name: &str) -> Option<u8> {
    DYE_NAMES.iter().position(|n| *n == name).map(|i| i as u8)
}

/// Common `Entity` fields lifted out of the load branch.
struct CommonFields {
    uuid: Uuid,
    feet: Vec3,
    vel: Vec3,
    y_rot: f32,
    x_rot: f32,
    on_ground: bool,
    fire: i32,
    ticks_frozen: i32,
    fall_distance: f64,
    custom_name: Option<Text>,
    custom_name_visible: bool,
    silent: bool,
    no_gravity: bool,
    glowing: bool,
    owner_uuid: Option<Uuid>,
    permanently_invulnerable: bool,
    invulnerable_time: i32,
    portal_cooldown: i32,
    tags: Vec<String>,
    first_tick: bool,
}

/// `LivingEntity.airSupply` when the entity models one
/// (`NonPlayerEntity::full_meta` writes 300 for everything else).
fn air_supply_of(e: &NonPlayerEntity) -> i32 {
    match &e.data {
        EntData::Mob(mob) => mob.living.air_supply,
        _ => 300,
    }
}

/// `NbtUtils.writeBlockPos`-style list `[x, y, z]` (the port stores `Pos`
/// the same way — `chunkgen::generated_entities`).
fn block_pos_to_tag(p: mc_data::math::BlockPos) -> Tag {
    Tag::List(mc_nbt::List::from_vec(vec![
        Tag::Int(p.x),
        Tag::Int(p.y),
        Tag::Int(p.z),
    ]))
}

/// Inverse of [`block_pos_to_tag`] (`NbtUtils.readBlockPos`, lenient on the
/// numeric width).
fn block_pos_from_tag(tag: &Tag) -> Option<mc_data::math::BlockPos> {
    let Tag::List(list) = tag else { return None };
    if list.len() != 3 {
        return None;
    }
    let num = |t: &Tag| match t {
        Tag::Int(v) => Some(*v),
        Tag::Short(v) => Some(*v as i32),
        Tag::Long(v) => Some(*v as i32),
        Tag::Double(v) => Some(*v as i32),
        Tag::Float(v) => Some(*v as i32),
        _ => None,
    };
    Some(mc_data::math::BlockPos::new(
        num(list.get(0)?)?,
        num(list.get(1)?)?,
        num(list.get(2)?)?,
    ))
}

/// `AbstractArrow.getDefaultPickupItem` for a trident: `new ItemStack(Items.TRIDENT)`
/// (`ThrownTrident.getDefaultPickupItem`, `ThrownTrident`). Used when a saved
/// trident has no `item` entry.
pub fn default_trident_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:trident").unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: mc_protocol::item::DataComponentPatch::default(),
    }
}

/// The stack a normal arrow would carry for a tipped arrow's potion
/// contents (`Arrow.getPickupItemStackOrigin` default = one arrow).
fn tipped_arrow_stack(potion: &mc_protocol::item::PotionContents) -> ItemStack {
    let mut stack = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:tipped_arrow")
            .or_else(|| mc_data::item::Item::from_name("minecraft:arrow"))
            .unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: mc_protocol::item::DataComponentPatch::default(),
    };
    stack
        .patch
        .set(mc_data::components::POTION_CONTENTS, mc_protocol::item::DataComponent::PotionContents(potion.clone()));
    stack
}

// ---------------------------------------------------------------------------
// Small NBT helpers (the 26.1 codecs over NbtOps)
// ---------------------------------------------------------------------------

/// Numeric read tolerant of the short/int narrowing vanilla applies
/// (`getIntOr` accepts shorter tags).
pub fn get_num(c: &Compound, key: &str) -> Option<f64> {
    c.get(key).and_then(|t| t.as_f64())
}

/// `getBooleanOr` — a NBT byte.
pub fn get_bool(c: &Compound, key: &str) -> Option<bool> {
    match c.get(key)? {
        Tag::Byte(b) => Some(*b != 0),
        Tag::Int(i) => Some(*i != 0),
        _ => None,
    }
}

/// `Vec3.CODEC` over NBT (`Codec.DOUBLE.listOf()`).
pub fn read_vec3(tag: Option<&Tag>) -> Option<Vec3> {
    let list = tag?.as_list()?;
    if list.len() < 3 {
        return None;
    }
    Some(Vec3::new(
        list.get(0)?.as_f64()?,
        list.get(1)?.as_f64()?,
        list.get(2)?.as_f64()?,
    ))
}

/// `Vec3.CODEC` encode — a list of three doubles.
pub fn vec3_tag(v: Vec3) -> Tag {
    Tag::List(List::from_vec(vec![
        Tag::Double(v.x),
        Tag::Double(v.y),
        Tag::Double(v.z),
    ]))
}

/// `Vec2.CODEC` over NBT (`Codec.FLOAT.listOf()`): `(yRot, xRot)`.
pub fn read_rot(tag: Option<&Tag>) -> Option<(f32, f32)> {
    let list = tag?.as_list()?;
    if list.len() < 2 {
        return None;
    }
    Some((list.get(0)?.as_f64()? as f32, list.get(1)?.as_f64()? as f32))
}

pub fn rot_tag(y_rot: f32, x_rot: f32) -> Tag {
    Tag::List(List::from_vec(vec![Tag::Float(y_rot), Tag::Float(x_rot)]))
}

/// `UUIDUtil.CODEC` = `Codec.INT_STREAM` → `[I; a, b, c, d]` (a string and a
/// list of ints are accepted for older data).
pub fn read_uuid(tag: Option<&Tag>) -> Option<Uuid> {
    match tag? {
        Tag::IntArray(v) if v.len() == 4 => Some(Uuid::from_u128(
            ((v[0] as u32 as u128) << 96)
                | ((v[1] as u32 as u128) << 64)
                | ((v[2] as u32 as u128) << 32)
                | (v[3] as u32 as u128),
        )),
        Tag::String(s) => Uuid::parse_str(s).ok(),
        Tag::List(list) if list.len() == 4 => {
            let mut words = [0u32; 4];
            for (i, w) in words.iter_mut().enumerate() {
                *w = list.get(i)?.as_f64()? as u32;
            }
            Some(Uuid::from_u128(
                ((words[0] as u128) << 96)
                    | ((words[1] as u128) << 64)
                    | ((words[2] as u128) << 32)
                    | words[3] as u128,
            ))
        }
        _ => None,
    }
}

pub fn uuid_tag(uuid: Uuid) -> Tag {
    let w = uuid.as_u128();
    Tag::IntArray(vec![
        (w >> 96) as u32 as i32,
        (w >> 64) as u32 as i32,
        (w >> 32) as u32 as i32,
        w as u32 as i32,
    ])
}

/// `TAG_LIST_CODEC` — a list of strings.
fn read_tags(c: &Compound) -> Vec<String> {
    c.get_list("Tags")
        .map(|l| l.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// `EntityType` name for a kind (`EntityKind::type_name`, kept here so the
/// load/save pair uses one source).
pub fn id_of(kind: EntityKind) -> &'static str {
    kind.type_name()
}

/// `mob_type_name` re-export for callers matching loaded ids to types.
pub fn mob_name(type_id: u16) -> &'static str {
    mob_type_name(type_id)
}

/// Which `ThrowableKind` a stored id maps to (throwables are spawn-only in
/// this build; used by tests).
pub fn throwable_kind_of(name: &str) -> Option<ThrowableKind> {
    match name {
        "minecraft:snowball" => Some(ThrowableKind::Snowball),
        "minecraft:egg" => Some(ThrowableKind::Egg),
        "minecraft:ender_pearl" => Some(ThrowableKind::EnderPearl),
        "minecraft:splash_potion" => Some(ThrowableKind::ThrownPotion),
        "minecraft:lingering_potion" => Some(ThrowableKind::LingeringPotion),
        "minecraft:experience_bottle" => Some(ThrowableKind::ThrownExpBottle),
        "minecraft:wind_charge" => Some(ThrowableKind::WindCharge),
        "minecraft:ice_ball" => Some(ThrowableKind::IceBall),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::dragon::DragonData;

    /// A server-shaped `NonPlayerEntity` with default bookkeeping around `data`.
    fn entity(data: EntData) -> NonPlayerEntity {
        NonPlayerEntity {
            eid: 1,
            uuid: Uuid::nil(),
            kind: data.kind(),
            data,
            random: mc_random::GameRng::stream(0, 1),
            pos: Vec3::default(),
            vel: Vec3::default(),
            level: beichen_world::LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: crate::entity::store::INITIAL_ACCELERATION_POWER,
            passengers: Vec::new(),
            passenger_save_order: Vec::new(),
            vehicle: None,
            meta_dirty: Vec::new(),
            meta_rev: 0,
            removed: false,
            spawn_data: 0,
            tick_count: 0,
            remaining_fire_ticks: 0,
            fire_bit_sent: false,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            first_tick: true,
            item_last_move: None,
            last_known_speed: mc_data::math::Vec3::ZERO,
            last_known_position: None,
            recent_kinetic_enemies: Default::default(),
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            custom_name: None,
            custom_name_visible: false,
            silent: false,
            no_gravity: false,
            glowing: false,
            collidable: true,
            permanently_invulnerable: false,
            invulnerable_time: 0,
            portal_cooldown: 0,
            portal_process: None,
            tags: Vec::new(),
            check_interval: 0,
        }
    }

    #[test]
    fn crystal_preserves_opaque_fields_without_synthesizing_an_animation_clock() {
        let crystal = crate::entity::crystal::CrystalData::new(Some(BlockPos::new(1, 80, 2)), true);
        let mut original = entity_to_nbt(&entity(EntData::Crystal(Box::new(crystal))));
        assert!(original.get("Time").is_none());
        original.put_long("Time", 9_007_199_254_740_993);
        original.put_str("pack:marker", "one");
        let EntityLoad::Live(loaded) = entity_from_nbt(&original) else { panic!("expected crystal") };
        let EntData::Crystal(mut crystal) = loaded.data else { panic!("expected crystal") };
        crystal.beam_target = None;
        crystal.show_bottom = false;
        let saved = entity_to_nbt(&entity(EntData::Crystal(crystal)));
        assert_eq!(saved.get("Time"), original.get("Time"));
        assert_eq!(saved.get_str("pack:marker"), Some("one"));
        assert!(saved.get("beam_target").is_none());
        assert_eq!(get_bool(&saved, "ShowBottom"), Some(false));
    }

    fn load_dragon(tag: &Compound) -> DragonData {
        match entity_from_nbt(tag) {
            EntityLoad::Live(loaded) => match loaded.data {
                EntData::Dragon(d) => *d,
                other => panic!("expected dragon, got {:?}", other.kind()),
            },
            _ => panic!("dragon NBT did not load live"),
        }
    }

    /// `EnderDragon.addAdditionalSaveData`/`readAdditionalSaveData`
    /// (`EnderDragon`): `DragonPhase`, `DragonDeathTime`
    /// and `sitting_damage_received` must survive a save → load → save
    /// round-trip, and load with the vanilla defaults when absent.
    #[test]
    fn dragon_save_round_trips_phase_death_time_and_sitting_damage() {
        let mut d = DragonData::default();
        d.phase = 2;
        d.death_time = 157;
        d.sitting_damage = 42.5;
        d.health = 123.0;
        let tag = entity_to_nbt(&entity(EntData::Dragon(Box::new(d))));
        assert_eq!(get_num(&tag, "DragonPhase"), Some(2.0));
        assert_eq!(get_num(&tag, "DragonDeathTime"), Some(157.0));
        assert_eq!(get_num(&tag, "sitting_damage_received"), Some(42.5));

        let loaded = load_dragon(&tag);
        assert_eq!(loaded.phase, 2);
        assert_eq!(loaded.death_time, 157);
        assert_eq!(loaded.sitting_damage, 42.5);
        assert_eq!(loaded.health, 123.0);

        // Re-save the decoded entity: every key keeps its value.
        let tag2 = entity_to_nbt(&entity(EntData::Dragon(Box::new(loaded))));
        for key in ["DragonPhase", "DragonDeathTime", "sitting_damage_received", "Health"] {
            assert_eq!(get_num(&tag2, key), get_num(&tag, key), "{key}");
        }
    }

    /// `AbstractArrow.addAdditionalSaveData` writes `inBlockState` with `BlockState.CODEC` only when the
    /// arrow has a last state (`storeNullable`, `AbstractArrow`), and reads it back
    /// (`AbstractArrow`). The 26.2 `{Name, Properties}` map still loads.
    #[test]
    fn arrow_in_block_state_round_trips_with_the_26_3_codec() {
        let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
        let mut stuck = Compound::new();
        stuck.put_str("id", "minecraft:arrow");
        stuck.put_byte("inGround", 1);
        stuck.insert("inBlockState", Tag::String("minecraft:stone".into()));
        let EntityLoad::Live(loaded) = entity_from_nbt(&stuck) else { panic!("arrow loads") };
        let id = match &loaded.data {
            EntData::Arrow { in_block_state, .. } => *in_block_state,
            _ => panic!("arrow"),
        };
        assert_eq!(id, Some(stone.0));
        let saved = entity_to_nbt(&entity(loaded.data));
        assert!(matches!(saved.get("inBlockState"), Some(Tag::String(s)) if s == "minecraft:stone"));

        let mut legacy = Compound::new();
        legacy.put_str("id", "minecraft:arrow");
        legacy.put_byte("inGround", 1);
        let mut props = Compound::new();
        props.put_str("Name", "minecraft:stone");
        legacy.insert("inBlockState", Tag::Compound(props));
        let EntityLoad::Live(legacy_loaded) = entity_from_nbt(&legacy) else { panic!("arrow loads") };
        assert!(matches!(legacy_loaded.data, EntData::Arrow { in_block_state: Some(id), .. } if id == stone.0));

        // A fresh arrow never hit a block: no key is written (`storeNullable`).
        let mut fresh = Compound::new();
        fresh.put_str("id", "minecraft:arrow");
        let EntityLoad::Live(fresh_loaded) = entity_from_nbt(&fresh) else { panic!("arrow loads") };
        assert!(entity_to_nbt(&entity(fresh_loaded.data)).get("inBlockState").is_none());
    }

    /// `input.getIntOr("DragonDeathTime", 0)` and
    /// `input.getFloatOr("sitting_damage_received", 0.0F)`
    /// (`EnderDragon`).
    #[test]
    fn dragon_load_defaults_when_keys_absent() {
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:ender_dragon");
        let d = load_dragon(&tag);
        assert_eq!(d.phase, 10); // DATA_PHASE default (HOVERING)
        assert_eq!(d.death_time, 0);
        assert_eq!(d.sitting_damage, 0.0);
        assert!(!d.no_ai);
        assert!(d.saved_extras.is_none());
    }

    /// The dragon and armor stand are specialized variants that model
    /// neither the shared `LivingEntity`/`Mob` half (`attributes`,
    /// `active_effects`, `HurtTime`, `CanPickUpLoot`, …) nor — for the
    /// dragon — `PersistenceRequired`: those unowned keys ride along
    /// verbatim on a load → save round-trip (the four-boot save gate's
    /// vanilla dragon/stand), typed `NoAI` is owned by the dragon, and
    /// common/`Passengers` keys never resurrect into the save.
    #[test]
    fn dragon_and_armor_stand_preserve_unowned_shared_living_nbt() {
        fn attr(id: &str, base: f64) -> Tag {
            let mut c = Compound::new();
            c.put_str("id", id);
            c.put_double("base", base);
            Tag::Compound(c)
        }

        let dragon_attrs = List::from_vec(vec![
            attr("minecraft:generic.max_health", 200.0),
            attr("minecraft:generic.armor", 0.0),
            attr("minecraft:generic.knockback_resistance", 1.0),
        ]);
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:ender_dragon");
        tag.insert("Pos", vec3_tag(Vec3::new(1.0, 96.0, 2.0)));
        tag.put_float("Health", 150.0);
        tag.put_int("DragonPhase", 3);
        tag.put_bool("NoAI", true);
        tag.put_bool("PersistenceRequired", true);
        tag.put_bool("CanPickUpLoot", false);
        tag.put_short("HurtTime", 4);
        tag.insert("attributes", Tag::List(dragon_attrs.clone()));
        tag.insert(
            "Passengers",
            Tag::List(List::from_vec(vec![Tag::Compound(Compound::new())])),
        );

        let d = load_dragon(&tag);
        assert!(d.no_ai);
        assert!(
            d.saved_extras
                .as_deref()
                .is_some_and(|e| e.get("Passengers").is_none() && e.get("Pos").is_none()),
            "common/passenger keys are excluded at capture"
        );
        let saved = entity_to_nbt(&entity(EntData::Dragon(Box::new(d))));
        assert_eq!(get_bool(&saved, "NoAI"), Some(true));
        assert_eq!(get_bool(&saved, "PersistenceRequired"), Some(true));
        assert_eq!(get_bool(&saved, "CanPickUpLoot"), Some(false));
        assert_eq!(get_num(&saved, "HurtTime"), Some(4.0));
        assert_eq!(saved.get("attributes"), Some(&Tag::List(dragon_attrs.clone())), "dragon attributes");
        assert!(saved.get("Passengers").is_none(), "stale passengers must not resurrect");
        assert_ne!(saved.get("Pos"), tag.get("Pos"), "Pos is the live entity's, not the loaded tag's");
        assert_eq!(get_num(&saved, "Health"), Some(150.0));

        // Second round-trip is stable.
        let d2 = load_dragon(&saved);
        assert!(d2.no_ai);
        let saved2 = entity_to_nbt(&entity(EntData::Dragon(Box::new(d2))));
        assert_eq!(saved2.get("attributes"), Some(&Tag::List(dragon_attrs)));
        assert_eq!(get_bool(&saved2, "PersistenceRequired"), Some(true));

        // Armor stand: its three original attribute values survive the save.
        let stand_attrs = List::from_vec(vec![
            attr("minecraft:generic.max_health", 20.0),
            attr("minecraft:generic.armor", 0.0),
            attr("minecraft:generic.armor_toughness", 0.0),
        ]);
        let mut stag = Compound::new();
        stag.put_str("id", "minecraft:armor_stand");
        stag.put_float("Health", 18.0);
        stag.put_bool("ShowArms", true);
        stag.put_short("HurtTime", 2);
        stag.insert("attributes", Tag::List(stand_attrs.clone()));
        stag.insert(
            "Passengers",
            Tag::List(List::from_vec(vec![Tag::Compound(Compound::new())])),
        );

        let EntityLoad::Live(loaded) = entity_from_nbt(&stag) else { panic!("armor stand loads") };
        let saved_stand = entity_to_nbt(&entity(loaded.data));
        assert_eq!(saved_stand.get("attributes"), Some(&Tag::List(stand_attrs.clone())), "stand attributes");
        assert_eq!(get_num(&saved_stand, "HurtTime"), Some(2.0));
        assert_eq!(get_num(&saved_stand, "Health"), Some(18.0), "owned Health wins");
        assert_eq!(get_bool(&saved_stand, "ShowArms"), Some(true));
        assert!(saved_stand.get("Passengers").is_none(), "stale passengers must not resurrect");

        let EntityLoad::Live(reloaded) = entity_from_nbt(&saved_stand) else { panic!("armor stand reloads") };
        let resaved = entity_to_nbt(&entity(reloaded.data));
        assert_eq!(resaved.get("attributes"), Some(&Tag::List(stand_attrs)));
    }

    /// A `ItemStack.CODEC` map carrying a component the port cannot round-trip.
    fn lossy_stack(id: &str) -> Compound {
        let mut components = Compound::new();
        components.insert("minecraft:not_a_component", Tag::Int(1));
        let mut stack = Compound::new();
        stack.put_str("id", id);
        stack.put_int("count", 1);
        stack.insert("components", Tag::Compound(components));
        stack
    }

    /// `AbstractArrow`/`ThrownTrident`/`ItemFrame` read their stack through
    /// `ItemStack.CODEC`; a component the port cannot round-trip stays live,
    /// and its original compound is written back unchanged on save.
    #[test]
    fn entity_item_stacks_with_unknown_components_stay_live_and_round_trip() {
        fn assert_live_and_saved(tag: &Compound, key: &str, raw: &Compound) {
            let EntityLoad::Live(loaded) = entity_from_nbt(tag) else { panic!("entity stays live") };
            let saved = entity_to_nbt(&entity(loaded.data));
            assert_eq!(saved.get_compound(key), Some(raw), "{key} raw compound");
        }

        let raw = lossy_stack("minecraft:arrow");
        let mut arrow = Compound::new();
        arrow.put_str("id", "minecraft:arrow");
        arrow.insert("item", Tag::Compound(raw.clone()));
        assert_live_and_saved(&arrow, "item", &raw);

        let raw = lossy_stack("minecraft:bow");
        let mut weapon_arrow = Compound::new();
        weapon_arrow.put_str("id", "minecraft:arrow");
        weapon_arrow.insert("weapon", Tag::Compound(raw.clone()));
        assert_live_and_saved(&weapon_arrow, "weapon", &raw);

        let raw = lossy_stack("minecraft:trident");
        let mut trident = Compound::new();
        trident.put_str("id", "minecraft:trident");
        trident.insert("item", Tag::Compound(raw.clone()));
        assert_live_and_saved(&trident, "item", &raw);

        for id in ["minecraft:item_frame", "minecraft:glow_item_frame"] {
            let raw = lossy_stack("minecraft:stone");
            let mut frame = Compound::new();
            frame.put_str("id", id);
            frame.insert("Item", Tag::Compound(raw.clone()));
            assert_live_and_saved(&frame, "Item", &raw);
        }
    }

    /// `ItemFrame.readAdditionalSaveData` → `setItem` → `copyWithCount(1)`
    /// (`ItemFrame`): a stored count above one loads as
    /// one, and the retained raw compound is saved with count 1, unknown
    /// component intact.
    #[test]
    fn item_frame_raw_stack_count_is_normalised_to_one() {
        for id in ["minecraft:item_frame", "minecraft:glow_item_frame"] {
            let mut raw = lossy_stack("minecraft:stone");
            raw.put_int("count", 5);
            let mut frame = Compound::new();
            frame.put_str("id", id);
            frame.insert("Item", Tag::Compound(raw.clone()));
            let EntityLoad::Live(loaded) = entity_from_nbt(&frame) else { panic!("frame stays live") };
            let saved = entity_to_nbt(&entity(loaded.data));
            let mut want = raw;
            want.put_int("count", 1);
            assert_eq!(saved.get_compound("Item"), Some(&want), "{id}");
        }
    }

    #[test]
    fn no_ai_cow_materializes_speed_on_the_first_tick_only() {
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:cow");
        tag.put_bool("NoAI", true);
        let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else { panic!("cow loads") };
        let mut cow = entity(loaded.data);
        assert!(entity_to_nbt(&cow).get_list("attributes").unwrap().is_empty());
        for _ in 0..2 {
            cow.bump_tick();
            let saved = entity_to_nbt(&cow);
            let mut attrs = saved.get_list("attributes").unwrap().iter();
            let speed = attrs.next().unwrap().as_compound().unwrap();
            assert_eq!(speed.get_str("id"), Some("minecraft:movement_speed"));
            assert_eq!(speed.get_double("base"), Some(0.2_f32 as f64));
            assert!(attrs.next().is_none());
        }
    }

    /// `LivingEntity.readAdditionalSaveData` reads `Health` through
    /// `Codec.FLOAT` (`LivingEntity`) and `setHealth` clamps
    /// (`LivingEntity`); a NaN NBT float must not stay NaN.
    #[test]
    fn armor_stand_health_stays_finite() {
        for (value, want) in [(f64::NAN, 0.0), (f64::NEG_INFINITY, 0.0), (f64::INFINITY, 20.0), (-5.0, 0.0), (25.0, 20.0)] {
            let mut tag = Compound::new();
            tag.put_str("id", "minecraft:armor_stand");
            tag.put_float("Health", value as f32);
            let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else { panic!("armor stand loads") };
            let EntData::ArmorStand { health, .. } = loaded.data else { panic!("armor stand") };
            assert_eq!(health, want, "Health {value}");
        }
    }

    /// `NeutralMob.addPersistentAngerSaveData` writes `angry_at` (`NeutralMob`): an iron golem's anger target
    /// UUID loads into the variant and saves back under the same key, so the anger survives a restart.
    #[test]
    fn an_iron_golem_angry_at_round_trips_through_the_save() {
        use crate::entity::living::MobVariant;
        let uuid = uuid::Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("id", "minecraft:iron_golem");
        tag.put_long("anger_end_time", 5000);
        tag.insert("angry_at", uuid_tag(uuid));
        let EntityLoad::Live(e) = entity_from_nbt(&tag) else { panic!("the golem loads") };
        let EntData::Mob(m) = &e.data else { panic!("a mob") };
        assert!(
            matches!(m.variant, MobVariant::IronGolem { angry_at: Some(u), .. } if u == uuid),
            "angry_at loads into the variant"
        );
        let saved = entity_to_nbt(&entity(e.data));
        assert_eq!(read_uuid(saved.get("angry_at")), Some(uuid), "angry_at saves back under the same key");
        assert_eq!(saved.get_long("anger_end_time"), Some(5000));
    }

    /// A summoned/chunk-loaded loyalty trident: the persisted `Owner` UUID
    /// loads into `LoadedEntity.owner_uuid` (the runtime eid stays
    /// unresolved until the loyalty tick resolves it), loyalty reloads
    /// from the loaded stack, and the save half writes `Owner` back
    /// (`Projectile.addAdditionalSaveData`) instead of dropping the link.
    #[test]
    fn trident_owner_uuid_loads_saves_and_loyalty_reloads() {
        let owner = Uuid::from_u128(0x11223344_5566_7788_99aa_bbccddeeff00);
        let loyalty_id = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:loyalty")
            .expect("loyalty") as i32;
        let mut stack = default_trident_stack();
        stack.patch.set(
            mc_data::components::ENCHANTMENTS,
            mc_protocol::item::DataComponent::Enchantments(vec![(loyalty_id, 3)]),
        );
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:trident");
        tag.insert("Owner", uuid_tag(owner));
        tag.put_bool("DealtDamage", true);
        tag.put_byte("pickup", 1);
        tag.insert("item", Tag::Compound(beichen_world::items_nbt::stack_to_nbt(&stack)));
        let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else { panic!("trident loads") };
        assert_eq!(loaded.owner_uuid, Some(owner));
        match &loaded.data {
            EntData::Trident { owner: eid, loyalty, dealt, pickup, .. } => {
                assert_eq!(*eid, None, "runtime eid is unresolved at load");
                assert_eq!(*loyalty, 3, "loyalty reloads from the loaded stack");
                assert!(*dealt);
                assert_eq!(*pickup, 1);
            }
            _ => panic!("expected trident"),
        }
        let mut ent = entity(loaded.data);
        ent.owner_uuid = Some(Box::new(owner));
        let saved = entity_to_nbt(&ent);
        assert_eq!(read_uuid(saved.get("Owner")), Some(owner));
        let EntityLoad::Live(reloaded) = entity_from_nbt(&saved) else { panic!("trident reloads") };
        assert_eq!(reloaded.owner_uuid, Some(owner));
    }
}

/// `LivingEntity.readAdditionalSaveData`'s `equipment` (`LivingEntity`) for an armour stand: the named
/// slots, empty slots absent. Without `equipment`, the pre-1.21.5 `HandItems` / `ArmorItems` lists
/// (structure templates such as the taiga armorer's stand, old saves) fill the same slots.
fn stand_equipment_from(tag: &mc_nbt::Compound) -> [mc_protocol::item::ItemStack; 8] {
    let mut out: [mc_protocol::item::ItemStack; 8] = std::array::from_fn(|_| beichen_world::items_nbt::empty_stack());
    if let Some(equip) = tag.get_compound("equipment") {
        for (key, value) in equip.iter() {
            let Some(slot) = super::living::equipment_slot_index(key) else { continue };
            let Some(c) = value.as_compound() else { continue };
            if let Some(stack) = beichen_world::items_nbt::stack_from_nbt(c) {
                out[slot] = stack;
            }
        }
    } else {
        for (slot, stack) in super::living::legacy_equipment_from(tag) {
            out[slot] = stack;
        }
    }
    out
}

#[cfg(test)]
mod stand_legacy_equipment_tests {
    use super::*;

    fn legacy_item(id: &str) -> Tag {
        let mut c = Compound::new();
        c.put_str("id", id);
        c.insert("Count", Tag::Byte(1));
        Tag::Compound(c)
    }

    /// A pre-1.21.5 armour stand (`HandItems` = `[mainhand, offhand]`, `ArmorItems` = `[feet, legs, chest, head]`)
    /// loads its gear into the named slots.
    #[test]
    fn an_armor_stand_loads_legacy_hand_and_armor_items() {
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:armor_stand");
        tag.insert(
            "HandItems",
            Tag::List(mc_nbt::List(vec![legacy_item("minecraft:iron_sword"), Tag::Compound(Compound::new())])),
        );
        tag.insert(
            "ArmorItems",
            Tag::List(mc_nbt::List(vec![
                legacy_item("minecraft:iron_boots"),
                Tag::Compound(Compound::new()),
                legacy_item("minecraft:iron_chestplate"),
                legacy_item("minecraft:iron_helmet"),
            ])),
        );
        let eq = stand_equipment_from(&tag);
        let name = |i: usize| eq[i].item.name();
        assert_eq!(name(0), "minecraft:iron_sword");
        assert!(eq[1].is_empty());
        assert_eq!(name(2), "minecraft:iron_boots");
        assert!(eq[3].is_empty());
        assert_eq!(name(4), "minecraft:iron_chestplate");
        assert_eq!(name(5), "minecraft:iron_helmet");
    }

    /// The modern `equipment` compound wins over stale legacy lists.
    #[test]
    fn an_armor_stand_prefers_modern_equipment() {
        let mut head = Compound::new();
        head.put_str("id", "minecraft:golden_helmet");
        head.put_int("count", 1);
        let mut equipment = Compound::new();
        equipment.insert("head", Tag::Compound(head));
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:armor_stand");
        tag.insert("equipment", Tag::Compound(equipment));
        tag.insert("HandItems", Tag::List(mc_nbt::List(vec![legacy_item("minecraft:iron_sword")])));
        let eq = stand_equipment_from(&tag);
        assert!(eq[0].is_empty(), "legacy HandItems ignored when equipment is present");
        assert_eq!(eq[5].item.name(), "minecraft:golden_helmet");
    }
}

#[cfg(test)]
mod air_load_tests {
    use super::*;

    /// `Entity.load` reads `Air` (`Entity`): `setAirSupply(input.getIntOr("Air", getMaxAirSupply()))`, so a saved
    /// dolphin keeps the air it had instead of the spawn default.
    #[test]
    fn a_saved_air_supply_loads_back_onto_a_mob() {
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("id", "minecraft:dolphin");
        tag.put_short("Air", 123);
        let EntityLoad::Live(e) = entity_from_nbt(&tag) else { panic!("the dolphin loads") };
        let EntData::Mob(m) = &e.data else { panic!("a mob") };
        assert_eq!(m.living.air_supply, 123);
    }
}

#[cfg(test)]
mod neutral_anger_key_tests {
    use super::*;

    /// `NeutralMob.addPersistentAngerSaveData` writes `anger_end_time` (`NeutralMob`) and
    /// `readPersistentAngerSaveData` reads it, with the legacy int `AngerTime` as the fallback.
    #[test]
    fn an_iron_golem_anger_saves_under_anger_end_time_and_loads_the_legacy_key() {
        use crate::entity::living::MobVariant;
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("id", "minecraft:iron_golem");
        tag.put_long("anger_end_time", 5000);
        let EntityLoad::Live(e) = entity_from_nbt(&tag) else { panic!("the golem loads") };
        let EntData::Mob(m) = &e.data else { panic!("a mob") };
        assert!(matches!(m.variant, MobVariant::IronGolem { anger_end_time: 5000, .. }), "the anger loads from anger_end_time");

        let mut legacy = mc_nbt::Compound::new();
        legacy.put_str("id", "minecraft:iron_golem");
        legacy.put_int("AngerTime", 77);
        let EntityLoad::Live(l) = entity_from_nbt(&legacy) else { panic!("the golem loads") };
        let EntData::Mob(m) = &l.data else { panic!("a mob") };
        assert!(matches!(m.variant, MobVariant::IronGolem { anger_end_time: 77, .. }), "the legacy AngerTime still loads");
    }
}

#[cfg(test)]
mod puff_state_tests {
    use super::*;

    /// `Pufferfish.readAdditionalSaveData` clamps `PuffState` to 2 (`Pufferfish`).
    #[test]
    fn a_saved_puff_state_is_clamped_to_two() {
        use crate::entity::living::MobVariant;
        let mut tag = mc_nbt::Compound::new();
        tag.put_str("id", "minecraft:pufferfish");
        tag.put_int("PuffState", 7);
        let EntityLoad::Live(e) = entity_from_nbt(&tag) else { panic!("the pufferfish loads") };
        let EntData::Mob(m) = &e.data else { panic!("a mob") };
        assert!(matches!(m.variant, MobVariant::Pufferfish { puff: 2, .. }), "PuffState 7 loads as 2");
    }

    #[test]
    fn glowing_tag_and_throwable_owner_uuid_and_coerced_numeric_nbt_load() {
        // 1. Glowing:1b round-trips through NBT and sets shared-flags bit 6.
        let mut pig_tag = mc_nbt::Compound::new();
        pig_tag.put_str("id", "minecraft:pig");
        pig_tag.put_byte("Glowing", 1);
        let EntityLoad::Live(loaded) = entity_from_nbt(&pig_tag) else { panic!("pig loads") };
        assert!(loaded.glowing, "Glowing:1b must load as true");

        // 2. Throwable Owner UUID loads cleanly and survives serialization.
        let owner = Uuid::from_u128(0x11223344_5566_7788_99aa_bbccddeeff00);
        let mut pearl_tag = mc_nbt::Compound::new();
        pearl_tag.put_str("id", "minecraft:ender_pearl");
        pearl_tag.insert("Owner", uuid_tag(owner));
        let EntityLoad::Live(loaded_pearl) = entity_from_nbt(&pearl_tag) else { panic!("pearl loads") };
        assert_eq!(loaded_pearl.owner_uuid, Some(owner));

        // 3. Coerced numeric NBT tags (Int where Float/Byte expected) load cleanly.
        let mut frame = mc_nbt::Compound::new();
        frame.put_str("id", "minecraft:item_frame");
        frame.put_int("Facing", 3);
        frame.put_int("ItemRotation", 5);
        frame.put_int("ItemDropChance", 1);
        let EntityLoad::Live(loaded_frame) = entity_from_nbt(&frame) else { panic!("frame loads") };
        match loaded_frame.data {
            EntData::ItemFrame { facing, rotation, drop_chance, .. } => {
                assert_eq!(facing, 3);
                assert_eq!(rotation, 5);
                assert!((drop_chance - 1.0).abs() < 1e-6);
            }
            _ => panic!("expected ItemFrame"),
        }

        let mut inter = mc_nbt::Compound::new();
        inter.put_str("id", "minecraft:interaction");
        inter.put_int("width", 2);
        inter.put_double("height", 3.5);
        let EntityLoad::Live(loaded_inter) = entity_from_nbt(&inter) else { panic!("interaction loads") };
        match loaded_inter.data {
            EntData::Interaction { width, height, .. } => {
                assert!((width - 2.0).abs() < 1e-6);
                assert!((height - 3.5).abs() < 1e-6);
            }
            _ => panic!("expected Interaction"),
        }
    }

}
