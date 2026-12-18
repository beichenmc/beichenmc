//! Version-parameterized `Particle` wire translator across protocols 763..=777.

use mc_protocol::{DecodeError, Encode};

use crate::config_phase::ConfigState;
use crate::generated::{ProtocolVersion, RegistryKind};
use crate::items::{translate_item_template_or_slot_with_cfg, SlotForm};
use crate::mappings::ViaMappings;
use crate::wire::*;

#[inline]
fn rgb_floats_to_i32(r: f32, g: f32, b: f32) -> i32 {
    let cr = (r.clamp(0.0, 1.0) * 255.0).round() as i32;
    let cg = (g.clamp(0.0, 1.0) * 255.0).round() as i32;
    let cb = (b.clamp(0.0, 1.0) * 255.0).round() as i32;
    (cr << 16) | (cg << 8) | cb
}

#[inline]
fn rgb_i32_to_floats(rgb: i32) -> (f32, f32, f32) {
    let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
    let b = (rgb & 0xFF) as f32 / 255.0;
    (r, g, b)
}

/// Translate one `Particle` (`VarInt particle_id | extra_data`) from `src` to `dst`.
pub fn translate_particle(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    translate_particle_with_cfg(r, out, src, dst, None)
}

/// Translate one `Particle` (`VarInt particle_id | extra_data`) from `src` to `dst`,
/// forwarding `cfg` so `minecraft:item` particle components remap synced dynamic registries.
pub fn translate_particle_with_cfg(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<()> {
    let src_id = read_varint(r)?;
    let (dst_id, extra_bytes) = translate_particle_split_with_cfg(src_id, r, src, dst, cfg)?;
    write_varint(out, dst_id);
    out.extend_from_slice(&extra_bytes);
    Ok(())
}

/// Translate a particle when `src_id` was read separately from its `extra_data` (needed for
/// `1.20.1..=1.20.4` `LevelParticles`, where `particle_id` precedes position/offsets and `extra_data`
/// follows `count`). Returns `(dst_particle_id, dst_extra_bytes)`.
pub fn translate_particle_split(
    src_id: i32,
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<(i32, Vec<u8>)> {
    translate_particle_split_with_cfg(src_id, r, src, dst, None)
}

/// Translate a split particle (`src_id` + `extra_data`) with optional [`ConfigState`] for
/// dynamic registry remapping inside `minecraft:item` particle data components.
pub fn translate_particle_split_with_cfg(
    src_id: i32,
    r: &mut &[u8],
    src: ProtocolVersion,
    dst: ProtocolVersion,
    cfg: Option<&ConfigState>,
) -> WireResult<(i32, Vec<u8>)> {
    let maps = ViaMappings::global();
    let src_name = maps
        .registry_name(RegistryKind::ParticleType, src, src_id)
        .unwrap_or("minecraft:cloud");
    let src_short = src_name.strip_prefix("minecraft:").unwrap_or(src_name);

    let poplar_downgrade_color: Option<i32> = if src >= ProtocolVersion::V26_3
        && dst < ProtocolVersion::V26_3
    {
        match src_short {
            "red_poplar_leaves" => Some(0xFF_C8_38_28u32 as i32),
            "orange_poplar_leaves" => Some(0xFF_E0_78_20u32 as i32),
            "yellow_poplar_leaves" => Some(0xFF_E8_C8_30u32 as i32),
            _ => None,
        }
    } else {
        None
    };

    let fallback_particle_id = || -> i32 {
        maps.registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:cloud")
            .or_else(|| maps.registry_id_by_name(RegistryKind::ParticleType, dst, "minecraft:poof"))
            .unwrap_or(0)
    };
    let dst_id = if poplar_downgrade_color.is_some() {
        let fallback_name = if dst >= ProtocolVersion::V1_21_5 {
            "minecraft:tinted_leaves"
        } else {
            "minecraft:cherry_leaves"
        };
        maps.registry_id_by_name(RegistryKind::ParticleType, dst, fallback_name)
            .or_else(|| maps.map_registry(RegistryKind::ParticleType, src, dst, src_id))
            .unwrap_or_else(fallback_particle_id)
    } else {
        maps.map_registry(RegistryKind::ParticleType, src, dst, src_id)
            .unwrap_or_else(fallback_particle_id)
    };
    let dst_name = maps
        .registry_name(RegistryKind::ParticleType, dst, dst_id)
        .unwrap_or("minecraft:cloud");
    let dst_short = dst_name.strip_prefix("minecraft:").unwrap_or(dst_name);

    let mut out = Vec::with_capacity(24);

    // 1. Read source extra data (consuming exact source wire bytes!)
    enum Extra {
        None,
        BlockState(i32),
        Dust { color: i32, scale: f32 },
        DustTransition { from: i32, to: i32, scale: f32 },
        ColorI32(i32),
        Float(f32),
        VarInt(i32),
        Item(Vec<u8>), // already translated to dst's item form
        Vibration(Vec<u8>),
        Trail { target: [u8; 24], color: i32, duration: i32 },
        SpellEffect { color: i32, power: f32 },
        Geyser { water_blocks: i32, burst_impulse: f32 },
    }

    let extra = match src_short {
        "block" | "block_marker" | "falling_dust" | "dust_pillar" | "block_crumble" => {
            let st = read_varint(r)?;
            Extra::BlockState(maps.map_block_state(src, dst, st))
        }
        "dust" => {
            if src <= ProtocolVersion::V1_21 {
                let cr = read_f32(r)?;
                let cg = read_f32(r)?;
                let cb = read_f32(r)?;
                let scale = read_f32(r)?;
                Extra::Dust {
                    color: rgb_floats_to_i32(cr, cg, cb),
                    scale,
                }
            } else {
                let color = read_i32(r)?;
                let scale = read_f32(r)?;
                Extra::Dust { color, scale }
            }
        }
        "dust_color_transition" => {
            if src <= ProtocolVersion::V1_20_3 {
                // 1.20.1..=1.20.4: fromRGB (3xf32), scale (f32), toRGB (3xf32)
                let fr = read_f32(r)?;
                let fg = read_f32(r)?;
                let fb = read_f32(r)?;
                let scale = read_f32(r)?;
                let tr = read_f32(r)?;
                let tg = read_f32(r)?;
                let tb = read_f32(r)?;
                Extra::DustTransition {
                    from: rgb_floats_to_i32(fr, fg, fb),
                    to: rgb_floats_to_i32(tr, tg, tb),
                    scale,
                }
            } else if src <= ProtocolVersion::V1_21 {
                // 1.20.5..=1.21.1: fromRGB (3xf32), toRGB (3xf32), scale (f32)
                let fr = read_f32(r)?;
                let fg = read_f32(r)?;
                let fb = read_f32(r)?;
                let tr = read_f32(r)?;
                let tg = read_f32(r)?;
                let tb = read_f32(r)?;
                let scale = read_f32(r)?;
                Extra::DustTransition {
                    from: rgb_floats_to_i32(fr, fg, fb),
                    to: rgb_floats_to_i32(tr, tg, tb),
                    scale,
                }
            } else {
                let from = read_i32(r)?;
                let to = read_i32(r)?;
                let scale = read_f32(r)?;
                Extra::DustTransition { from, to, scale }
            }
        }
        "entity_effect" if src >= ProtocolVersion::V1_20_5 => Extra::ColorI32(read_i32(r)?),
        "tinted_leaves" if src >= ProtocolVersion::V1_21_5 => Extra::ColorI32(read_i32(r)?),
        "flash" if src >= ProtocolVersion::V1_21_9 => Extra::ColorI32(read_i32(r)?),
        "dragon_breath" if src >= ProtocolVersion::V1_21_11 => Extra::Float(read_f32(r)?),
        "effect" | "instant_effect" if src >= ProtocolVersion::V1_21_11 => {
            let color = read_i32(r)?;
            let power = read_f32(r)?;
            Extra::SpellEffect { color, power }
        }
        "sculk_charge" => Extra::Float(read_f32(r)?),
        "shriek" => Extra::VarInt(read_varint(r)?),
        "item" => {
            let src_form = if src >= ProtocolVersion::V26_1 {
                SlotForm::ItemStackTemplate
            } else {
                SlotForm::Slot
            };
            let dst_form = if dst >= ProtocolVersion::V26_1 {
                SlotForm::ItemStackTemplate
            } else {
                SlotForm::Slot
            };
            let mut item_out = Vec::with_capacity(32);
            translate_item_template_or_slot_with_cfg(r, &mut item_out, src, dst, src_form, dst_form, cfg)?;
            Extra::Item(item_out)
        }
        "vibration" => {
            let mut vbuf = Vec::with_capacity(28);
            let pos_type = if src <= ProtocolVersion::V1_20_3 {
                let s = read_str(r)?;
                match s.strip_prefix("minecraft:").unwrap_or(&s) {
                    "block" => 0,
                    "entity" => 1,
                    _ => 0,
                }
            } else {
                read_varint(r)?
            };
            if dst <= ProtocolVersion::V1_20_3 {
                write_str(&mut vbuf, if pos_type == 1 { "minecraft:entity" } else { "minecraft:block" });
            } else {
                write_varint(&mut vbuf, pos_type);
            }
            match pos_type {
                0 => copy_bytes(r, &mut vbuf, 8)?, // block position i64
                1 => {
                    let eid = read_varint(r)?;
                    write_varint(&mut vbuf, eid);
                    copy_bytes(r, &mut vbuf, 4)?; // eye height f32
                }
                other => return Err(DecodeError::UnknownPositionSource(other)),
            }
            let ticks = read_varint(r)?;
            write_varint(&mut vbuf, ticks);
            Extra::Vibration(vbuf)
        }
        "trail" => {
            let mut target = [0u8; 24];
            target.copy_from_slice(read_bytes(r, 24)?);
            let color = read_i32(r)?;
            let duration = if src >= ProtocolVersion::V1_21_4 {
                read_varint(r)?
            } else {
                20
            };
            Extra::Trail { target, color, duration }
        }
        "geyser" | "geyser_plume" if src >= ProtocolVersion::V26_2 => {
            Extra::Geyser { water_blocks: read_i32(r)?, burst_impulse: 0.0 }
        }
        "geyser_base" | "geyser_poof" if src >= ProtocolVersion::V26_2 => {
            let wb = read_i32(r)?;
            let bi = read_f32(r)?;
            Extra::Geyser { water_blocks: wb, burst_impulse: bi }
        }
        _ => Extra::None,
    };

    // 2. Write destination extra data matching `dst_short` in `dst`
    match dst_short {
        "block" | "block_marker" | "falling_dust" | "dust_pillar" | "block_crumble" => {
            let st = match extra {
                Extra::BlockState(s) => s,
                _ => 1,
            };
            write_varint(&mut out, st);
        }
        "dust" => {
            let (color, scale) = match extra {
                Extra::Dust { color, scale } => (color, scale),
                _ => (0x00FF_0000, 1.0),
            };
            if dst <= ProtocolVersion::V1_21 {
                let (cr, cg, cb) = rgb_i32_to_floats(color);
                cr.encode(&mut out);
                cg.encode(&mut out);
                cb.encode(&mut out);
                scale.encode(&mut out);
            } else {
                color.encode(&mut out);
                scale.encode(&mut out);
            }
        }
        "dust_color_transition" => {
            let (from, to, scale) = match extra {
                Extra::DustTransition { from, to, scale } => (from, to, scale),
                _ => (0x00FF_0000, 0x00FF_FFFF, 1.0),
            };
            if dst <= ProtocolVersion::V1_20_3 {
                let (fr, fg, fb) = rgb_i32_to_floats(from);
                let (tr, tg, tb) = rgb_i32_to_floats(to);
                fr.encode(&mut out);
                fg.encode(&mut out);
                fb.encode(&mut out);
                scale.encode(&mut out);
                tr.encode(&mut out);
                tg.encode(&mut out);
                tb.encode(&mut out);
            } else if dst <= ProtocolVersion::V1_21 {
                let (fr, fg, fb) = rgb_i32_to_floats(from);
                let (tr, tg, tb) = rgb_i32_to_floats(to);
                fr.encode(&mut out);
                fg.encode(&mut out);
                fb.encode(&mut out);
                tr.encode(&mut out);
                tg.encode(&mut out);
                tb.encode(&mut out);
                scale.encode(&mut out);
            } else {
                from.encode(&mut out);
                to.encode(&mut out);
                scale.encode(&mut out);
            }
        }
        "entity_effect" if dst >= ProtocolVersion::V1_20_5 => {
            let color = match extra {
                Extra::ColorI32(c) => c,
                _ => -1,
            };
            color.encode(&mut out);
        }
        "tinted_leaves" if dst >= ProtocolVersion::V1_21_5 => {
            let color = match extra {
                Extra::ColorI32(c) => c,
                _ => poplar_downgrade_color.unwrap_or(-1),
            };
            color.encode(&mut out);
        }
        "flash" if dst >= ProtocolVersion::V1_21_9 => {
            let color = match extra {
                Extra::ColorI32(c) => c,
                _ => -1,
            };
            color.encode(&mut out);
        }
        "dragon_breath" if dst >= ProtocolVersion::V1_21_11 => {
            let power = match extra {
                Extra::Float(p) => p,
                _ => 1.0,
            };
            power.encode(&mut out);
        }
        "effect" | "instant_effect" if dst >= ProtocolVersion::V1_21_11 => {
            let (color, power) = match extra {
                Extra::SpellEffect { color, power } => (color, power),
                _ => (-1, 1.0),
            };
            color.encode(&mut out);
            power.encode(&mut out);
        }
        "sculk_charge" => {
            let roll = match extra {
                Extra::Float(f) => f,
                _ => 0.0,
            };
            roll.encode(&mut out);
        }
        "shriek" => {
            let delay = match extra {
                Extra::VarInt(v) => v,
                _ => 0,
            };
            write_varint(&mut out, delay);
        }
        "item" => {
            if let Extra::Item(bytes) = extra {
                out.extend_from_slice(&bytes);
            } else if !dst.has_data_components() {
                write_bool(&mut out, true);
                write_varint(&mut out, 1);
                1i8.encode(&mut out);
                out.push(0x00);
            } else if dst >= ProtocolVersion::V26_1 {
                write_varint(&mut out, 1);
                write_varint(&mut out, 1);
                write_varint(&mut out, 0);
                write_varint(&mut out, 0);
            } else {
                write_varint(&mut out, 1);
                write_varint(&mut out, 1);
                write_varint(&mut out, 0);
                write_varint(&mut out, 0);
            }
        }
        "vibration" => {
            if let Extra::Vibration(bytes) = extra {
                out.extend_from_slice(&bytes);
            } else {
                if dst <= ProtocolVersion::V1_20_3 {
                    write_str(&mut out, "minecraft:block");
                } else {
                    write_varint(&mut out, 0);
                }
                0i64.encode(&mut out);
                write_varint(&mut out, 1);
            }
        }
        "trail" => {
            if let Extra::Trail { target, color, duration } = extra {
                out.extend_from_slice(&target);
                color.encode(&mut out);
                if dst >= ProtocolVersion::V1_21_4 {
                    write_varint(&mut out, duration);
                }
            } else {
                out.extend_from_slice(&[0u8; 24]);
                (-1i32).encode(&mut out);
                if dst >= ProtocolVersion::V1_21_4 {
                    write_varint(&mut out, 1);
                }
            }
        }
        "geyser" | "geyser_plume" if dst >= ProtocolVersion::V26_2 => {
            let wb = match extra {
                Extra::Geyser { water_blocks, .. } => water_blocks,
                _ => 1,
            };
            wb.encode(&mut out);
        }
        "geyser_base" | "geyser_poof" if dst >= ProtocolVersion::V26_2 => {
            let (wb, bi) = match extra {
                Extra::Geyser { water_blocks, burst_impulse } => (water_blocks, burst_impulse),
                _ => (1, 0.0),
            };
            wb.encode(&mut out);
            bi.encode(&mut out);
        }
        _ => {}
    }

    Ok((dst_id, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_particle_remaps_dynamic_enchantment_ids_using_config_state() {
        let maps = ViaMappings::global();
        if !ViaMappings::has_multi_version() {
            return;
        }
        let src = ProtocolVersion::V26_4;
        let item_particle_src = maps
            .registry_id_by_name(RegistryKind::ParticleType, src, "minecraft:item")
            .expect("26.4 item particle");
        let diamond_sword_src = maps
            .registry_id_by_name(RegistryKind::Item, src, "minecraft:diamond_sword")
            .expect("26.4 diamond_sword");
        let ench_comp_src = maps
            .registry_id_by_name(RegistryKind::DataComponentType, src, "minecraft:enchantments")
            .expect("26.4 enchantments component");

        // Build a 26.4 `minecraft:item` particle carrying a diamond sword with dynamic
        // enchantment backend ID 42 (level 5) that must remap to client ID 3 via ConfigState.
        let mut src_wire = Vec::new();
        write_varint(&mut src_wire, item_particle_src);
        // ItemStackTemplate (26.1+): item_id | count | added_count | removed_count | components
        write_varint(&mut src_wire, diamond_sword_src);
        write_varint(&mut src_wire, 1);
        write_varint(&mut src_wire, 1); // 1 added component
        write_varint(&mut src_wire, 0); // 0 removed components
        write_varint(&mut src_wire, ench_comp_src);
        // Enchantments (1.21.5+): VarInt(count) | (VarInt(ench_id) | VarInt(level))
        write_varint(&mut src_wire, 1);
        write_varint(&mut src_wire, 42);
        write_varint(&mut src_wire, 5);

        let mut cfg = ConfigState::default();
        let mut ench_map = vec![0i32; 43];
        ench_map[42] = 3;
        cfg.dynamic_maps
            .insert("minecraft:enchantment".to_owned(), ench_map.clone());
        cfg.tag_dynamic_maps
            .insert("minecraft:enchantment".to_owned(), ench_map);

        for dst in [ProtocolVersion::V1_21_11, ProtocolVersion::V26_3] {
            let mut r = src_wire.as_slice();
            let mut dst_wire = Vec::new();
            translate_particle_with_cfg(&mut r, &mut dst_wire, src, dst, Some(&cfg))
                .expect("item particle translation with ConfigState");
            assert!(r.is_empty(), "must consume all source bytes for {dst}");

            let mut dr = dst_wire.as_slice();
            let dst_pid = read_varint(&mut dr).unwrap();
            assert_eq!(
                maps.registry_name(RegistryKind::ParticleType, dst, dst_pid),
                Some("minecraft:item")
            );
            if dst >= ProtocolVersion::V26_1 {
                // ItemStackTemplate: item_id | count | added | removed | comp_id | ench_count | ench_id | lvl
                let _item_id = read_varint(&mut dr).unwrap();
                let count = read_varint(&mut dr).unwrap();
                assert_eq!(count, 1);
            } else {
                // Slot (<=1.21.11): count | item_id | added | removed | comp_id | ench_count | ench_id | lvl
                let count = read_varint(&mut dr).unwrap();
                assert_eq!(count, 1);
                let _item_id = read_varint(&mut dr).unwrap();
            }
            let added = read_varint(&mut dr).unwrap();
            let removed = read_varint(&mut dr).unwrap();
            assert_eq!((added, removed), (1, 0));
            let dst_cid = read_varint(&mut dr).unwrap();
            assert_eq!(
                maps.registry_name(RegistryKind::DataComponentType, dst, dst_cid),
                Some("minecraft:enchantments")
            );
            let n_ench = read_varint(&mut dr).unwrap();
            let remapped_ench_id = read_varint(&mut dr).unwrap();
            let lvl = read_varint(&mut dr).unwrap();
            assert_eq!((n_ench, remapped_ench_id, lvl), (1, 3, 5));
            assert!(dr.is_empty());
        }
    }
}
