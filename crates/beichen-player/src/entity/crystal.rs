//! `EndCrystal` runtime state.
//!
//! Behavior (tick fire, hurt explosion, fight callback) lives in
//! `server::gameplay::mobs::crystal`; this is the `EntData::Crystal` payload.
//!
//! Vanilla anchors:
//! - `EndCrystal` — `DATA_BEAM_TARGET` (OPTIONAL_BLOCK_POS, wire
//!   index 8; base `Entity` ids 0-7) and `DATA_SHOW_BOTTOM` (BOOLEAN, 9).

use mc_data::math::BlockPos;

pub struct CrystalData {
    /// `DATA_BEAM_TARGET` — `null` when no beam.
    pub beam_target: Option<BlockPos>,
    /// `DATA_SHOW_BOTTOM` (`end_crystal` NBT `ShowBottom`).
    pub show_bottom: bool,
    /// 26.4 doesn't persist the animation clock. Keep any older `Time` or
    /// datapack extension exactly as saved, without inventing one on tick.
    pub(crate) saved_extras: Option<Box<mc_nbt::Compound>>,
}

impl CrystalData {
    pub fn new(beam_target: Option<BlockPos>, show_bottom: bool) -> Self {
        Self { beam_target, show_bottom, saved_extras: None }
    }
}

impl Default for CrystalData {
    /// Vanilla construction state: no beam, bottom plate shown
    /// (`EndCrystal` `DEFAULT_SHOW_BOTTOM = true`,
    /// `defineSynchedData`).
    fn default() -> Self {
        Self::new(None, true)
    }
}
