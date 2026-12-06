//! Vanilla `net.minecraft.world.level.pathfinder` port.

mod amphibious;
mod eval;
mod finder;
mod fly;
mod node;
mod swim;
mod walk;

pub use amphibious::{AmphibiousNodeEvaluator, find_amphibious_path};
pub use eval::{NodeEvaluator, PathTypeCache, PathfindingContext, is_burning_block};
pub use finder::{NodeEval, PathFinder, find_walk_path, find_walk_path_with};
pub use swim::{SwimNodeEvaluator, find_swim_path};
pub use fly::FlyNodeEvaluator;
pub use node::{BinaryHeap, Node, Path, Target};
pub use walk::{WalkNodeEvaluator, check_neighbour_blocks, get_floor_level, get_path_type_from_state, get_path_type_static};

/// `PathComputationType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathComputationType {
    Land,
    Water,
    Air,
}

/// `PathType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PathType {
    Blocked = 0,
    Open = 1,
    Walkable = 2,
    WalkableDoor = 3,
    Trapdoor = 4,
    PowderSnow = 5,
    OnTopOfPowderSnow = 6,
    Fence = 7,
    Lava = 8,
    Water = 9,
    WaterBorder = 10,
    Rail = 11,
    UnpassableRail = 12,
    FireInNeighbor = 13,
    Fire = 14,
    DamagingInNeighbor = 15,
    Damaging = 16,
    DoorOpen = 17,
    DoorWoodClosed = 18,
    DoorIronClosed = 19,
    Breach = 20,
    Leaves = 21,
    StickyHoney = 22,
    Cocoa = 23,
    DamageCautious = 24,
    OnTopOfTrapdoor = 25,
    BigMobsCloseToDanger = 26,
}

impl PathType {
    pub const COUNT: usize = 27;

    /// `PathType.getMalus` — `PathType`.
    pub fn malus(self) -> f32 {
        match self {
            PathType::Blocked => -1.0,
            PathType::Open => 0.0,
            PathType::Walkable => 0.0,
            PathType::WalkableDoor => 0.0,
            PathType::Trapdoor => 0.0,
            PathType::PowderSnow => -1.0,
            PathType::OnTopOfPowderSnow => 0.0,
            PathType::Fence => -1.0,
            PathType::Lava => -1.0,
            PathType::Water => 8.0,
            PathType::WaterBorder => 8.0,
            PathType::Rail => 0.0,
            PathType::UnpassableRail => -1.0,
            PathType::FireInNeighbor => 8.0,
            PathType::Fire => 16.0,
            PathType::DamagingInNeighbor => 8.0,
            PathType::Damaging => -1.0,
            PathType::DoorOpen => 0.0,
            PathType::DoorWoodClosed => -1.0,
            PathType::DoorIronClosed => -1.0,
            PathType::Breach => 4.0,
            PathType::Leaves => -1.0,
            PathType::StickyHoney => 8.0,
            PathType::Cocoa => 0.0,
            PathType::DamageCautious => 0.0,
            PathType::OnTopOfTrapdoor => 0.0,
            PathType::BigMobsCloseToDanger => 4.0,
        }
    }
}
