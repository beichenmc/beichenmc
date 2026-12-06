//! `Mannequin` — `decoration
//! Mannequin` (26.1.2).
//!
//! An `Avatar` (a `LivingEntity` subclass) with no goals, no
//! movement and no damage path: the server keeps the synched
//! profile / pose / arm / layer state and the NBT round-trip;
//! `aiStep`'s `updateSwingTime` is the only per-tick behavior
//! and is client-side for us (the swing anim is driven by the
//! arm swing packet, which the ported player path already
//! carries).
//!
//! Vanilla anchors: `Mannequin` (synched data,
//! save/load), `Avatar` (main-hand +
//! model-customisation ids 15/16), `EntityType`
//! (0.6×1.8, eye 1.62, tracking 32, update interval 2).

use mc_protocol::item::ResolvableProfile;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::text::Text;

use super::store::MetaOut;

/// `Mannequin` state. `LivingEntity`-side state the port's
/// `EntData::Mob` normally carries (health, air, …) is not
/// modelled for the mannequin: it is never hurt, never drowns
/// and never despawns (`removeWhenFarAway` is false for the
/// `MISC` category's `Mannequin::create` — the type has no
/// `Mob` goals, so `checkDespawn` never runs).
#[derive(Clone, Debug)]
pub struct MannequinData {
    /// `DATA_PROFILE` (17) — `Mannequin`.
    pub profile: ResolvableProfile,
    /// `DATA_IMMOVABLE` (18) — `Mannequin`.
    pub immovable: bool,
    /// `DATA_DESCRIPTION` (19) — `Mannequin`.
    /// `None` = hidden (`hide_description: true`).
    pub description: Option<Text>,
    /// `Avatar.DATA_PLAYER_MAIN_HAND` (15) —
    /// `Avatar`; `HumanoidArm` codec
    /// (`0` left, `1` right).
    pub main_hand: i32,
    /// `Avatar.DATA_PLAYER_MODE_CUSTOMISATION` (16) — the
    /// `PlayerModelPart` mask; `Mannequin` starts with every
    /// layer shown (`ALL_LAYERS`, `Mannequin`).
    pub layers: i8,
    /// `hidden_layers` as saved (`Mannequin`): the
    /// inverse mask the codec round-trips through. The wire
    /// metadata always carries the *positive* mask; the NBT
    /// key carries the inverse.
    pub hidden_layers: i8,
    /// The in-memory `description` field (`Mannequin`)
    /// — the component behind `DATA_DESCRIPTION` before
    /// `hideDescription` masks it.
    pub raw_description: Text,
    /// `Mannequin.hideDescription`.
    pub hide_description: bool,
    /// `Entity.getPose` — `Pose` id (0 STANDING, 1 FALL_FLYING,
    /// 2 SLEEPING, 3 SWIMMING, 4 SPIN_ATTACK, 5 CROUCHING,
    /// 6 DYING; `Mannequin.POSE_CODEC` validates the subset
    /// STANDING/CROUCHING/SWIMMING/FALL_FLYING/SLEEPING,
    /// `Mannequin`).
    pub pose: i32,
}

impl Default for MannequinData {
    /// `Mannequin` constructor + `defineSynchedData`
    /// (`Mannequin`): the default profile is
    /// `ResolvableProfile.Static.EMPTY`, every model part
    /// shown, right main hand, standing, description
    /// `entity.minecraft.mannequin.label`.
    fn default() -> Self {
        Self {
            profile: ResolvableProfile {
                profile: mc_protocol::item::ProfileOrPartial::Partial(
                    mc_protocol::item::PartialProfile {
                        name: None,
                        id: None,
                        properties: Vec::new(),
                    },
                ),
                skin_patch: mc_protocol::item::PlayerSkinPatch::default(),
            },
            immovable: false,
            description: Some(Text::translatable("entity.minecraft.mannequin.label")),
            main_hand: 1,
            layers: 0x7f,
            hidden_layers: 0,
            raw_description: Text::translatable("entity.minecraft.mannequin.label"),
            hide_description: false,
            pose: 0,
        }
    }
}

