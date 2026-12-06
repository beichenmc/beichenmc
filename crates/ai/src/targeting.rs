//! `TargetingConditions` — `TargetingConditions`.

use crate::world::EntityRef;
use mc_data::math::Vec3;

pub type Selector = fn(&EntityRef) -> bool;

/// A selector that also sees the *targeter* (the mob). Vanilla's
/// `TargetingConditions.Selector.test(target, level)` closes over the mob, so
/// per-mob gates (e.g. the slime's `Math.abs(target.getY() - this.getY()) <=
/// 4.0`, `cubemob/Slime`) can be expressed as plain fn pointers here.
pub type MobSelector = fn(&EntityRef, &EntityRef) -> bool;

/// Vanilla targeting predicate used by sensors and attack AI.
#[derive(Clone, Debug)]
pub struct TargetingConditions {
    pub is_combat: bool,
    pub range: f64,
    pub check_line_of_sight: bool,
    pub test_invisible: bool,
    pub selector: Option<Selector>,
    /// Optional per-mob gate (`selector(target, targeter)`).
    pub mob_selector: Option<MobSelector>,
}

impl TargetingConditions {
    pub fn for_combat() -> Self {
        Self {
            is_combat: true,
            range: -1.0,
            check_line_of_sight: true,
            test_invisible: true,
            selector: None,
            mob_selector: None,
        }
    }

    pub fn for_non_combat() -> Self {
        Self {
            is_combat: false,
            range: -1.0,
            check_line_of_sight: true,
            test_invisible: true,
            selector: None,
            mob_selector: None,
        }
    }

    pub fn range(mut self, range: f64) -> Self {
        self.range = range;
        self
    }

    pub fn ignore_line_of_sight(mut self) -> Self {
        self.check_line_of_sight = false;
        self
    }

    pub fn ignore_invisibility_testing(mut self) -> Self {
        self.test_invisible = false;
        self
    }

    /// `TargetingConditions.test` — `TargetingConditions`.
    pub fn test(
        &self,
        targeter: Option<&EntityRef>,
        target: &EntityRef,
        difficulty_peaceful: bool,
        has_los: bool,
    ) -> bool {
        if let Some(t) = targeter {
            if t.id == target.id {
                return false;
            }
        }
        if !target.can_be_seen_by_anyone {
            return false;
        }
        if let Some(sel) = self.selector {
            if !sel(target) {
                return false;
            }
        }
        if let Some(sel) = self.mob_selector {
            if let Some(t) = targeter {
                if !sel(target, t) {
                    return false;
                }
            }
        }
        if targeter.is_none() {
            if self.is_combat && (!target.can_be_seen_as_enemy || difficulty_peaceful) {
                return false;
            }
        } else {
            let t = targeter.unwrap();
            if self.is_combat && (!t.can_attack || t.is_allied) {
                return false;
            }
            if self.range > 0.0 {
                let modifier = if self.test_invisible {
                    target.visibility_percent_for(t.type_id)
                } else {
                    1.0
                };
                let vis = (self.range * modifier).max(2.0);
                let d2 = t.distance_to_sqr(target.pos);
                if d2 > vis * vis {
                    return false;
                }
            }
            if self.check_line_of_sight && !has_los {
                return false;
            }
        }
        true
    }

    pub fn test_pos(&self, from: Vec3, target: &EntityRef, has_los: bool) -> bool {
        let dummy = EntityRef {
            id: -1,
            pos: from,
            eye_y: from.y,
            is_player: false,
            is_alive: true,
            can_be_seen_by_anyone: true,
            can_be_seen_as_enemy: true,
            invisible: false,
            visibility_percent: 1.0,
            mob_visibility: None,
            is_spectator: false,
            is_allied: false,
            cat_resting: false,
            llama_strength: None,
            type_id: 0,
            tame: None,
            type_name: "",
            health: 1.0,
            is_creative: false,
            discrete: false,
            has_last_hurt_mob: false,
            target_id: None,
            main_hand: mc_data::item::Item::AIR,
            off_hand: mc_data::item::Item::AIR,
            armor: [mc_data::item::Item::AIR; 4],
            x_rot: 0.0,
            y_rot: 0.0,
            age: 0,
            is_baby: false,
            is_in_love: false,
            is_panicking: false,
            hoglin_can_be_hunted: false,
            item: None,
            can_attack: true,
            bb_width: 0.6,
            bb_height: 1.8,
            sheep_blue: false,
            item_has_pickup_delay: false,
            item_in_water: false,
        };
        self.test(Some(&dummy), target, false, has_los)
    }
}
