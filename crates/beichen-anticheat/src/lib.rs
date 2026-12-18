//! `beichen-anticheat` — engine-native anticheat for BeichenMC.
//!
//! Java anticheats shadow every chunk and entity and re-implement Mojang's physics in a plugin.
//! BeichenMC owns the authoritative engine, so this crate validates against it directly:
//!
//! | module | what it does | built on |
//! |---|---|---|
//! | [`movement`] | Grim-style discrete input-grid movement verifier (Fly, Speed, Step, Jesus, NoSlow, AntiKB, NoFall, Phase, Elytra, Spider, BoatFly) | `mc_physics::{collide, fluid, glide}` over any immutable [`mc_physics::BlockGetter`] |
//! | [`combat`] | 40-tick lag-compensation ring buffer, Reach / Hitbox / Wall-hit / Backtrack, rotation GCD (AimAssist), AutoClicker statistics | `mc_physics::clip_blocks` |
//! | [`timing`] | microsecond packet cadence: Timer, Blink/FakeLag, PingSpoof against kernel `TCP_INFO` RTT | plain `u64` micros |
//! | [`xray`] | inline Anti-Xray section obfuscator + UHC ore-tunnel scorer | `mc_world::Section`, `mc_data::block` |
//! | [`antiesp`] | multi-point LOS + acoustic Anti-ESP + metadata redaction | `mc_physics::clip_blocks` over `&impl BlockGetter` |
//! | [`engine`] / [`config`] | VL accumulation with time decay, Shadow/Alert/Mitigate, [`ViolationEvent`], [`engine::ServerBridge`] | everything above |
//!
//! No module owns a copy of the world: movement, combat, and Anti-ESP borrow the caller's `BlockGetter`
//! (`&W`, immutable, so a worker pool can verify many players in parallel), and the Anti-Xray pass
//! reads the shared chunk `Section` and only materialises replacement data for sections that
//! actually contain hidden ore.
//!
//! The hot paths use only stack structs and fixed-size arrays; the only heap use is the
//! per-player state allocated once at join (and `mc_physics::collide`'s own shape scratch).
#![forbid(unsafe_code)]

pub mod antiesp;
pub mod blocks;
pub mod combat;
pub mod config;
pub mod engine;
pub mod movement;
pub mod timing;
pub mod xray;

pub use antiesp::{
    AntiEspTracker, ArmorSlotMetadata, EquipmentRedactor, ImpulseKind, TargetInfo,
    ViewerInfo, ViewerRelation, VisibilityDecision, VisibleMetadata,
};
pub use combat::AttackMetrics;
pub use config::{
    AntiEspConfig, AnticheatConfig, BedrockMovementConfig, BedrockPose, BedrockTimingConfig,
    CheckSettings, ClientPhysicsTier, ClientVersionProfile, Mode,
};
pub use engine::{
    Action, AnticheatEngine, Evidence, PlayerPolicyOverride, ServerBridge, ViolationEvent,
};
pub use movement::DeclaredInput;

use serde::{Deserialize, Serialize};

/// Opaque per-connection player handle (the server can use the entity id or a hash of the UUID).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PlayerId(pub u64);

impl From<u64> for PlayerId {
    #[inline]
    fn from(id: u64) -> Self {
        Self(id)
    }
}

/// Network entity id of a tracked (attackable) entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntityId(pub i32);

/// Broad grouping used for alert routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Movement,
    Combat,
    Network,
    World,
}

macro_rules! checks {
    ($( $variant:ident => ($name:literal, $cat:ident) ),+ $(,)?) => {
        /// Every detector the engine can raise.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum CheckKind { $( $variant ),+ }

        impl CheckKind {
            /// All checks in declaration order (index == [`CheckKind::index`]).
            pub const ALL: &'static [CheckKind] = &[ $( CheckKind::$variant ),+ ];
            /// Number of checks.
            pub const COUNT: usize = Self::ALL.len();
            /// Stable lowercase name used in alerts and `beichenmc.yml`.
            pub const fn name(self) -> &'static str {
                match self { $( CheckKind::$variant => $name ),+ }
            }
            /// Alert-routing category.
            pub const fn category(self) -> Category {
                match self { $( CheckKind::$variant => Category::$cat ),+ }
            }
            /// Dense index into per-check arrays.
            #[inline]
            pub const fn index(self) -> usize { self as usize }
        }
    };
}

