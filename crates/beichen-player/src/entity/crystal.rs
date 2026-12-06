//! `EndCrystal` runtime state (`EndCrystal`, 26.1.2).
//!
//! Behavior (tick fire, hurt explosion, fight callback) lives in
//! `server::gameplay::mobs::crystal`; this is the `EntData::Crystal` payload.
//!
//! Vanilla anchors:
//! - `EndCrystal` — `DATA_BEAM_TARGET` (OPTIONAL_BLOCK_POS, wire
//!   index 8; base `Entity` ids 0-7) and `DATA_SHOW_BOTTOM` (BOOLEAN, 9).
//! - `EndCrystal` — `time` (long, ticks).

use mc_data::math::BlockPos;

pub struct CrystalData {
    /// `DATA_BEAM_TARGET` — `null` when no beam.
    pub beam_target: Option<BlockPos>,
    /// `DATA_SHOW_BOTTOM` (`end_crystal` NBT `ShowBottom`).
    pub show_bottom: bool,
    /// `EndCrystal.time` (NBT `Time`) — ticks lived.
    pub age: i64,
}

impl CrystalData {
    pub fn new(beam_target: Option<BlockPos>, show_bottom: bool) -> Self {
        Self { beam_target, show_bottom, age: 0 }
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
