//! Version-parameterized `SetEntityData` (`EntityMetadata`) translator for 763..=777.
//!
//! Handles:
//! - Exact serializer ID tables for every version `763..=777` (28 -> 44 serializers)
//! - `LivingEntity` `EFFECT_COLOR` (`Int`, `<=1.20.4`) <-> `EFFECT_PARTICLES` (`Particles`, `>=1.20.5`)
//! - `Player`/`Avatar` index remapping (`1.20.1..1.21.8` vs `1.21.9..1.21.10` vs `1.21.11..26.3`)
//! - `Slime` / `SulfurCube` (`AbstractCubeMob`) size index & unknown-field filtering
//! - Nested `Slot`, `Particle`, `BlockState`, `ResolvableProfile`, `PaintingVariant`, and `WolfVariant` translation

use mc_protocol::{DecodeError, Encode};

use crate::config_phase::ConfigState;
use crate::generated::{ProtocolVersion, RegistryKind};
use crate::items::{translate_resolvable_profile, translate_slot_with_cfg};
use crate::mappings::ViaMappings;
use crate::particles::translate_particle_with_cfg;
use crate::wire::*;

/// Canonical serializer kind across 769..=777.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Serializer {
    Byte,
    Int,
    Long,
    Float,
    String,
    Component,
    OptionalComponent,
    ItemStack,
    Boolean,
    Rotations,
    BlockPos,
    OptionalBlockPos,
    Direction,
    OptionalUuid,
    BlockState,
    OptionalBlockState,
    CompoundTag,
    Particle,
    Particles,
    VillagerData,
    OptionalUnsignedInt,
    Pose,
    CatVariant,
    CatSoundVariant,
    CowVariant,
    CowSoundVariant,
    WolfVariant,
    WolfSoundVariant,
    FrogVariant,
    PigVariant,
    PigSoundVariant,
    ChickenVariant,
    ChickenSoundVariant,
    ZombieNautilusVariant,
    OptionalGlobalPos,
    PaintingVariant,
    SnifferState,
    ArmadilloState,
    CopperGolemState,
    WeatheringCopperGolemState,
    Vector3,
    Quaternion,
    ResolvableProfile,
    HumanoidArm,
    DyeColor,
}

const SER_763_765: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::CompoundTag,
    Serializer::Particle,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::FrogVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::Vector3,
    Serializer::Quaternion,
];

const SER_766_769: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::CompoundTag,
    Serializer::Particle,
    Serializer::Particles,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::WolfVariant,
    Serializer::FrogVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::ArmadilloState,
    Serializer::Vector3,
    Serializer::Quaternion,
];

const SER_770_772: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::CompoundTag,
    Serializer::Particle,
    Serializer::Particles,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::CowVariant,
    Serializer::WolfVariant,
    Serializer::WolfSoundVariant,
    Serializer::FrogVariant,
    Serializer::PigVariant,
    Serializer::ChickenVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::ArmadilloState,
    Serializer::Vector3,
    Serializer::Quaternion,
];

const SER_773: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::Particle,
    Serializer::Particles,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::CowVariant,
    Serializer::WolfVariant,
    Serializer::WolfSoundVariant,
    Serializer::FrogVariant,
    Serializer::PigVariant,
    Serializer::ChickenVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::ArmadilloState,
    Serializer::CopperGolemState,
    Serializer::WeatheringCopperGolemState,
    Serializer::Vector3,
    Serializer::Quaternion,
    Serializer::ResolvableProfile,
];

const SER_774: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::Particle,
    Serializer::Particles,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::CowVariant,
    Serializer::WolfVariant,
    Serializer::WolfSoundVariant,
    Serializer::FrogVariant,
    Serializer::PigVariant,
    Serializer::ChickenVariant,
    Serializer::ZombieNautilusVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::ArmadilloState,
    Serializer::CopperGolemState,
    Serializer::WeatheringCopperGolemState,
    Serializer::Vector3,
    Serializer::Quaternion,
    Serializer::ResolvableProfile,
    Serializer::HumanoidArm,
];

const SER_775_776: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::Particle,
    Serializer::Particles,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::CatSoundVariant,
    Serializer::CowVariant,
    Serializer::CowSoundVariant,
    Serializer::WolfVariant,
    Serializer::WolfSoundVariant,
    Serializer::FrogVariant,
    Serializer::PigVariant,
    Serializer::PigSoundVariant,
    Serializer::ChickenVariant,
    Serializer::ChickenSoundVariant,
    Serializer::ZombieNautilusVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::ArmadilloState,
    Serializer::CopperGolemState,
    Serializer::WeatheringCopperGolemState,
    Serializer::Vector3,
    Serializer::Quaternion,
    Serializer::ResolvableProfile,
    Serializer::HumanoidArm,
];