checks! {
    Fly => ("fly", Movement),
    Speed => ("speed", Movement),
    Step => ("step", Movement),
    Jesus => ("jesus", Movement),
    NoSlow => ("no_slow", Movement),
    AntiKb => ("anti_kb", Movement),
    NoFall => ("no_fall", Movement),
    Phase => ("phase", Movement),
    Elytra => ("elytra", Movement),
    Spider => ("spider", Movement),
    BoatFly => ("boat_fly", Movement),
    Reach => ("reach", Combat),
    Hitbox => ("hitbox", Combat),
    WallHit => ("wall_hit", Combat),
    Backtrack => ("backtrack", Combat),
    AimAssist => ("aim_assist", Combat),
    AutoClicker => ("auto_clicker", Combat),
    KillAura => ("kill_aura", Combat),
    Timer => ("timer", Network),
    Blink => ("blink", Network),
    PingSpoof => ("ping_spoof", Network),
    XrayTunnel => ("xray_tunnel", World),
    Scaffold => ("scaffold", World),
    Nuker => ("nuker", World),
    FastBreak => ("fast_break", World),
}

/// A single detector result before VL accounting: produced by the stateless-ish check modules,
/// consumed by [`AnticheatEngine`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Finding {
    pub check: CheckKind,
    /// How far over the limit, in units of the check's tolerance (>= 1.0 for a real flag).
    pub severity: f64,
    /// Value the engine predicted/allowed.
    pub expected: f64,
    /// Value the client actually produced.
    pub actual: f64,
    /// Short static explanation (no allocation) for staff alerts.
    pub note: &'static str,
}

/// Fixed-capacity list of findings for one packet (no heap).
#[derive(Clone, Copy, Debug)]
pub struct Findings {
    items: [Option<Finding>; Findings::CAP],
    len: usize,
}

impl Findings {
    pub const CAP: usize = 6;

    pub const fn new() -> Self {
        Self { items: [None; Self::CAP], len: 0 }
    }

    pub fn push(&mut self, f: Finding) {
        if self.len < Self::CAP {
            self.items[self.len] = Some(f);
            self.len += 1;
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &Finding> {
        self.items[..self.len].iter().flatten()
    }

    pub fn contains(&self, check: CheckKind) -> bool {
        self.iter().any(|f| f.check == check)
    }
}

impl Default for Findings {
    fn default() -> Self {
        Self::new()
    }
}

// ---- tiny Vec3 helpers (mc_data::math::Vec3 has no operators) ----

use mc_data::math::Vec3;

#[inline]
pub(crate) fn v_sub(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

#[cfg(test)]
#[inline]
pub(crate) fn v_add(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

#[inline]
pub(crate) fn v_len(a: Vec3) -> f64 {
    (a.x * a.x + a.y * a.y + a.z * a.z).sqrt()
}

#[inline]
pub(crate) fn h_len(a: Vec3) -> f64 {
    (a.x * a.x + a.z * a.z).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_names_unique_and_indexed() {
        for (i, c) in CheckKind::ALL.iter().enumerate() {
            assert_eq!(c.index(), i);
        }
        let mut names: Vec<_> = CheckKind::ALL.iter().map(|c| c.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), CheckKind::COUNT);
    }

    #[test]
    fn findings_cap() {
        let mut f = Findings::new();
        for _ in 0..10 {
            f.push(Finding { check: CheckKind::Fly, severity: 1.0, expected: 0.0, actual: 1.0, note: "x" });
        }
        assert_eq!(f.len(), Findings::CAP);
        assert!(f.contains(CheckKind::Fly));
        assert!(!f.contains(CheckKind::Speed));
    }
}
