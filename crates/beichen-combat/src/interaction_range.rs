//! Interaction reach — the single gate every packet handler that names a block
//! or an entity guards with, translated from vanilla 26.3.
//!
//! Vanilla keeps the rule in two `Player` methods and calls them from every
//! handler (`ServerGamePacketListenerImpl.handleUseItemOn`,
//! `handlePickItemFromBlock`, `handlePickItemFromEntity`,
//! `handleInteract`, `handleSpectatorAction`) and from the menu and
//! sign validity checks (`AbstractContainerMenu.stillValid`,
//! `ItemCombinerMenu.stillValid`, `Container.stillValidBlockEntity`,
//! `SignBlockEntity.playerIsTooFarAwayToEdit`). The ranges are ATTRIBUTES
//! (`minecraft:block_interaction_range` 4.5, `minecraft:entity_interaction_range`
//! 3.0 — `Attributes`, plus the creative-mode modifiers
//! `ServerPlayer`), so an `/attribute` change must move the gate.
//!
//! Before this module each handler carried its own approximation of the rule — a
//! 6-block sphere for dig, pick and sign writes, 8.5 from the block centre for
//! menus, and none at all for `use_item_on` — so an out-of-range click still
//! opened menus, dug blocks and used items.

use mc_data::math::{Aabb, BlockPos, Vec3};

use beichen_state::ServerState;

/// `ServerPlayer.BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER`
/// (`ServerPlayer`).
pub const BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER: f64 = 1.0;

/// `ServerPlayer.ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER`
/// (`ServerPlayer`).
pub const ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER: f64 = 3.0;

/// `Entity.getEyePosition()` (`Entity`):
/// `position + (0, getEyeHeight(pose), 0)` — the pose-aware eye height
/// (`Entity.getEyeHeight(Pose)`), so a sneaking player's eye is at
/// 1.27 and a swimming one at 0.4.
pub fn eye_position(pos: Vec3, pose: i32) -> Vec3 {
    Vec3::new(pos.x, pos.y + beichen_player::pose_eye_height(pose), pos.z)
}

/// `Player.isWithinBlockInteractionRange(BlockPos, buffer)`
/// (`Player`):
/// `new AABB(pos).distanceToSqr(getEyePosition()) < (blockInteractionRange() + buffer)²`.
pub fn within_block_range(eye: Vec3, block_range: f64, pos: BlockPos, buffer: f64) -> bool {
    let max_range = block_range + buffer;
    Aabb::of_block(pos).distance_to_sqr(eye) < max_range * max_range
}

/// `Player.isWithinEntityInteractionRange(AABB, buffer)`
/// (`Player`):
/// `aabb.distanceToSqr(getEyePosition()) < (entityInteractionRange() + buffer)²`.
pub fn within_entity_range(eye: Vec3, entity_range: f64, bb: Aabb, buffer: f64) -> bool {
    let max_range = entity_range + buffer;
    bb.distance_to_sqr(eye) < max_range * max_range
}

/// One player's reach state for a packet: `getEyePosition()` and both ranges
/// (`Player.blockInteractionRange` `Player`,
/// `entityInteractionRange`), read once so a handler's gate and its
/// following work see the same values.
pub struct Reach {
    pub eye: Vec3,
    pub block: f64,
    pub entity: f64,
}

impl Reach {
    /// `Player.isWithinBlockInteractionRange(pos, buffer)`.
    pub fn within_block(&self, pos: BlockPos, buffer: f64) -> bool {
        within_block_range(self.eye, self.block, pos, buffer)
    }

    /// `Player.isWithinEntityInteractionRange(bb, buffer)`.
    pub fn within_entity(&self, bb: Aabb, buffer: f64) -> bool {
        within_entity_range(self.eye, self.entity, bb, buffer)
    }
}