const SER_777: &[Serializer] = &[
    Serializer::Byte,
    Serializer::Int,
    Serializer::Long,
    Serializer::Float,
    Serializer::String,
    Serializer::Component,
    Serializer::OptionalComponent,
    Serializer::ItemStack,
    Serializer::Boolean,
    Serializer::Rotations,
    Serializer::BlockPos,
    Serializer::OptionalBlockPos,
    Serializer::Direction,
    Serializer::OptionalUuid,
    Serializer::BlockState,
    Serializer::OptionalBlockState,
    Serializer::Particle,
    Serializer::Particles,
    Serializer::VillagerData,
    Serializer::OptionalUnsignedInt,
    Serializer::Pose,
    Serializer::CatVariant,
    Serializer::CatSoundVariant,
    Serializer::CowVariant,
    Serializer::CowSoundVariant,
    Serializer::WolfVariant,
    Serializer::WolfSoundVariant,
    Serializer::FrogVariant,
    Serializer::PigVariant,
    Serializer::PigSoundVariant,
    Serializer::ChickenVariant,
    Serializer::ChickenSoundVariant,
    Serializer::ZombieNautilusVariant,
    Serializer::OptionalGlobalPos,
    Serializer::PaintingVariant,
    Serializer::SnifferState,
    Serializer::ArmadilloState,
    Serializer::CopperGolemState,
    Serializer::WeatheringCopperGolemState,
    Serializer::Vector3,
    Serializer::Quaternion,
    Serializer::ResolvableProfile,
    Serializer::HumanoidArm,
    Serializer::DyeColor,
];

fn serializer_table(ver: ProtocolVersion) -> &'static [Serializer] {
    match ver {
        ProtocolVersion::V1_20 | ProtocolVersion::V1_20_2 | ProtocolVersion::V1_20_3 => SER_763_765,
        ProtocolVersion::V1_20_5
        | ProtocolVersion::V1_21
        | ProtocolVersion::V1_21_2
        | ProtocolVersion::V1_21_4 => SER_766_769,
        ProtocolVersion::V1_21_5 | ProtocolVersion::V1_21_6 | ProtocolVersion::V1_21_7 => SER_770_772,
        ProtocolVersion::V1_21_9 => SER_773,
        ProtocolVersion::V1_21_11 => SER_774,
        ProtocolVersion::V26_1 | ProtocolVersion::V26_2 => SER_775_776,
        ProtocolVersion::V26_3 | ProtocolVersion::V26_4 | ProtocolVersion::V26_4_1 => SER_777,
    }
}

pub fn serializer_from_id(ver: ProtocolVersion, id: i32) -> Option<Serializer> {
    if id < 0 {
        return None;
    }
    serializer_table(ver).get(id as usize).copied()
}

pub fn serializer_to_id(ver: ProtocolVersion, ser: Serializer) -> Option<i32> {
    serializer_table(ver)
        .iter()
        .position(|&s| s == ser)
        .map(|i| i as i32)
}

/// All non-cube `AgeableMob` entity types that gained `AGE_LOCKED` (Boolean) at metadata index 17
/// in 26.1 (shifting all subclass metadata fields `>= 17` up by +1 in `26.1..=26.3`).
fn is_ageable_non_cube(et_short: &str) -> bool {
    matches!(
        et_short,
        "armadillo"
            | "axolotl"
            | "bee"
            | "camel"
            | "camel_husk"
            | "cat"
            | "chicken"
            | "cow"
            | "dolphin"
            | "donkey"
            | "fox"
            | "frog"
            | "glow_squid"
            | "goat"
            | "happy_ghast"
            | "hoglin"
            | "horse"
            | "llama"
            | "mooshroom"
            | "mule"
            | "nautilus"
            | "ocelot"
            | "panda"
            | "parrot"
            | "pig"
            | "polar_bear"
            | "rabbit"
            | "sheep"
            | "skeleton_horse"
            | "sniffer"
            | "squid"
            | "strider"
            | "trader_llama"
            | "turtle"
            | "villager"
            | "wandering_trader"
            | "wolf"
            | "zombie_horse"
            | "zombie_nautilus"
    )
}

fn is_minecart(et_short: &str) -> bool {
    matches!(
        et_short,
        "minecart"
            | "chest_minecart"
            | "command_block_minecart"
            | "furnace_minecart"
            | "hopper_minecart"
            | "spawner_minecart"
            | "tnt_minecart"
    )
}

/// Translate the body of `ClientboundSetEntityDataPacket` (`entity_id` + packed metadata entries + `0xFF`).
pub fn translate_set_entity_data(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    entity_type_name: Option<&str>,
) -> WireResult<()> {
    translate_set_entity_data_with_cfg(r, out, src, dst, entity_type_name, None)
}

