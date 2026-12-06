//! `Sensing` — `Sensing`.

use rustc_hash::FxHashSet;

use crate::world::MobWorld;
use mc_data::math::Vec3;

/// Line-of-sight cache cleared each tick.
pub struct Sensing {
    seen: FxHashSet<i32>,
    unseen: FxHashSet<i32>,
}

impl Sensing {
    pub fn new() -> Self {
        Self {
            seen: FxHashSet::default(),
            unseen: FxHashSet::default(),
        }
    }

    /// `Sensing.tick` — `Sensing`.
    pub fn tick(&mut self) {
        self.seen.clear();
        self.unseen.clear();
    }

    /// `Sensing.hasLineOfSight` — `Sensing`.
    pub fn has_line_of_sight(&mut self, world: &dyn MobWorld, from: Vec3, to: Vec3, target_id: i32) -> bool {
        if self.seen.contains(&target_id) {
            return true;
        }
        if self.unseen.contains(&target_id) {
            return false;
        }
        let los = world.has_line_of_sight(from, to);
        if los {
            self.seen.insert(target_id);
        } else {
            self.unseen.insert(target_id);
        }
        los
    }
}

impl Default for Sensing {
    fn default() -> Self {
        Self::new()
    }
}