/// [`Reach`] for one online player; `None` for an id that is not a connected
/// player (vanilla would have thrown long before any handler).
pub fn reach(server: &ServerState, eid: i32) -> Option<Reach> {
    let p = server.players().players.get(&eid)?;
    Some(Reach {
        eye: eye_position(p.pos, p.pose),
        block: p.attributes.value_now("block_interaction_range"),
        entity: p.attributes.value_now("entity_interaction_range"),
    })
}

/// `Entity.getBoundingBox()` (`Entity`) as the
/// interaction gates need it: the `Avatar` 0.6 × 1.8 box around a player's feet
/// position, a store mob's `EntityType` dimensions around its physics centre,
/// and the 1 × 1 fallback for the entity kinds whose box the store does not
/// model. One definition, so `handleInteract`, `handleSpectatorAction` and
/// `handlePickItemFromEntity` cannot drift apart again.
pub fn entity_box(server: &ServerState, eid: i32) -> Option<Aabb> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(Aabb::new(p.pos.x - 0.3, p.pos.y, p.pos.z - 0.3, p.pos.x + 0.3, p.pos.y + 1.8, p.pos.z + 0.3));
    }
    server.entity_of(eid).map(|e| {
        let (w, h) = match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => m.dims(),
            _ => (1.0, 1.0),
        };
        let (hw, hh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
        Aabb::new(e.pos.x - hw, e.pos.y - hh, e.pos.z - hw, e.pos.x + hw, e.pos.y + hh, e.pos.z + hw)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Player.isWithinBlockInteractionRange` (`Player`): the
    /// distance is to the block BOX, so the far corner of a block under the
    /// player's feet is inside the range while the same offset one block past it
    /// is not.
    #[test]
    fn block_range_measures_to_the_box() {
        let eye = Vec3::new(0.5, 1.62, 0.5);
        // Standing on the block: distance 0.
        assert!(within_block_range(eye, 4.5, BlockPos::new(0, 0, 0), 1.0));
        // 5 blocks east: the nearest face is at x = 5, so 4.5 away < 5.5.
        assert!(within_block_range(eye, 4.5, BlockPos::new(5, 0, 0), 1.0));
        // 6 blocks east is one past the 5.5 budget.
        assert!(!within_block_range(eye, 4.5, BlockPos::new(6, 0, 0), 1.0));
        // The buffer is part of the rule: 6 blocks is inside a 1.0 block buffer
        // only when the attribute grows, which is what the attribute does.
        assert!(within_block_range(eye, 5.5, BlockPos::new(6, 0, 0), 1.0));
    }

    #[test]
    fn entity_range_measures_to_the_box() {
        let eye = Vec3::new(0.5, 1.62, 0.5);
        let bb = Aabb::new(4.0, 0.0, 0.0, 4.6, 1.8, 0.6);
        // Nearest point is 3.5 away: inside 3.0 + 3.0.
        assert!(within_entity_range(eye, 3.0, bb, 3.0));
        let far = Aabb::new(6.0, 0.0, 0.0, 6.6, 1.8, 0.6);
        // 5.5 > 6.0? No — 5.0 < 6.0, still inside; 7 blocks is outside.
        assert!(within_entity_range(eye, 3.0, far, 3.0));
        let past = Aabb::new(7.0, 0.0, 0.0, 7.6, 1.8, 0.6);
        assert!(!within_entity_range(eye, 3.0, past, 3.0));
    }

    /// `Entity.getEyePosition` (`Entity`) is pose aware: the
    /// crouching eye (`Avatar.POSE_DIMENSIONS`) sits 0.35 lower.
    #[test]
    fn eye_position_follows_the_pose() {
        let pos = Vec3::new(1.0, 64.0, 1.0);
        let near = |a: f64, b: f64| (a - b).abs() < 1.0e-9;
        assert!(near(eye_position(pos, beichen_player::pose::STANDING).y, 65.62));
        assert!(near(eye_position(pos, beichen_player::pose::CROUCHING).y, 65.27));
        assert!(near(eye_position(pos, beichen_player::pose::SWIMMING).y, 64.4));
    }
}