/// Translate `ClientboundSetEntityDataPacket` with optional `ConfigState` for dynamic registry remapping
/// inside nested `ItemStack` metadata entries.
pub fn translate_set_entity_data_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    entity_type_name: Option<&str>,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let entity_id = read_varint(r)?;
    write_varint(out, entity_id);

    let et_short = entity_type_name
        .map(|s| s.strip_prefix("minecraft:").unwrap_or(s))
        .unwrap_or("");
    let is_player = et_short == "player";
    let is_cube = matches!(et_short, "slime" | "magma_cube" | "sulfur_cube");
    let is_ageable = is_ageable_non_cube(et_short);
    let is_hanging = matches!(et_short, "item_frame" | "glow_item_frame" | "painting");

    let maps = ViaMappings::global();
    let entity_absent_in_dst = dst < src
        && !et_short.is_empty()
        && maps
            .registry_id_by_name(RegistryKind::EntityType, dst, et_short)
            .is_none();
    let armor_stand_invisible_downgrade =
        entity_absent_in_dst && matches!(et_short, "cushion" | "ominous_item_spawner");
    let mut saw_index_0 = false;
    let mut val_buf = Vec::with_capacity(64);

    loop {
        let index = read_u8(r)?;
        if index == 0xFF {
            if armor_stand_invisible_downgrade
                && let Some(byte_sid) = serializer_to_id(dst, Serializer::Byte)
            {
                if !saw_index_0 {
                    out.push(0);
                    write_varint(out, byte_sid);
                    out.push(0x20); // Entity.FLAG_INVISIBLE
                }
                // ArmorStand.DATA_CLIENT_FLAGS (index 15): CLIENT_FLAG_MARKER (0x10)
                out.push(15);
                write_varint(out, byte_sid);
                out.push(0x10);
            }
            out.push(0xFF);
            break;
        }
        let ser_id = read_varint(r)?;
        let ser = serializer_from_id(src, ser_id)
            .ok_or(DecodeError::UnknownSerializer(ser_id as u8))?;

        if is_player && translate_player_meta_entry(index, ser, r, out, src, dst)?.is_some() {
            continue;
        }

        let mut dst_index = index;
        let mut drop_entry = false;
        if is_cube {
            if src >= ProtocolVersion::V26_2 && dst < ProtocolVersion::V26_2 {
                if index == 18 {
                    dst_index = 16;
                } else if index >= 16 {
                    drop_entry = true;
                }
            } else if src < ProtocolVersion::V26_2 && dst >= ProtocolVersion::V26_2 && index == 16 {
                dst_index = 18;
            }
        } else if is_ageable {
            // 26.1 added `AgeableMob.AGE_LOCKED` (Boolean) at index 17, shifting all subclass fields >= 17 by +1!
            if src >= ProtocolVersion::V26_1 && dst < ProtocolVersion::V26_1 {
                if index == 17 {
                    drop_entry = true;
                } else if index >= 18 {
                    dst_index = index - 1;
                }
                // `Villager.DATA_VILLAGER_DATA_FINALIZED` was added in 26.1 at index 20.
                if et_short == "villager" && index == 20 {
                    drop_entry = true;
                }
            } else if src < ProtocolVersion::V26_1 && dst >= ProtocolVersion::V26_1 && index >= 17 {
                dst_index = index + 1;
            }
        } else if is_hanging {
            // 1.21.6 added `HangingEntity.DATA_DIRECTION` (Direction) at index 8, shifting
            // `ItemFrame`/`GlowItemFrame` (`DATA_ITEM` 8->9, `DATA_ROTATION` 9->10) and
            // `Painting` (`DATA_PAINTING_VARIANT_ID` 8->9) up by +1.
            if src >= ProtocolVersion::V1_21_6 && dst < ProtocolVersion::V1_21_6 {
                if index == 8 {
                    drop_entry = true;
                } else if index >= 9 {
                    dst_index = index - 1;
                }
            } else if src < ProtocolVersion::V1_21_6 && dst >= ProtocolVersion::V1_21_6 && index >= 8 {
                dst_index = index + 1;
            }
        } else if et_short == "tadpole"
            && src >= ProtocolVersion::V26_1
            && dst < ProtocolVersion::V26_1
            && index == 17
        {
            // `Tadpole.AGE_LOCKED` (Boolean) added in 26.1 at index 17.
            drop_entry = true;
        } else if et_short == "zombie_villager" {
            // 26.4 added Zombie DATA_FROSTBITE_CONVERSION_ID at slot 19, shifting ZombieVillager 19..=21 -> 20..=22.
            // 26.1 added ZombieVillager DATA_VILLAGER_DATA_FINALIZED at slot 21 (22 in 26.4).
            let mut norm_263 = index;
            if src >= ProtocolVersion::V26_4 {
                if index == 19 {
                    drop_entry = true;
                } else if index >= 20 {
                    norm_263 = index - 1;
                }
            }
            if !drop_entry {
                if dst < ProtocolVersion::V26_1 && norm_263 == 21 {
                    drop_entry = true;
                } else if dst >= ProtocolVersion::V26_4 && norm_263 >= 19 {
                    dst_index = norm_263 + 1;
                } else {
                    dst_index = norm_263;
                }
            }
        } else if matches!(
            et_short,
            "zombie" | "husk" | "drowned" | "frostbite" | "zombified_piglin"
        ) && src >= ProtocolVersion::V26_4
            && dst < ProtocolVersion::V26_4
            && index == 19
        {
            drop_entry = true;
        }

        // Dolphin & Turtle removed BlockPos fields in 1.21.5 (`TREASURE_POS` / `HOME_POS`), shifting 18..=19 -> 17..=18.
        if !drop_entry && matches!(et_short, "dolphin" | "turtle") {
            let src_old = src <= ProtocolVersion::V1_21_4;
            let dst_old = dst <= ProtocolVersion::V1_21_4;
            if !src_old && dst_old && (dst_index == 17 || dst_index == 18) {
                dst_index += 1;
            } else if src_old && !dst_old {
                if index == 17 || index >= 20 {
                    drop_entry = true;
                } else if index == 18 || index == 19 {
                    dst_index = if dst >= ProtocolVersion::V26_1 { index } else { index - 1 };
                }
            }
        }

        // If the entity type itself does not exist in `dst` (e.g. happy_ghast, copper_golem,
        // mannequin, nautilus, zombie_nautilus, camel_husk, parched, cushion, ominous_item_spawner),
        // drop subclass-specific metadata so the fallback entity never throws ClassCastException.
        // (`is_cube` such as `sulfur_cube -> slime` already handled `index >= 16` above so `18 -> 16` size survives.)
        if entity_absent_in_dst && !is_cube && index >= 8 {
            if matches!(et_short, "cushion" | "ominous_item_spawner")
                || (et_short == "mannequin" && index >= 15)
                || index >= 16
            {
                drop_entry = true;
            }
        }

        // Enforce `INVISIBLE (0x20)` on downgraded `cushion` / `ominous_item_spawner` -> `armor_stand`
        // whenever index 0 is updated so the fallback armor stand never turns visible.
        if !drop_entry && armor_stand_invisible_downgrade && index == 0 && ser == Serializer::Byte {
            let flags = read_u8(r)?;
            saw_index_0 = true;
            if let Some(dsid) = serializer_to_id(dst, Serializer::Byte) {
                out.push(0);
                write_varint(out, dsid);
                out.push(flags | 0x20);
            }
            continue;
        }

        // Handle entity-specific serializer changes across versions!
        if !drop_entry {
            // 0. LivingEntity index 10: `EFFECT_COLOR: Int` (<=1.20.4) <-> `EFFECT_PARTICLES: Particles` (>=1.20.5).
            if index == 10
                && src >= ProtocolVersion::V1_20_5
                && dst <= ProtocolVersion::V1_20_3
                && ser == Serializer::Particles
            {
                let n = read_count(r, 1024)?;
                let ee_src = maps.registry_id_by_name(
                    RegistryKind::ParticleType,
                    src,
                    "minecraft:entity_effect",
                );
                let mut extracted_rgb = 0i32;
                let mut sink = Vec::new();
                for _ in 0..n {
                    if extracted_rgb == 0 && let Some(ee_id) = ee_src {
                        let mut peek = *r;
                        if read_varint(&mut peek).ok() == Some(ee_id)
                            && let Ok(argb) = read_i32(&mut peek)
                        {
                            extracted_rgb = argb & 0x00FF_FFFF;
                        }
                    }
                    sink.clear();
                    translate_particle_with_cfg(r, &mut sink, src, dst, cfg)?;
                }
                if let Some(dsid) = serializer_to_id(dst, Serializer::Int) {
                    out.push(dst_index);
                    write_varint(out, dsid);
                    write_varint(out, extracted_rgb);
                }
                continue;
            }
            if index == 10
                && src <= ProtocolVersion::V1_20_3
                && dst >= ProtocolVersion::V1_20_5
                && ser == Serializer::Int
                && is_living_entity(et_short)
            {
                let color = read_varint(r)?;
                if let Some(dsid) = serializer_to_id(dst, Serializer::Particles) {
                    out.push(dst_index);
                    write_varint(out, dsid);
                    if color == 0 {
                        write_varint(out, 0);
                    } else if let Some(ee_id) =
                        maps.registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:entity_effect")
                    {
                        write_varint(out, 1);
                        write_varint(out, ee_id);
                        (color | (0xFF00_0000u32 as i32)).encode(out);
                    } else {
                        write_varint(out, 0);
                    }
                }
                continue;
            }

            // 1. Wolf (22 in 26.1+, 21 in <=1.21.11) & Bee (19 in 26.1+, 18 in <=1.21.11):
            //    `DATA_REMAINING_ANGER_TIME: Int` (<=1.21.9) <-> `DATA_ANGER_END_TIME: Long` (>=1.21.11).
            let is_anger_field = (et_short == "wolf"
                && ((src >= ProtocolVersion::V26_1 && index == 22)
                    || (src < ProtocolVersion::V26_1 && index == 21)))
                || (et_short == "bee"
                    && ((src >= ProtocolVersion::V26_1 && index == 19)
                        || (src < ProtocolVersion::V26_1 && index == 18)));
            if is_anger_field
                && (src >= ProtocolVersion::V1_21_11) != (dst >= ProtocolVersion::V1_21_11)
            {
                if src >= ProtocolVersion::V1_21_11 && ser == Serializer::Long {
                    let end_time = read_varlong(r)?;
                    let remaining = (end_time.max(0)).min(i32::MAX as i64) as i32;
                    if let Some(dsid) = serializer_to_id(dst, Serializer::Int) {
                        out.push(dst_index);
                        write_varint(out, dsid);
                        write_varint(out, remaining);
                    }
                    continue;
                } else if src < ProtocolVersion::V1_21_11 && ser == Serializer::Int {
                    let remaining = read_varint(r)?;
                    if let Some(dsid) = serializer_to_id(dst, Serializer::Long) {
                        out.push(dst_index);
                        write_varint(out, dsid);
                        write_varlong(out, remaining.max(0) as i64);
                    }
                    continue;
                }
            }

            // 2. Mooshroom `DATA_TYPE`: `String` ("red"/"brown") in <=1.21.4 <-> `Int` (0/1) in 1.21.5+.
            let is_mooshroom_type = et_short == "mooshroom"
                && ((src >= ProtocolVersion::V26_1 && index == 18)
                    || (src < ProtocolVersion::V26_1 && index == 17));
            if is_mooshroom_type
                && (src <= ProtocolVersion::V1_21_4) != (dst <= ProtocolVersion::V1_21_4)
            {
                if src <= ProtocolVersion::V1_21_4 && ser == Serializer::String {
                    let s = read_str(r)?;
                    let v = if s == "brown" { 1 } else { 0 };
                    if let Some(dsid) = serializer_to_id(dst, Serializer::Int) {
                        out.push(dst_index);
                        write_varint(out, dsid);
                        write_varint(out, v);
                    }
                    continue;
                } else if dst <= ProtocolVersion::V1_21_4 && ser == Serializer::Int {
                    let v = read_varint(r)?;
                    let s = if v == 1 { "brown" } else { "red" };
                    if let Some(dsid) = serializer_to_id(dst, Serializer::String) {
                        out.push(dst_index);
                        write_varint(out, dsid);
                        write_str(out, s);
                    }
                    continue;
                }
            }

            // 3. Minecart `DATA_ID_CUSTOM_DISPLAY_BLOCK` at index 11: `Int` (<=1.21.4) <-> `OptionalBlockState` (1.21.5+).
            if is_minecart(et_short)
                && index == 11
                && (src <= ProtocolVersion::V1_21_4) != (dst <= ProtocolVersion::V1_21_4)
            {
                if src <= ProtocolVersion::V1_21_4 && ser == Serializer::Int {
                    let st = read_varint(r)?;
                    let mapped = if st == 0 { 0 } else { maps.map_block_state(src, dst, st) };
                    if let Some(dsid) = serializer_to_id(dst, Serializer::OptionalBlockState) {
                        out.push(dst_index);
                        write_varint(out, dsid);
                        write_varint(out, mapped);
                    }
                    continue;
                } else if dst <= ProtocolVersion::V1_21_4 && ser == Serializer::OptionalBlockState {
                    let st = read_varint(r)?;
                    let mapped = if st == 0 { 0 } else { maps.map_block_state(src, dst, st) };
                    if let Some(dsid) = serializer_to_id(dst, Serializer::Int) {
                        out.push(dst_index);
                        write_varint(out, dsid);
                        write_varint(out, mapped);
                    }
                    continue;
                }
            }
        }

        let dst_ser_id = if drop_entry {
            None
        } else {
            serializer_to_id(dst, ser)
        };

        val_buf.clear();
        translate_serializer_value(ser, r, &mut val_buf, src, dst, maps, cfg)?;

        if let Some(dsid) = dst_ser_id {
            out.push(dst_index);
            write_varint(out, dsid);
            out.extend_from_slice(&val_buf);
        }
    }

    Ok(())
}