/// `LivingEntity.setHealth(this.getMaxHealth())` in the constructor
/// (`LivingEntity`) with the `generic.max_health` default of 20
/// (`Attributes`). A mannequin never takes damage, so its health stays
/// at that value: the one `LivingEntity` slot that differs from its
/// `defineSynchedData` default of 1.0 (`LivingEntity`).
const MANNEQUIN_HEALTH: f32 = 20.0;

impl MannequinData {
    /// `Mannequin` synched data — `defineSynchedData` (`Mannequin`).
    /// `Entity` owns 0-7; `LivingEntity` 8-14 hold their `defineSynchedData`
    /// values except health (`LivingEntity`); `Avatar` owns 15/16
    /// (`Avatar`) and `Mannequin` 17-19. The pairing filter drops
    /// every slot still at its default, so only health and the layer mask reach
    /// a fresh mannequin's pairing packet.
    pub fn metadata(&self, out: &mut MetaOut) {
        out.push(EntityDataItem::new(8, EntityDataValue::Byte(0)));
        out.push(EntityDataItem::new(9, EntityDataValue::Float(MANNEQUIN_HEALTH)));
        out.push(EntityDataItem::new(10, EntityDataValue::Particles(Vec::new())));
        out.push(EntityDataItem::new(11, EntityDataValue::Boolean(false)));
        out.push(EntityDataItem::new(12, EntityDataValue::Int(0)));
        out.push(EntityDataItem::new(13, EntityDataValue::Int(0)));
        out.push(EntityDataItem::new(14, EntityDataValue::OptionalBlockPos(None)));
        out.push(EntityDataItem::new(
            15,
            EntityDataValue::HumanoidArm(self.main_hand),
        ));
        out.push(EntityDataItem::new(
            16,
            EntityDataValue::Byte(self.layers),
        ));
        out.push(EntityDataItem::new(
            17,
            EntityDataValue::ResolvableProfile(Box::new(self.profile.clone())),
        ));
        out.push(EntityDataItem::new(
            18,
            EntityDataValue::Boolean(self.immovable),
        ));
        out.push(EntityDataItem::new(
            19,
            EntityDataValue::OptionalComponent(self.description.clone().map(Box::new)),
        ));
    }

    /// `Mannequin.updateDescription` — recompute
    /// the synched description from the raw field + the hide
    /// knob.
    pub fn update_description(&mut self) {
        self.description = if self.hide_description {
            None
        } else {
            Some(self.raw_description.clone())
        };
    }

    /// `Mannequin.isImmobile` — an immovable
    /// mannequin never moves.
    pub fn is_immobile(&self) -> bool {
        self.immovable
    }

    /// `Mannequin.isEffectiveAi`.
    pub fn is_effective_ai(&self) -> bool {
        !self.immovable
    }
}

/// `Mannequin.LAYERS_CODEC` decode (`Mannequin`):
/// a list of shown `PlayerModelPart` names → the inverse mask
/// stored under `hidden_layers`. The port stores the NBT mask
/// directly (`from_nbt`), so this helper exists for the
/// SNBT-list form the vanilla codec reads.
pub fn hidden_layers_from_names(names: &[String]) -> i8 {
    let mut mask = 0x7f_i32;
    for n in names {
        let part = match n.as_str() {
            "cape" => 0x01,
            "jacket" => 0x02,
            "left_sleeve" => 0x04,
            "right_sleeve" => 0x08,
            "left_pants" => 0x10,
            "right_pants" => 0x20,
            "hat" => 0x40,
            _ => continue,
        };
        mask &= !part;
    }
    mask as i8
}

/// `PlayerModelPart.getMask` inverse — the wire mask the
/// codec's `unmap` produces (`Mannequin`): the
/// parts whose mask bit is *clear* in `hidden_layers`.
pub fn layer_names(mask: i8) -> Vec<&'static str> {
    let m = mask as i32;
    let mut names = Vec::new();
    for (name, bit) in [
        ("cape", 0x01),
        ("jacket", 0x02),
        ("left_sleeve", 0x04),
        ("right_sleeve", 0x08),
        ("left_pants", 0x10),
        ("right_pants", 0x20),
        ("hat", 0x40),
    ] {
        if m & bit == 0 {
            names.push(name);
        }
    }
    names
}
