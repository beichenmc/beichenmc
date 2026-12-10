//! `Sensing` — `Sensing`.

use crate::world::MobWorld;
use mc_data::math::Vec3;

/// Line-of-sight cache cleared each tick.
/// Uses small `Vec<i32>`s instead of `FxHashSet<i32>` so idle mobs (95%+) do zero
/// heap allocations and small target sets (1-4 entities) avoid hashing overhead.
pub struct Sensing {
    seen: Vec<i32>,
    unseen: Vec<i32>,
}

impl Sensing {
    pub fn new() -> Self {
        Self {
            seen: Vec::new(),
            unseen: Vec::new(),
        }
    }

    /// `Sensing.tick` — `Sensing`.
    #[inline]
    pub fn tick(&mut self) {
        self.seen.clear();
        self.unseen.clear();
    }

    /// `Sensing.hasLineOfSight` — `Sensing`.
    #[inline]
    pub fn has_line_of_sight(&mut self, world: &dyn MobWorld, from: Vec3, to: Vec3, target_id: i32) -> bool {
        if self.seen.contains(&target_id) {
            return true;
        }
        if self.unseen.contains(&target_id) {
            return false;
        }
        let los = world.has_line_of_sight(from, to);
        if los {
            self.seen.push(target_id);
        } else {
            self.unseen.push(target_id);
        }
        los
    }
}

impl Default for Sensing {
    fn default() -> Self {
        Self::new()
    }
}