fn translate_player_meta_entry(
    index: u8,
    ser: Serializer,
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<Option<()>> {
    if !(15..=20).contains(&index) {
        return Ok(None);
    }

    let src_avatar = src >= ProtocolVersion::V1_21_9;
    let dst_avatar = dst >= ProtocolVersion::V1_21_9;
    let src_arm_ser = src >= ProtocolVersion::V1_21_11;
    let dst_arm_ser = dst >= ProtocolVersion::V1_21_11;

    enum PlayerField {
        MainHand(i32),
        SkinParts(i8),
        Absorption(f32),
        Score(i32),
        Shoulder { left: bool, val: Option<i32> },
    }

    let field = if !src_avatar {
        match (index, ser) {
            (15, Serializer::Float) => PlayerField::Absorption(read_f32(r)?),
            (16, Serializer::Int) => PlayerField::Score(read_varint(r)?),
            (17, Serializer::Byte) => PlayerField::SkinParts(read_i8(r)?),
            (18, Serializer::Byte) => PlayerField::MainHand(read_i8(r)? as i32),
            (19, Serializer::CompoundTag) => {
                let _ = read_nbt_ver(r, src)?;
                PlayerField::Shoulder { left: true, val: None }
            }
            (20, Serializer::CompoundTag) => {
                let _ = read_nbt_ver(r, src)?;
                PlayerField::Shoulder { left: false, val: None }
            }
            _ => return Ok(None),
        }
    } else {
        match (index, ser) {
            (15, Serializer::HumanoidArm) if src_arm_ser => PlayerField::MainHand(read_varint(r)?),
            (15, Serializer::Byte) if !src_arm_ser => PlayerField::MainHand(read_i8(r)? as i32),
            (16, Serializer::Byte) => PlayerField::SkinParts(read_i8(r)?),
            (17, Serializer::Float) => PlayerField::Absorption(read_f32(r)?),
            (18, Serializer::Int) => PlayerField::Score(read_varint(r)?),
            (19, Serializer::OptionalUnsignedInt) => {
                let v = read_varint(r)?;
                let val = if v == 0 {
                    None
                } else {
                    Some(
                        v.checked_sub(1)
                            .filter(|&x| x >= 0)
                            .ok_or(DecodeError::InvalidLength { len: v, max: i32::MAX })?,
                    )
                };
                PlayerField::Shoulder { left: true, val }
            }
            (20, Serializer::OptionalUnsignedInt) => {
                let v = read_varint(r)?;
                let val = if v == 0 {
                    None
                } else {
                    Some(
                        v.checked_sub(1)
                            .filter(|&x| x >= 0)
                            .ok_or(DecodeError::InvalidLength { len: v, max: i32::MAX })?,
                    )
                };
                PlayerField::Shoulder { left: false, val }
            }
            _ => return Ok(None),
        }
    };

    match field {
        PlayerField::Absorption(f) => {
            out.push(if dst_avatar { 17 } else { 15 });
            write_varint(out, serializer_to_id(dst, Serializer::Float).unwrap());
            f.encode(out);
        }
        PlayerField::Score(s) => {
            out.push(if dst_avatar { 18 } else { 16 });
            write_varint(out, serializer_to_id(dst, Serializer::Int).unwrap());
            write_varint(out, s);
        }
        PlayerField::SkinParts(b) => {
            out.push(if dst_avatar { 16 } else { 17 });
            write_varint(out, serializer_to_id(dst, Serializer::Byte).unwrap());
            b.encode(out);
        }
        PlayerField::MainHand(hand) => {
            if dst_arm_ser {
                out.push(15);
                write_varint(out, serializer_to_id(dst, Serializer::HumanoidArm).unwrap());
                write_varint(out, if hand == 0 { 0 } else { 1 });
            } else if dst_avatar {
                out.push(15);
                write_varint(out, serializer_to_id(dst, Serializer::Byte).unwrap());
                (if hand == 0 { 0i8 } else { 1i8 }).encode(out);
            } else {
                out.push(18);
                write_varint(out, serializer_to_id(dst, Serializer::Byte).unwrap());
                (if hand == 0 { 0i8 } else { 1i8 }).encode(out);
            }
        }
        PlayerField::Shoulder { left, val } => {
            let idx = if left { 19 } else { 20 };
            if dst_avatar {
                out.push(idx);
                write_varint(out, serializer_to_id(dst, Serializer::OptionalUnsignedInt).unwrap());
                let wire = match val {
                    None => 0,
                    Some(v) => v
                        .checked_add(1)
                        .ok_or(DecodeError::InvalidLength { len: v, max: i32::MAX - 1 })?,
                };
                write_varint(out, wire);
            } else {
                out.push(idx);
                write_varint(out, serializer_to_id(dst, Serializer::CompoundTag).unwrap());
                if dst.has_nameless_nbt() {
                    out.push(0x0A);
                    out.push(0x00);
                } else {
                    // 1.20.1 named empty root compound
                    out.extend_from_slice(&[0x0A, 0x00, 0x00, 0x00]);
                }
            }
        }
    }

    Ok(Some(()))
}

fn translate_serializer_value(
    ser: Serializer,
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    maps: &ViaMappings,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    match ser {
        Serializer::Byte | Serializer::Boolean => copy_bytes(r, out, 1)?,
        Serializer::Int
        | Serializer::Direction
        | Serializer::OptionalUnsignedInt
        | Serializer::Pose
        | Serializer::SnifferState
        | Serializer::ArmadilloState
        | Serializer::CopperGolemState
        | Serializer::WeatheringCopperGolemState
        | Serializer::HumanoidArm
        | Serializer::DyeColor => {
            write_varint(out, read_varint(r)?);
        }
        Serializer::CatVariant
        | Serializer::CatSoundVariant
        | Serializer::CowVariant
        | Serializer::CowSoundVariant
        | Serializer::WolfSoundVariant
        | Serializer::FrogVariant
        | Serializer::PigVariant
        | Serializer::PigSoundVariant
        | Serializer::ChickenVariant
        | Serializer::ChickenSoundVariant
        | Serializer::ZombieNautilusVariant => {
            let id = read_varint(r)?;
            let reg_name = match ser {
                Serializer::CatVariant => "minecraft:cat_variant",
                Serializer::CatSoundVariant => "minecraft:cat_sound_variant",
                Serializer::CowVariant => "minecraft:cow_variant",
                Serializer::CowSoundVariant => "minecraft:cow_sound_variant",
                Serializer::WolfSoundVariant => "minecraft:wolf_sound_variant",
                Serializer::FrogVariant => "minecraft:frog_variant",
                Serializer::PigVariant => "minecraft:pig_variant",
                Serializer::PigSoundVariant => "minecraft:pig_sound_variant",
                Serializer::ChickenVariant => "minecraft:chicken_variant",
                Serializer::ChickenSoundVariant => "minecraft:chicken_sound_variant",
                Serializer::ZombieNautilusVariant => "minecraft:zombie_nautilus_variant",
                _ => unreachable!(),
            };
            let mapped = cfg.map_or(id, |c| c.map_dynamic(reg_name, id));
            write_varint(out, mapped);
        }
        Serializer::WolfVariant => {
            let src_holder = src <= ProtocolVersion::V1_21_4;
            let dst_holder = dst <= ProtocolVersion::V1_21_4;
            if src_holder {
                let h = read_varint(r)?;
                if h == 0 {
                    let _ = read_str(r)?;
                    let _ = read_str(r)?;
                    let _ = read_str(r)?;
                    let mut sink = Vec::new();
                    translate_id_set(r, &mut sink, src, dst, None)?;
                    write_varint(out, if dst_holder { 1 } else { 0 });
                } else if h < 0 {
                    return Err(DecodeError::InvalidLength { len: h, max: i32::MAX });
                } else {
                    let mapped = cfg.map_or(h - 1, |c| c.map_dynamic("minecraft:wolf_variant", h - 1));
                    if dst_holder {
                        write_varint(out, mapped.saturating_add(1).max(1));
                    } else {
                        write_varint(out, mapped);
                    }
                }
            } else {
                let id = read_varint(r)?;
                let mapped = cfg.map_or(id, |c| c.map_dynamic("minecraft:wolf_variant", id));
                if dst_holder {
                    let wire = mapped
                        .checked_add(1)
                        .filter(|&v| v > 0)
                        .ok_or(DecodeError::InvalidLength { len: mapped, max: i32::MAX - 1 })?;
                    write_varint(out, wire);
                } else {
                    write_varint(out, mapped);
                }
            }
        }
        Serializer::Long => write_varlong(out, read_varlong(r)?),
        Serializer::Float => copy_bytes(r, out, 4)?,
        Serializer::String => copy_str(r, out)?,
        Serializer::CompoundTag => copy_nbt_ver(r, out, src, dst)?,
        Serializer::Component => crate::text::copy_text_nbt(r, out, src, dst)?,
        Serializer::OptionalComponent => crate::text::copy_opt_text_nbt(r, out, src, dst)?,
        Serializer::ItemStack => translate_slot_with_cfg(r, out, src, dst, cfg)?,
        Serializer::Rotations | Serializer::Vector3 => copy_bytes(r, out, 12)?,
        Serializer::Quaternion => copy_bytes(r, out, 16)?,
        Serializer::BlockPos => copy_bytes(r, out, 8)?,
        Serializer::OptionalBlockPos => {
            let p = read_bool(r)?;
            write_bool(out, p);
            if p {
                copy_bytes(r, out, 8)?;
            }
        }
        Serializer::OptionalUuid => {
            let p = read_bool(r)?;
            write_bool(out, p);
            if p {
                copy_bytes(r, out, 16)?;
            }
        }
        Serializer::BlockState => {
            let st = read_varint(r)?;
            write_varint(out, maps.map_block_state(src, dst, st));
        }
        Serializer::OptionalBlockState => {
            let st = read_varint(r)?;
            write_varint(out, if st == 0 { 0 } else { maps.map_block_state(src, dst, st) });
        }
        Serializer::Particle => translate_particle_with_cfg(r, out, src, dst, cfg)?,
        Serializer::Particles => {
            let n = read_count(r, 1024)?;
            write_varint(out, n as i32);
            for _ in 0..n {
                translate_particle_with_cfg(r, out, src, dst, cfg)?;
            }
        }
        Serializer::VillagerData => {
            write_varint(out, read_varint(r)?);
            write_varint(out, read_varint(r)?);
            write_varint(out, read_varint(r)?);
        }
        Serializer::OptionalGlobalPos => {
            let p = read_bool(r)?;
            write_bool(out, p);
            if p {
                copy_str(r, out)?;
                copy_bytes(r, out, 8)?;
            }
        }
        Serializer::PaintingVariant => {
            let src_holder = src >= ProtocolVersion::V1_21;
            let dst_holder = dst >= ProtocolVersion::V1_21;
            if !src_holder && !dst_holder {
                write_varint(out, read_varint(r)?);
            } else if !src_holder && dst_holder {
                let id = read_varint(r)?;
                let wire = id
                    .checked_add(1)
                    .filter(|&v| v > 0)
                    .unwrap_or(1);
                write_varint(out, wire);
            } else if src_holder && !dst_holder {
                let h = read_varint(r)?;
                if h == 0 {
                    let _width = read_varint(r)?;
                    let _height = read_varint(r)?;
                    let _ = read_str(r)?;
                    if src >= ProtocolVersion::V1_21_2 {
                        let mut sink = Vec::new();
                        copy_opt_nbt(r, &mut sink)?;
                        copy_opt_nbt(r, &mut sink)?;
                    }
                    write_varint(out, 0);
                } else {
                    write_varint(out, (h - 1).clamp(0, 29));
                }
            } else {
                let h = read_varint(r)?;
                let mapped_h = if h > 0 {
                    cfg.map_or(h, |c| c.map_dynamic("minecraft:painting_variant", h - 1) + 1)
                } else {
                    0
                };
                write_varint(out, mapped_h);
                if h == 0 {
                    write_varint(out, read_varint(r)?); // width
                    write_varint(out, read_varint(r)?); // height
                    copy_str(r, out)?; // asset_id
                    let mut title_buf = Vec::new();
                    let mut author_buf = Vec::new();
                    if src >= ProtocolVersion::V1_21_2 {
                        crate::text::copy_opt_text_nbt(r, &mut title_buf, src, dst)?;
                        crate::text::copy_opt_text_nbt(r, &mut author_buf, src, dst)?;
                    }
                    if dst >= ProtocolVersion::V1_21_2 {
                        if title_buf.is_empty() {
                            write_bool(out, false);
                        } else {
                            out.extend_from_slice(&title_buf);
                        }
                        if author_buf.is_empty() {
                            write_bool(out, false);
                        } else {
                            out.extend_from_slice(&author_buf);
                        }
                    }
                }
            }
        }
        Serializer::ResolvableProfile => {
            translate_resolvable_profile(r, out, src, dst)?;
        }
    }
    Ok(())
}

fn is_living_entity(et_short: &str) -> bool {
    !matches!(
        et_short,
        "" | "item"
            | "experience_orb"
            | "area_effect_cloud"
            | "arrow"
            | "spectral_arrow"
            | "trident"
            | "snowball"
            | "egg"
            | "ender_pearl"
            | "eye_of_ender"
            | "potion"
            | "splash_potion"
            | "lingering_potion"
            | "experience_bottle"
            | "fireball"
            | "small_fireball"
            | "dragon_fireball"
            | "wither_skull"
            | "shulker_bullet"
            | "llama_spit"
            | "wind_charge"
            | "breeze_wind_charge"
            | "ice_ball"
            | "firework_rocket"
            | "tnt"
            | "falling_block"
            | "item_frame"
            | "glow_item_frame"
            | "painting"
            | "leash_knot"
            | "cushion"
            | "end_crystal"
            | "evoker_fangs"
            | "fishing_bobber"
            | "lightning_bolt"
            | "marker"
            | "interaction"
            | "ominous_item_spawner"
            | "block_display"
            | "item_display"
            | "text_display"
            | "boat"
            | "chest_boat"
            | "oak_boat"
            | "spruce_boat"
            | "birch_boat"
            | "jungle_boat"
            | "acacia_boat"
            | "cherry_boat"
            | "dark_oak_boat"
            | "pale_oak_boat"
            | "mangrove_boat"
            | "poplar_boat"
            | "bamboo_raft"
            | "oak_chest_boat"
            | "spruce_chest_boat"
            | "birch_chest_boat"
            | "jungle_chest_boat"
            | "acacia_chest_boat"
            | "cherry_chest_boat"
            | "dark_oak_chest_boat"
            | "pale_oak_chest_boat"
            | "mangrove_chest_boat"
            | "poplar_chest_boat"
            | "bamboo_chest_raft"
            | "minecart"
            | "chest_minecart"
            | "command_block_minecart"
            | "furnace_minecart"
            | "hopper_minecart"
            | "spawner_minecart"
            | "tnt_minecart"
    )
}
