//! `LivingEntity.getSoundVolume()` (`LivingEntity`) — the
//! per-type volume `makeSound` passes to `playSound` and
//! `playHurtSound`/`playDeathSound` to theirs.
//!
//! The volume is not cosmetic: `Level.playSound`'s volume sets the audible
//! radius (`ServerLevel`/`PlayerList.broadcast`'s `volume * 16` window) as
//! well as the wire `volume` field, so a ghast's ambient reaches 80 blocks
//! and a bat's only 1.6.
//!
//! Every override in the reference tree:
//!
//! | type | volume | anchor |
//! |---|---|---|
//! | `Bat` | 0.1 | `Bat` |
//! | `Allay`, `Bee`, `AbstractCow`, `Wolf`, `Squid` | 0.4 | `Allay`, `Bee`, `AbstractCow`, `Wolf`, `Squid` |
//! | `AbstractCubeMob` (slime/magma cube) | `0.4 * getSize()` | `AbstractCubeMob` |
//! | `AbstractHorse` | 0.8 | `AbstractHorse` |
//! | `HappyGhast` | baby 1.0, else 4.0 | `HappyGhast` |
//! | `Warden` | 4.0 | `Warden` |
//! | `Ghast` | 5.0 | `Ghast` |
//! | `EnderDragon` | 5.0 | `EnderDragon` |
//!
//! The `Mob` default is 1.0, so every type without a row here keeps
//! `LivingEntity`'s.

use beichen_player::entity::living::MobVariant;

/// `Entity.getSoundVolume()` for a modelled mob variant.
pub fn sound_volume(variant: &MobVariant) -> f32 {
    use MobVariant as V;
    match variant {
        // `Bat`.
        V::Bat { .. } => 0.1,
        // `AbstractCubeMob` — `0.4F * getSize()`; the variant's
        // `size` is the slime magnitude (`Slime.getSize`, `Slime`
        // returns the synced `ID_SIZE`).
        V::Slime { size, .. } | V::MagmaCube { size, .. } => 0.4 * (*size as f32),
        // `Allay`, `Bee`, `AbstractCow`,
        // `Wolf`, `Squid`.
        V::Allay { .. }
        | V::Bee { .. }
        | V::Cow { .. }
        | V::Mooshroom { .. }
        | V::Wolf { .. }
        | V::Squid { .. }
        | V::GlowSquid { .. } => 0.4,
        // `AbstractHorse`.
        V::Horse { .. }
        | V::Donkey { .. }
        | V::Mule { .. }
        | V::SkeletonHorse { .. }
        | V::ZombieHorse { .. } => 0.8,
        // `HappyGhast` — `isBaby() ? 1.0F : 4.0F`.
        V::HappyGhast { .. } => {
            if variant.is_baby() {
                1.0
            } else {
                4.0
            }
        }
        // `Warden`.
        V::Warden { .. } => 4.0,
        // `Ghast`, `EnderDragon`.
        V::Ghast { .. } => 5.0,
        // `LivingEntity`.
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_player::entity::living::MobData;

    /// The table's anchors, at the values the vanilla overrides return.
    /// Built through `/summon` round-trips (`MobData::new`) so the variants
    /// carry their real field values rather than a hand-made literal.
    #[test]
    fn sound_volumes_match_the_vanilla_overrides() {
        let make = |name: &str| MobData::new(name).expect(name);
        assert_eq!(sound_volume(&make("minecraft:bat").variant), 0.1);
        assert_eq!(sound_volume(&make("minecraft:bee").variant), 0.4);
        assert_eq!(sound_volume(&make("minecraft:cow").variant), 0.4);
        assert_eq!(sound_volume(&make("minecraft:wolf").variant), 0.4);
        assert_eq!(sound_volume(&make("minecraft:horse").variant), 0.8);
        assert_eq!(sound_volume(&make("minecraft:warden").variant), 4.0);
        assert_eq!(sound_volume(&make("minecraft:ghast").variant), 5.0);
        // `AbstractCubeMob` — `0.4F * getSize()`: the volume tracks
        // the variant's own size rather than being a constant.
        let slime = make("minecraft:slime");
        let size = match slime.variant {
            MobVariant::Slime { size, .. } => size,
            _ => panic!("slime"),
        };
        assert_eq!(
            sound_volume(&slime.variant),
            0.4 * size as f32,
            "the cube volume is 0.4 * getSize() (size {size})"
        );
        // No override: `LivingEntity`'s 1.0.
        assert_eq!(sound_volume(&make("minecraft:zombie").variant), 1.0);
    }
}
