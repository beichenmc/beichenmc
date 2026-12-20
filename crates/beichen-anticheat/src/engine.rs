//! `AnticheatEngine`: per-player state, VL decay, Shadow/Alert/Mitigate modes, and [`ServerBridge`].
//!
//! # Hookup into `beichen-server` (~10 lines)
//! ```ignore
//! // 1. At server boot (from `beichenmc.yml` `anticheat:` section):
//! let mut ac = AnticheatEngine::new(config.anticheat.clone());
//!
//! // 2. On player join / quit:
//! ac.add_player(PlayerId(p.id), p.pos, p.on_ground);
//!
//! // 3. End of entity tick (record attackable entity poses into the 40-tick lag ring buffer):
//! ac.record_entity_pose(EntityId(e.id), tick, e.aabb());
//!
//! // 4. On inbound Play packets (`reader_task` monotonic `ts_us` + `TCP_INFO` snapshot):
//! let events = ac.on_move(PlayerId(p.id), &world, &client_move, &ctx, ts_us, tcp_info);
//! ac.dispatch(&events, &mut my_server_bridge); // setback / staff alerts / replay marker / WASM
//!
//! // 5. On outbound `LevelChunkWithLight` section write:
//! ac.write_obfuscated_section(sec, neighbors, out_buf);
//! ```

use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::BlockGetter;
use mc_world::section::Section;
use rustc_hash::FxHashMap;
use serde::Serialize;

use crate::antiesp::{AntiEspTracker, ImpulseKind, TargetInfo, ViewerInfo, VisibilityDecision};
use crate::blocks::{BlockBreakInput, BlockPlaceInput, BlockVerifier};
use crate::combat::{AttackCheckInput, AttackMetrics, CombatVerifier, EntityHistory};
use crate::config::{AnticheatConfig, ClientPhysicsTier, ClientVersionProfile, Mode};
use crate::movement::{ClientMove, MovementVerifier, PlayerContext, VehicleMoveInput};
use crate::timing::{TcpTelemetry, TimingVerifier};
use crate::xray::{OreTable, SectionNeighbors, TunnelScorer, write_obfuscated_section_network};
use crate::{Category, CheckKind, EntityId, Finding, PlayerId};

mod history;
pub use history::MovementSample;
use history::MotionHistory;

mod vec3_serde {
    use mc_data::math::Vec3;
    use serde::Serializer;

    pub fn serialize<S: Serializer>(v: &Vec3, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeTuple;
        let mut tup = s.serialize_tuple(3)?;
        tup.serialize_element(&v.x)?;
        tup.serialize_element(&v.y)?;
        tup.serialize_element(&v.z)?;
        tup.end()
    }
}

/// Concrete enforcement decision emitted inside a [`ViolationEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Recorded in Shadow mode or before `alert_vl` was reached.
    LogOnly,
    /// Notify online staff / Discord webhook.
    Alert,
    /// Teleport/setback player to last valid position (movement exploits in `Mitigate` mode).
    Setback(#[serde(with = "vec3_serde")] Vec3),
    /// Reject/cancel the combat interaction (combat exploits in `Mitigate` mode).
    CancelAttack,
    /// Reject/cancel a block place or break (Scaffold / Nuker / FastBreak in `Mitigate` mode).
    CancelBlock,
    /// Flag mining session for staff / replay review.
    FlagXray,
}

/// Structured evidence attached to every [`ViolationEvent`] (JSON/replay/WASM ready).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Evidence {
    pub expected: f64,
    pub actual: f64,
    pub note: &'static str,
    #[serde(with = "vec3_serde")]
    pub pos: Vec3,
}

/// Emitted whenever a detector fires (including `Shadow` mode so telemetry/replay markers see it).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ViolationEvent {
    pub player: PlayerId,
    pub check: CheckKind,
    pub category: Category,
    pub mode: Mode,
    pub action: Action,
    pub vl: f64,
    pub severity: f64,
    /// Corroboration of this finding, not a probability of cheating.
    pub confidence: f64,
    pub tick: u64,
    pub timestamp_us: u64,
    pub evidence: Evidence,
}

/// Hook trait implemented by `beichen-server` to route alerts, replay markers, mitigations, and
/// WASM plugin events without coupling `beichen-anticheat` to server internals.
pub trait ServerBridge {
    /// Deliver staff chat/hover alert (`Action::Alert` or higher).
    fn on_staff_alert(&mut self, _event: &ViolationEvent) {}
    /// Emit a bookmark/marker into the `.bcr` flight recorder (even in `Shadow` mode).
    fn on_replay_marker(&mut self, _event: &ViolationEvent) {}
    /// Apply enforcement (`Action::Setback`, `Action::CancelAttack`, etc.).
    fn on_mitigate(&mut self, _event: &ViolationEvent) {}
    /// Forward structured event to WASM plugins (`on_anticheat_violation`).
    fn on_wasm_hook(&mut self, _event: &ViolationEvent) {}
}

#[derive(Clone, Debug)]
struct CheckVl {
    vl: f64,
    last_decay_us: u64,
}

impl Default for CheckVl {
    fn default() -> Self {
        Self { vl: 0.0, last_decay_us: 0 }
    }
}

/// Per-player runtime policy override controlled by WASM plugins (e.g. `beichen-sentinel` or game modes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerPolicyOverride {
    /// Optional per-player mode override (`None` = inherit global/per-check config).
    pub mode: Option<Mode>,
    /// Bitmask of exempted [`Category`] values (bit 0 = Movement, 1 = Combat, 2 = Network, 3 = World).
    pub exemption_mask: u32,
    /// Server tick until which `exemption_mask` stays active (`0` = no active exemption).
    pub exemption_until_tick: u64,
    /// Optional silent melee reach clamp (blocks); `0.0` = disabled.
    pub silent_reach_clamp: f32,
    /// Optional silent damage multiplier (`1.0` = unmodified).
    pub silent_damage_scale: f32,
}

impl Default for PlayerPolicyOverride {
    fn default() -> Self {
        Self {
            mode: None,
            exemption_mask: 0,
            exemption_until_tick: 0,
            silent_reach_clamp: 0.0,
            silent_damage_scale: 1.0,
        }
    }
}

impl PlayerPolicyOverride {
    #[inline]
    pub fn is_exempt(&self, cat: Category, tick: u64) -> bool {
        if self.exemption_mask == 0 || self.exemption_until_tick == 0 || tick > self.exemption_until_tick {
            return false;
        }
        let bit = match cat {
            Category::Movement => 1u32 << 0,
            Category::Combat => 1u32 << 1,
            Category::Network => 1u32 << 2,
            Category::World => 1u32 << 3,
        };
        (self.exemption_mask & bit) != 0
    }
}

/// Per-player bundle of all anticheat verifiers and VL counters.
#[derive(Clone, Debug)]
pub struct PlayerState {
    pub movement: MovementVerifier,
    pub combat: CombatVerifier,
    pub blocks: BlockVerifier,
    pub timing: TimingVerifier,
    pub xray: TunnelScorer,
    pub policy: PlayerPolicyOverride,
    pub version_profile: ClientVersionProfile,
    history: MotionHistory,
    vls: [CheckVl; CheckKind::COUNT],
}

impl PlayerState {
    pub fn new(spawn_pos: Vec3, on_ground: bool) -> Self {
        Self {
            movement: MovementVerifier::new(spawn_pos, on_ground),
            combat: CombatVerifier::new(),
            blocks: BlockVerifier::new(),
            timing: TimingVerifier::new(),
            xray: TunnelScorer::new(),
            policy: PlayerPolicyOverride::default(),
            version_profile: ClientVersionProfile::default(),
            history: MotionHistory::new(),
            vls: core::array::from_fn(|_| CheckVl::default()),
        }
    }

    /// Oldest to newest. Resets retain the evidence leading up to a correction.
    pub fn movement_history(&self) -> &std::collections::VecDeque<MovementSample> {
        &self.history.samples
    }
}

/// Top-level anticheat engine owned by the server tick/network pipeline.
pub struct AnticheatEngine {
    pub config: AnticheatConfig,
    pub ore_table: Arc<OreTable>,
    pub antiesp: AntiEspTracker,
    players: FxHashMap<PlayerId, PlayerState>,
    entity_history: FxHashMap<EntityId, EntityHistory>,
}

impl AnticheatEngine {
    pub fn new(config: AnticheatConfig) -> Self {
        let ore_table = Arc::new(OreTable::from_config(&config.xray));
        Self {
            config,
            ore_table,
            antiesp: AntiEspTracker::new(),
            players: FxHashMap::default(),
            entity_history: FxHashMap::default(),
        }
    }

    pub fn reload_config(&mut self, config: AnticheatConfig) {
        self.ore_table = Arc::new(OreTable::from_config(&config.xray));
        self.config = config;
    }

    pub fn ore_table_arc(&self) -> Arc<OreTable> {
        Arc::clone(&self.ore_table)
    }

    pub fn set_player_policy(&mut self, id: PlayerId, policy: PlayerPolicyOverride) {
        if let Some(p) = self.players.get_mut(&id) {
            p.policy = policy;
        }
    }

    pub fn player_policy(&self, id: PlayerId) -> PlayerPolicyOverride {
        self.players.get(&id).map_or_default(|p| p.policy)
    }

    /// Setback-capable checks must run before committing movement side effects.
    /// The usual unpinned path only needs the global/player mode.
    pub fn may_setback(&self, id: PlayerId) -> bool {
        if !self.config.enabled || self.config.mode == Mode::Off {
            return false;
        }
        let policy = self.player_policy(id).mode;
        if let Some(mode) = policy {
            return mode == Mode::Mitigate;
        }
        self.config.mode == Mode::Mitigate || self.config.checks.iter().any(|(&kind, settings)| {
            settings.enabled && settings.mode == Some(Mode::Mitigate)
                && (kind.category() == Category::Movement || matches!(kind, CheckKind::Timer | CheckKind::Blink))
        })
    }

    pub fn set_player_version(&mut self, id: PlayerId, profile: ClientVersionProfile) {
        if let Some(p) = self.players.get_mut(&id) {
            if p.version_profile != profile {
                p.history.reset_confidence();
            }
            p.version_profile = profile;
        }
    }

    /// Diagnostic clock only: untrusted client boundaries cannot accelerate VL.
    pub fn note_client_tick_end(&mut self, id: PlayerId) {
        if let Some(p) = self.players.get_mut(&id) {
            p.history.client_tick = p.history.client_tick.wrapping_add(1);
        }
    }

    pub fn player_version(&self, id: PlayerId) -> ClientVersionProfile {
        self.players.get(&id).map_or_default(|p| p.version_profile)
    }

    /// Update whether `id` is using Bedrock Touch input (only takes effect for Bedrock players).
    pub fn set_player_touch_input(&mut self, id: PlayerId, is_touch_input: bool) {
        if let Some(p) = self.players.get_mut(&id) {
            p.version_profile = p.version_profile.with_touch_input(is_touch_input);
        }
    }

    /// Whether `id` currently has Bedrock Touch attack-angle relaxation enabled.
    pub fn is_player_touch_input(&self, id: PlayerId) -> bool {
        self.players
            .get(&id)
            .is_some_and(|p| p.version_profile.is_touch_input)
    }

    pub fn add_player(&mut self, id: PlayerId, spawn_pos: Vec3, on_ground: bool) {
        self.players.insert(id, PlayerState::new(spawn_pos, on_ground));
    }

    pub fn remove_player(&mut self, id: PlayerId) {
        self.players.remove(&id);
        self.antiesp.remove_player(id);
    }

    /// Record an acoustic/combat impulse for Anti-ESP reveal hysteresis.
    pub fn record_acoustic_impulse(
        &mut self,
        target: PlayerId,
        pos: Vec3,
        kind: ImpulseKind,
        tick: u64,
    ) {
        if self.config.enabled && self.config.antiesp.enabled {
            self.antiesp
                .record_impulse(target, pos, kind, tick, &self.config.antiesp);
        }
    }

    /// Evaluate native LOS + acoustic Anti-ESP visibility and metadata redaction for `(viewer, target)`.
    #[inline(always)]
    pub fn check_visibility<G: BlockGetter>(
        &mut self,
        viewer: ViewerInfo,
        target: TargetInfo,
        world: &G,
        tick: u64,
    ) -> VisibilityDecision {
        self.check_visibility_dyn(viewer, target, world, tick)
    }

    /// Non-generic core of [`Self::check_visibility`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn check_visibility_dyn(
        &mut self,
        viewer: ViewerInfo,
        target: TargetInfo,
        world: &dyn BlockGetter,
        tick: u64,
    ) -> VisibilityDecision {
        if !self.config.enabled || !self.config.antiesp.enabled {
            return VisibilityDecision::Visible {
                redact_equipment: false,
                redact_health: false,
            };
        }
        self.antiesp
            .evaluate_dyn(viewer, target, world, tick, &self.config.antiesp)
    }

    pub fn player(&self, id: PlayerId) -> Option<&PlayerState> {
        self.players.get(&id)
    }

    pub fn player_mut(&mut self, id: PlayerId) -> Option<&mut PlayerState> {
        self.players.get_mut(&id)
    }

    /// Record an attackable entity's bounding box for `tick` into its 40-tick lag buffer.
    pub fn record_entity_pose(&mut self, entity: EntityId, tick: u64, aabb: Aabb) {
        self.entity_history.entry(entity).or_default().push(tick, aabb);
    }

    pub fn remove_entity(&mut self, entity: EntityId) {
        self.entity_history.remove(&entity);
    }

    /// Drop any entity history entry whose latest sample is older than `max_age_ticks`
    /// (`MH-050`: prevents unbounded growth and multi-hundred-ms rehash stalls).
    pub fn prune_stale_entities(&mut self, current_tick: u64, max_age_ticks: u64) {
        self.entity_history.retain(|_, hist| {
            hist.latest_tick()
                .is_some_and(|t| current_tick.saturating_sub(t) <= max_age_ticks)
        });
    }

    pub fn entity_history(&self, entity: EntityId) -> Option<&EntityHistory> {
        self.entity_history.get(&entity)
    }

    pub fn push_teleport(&mut self, id: PlayerId, pos: Vec3) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.push_teleport(pos);
        }
    }

    /// Confirm a server teleport upon `ServerboundAcceptTeleportation`, resyncing both
    /// movement anchor and rotation GCD baseline.
    pub fn ack_teleport(&mut self, id: PlayerId, pos: Vec3, on_ground: bool) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.ack_teleport(pos, on_ground);
            p.history.reset_confidence();
            p.combat.reset_rotation();
        }
    }

    /// Record an active attached firework rocket boost on an Elytra-gliding player.
    pub fn record_firework_boost(&mut self, id: PlayerId, grace_ticks: u8) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.record_firework_boost(grace_ticks);
        }
    }

    /// Record a canceled/rolled-back Elytra firework rocket (Bedrock 6-tick rollback grace).
    pub fn record_firework_cancel(&mut self, id: PlayerId, grace_ticks: u8) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.record_firework_cancel(grace_ticks);
        }
    }

    /// Record a server Wind Charge impulse for Bedrock vertical/horizontal impulse envelope tracking.
    pub fn record_wind_charge_impulse(&mut self, id: PlayerId, vel: Vec3, tick: u64) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.record_wind_charge_impulse(vel, tick);
        }
    }

    /// Record a Riptide trident spin-attack launch (20-tick Bedrock movement grace).
    pub fn record_riptide_launch(&mut self, id: PlayerId) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.record_riptide_launch();
        }
    }

    /// Notify anticheat of a dimension change (resets anchor + arms Bedrock 5-tick abstention).
    pub fn notify_dimension_change(&mut self, id: PlayerId, spawn_pos: Vec3, on_ground: bool) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.notify_dimension_change(spawn_pos, on_ground);
            p.history.reset_confidence();
            p.combat.reset_rotation();
        }
    }

    /// Notify anticheat of a gamemode change (arms Bedrock 5-tick abstention).
    pub fn notify_gamemode_change(&mut self, id: PlayerId) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.notify_gamemode_change();
            p.history.reset_confidence();
        }
    }

    /// Notify anticheat of a mount/dismount event (arms Bedrock 5-tick abstention).
    pub fn notify_mount_change(&mut self, id: PlayerId) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.notify_mount_change();
            p.history.reset_confidence();
        }
    }

    pub fn push_velocity(&mut self, id: PlayerId, vel: Vec3, tick: u64) {
        self.push_velocity_tx(id, vel, tick, None);
    }

    pub fn push_velocity_tx(&mut self, id: PlayerId, vel: Vec3, tick: u64, tx_id: Option<i32>) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.push_velocity_tx(vel, tick, tx_id);
        }
    }

    /// Record an additive explosion velocity impulse (`ClientboundExplodePacket`, `MH-053`/`MH-037`).
    pub fn push_explosion_velocity(&mut self, id: PlayerId, vel: Vec3, tick: u64) {
        self.push_explosion_velocity_tx(id, vel, tick, None);
    }

    pub fn push_explosion_velocity_tx(
        &mut self,
        id: PlayerId,
        vel: Vec3,
        tick: u64,
        tx_id: Option<i32>,
    ) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.push_explosion_velocity_tx(vel, tick, tx_id);
        }
    }

    /// Confirm a monotonic `ClientboundPing` transaction upon `ServerboundPlay::Pong(tx_id)`.
    pub fn ack_transaction(&mut self, id: PlayerId, tx_id: i32, tick: u64) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.ack_transaction(tx_id, tick);
        }
    }

    /// Take the latest realized-vs-expected horizontal KB ratio for `id` (if a KB resolved).
    pub fn take_last_kb_ratio(&mut self, id: PlayerId) -> Option<f32> {
        self.players
            .get_mut(&id)
            .and_then(|p| p.movement.take_last_kb_ratio())
    }

    /// Resync movement verifier position/velocity (e.g. while spectator or dead, `MH-058`).
    pub fn reset_player(&mut self, id: PlayerId, pos: Vec3, on_ground: bool) {
        if let Some(p) = self.players.get_mut(&id) {
            p.movement.reset(pos, on_ground);
            p.history.reset_confidence();
        }
    }

    /// Current decayed VL of `check` for `player` at `now_us`.
    pub fn vl_of(&mut self, id: PlayerId, check: CheckKind, now_us: u64) -> f64 {
        let Some(p) = self.players.get_mut(&id) else {
            return 0.0;
        };
        let settings = self.config.settings(check);
        decay_vl(&mut p.vls[check.index()], now_us, settings.decay_per_sec)
    }

    /// Verify a client movement + packet-timing step against immutable `world`.
    #[inline(always)]
    pub fn on_move<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        world: &G,
        client: &ClientMove,
        ctx: &PlayerContext,
        ts_us: u64,
        tcp: Option<TcpTelemetry>,
    ) -> Vec<ViolationEvent> {
        self.on_move_dyn(id, world, client, ctx, ts_us, tcp)
    }

    /// Non-generic core of [`Self::on_move`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn on_move_dyn(
        &mut self,
        id: PlayerId,
        world: &dyn BlockGetter,
        client: &ClientMove,
        ctx: &PlayerContext,
        ts_us: u64,
        tcp: Option<TcpTelemetry>,
    ) -> Vec<ViolationEvent> {
        let mut events = Vec::new();
        if !self.config.enabled {
            return events;
        }
        let Some(p) = self.players.get_mut(&id) else {
            return events;
        };

        let last_valid_pos = p.movement.pos;
        let last_valid_ground = p.movement.on_ground;
        let incoming_velocity = p.movement.vel;
        let version = p.version_profile;

        // Zero-copy fast path for Native Java players; compute tier-adjusted configs only for
        // TranslatedJava / Bedrock sessions.
        let (timing_findings, move_findings) = if version.tier == ClientPhysicsTier::Native {
            let tf = p.timing.record_packet(ts_us, tcp, &self.config.timing);
            let mf = p
                .movement
                .verify_tick_dyn(world, client, ctx, &self.config.movement);
            (tf, mf)
        } else {
            let timing_cfg = version.effective_timing_config(&self.config.timing);
            let move_cfg = version.effective_movement_config(&self.config.movement);
            let tf = p.timing.record_packet(ts_us, tcp, &timing_cfg);
            let mf = if !version.has_native_player_input() && ctx.declared_input.is_some() {
                let mut fallback_ctx = ctx.clone();
                fallback_ctx.declared_input = None;
                p.movement
                    .verify_tick_dyn(world, client, &fallback_ctx, &move_cfg)
            } else {
                p.movement.verify_tick_dyn(world, client, ctx, &move_cfg)
            };
            (tf, mf)
        };

        let mut should_setback = false;
        for f in timing_findings
            .iter()
            .chain(move_findings.iter())
            .filter(|f| !version.is_check_exempt(f.check))
        {
            if let Some(ev) = record_finding(
                &self.config,
                id,
                p,
                f,
                client.tick,
                ts_us,
                client.pos,
                last_valid_pos,
            ) {
                if matches!(ev.action, Action::Setback(_)) {
                    should_setback = true;
                }
                events.push(ev);
            }
        }

        p.history.record(
            client, ctx, version, ts_us,
            (last_valid_pos, incoming_velocity, last_valid_ground),
            &p.movement,
            events.iter().find(|e| e.category == Category::Movement).map(|e| e.check),
        );
        if should_setback {
            p.history.reset_confidence();
            p.movement.reset(last_valid_pos, last_valid_ground);
        }
        events
    }

    /// Verify an attack against `target` using its lag-compensated [`EntityHistory`] and `world`.
    #[inline(always)]
    pub fn on_attack<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        target: EntityId,
        world: &G,
        attack: &AttackCheckInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        self.on_attack_with_metrics_dyn(id, target, world, attack, ts_us).0
    }

    /// Verify an attack and return `(events, metrics, silent_cancel)` where `silent_cancel` is true
    /// when a per-player `silent_reach_clamp` (from WASM policy) rejects an over-reach hit cleanly.
    #[inline(always)]
    pub fn on_attack_with_metrics<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        target: EntityId,
        world: &G,
        attack: &AttackCheckInput,
        ts_us: u64,
    ) -> (Vec<ViolationEvent>, Option<AttackMetrics>, bool) {
        self.on_attack_with_metrics_dyn(id, target, world, attack, ts_us)
    }

    /// Non-generic core of [`Self::on_attack_with_metrics`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn on_attack_with_metrics_dyn(
        &mut self,
        id: PlayerId,
        target: EntityId,
        world: &dyn BlockGetter,
        attack: &AttackCheckInput,
        ts_us: u64,
    ) -> (Vec<ViolationEvent>, Option<AttackMetrics>, bool) {
        self.on_attack_with_alt_eye_dyn(id, target, world, attack, None, ts_us)
    }

    /// Variant of [`Self::on_attack_with_metrics`] accepting an alternate attacker eye position
    /// (for 1-tick crouch/stand pose transitions).
    #[inline(always)]
    pub fn on_attack_with_alt_eye<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        target: EntityId,
        world: &G,
        attack: &AttackCheckInput,
        alt_eye: Option<Vec3>,
        ts_us: u64,
    ) -> (Vec<ViolationEvent>, Option<AttackMetrics>, bool) {
        self.on_attack_with_alt_eye_dyn(id, target, world, attack, alt_eye, ts_us)
    }

    /// Non-generic core of [`Self::on_attack_with_alt_eye`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn on_attack_with_alt_eye_dyn(
        &mut self,
        id: PlayerId,
        target: EntityId,
        world: &dyn BlockGetter,
        attack: &AttackCheckInput,
        alt_eye: Option<Vec3>,
        ts_us: u64,
    ) -> (Vec<ViolationEvent>, Option<AttackMetrics>, bool) {
        let mut events = Vec::new();
        if !self.config.enabled {
            return (events, None, false);
        }
        let (Some(p), Some(hist)) = (self.players.get_mut(&id), self.entity_history.get(&target)) else {
            return (events, None, false);
        };

        // Never allow PingSpoof to inflate the rewind window: bound by authoritative RTT.
        let mut bounded = *attack;
        bounded.rtt_us = attack.rtt_us.min(p.timing.authoritative_rtt_us.max(50_000));

        let version = p.version_profile;
        let (findings, metrics) = if version.tier == ClientPhysicsTier::Native && !self.config.combat.is_touch_input {
            p.combat.verify_attack_with_eyes_dyn(
                target,
                world,
                &bounded,
                alt_eye,
                hist,
                &self.config.combat,
            )
        } else {
            let combat_cfg = version.effective_combat_config(&self.config.combat);
            p.combat
                .verify_attack_with_eyes_dyn(target, world, &bounded, alt_eye, hist, &combat_cfg)
        };
        let policy = p.policy;
        let silent_cancel = !attack.creative
            && policy.silent_reach_clamp > 0.0
            && metrics.min_dist.is_finite()
            && metrics.min_dist > f64::from(policy.silent_reach_clamp);

        for f in findings.iter() {
            if let Some(ev) = record_finding(
                &self.config,
                id,
                p,
                f,
                attack.tick,
                ts_us,
                attack.attacker_eye,
                attack.attacker_eye,
            ) {
                events.push(ev);
            }
        }
        (events, Some(metrics), silent_cancel)
    }

    pub fn on_rotation(
        &mut self,
        id: PlayerId,
        y_rot: f32,
        x_rot: f32,
        tick: u64,
        ts_us: u64,
    ) -> Option<ViolationEvent> {
        if !self.config.enabled {
            return None;
        }
        let p = self.players.get_mut(&id)?;
        if p.version_profile.is_check_exempt(CheckKind::AimAssist) {
            p.combat.observe_rotation(y_rot, x_rot);
            return None;
        }
        // AimAssist GCD is a combat check: outside recent combat (5 s), track the latest
        // angle without scoring zoom/spyglass/lobby camera motion.
        if !p.combat.recently_attacked(tick, 100) {
            p.combat.observe_rotation(y_rot, x_rot);
            return None;
        }
        let pos = p.movement.pos;
        let f = p.combat.record_rotation(y_rot, x_rot, &self.config.combat)?;
        record_finding(&self.config, id, p, &f, tick, ts_us, pos, pos)
    }

    pub fn on_click(&mut self, id: PlayerId, tick: u64, ts_us: u64) -> Option<ViolationEvent> {
        if !self.config.enabled {
            return None;
        }
        let p = self.players.get_mut(&id)?;
        let pos = p.movement.pos;
        let f = p.combat.record_click(ts_us, &self.config.combat)?;
        record_finding(&self.config, id, p, &f, tick, ts_us, pos, pos)
    }

    pub fn on_pong(
        &mut self,
        id: PlayerId,
        pong_rtt_us: u64,
        tcp: Option<TcpTelemetry>,
        tick: u64,
        ts_us: u64,
    ) -> Option<ViolationEvent> {
        if !self.config.enabled {
            return None;
        }
        let p = self.players.get_mut(&id)?;
        let pos = p.movement.pos;
        let f = p.timing.record_pong(pong_rtt_us, tcp, &self.config.timing)?;
        record_finding(&self.config, id, p, &f, tick, ts_us, pos, pos)
    }

    pub fn on_block_break(
        &mut self,
        id: PlayerId,
        pos: BlockPos,
        state: BlockState,
        was_exposed: bool,
        tick: u64,
        ts_us: u64,
    ) -> Option<ViolationEvent> {
        if !self.config.enabled {
            return None;
        }
        let p = self.players.get_mut(&id)?;
        let ppos = p.movement.pos;
        let f = p
            .xray
            .record_break(pos, state, was_exposed, &self.ore_table, &self.config.xray)?;
        record_finding(&self.config, id, p, &f, tick, ts_us, ppos, ppos)
    }

    /// Verify a `ServerboundMoveVehicle` packet (`MH-062`: BoatFly / BoatSpeed).
    #[inline(always)]
    pub fn on_vehicle_move<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        world: &G,
        input: &VehicleMoveInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        self.on_vehicle_move_dyn(id, world, input, ts_us)
    }

    /// Non-generic core of [`Self::on_vehicle_move`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn on_vehicle_move_dyn(
        &mut self,
        id: PlayerId,
        world: &dyn BlockGetter,
        input: &VehicleMoveInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        let mut events = Vec::new();
        if !self.config.enabled {
            return events;
        }
        let Some(p) = self.players.get_mut(&id) else {
            return events;
        };
        let version = p.version_profile;
        let findings = if version.tier == ClientPhysicsTier::Native {
            p.movement
                .verify_vehicle_dyn(world, input, &self.config.movement)
        } else {
            let move_cfg = version.effective_movement_config(&self.config.movement);
            p.movement.verify_vehicle_dyn(world, input, &move_cfg)
        };
        for f in findings.iter().filter(|f| !version.is_check_exempt(f.check)) {
            if let Some(ev) = record_finding(
                &self.config,
                id,
                p,
                f,
                input.tick,
                ts_us,
                input.pos,
                input.prev_pos,
            ) {
                events.push(ev);
            }
        }
        events
    }

    /// Verify a block placement (`MH-063`: Scaffold / Ghost-Place / FastPlace).
    #[inline(always)]
    pub fn on_block_place<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        world: &G,
        input: &BlockPlaceInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        self.on_block_place_dyn(id, world, input, ts_us)
    }

    /// Non-generic core of [`Self::on_block_place`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn on_block_place_dyn(
        &mut self,
        id: PlayerId,
        world: &dyn BlockGetter,
        input: &BlockPlaceInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        let mut events = Vec::new();
        if !self.config.enabled {
            return events;
        }
        let Some(p) = self.players.get_mut(&id) else {
            return events;
        };
        let findings = p.blocks.verify_place_dyn(world, input, ts_us, &self.config.blocks);
        for f in findings.iter() {
            if let Some(ev) = record_finding(
                &self.config,
                id,
                p,
                f,
                input.tick,
                ts_us,
                input.eye,
                input.eye,
            ) {
                events.push(ev);
            }
        }
        events
    }

    /// Record the start of a survival block dig for FastBreak ground/water-flip tracking.
    pub fn on_dig_start(
        &mut self,
        id: impl Into<PlayerId>,
        pos: BlockPos,
        start_tick: i32,
        per_tick: f32,
        server_tick: u64,
        eye: Vec3,
    ) {
        if let Some(p) = self.players.get_mut(&id.into()) {
            p.blocks.on_dig_start(pos, start_tick, per_tick, server_tick, eye);
        }
    }

    /// Record a tick sample during an active survival block dig.
    pub fn on_dig_tick(
        &mut self,
        id: impl Into<PlayerId>,
        pos: BlockPos,
        start_tick: i32,
        per_tick: f32,
        server_tick: u64,
        eye: Vec3,
    ) {
        if let Some(p) = self.players.get_mut(&id.into()) {
            p.blocks.on_dig_tick(pos, start_tick, per_tick, server_tick, eye);
        }
    }

    /// Clear active dig tracking for `id`.
    pub fn on_dig_abort(&mut self, id: impl Into<PlayerId>) {
        if let Some(p) = self.players.get_mut(&id.into()) {
            p.blocks.on_dig_abort();
        }
    }

    /// Read `(min_expected_ticks, accumulated_progress)` for the active dig on `(pos, start_tick)`.
    pub fn active_dig_snapshot(
        &self,
        id: impl Into<PlayerId>,
        pos: BlockPos,
        start_tick: i32,
        current_per_tick: f32,
        server_tick: u64,
    ) -> (f32, f32) {
        self.players
            .get(&id.into())
            .map(|p| p.blocks.active_dig_snapshot(pos, start_tick, current_per_tick, server_tick))
            .unwrap_or((f32::INFINITY, 0.0))
    }

    /// Verify a block break / premature STOP (`MH-096`: Nuker / FastBreak / Reach / Wall Break).
    #[inline(always)]
    pub fn on_block_break_check<G: BlockGetter>(
        &mut self,
        id: PlayerId,
        world: &G,
        input: &BlockBreakInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        self.on_block_break_check_dyn(id, world, input, ts_us)
    }

    /// Non-generic core of [`Self::on_block_break_check`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn on_block_break_check_dyn(
        &mut self,
        id: PlayerId,
        world: &dyn BlockGetter,
        input: &BlockBreakInput,
        ts_us: u64,
    ) -> Vec<ViolationEvent> {
        let mut events = Vec::new();
        if !self.config.enabled {
            return events;
        }
        let Some(p) = self.players.get_mut(&id) else {
            return events;
        };
        let findings = p.blocks.verify_break_dyn(world, input, ts_us, &self.config.blocks);
        for f in findings.iter() {
            if let Some(ev) = record_finding(
                &self.config,
                id,
                p,
                f,
                input.tick,
                ts_us,
                input.eye,
                input.eye,
            ) {
                events.push(ev);
            }
        }
        events
    }

    /// Encode `section` to wire bytes with inline zero-copy Anti-Xray obfuscation (if enabled).
    pub fn write_obfuscated_section(
        &self,
        section: &Section,
        neighbors: SectionNeighbors<'_>,
        out: &mut Vec<u8>,
    ) -> usize {
        if !self.config.enabled || !self.config.xray.obfuscate {
            section.write_network(out);
            return 0;
        }
        write_obfuscated_section_network(section, neighbors, &self.ore_table, out)
    }

    /// Route emitted [`ViolationEvent`]s to staff alerts, `.bcr` replay markers, mitigations, and WASM hooks.
    pub fn dispatch<B: ServerBridge>(&self, events: &[ViolationEvent], bridge: &mut B) {
        for ev in events {
            bridge.on_replay_marker(ev);
            bridge.on_wasm_hook(ev);
            match ev.action {
                Action::LogOnly => {}
                Action::Alert => bridge.on_staff_alert(ev),
                Action::Setback(_) | Action::CancelAttack | Action::CancelBlock | Action::FlagXray => {
                    bridge.on_staff_alert(ev);
                    bridge.on_mitigate(ev);
                }
            }
        }
    }
}

fn decay_vl(entry: &mut CheckVl, now_us: u64, decay_per_sec: f64) -> f64 {
    if entry.last_decay_us > 0 && now_us > entry.last_decay_us && decay_per_sec > 0.0 {
        let dt_sec = (now_us - entry.last_decay_us) as f64 / 1_000_000.0;
        entry.vl = (entry.vl - dt_sec * decay_per_sec).max(0.0);
    }
    entry.last_decay_us = now_us;
    entry.vl
}

#[allow(clippy::too_many_arguments)]
fn record_finding(
    cfg: &AnticheatConfig,
    player: PlayerId,
    state: &mut PlayerState,
    f: &Finding,
    tick: u64,
    ts_us: u64,
    pos: Vec3,
    setback_pos: Vec3,
) -> Option<ViolationEvent> {
    if state.policy.is_exempt(f.check.category(), tick) {
        return None;
    }
    // An explicit rollout is an upper bound, even for guest policy overrides.
    let configured = cfg.effective_mode(f.check);
    let settings = cfg.settings(f.check);
    let mode = match state.policy.mode {
        Some(m) if settings.mode.is_some() => m.min(configured),
        Some(m) => m,
        None => configured,
    };
    if configured == Mode::Off || mode == Mode::Off {
        return None;
    }

    let entry = &mut state.vls[f.check.index()];
    decay_vl(entry, ts_us, settings.decay_per_sec);
    // Non-finite and teleport-scale moves fail before simulation. Keep these
    // hard constraints immediate; a prediction residual needs corroboration.
    let prediction = matches!(f.check, CheckKind::Fly | CheckKind::Spider)
        || (f.check == CheckKind::Speed && state.movement.last_prediction().is_some());
    let (confidence, credit) = if prediction {
        state.history.observe(f.check, tick)
    } else {
        (1.0, true)
    };
    if credit {
        if prediction {
            let increment = settings.weight * f.severity.clamp(0.5, 2.0) * confidence;
            let limit = settings.alert_vl.max(settings.mitigate_vl) + 5.0;
            entry.vl = (entry.vl + increment).min(limit);
        } else {
            entry.vl += settings.weight * f.severity.clamp(0.5, 10.0);
        }
    }
    let vl = entry.vl;

    let action = match mode {
        _ if !credit || confidence < 1.0 => Action::LogOnly,
        Mode::Off => return None,
        Mode::Shadow => Action::LogOnly,
        Mode::Alert => {
            if vl >= settings.alert_vl {
                Action::Alert
            } else {
                Action::LogOnly
            }
        }
        Mode::Mitigate => {
            if vl >= settings.mitigate_vl {
                match f.check.category() {
                    Category::Movement => Action::Setback(setback_pos),
                    Category::Combat => Action::CancelAttack,
                    Category::Network => {
                        if matches!(f.check, CheckKind::Timer | CheckKind::Blink) {
                            Action::Setback(setback_pos)
                        } else {
                            Action::Alert
                        }
                    }
                    Category::World => {
                        if f.check == CheckKind::XrayTunnel {
                            Action::FlagXray
                        } else {
                            Action::CancelBlock
                        }
                    }
                }
            } else if vl >= settings.alert_vl {
                Action::Alert
            } else {
                Action::LogOnly
            }
        }
    };

    Some(ViolationEvent {
        player,
        check: f.check,
        category: f.check.category(),
        mode,
        action,
        vl,
        severity: f.severity,
        confidence,
        tick,
        timestamp_us: ts_us,
        evidence: Evidence {
            expected: f.expected,
            actual: f.actual,
            note: f.note,
            pos,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CheckSettings;
    use mc_data::block::state_from_name_and_props;
    use mc_world::container::{ContainerKind, PalettedContainer};
    use std::time::Instant;

    struct FlatStone;
    impl BlockGetter for FlatStone {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            if pos.y <= 63 {
                state_from_name_and_props("minecraft:stone", &[]).unwrap()
            } else {
                BlockState::AIR
            }
        }
    }

    #[derive(Default)]
    struct TestBridge {
        alerts: usize,
        markers: usize,
        mitigations: usize,
        wasm: usize,
    }

    impl ServerBridge for TestBridge {
        fn on_staff_alert(&mut self, _: &ViolationEvent) { self.alerts += 1; }
        fn on_replay_marker(&mut self, _: &ViolationEvent) { self.markers += 1; }
        fn on_mitigate(&mut self, _: &ViolationEvent) { self.mitigations += 1; }
        fn on_wasm_hook(&mut self, _: &ViolationEvent) { self.wasm += 1; }
    }

    #[test]
    fn movement_rollout_includes_explicit_setbacks_but_not_combat_pins() {
        let mut engine = AnticheatEngine::new(AnticheatConfig::shadow());
        let pid = PlayerId(9);
        engine.add_player(pid, Vec3::ZERO, true);
        let pin = CheckSettings { mode: Some(Mode::Mitigate), ..Default::default() };
        engine.config.checks.insert(CheckKind::Reach, pin.clone());
        assert!(!engine.may_setback(pid));
        engine.config.checks.insert(CheckKind::Fly, pin);
        assert!(engine.may_setback(pid));
        engine.set_player_policy(pid, PlayerPolicyOverride { mode: Some(Mode::Alert), ..Default::default() });
        assert!(!engine.may_setback(pid));
        engine.config.mode = Mode::Off;
        assert_eq!(engine.config.effective_mode(CheckKind::Fly), Mode::Off);
    }

    #[test]
    fn movement_confidence_is_axis_local_tick_bounded_and_reset_on_correction() {
        let mut cfg = AnticheatConfig { mode: Mode::Mitigate, ..Default::default() };
        for check in [CheckKind::Fly, CheckKind::Speed] {
            cfg.checks.insert(check, CheckSettings {
                alert_vl: 0.1, mitigate_vl: 0.2, ..cfg.settings(check)
            });
        }
        let mut engine = AnticheatEngine::new(cfg);
        let pid = PlayerId(9);
        let start = Vec3::new(0.5, 70.0, 0.5);
        engine.add_player(pid, start, false);
        let ctx = PlayerContext::default();
        let mut y = start.y;
        let mut step = |engine: &mut AnticheatEngine, tick| {
            y += 0.4;
            let cm = ClientMove {
                pos: Vec3::new(start.x, y, start.z), y_rot: 0.0, x_rot: 0.0,
                on_ground: false, sprinting: false, sneaking: false, tick,
            };
            engine.note_client_tick_end(pid);
            engine.on_move(pid, &FlatStone, &cm, &ctx, tick * 50_000, None)
                .into_iter().find(|e| e.check == CheckKind::Fly).unwrap()
        };
        let first = step(&mut engine, 1);
        assert_eq!(first.action, Action::LogOnly);
        for _ in 0..4 {
            let duplicate = step(&mut engine, 1);
            assert_eq!(duplicate.vl, first.vl);
            assert_eq!(duplicate.confidence, first.confidence);
            assert_eq!(duplicate.action, Action::LogOnly);
        }
        assert_eq!(step(&mut engine, 2).action, Action::LogOnly);
        assert!(matches!(step(&mut engine, 3).action, Action::Setback(_)));
        assert_eq!(step(&mut engine, 4).action, Action::LogOnly);
        assert_eq!(step(&mut engine, 20).confidence, first.confidence);
        let p = engine.player(pid).unwrap();
        let last = p.movement_history().back().unwrap();
        assert_eq!((last.tick, last.client_tick), (20, 9));
        assert_eq!(last.finding, Some(CheckKind::Fly));
        assert!(last.predicted.unwrap().y < last.actual.y);
    }

    #[test]
    fn sustained_motion_is_bounded_and_guest_cannot_escalate_a_shadow_check() {
        let mut cfg = AnticheatConfig::default();
        cfg.checks.insert(CheckKind::Speed, CheckSettings {
            mode: Some(Mode::Shadow), ..cfg.settings(CheckKind::Speed)
        });
        let mut engine = AnticheatEngine::new(cfg);
        let pid = PlayerId(4);
        engine.add_player(pid, Vec3::new(0.5, 64.0, 0.5), true);
        engine.set_player_policy(pid, PlayerPolicyOverride {
            mode: Some(Mode::Mitigate), ..Default::default()
        });
        for tick in 1..=60 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 64.0, 0.5 + tick as f64), y_rot: 0.0, x_rot: 0.0,
                on_ground: true, sprinting: false, sneaking: false, tick,
            };
            let events = engine.on_move(pid, &FlatStone, &cm, &PlayerContext::default(), tick * 50_000, None);
            let speed = events.iter().find(|e| e.check == CheckKind::Speed).unwrap();
            assert_eq!(speed.action, Action::LogOnly);
            assert!(speed.vl <= 15.0);
            if tick == 60 {
                assert!(speed.vl >= 10.0 && speed.confidence == 1.0);
            }
        }
        let history = engine.player(pid).unwrap().movement_history();
        assert_eq!(history.front().unwrap().tick, 21);
        assert_eq!(history.back().unwrap().tick, 60);
        assert_eq!(engine.vl_of(pid, CheckKind::Speed, 19_000_000), 0.0);
        engine.remove_player(pid);
        engine.add_player(pid, Vec3::ZERO, false);
        assert!(engine.player(pid).unwrap().movement_history().is_empty());
    }

    #[test]
    fn vl_accumulation_decay_and_modes() {
        let mut cfg = AnticheatConfig {
            mode: Mode::Mitigate,
            ..Default::default()
        };
        cfg.checks.insert(
            CheckKind::Fly,
            CheckSettings {
                enabled: true,
                mode: None,
                weight: 2.0,
                alert_vl: 3.0,
                mitigate_vl: 5.0,
                decay_per_sec: 1.0,
            },
        );
        let mut engine = AnticheatEngine::new(cfg);
        let pid = PlayerId(1);
        engine.add_player(pid, Vec3::new(0.5, 70.0, 0.5), false);
        let world = FlatStone;
        let ctx = PlayerContext::default();
        let mut bridge = TestBridge::default();

        let mut got_mitigate = false;
        let mut ts = 1_000_000_u64;
        for t in 1..=10u64 {
            ts += 50_000;
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0 + t as f64 * 0.4, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let evs = engine.on_move(pid, &world, &cm, &ctx, ts, None);
            engine.dispatch(&evs, &mut bridge);
            if evs.iter().any(|e| matches!(e.action, Action::Setback(_))) {
                got_mitigate = true;
            }
        }
        assert!(got_mitigate);
        assert!(bridge.alerts > 0);
        assert!(bridge.markers >= bridge.alerts);
        assert!(bridge.mitigations > 0);
        assert!(bridge.wasm == bridge.markers);

        // After 10 seconds of idle, VL decays significantly; after 300 seconds, VL decays back to 0.
        let before = engine.vl_of(pid, CheckKind::Fly, ts);
        let after_10s = engine.vl_of(pid, CheckKind::Fly, ts + 10_000_000);
        assert!(before >= 5.0);
        assert_eq!(after_10s, (before - 10.0).max(0.0));
        let after_300s = engine.vl_of(pid, CheckKind::Fly, ts + 300_000_000);
        assert_eq!(after_300s, 0.0);

        // ViolationEvent serializes cleanly to JSON for staff alerts, replay markers, and WASM hooks.
        let sample_ev = ViolationEvent {
            player: pid,
            check: CheckKind::Fly,
            category: Category::Movement,
            mode: Mode::Alert,
            action: Action::Alert,
            vl: 5.0,
            severity: 2.0,
            confidence: 1.0,
            tick: 10,
            timestamp_us: ts,
            evidence: Evidence {
                expected: -0.08,
                actual: 0.4,
                note: "test",
                pos: Vec3::new(0.5, 70.0, 0.5),
            },
        };
        let json = serde_json::to_string(&sample_ev).unwrap();
        assert!(json.contains("\"fly\""));
        assert!(json.contains("\"alert\""));

        // Shadow mode records markers/events with LogOnly and zero alerts/mitigations.
        let mut shadow_eng = AnticheatEngine::new(AnticheatConfig::shadow());
        shadow_eng.add_player(pid, Vec3::new(0.5, 70.0, 0.5), false);
        let mut sbridge = TestBridge::default();
        let mut ts2 = 1_000_000_u64;
        for t in 1..=8u64 {
            ts2 += 50_000;
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0 + t as f64 * 0.4, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let evs = shadow_eng.on_move(pid, &world, &cm, &ctx, ts2, None);
            shadow_eng.dispatch(&evs, &mut sbridge);
        }
        assert!(sbridge.markers > 0);
        assert_eq!(sbridge.alerts, 0);
        assert_eq!(sbridge.mitigations, 0);
    }

    #[test]
    fn extreme_displacement_does_not_loop_in_alert_mode_but_rolls_back_in_mitigate() {
        let world = FlatStone;
        let ctx = PlayerContext::default();
        let pid = PlayerId(77);

        // 1. Alert mode: one extreme jump without teleport flags ONCE and advances `pos`,
        // so subsequent normal ticks at the new location do NOT spam alerts forever.
        let mut alert_eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Alert,
            ..Default::default()
        });
        alert_eng.add_player(pid, Vec3::new(0.5, 64.0, 0.5), true);
        let ev1 = alert_eng.on_move(
            pid,
            &world,
            &ClientMove {
                pos: Vec3::new(500.5, 64.0, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: 1,
            },
            &ctx,
            1_050_000,
            None,
        );
        assert!(ev1.iter().any(|e| e.check == CheckKind::Speed));
        for t in 2..=10u64 {
            let ev_next = alert_eng.on_move(
                pid,
                &world,
                &ClientMove {
                    pos: Vec3::new(500.5, 64.0, 0.5),
                    y_rot: 0.0,
                    x_rot: 0.0,
                    on_ground: true,
                    sprinting: false,
                    sneaking: false,
                    tick: t,
                },
                &ctx,
                1_000_000 + t * 50_000,
                None,
            );
            assert!(
                ev_next.is_empty(),
                "Alert mode kept spamming after extreme displacement at tick {t}: {ev_next:?}"
            );
        }

        // 2. Mitigate mode: extreme jump emits Setback(old_pos) and keeps verifier anchored at old_pos.
        let mut mit_eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Mitigate,
            ..Default::default()
        });
        let origin = Vec3::new(0.5, 64.0, 0.5);
        mit_eng.add_player(pid, origin, true);
        let ev_mit = mit_eng.on_move(
            pid,
            &world,
            &ClientMove {
                pos: Vec3::new(500.5, 64.0, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: 1,
            },
            &ctx,
            1_050_000,
            None,
        );
        assert!(
            ev_mit.iter().any(|e| e.action == Action::Setback(origin)),
            "Mitigate mode must setback to origin: {ev_mit:?}"
        );
        assert_eq!(mit_eng.player(pid).unwrap().movement.pos, origin);

        // 3. Non-combat rotations (no recent attack) do not trigger AimAssist in `on_rotation`.
        let mut cy = 0.0_f32;
        let mut cx = 0.0_f32;
        for t in 1..=45u64 {
            cy += 0.73129 + (t as f32 * 0.0137);
            cx += 0.11371 + ((t as f32 * 0.17).sin() * 0.031);
            assert!(
                alert_eng.on_rotation(pid, cy, cx, t, 2_000_000 + t * 50_000).is_none(),
                "non-combat camera rotation triggered AimAssist at tick {t}"
            );
        }
    }

    #[test]
    fn microbenchmark_latencies() {
        let cfg = AnticheatConfig::default();
        let mut engine = AnticheatEngine::new(cfg.clone());
        let pid = PlayerId(42);
        let eid = EntityId(7);
        engine.add_player(pid, Vec3::new(0.5, 64.0, 0.5), true);
        let world = FlatStone;
        let ctx = PlayerContext::default();

        // 1. Movement verification latency (legit sprinting across 2,000 ticks)
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        let mut vel = Vec3::ZERO;
        let mut ts = 1_000_000_u64;
        let mut moves = Vec::with_capacity(2000);
        for t in 1..=2000u64 {
            // Compute exact vanilla sprint step for input to simulate real client packets
            let rad = 0.0_f64;
            let _ = rad;
            let speed = 0.1 * 1.3 * (0.21600002 / (0.6_f64.powi(3)));
            vel.z += speed;
            pos.z += vel.z;
            vel.z *= 0.6 * 0.91;
            ts += 50_000;
            moves.push((t, ts, pos));
        }

        let t0 = Instant::now();
        for &(t, t_us, p) in &moves {
            let cm = ClientMove {
                pos: p,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            let evs = engine.on_move(pid, &world, &cm, &ctx, t_us, None);
            debug_assert!(evs.is_empty());
        }
        let move_us = t0.elapsed().as_secs_f64() * 1e6 / moves.len() as f64;

        // 2. Combat rewind + mc_physics::clip_blocks latency (2,000 attacks)
        for t in 1..=40u64 {
            engine.record_entity_pose(eid, t, Aabb::new(0.2, 64.0, 2.2, 0.8, 65.8, 2.8));
        }
        let atk = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 40,
            creative: false,
            rtt_us: 100_000,
            max_reach: None,
        };
        let t1 = Instant::now();
        for i in 0..2000u64 {
            let evs = engine.on_attack(pid, eid, &world, &atk, 2_000_000 + i * 50_000);
            debug_assert!(evs.is_empty());
        }
        let combat_us = t1.elapsed().as_secs_f64() * 1e6 / 2000.0;

        // 3. Anti-Xray 16x16x16 section obfuscation pass (ore-bearing vs stone-only fast path)
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let diamond = state_from_name_and_props("minecraft:diamond_ore", &[]).unwrap();
        let stone_sec = Section::new(
            PalettedContainer::new(ContainerKind::Blocks, stone.0),
            PalettedContainer::new(ContainerKind::Biomes, mc_world::biome_plains()),
        );
        let mut ore_sec = stone_sec.clone();
        for i in 1..15 {
            ore_sec.set_block(i, i, i, diamond);
        }
        let neighbors = SectionNeighbors {
            neg_x: Some(&stone_sec),
            pos_x: Some(&stone_sec),
            neg_y: Some(&stone_sec),
            pos_y: Some(&stone_sec),
            neg_z: Some(&stone_sec),
            pos_z: Some(&stone_sec),
        };
        let mut out = Vec::with_capacity(8192);

        let t2 = Instant::now();
        for _ in 0..500 {
            out.clear();
            let n = engine.write_obfuscated_section(&ore_sec, neighbors, &mut out);
            debug_assert_eq!(n, 14);
        }
        let xray_ore_us = t2.elapsed().as_secs_f64() * 1e6 / 500.0;

        let t3 = Instant::now();
        for _ in 0..5000 {
            out.clear();
            let n = engine.write_obfuscated_section(&stone_sec, neighbors, &mut out);
            debug_assert_eq!(n, 0);
        }
        let xray_fast_us = t3.elapsed().as_secs_f64() * 1e6 / 5000.0;

        // 4. Native LOS + Acoustic Anti-ESP viewer-target visibility check (5-ray occluded worst case)
        let viewer = ViewerInfo {
            id: pid,
            eye: Vec3::new(0.5, 65.62, 0.5),
            relation: crate::antiesp::ViewerRelation::Enemy,
        };
        let target = TargetInfo {
            id: PlayerId(99),
            aabb: Aabb::new(0.2, 64.0, 20.2, 0.8, 65.8, 20.8),
        };
        struct Wall20;
        impl BlockGetter for Wall20 {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                if pos.y <= 63 || (pos.z == 10 && (63..=67).contains(&pos.y) && (-2..=2).contains(&pos.x)) {
                    state_from_name_and_props("minecraft:stone", &[]).unwrap()
                } else {
                    BlockState::AIR
                }
            }
        }
        let w20 = Wall20;
        let t4 = Instant::now();
        for i in 0..2000u64 {
            let dec = engine.check_visibility(viewer, target, &w20, i + 100);
            debug_assert_eq!(dec, VisibilityDecision::Hidden);
        }
        let antiesp_us = t4.elapsed().as_secs_f64() * 1e6 / 2000.0;

        // 5. Realistic 50-player mix (35 moving/turning + 15 stationary) (`MH-002`: < 1 ms/tick)
        let mut engine50 = AnticheatEngine::new(cfg.clone());
        let mut states50 = Vec::with_capacity(50);
        for i in 0..50u64 {
            let p50 = PlayerId(1000 + i);
            let start = Vec3::new(i as f64 * 2.0 + 0.5, 64.0, 0.5);
            engine50.add_player(p50, start, true);
            states50.push((p50, start, Vec3::ZERO, (i as f32) * 7.2));
        }
        let mut ts50 = 1_000_000u64;
        for warm in 1..=2u64 {
            ts50 += 50_000;
            for (p50, pos50, _, yaw) in &states50 {
                let cm = ClientMove {
                    pos: *pos50,
                    y_rot: *yaw,
                    x_rot: 0.0,
                    on_ground: true,
                    sprinting: false,
                    sneaking: false,
                    tick: warm,
                };
                let _ = engine50.on_move(*p50, &world, &cm, &ctx, ts50, None);
            }
        }
        let speed_sprint = 0.1 * 1.3 * (0.21600002 / (0.6_f64.powi(3)));
        let t50 = Instant::now();
        const TICKS50: u64 = 100;
        for step in 3..(3 + TICKS50) {
            ts50 += 50_000;
            for (idx, (p50, pos50, vel50, yaw)) in states50.iter_mut().enumerate() {
                let moving = idx < 35;
                if moving {
                    *yaw = (*yaw + 3.0) % 360.0;
                    let rad = f64::from(*yaw) * (core::f64::consts::PI / 180.0);
                    vel50.x += -rad.sin() * speed_sprint;
                    vel50.z += rad.cos() * speed_sprint;
                    pos50.x += vel50.x;
                    pos50.z += vel50.z;
                    vel50.x *= 0.6 * 0.91;
                    vel50.z *= 0.6 * 0.91;
                }
                let cm = ClientMove {
                    pos: *pos50,
                    y_rot: *yaw,
                    x_rot: 0.0,
                    on_ground: true,
                    sprinting: moving,
                    sneaking: false,
                    tick: step,
                };
                let evs = engine50.on_move(*p50, &world, &cm, &ctx, ts50, None);
                debug_assert!(evs.is_empty(), "50-player legit mix false flag: {evs:?}");
            }
        }
        let fifty_players_ms = t50.elapsed().as_secs_f64() * 1e3 / TICKS50 as f64;
        println!(
            "ANTICHEAT BENCHMARK: move={move_us:.2} us/tick | 50p_mix={fifty_players_ms:.3} ms/tick | combat_rewind_raycast={combat_us:.2} us/hit | xray_ore_section={xray_ore_us:.2} us/sec | xray_clean_fastpath={xray_fast_us:.2} us/sec | antiesp_los_check={antiesp_us:.2} us/pair"
        );
        if cfg!(not(debug_assertions)) {
            assert!(fifty_players_ms < 1.0, "MH-002 budget exceeded: 50 players took {fifty_players_ms:.3} ms/tick");
        }
    }

    #[test]
    fn protocol_775_declared_input_allows_legit_and_catches_fake_input_strafe() {
        let world = FlatStone;
        let mut eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Alert,
            ..Default::default()
        });
        let pid = PlayerId(501);
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        eng.add_player(pid, pos, true);

        // 1. Legit forward sprint with matching `DeclaredInput` -> 0 flags.
        let mut vel = Vec3::ZERO;
        let speed_sprint = 0.13 * (0.216_000_02 / (0.6_f64 * 0.6 * 0.6));
        let mut ts = 1_000_000u64;
        for t in 1..=25u64 {
            ts += 50_000;
            vel.z += speed_sprint;
            pos.z += vel.z;
            vel.z *= 0.6 * 0.91;
            let ctx = PlayerContext {
                declared_input: Some(crate::movement::DeclaredInput {
                    forward: true,
                    sprint: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            let evs = eng.on_move(pid, &world, &cm, &ctx, ts, None);
            assert!(evs.is_empty(), "legit declared sprint must not flag at tick {t}: {evs:?}");
        }

        // 2. Cheat claims `DeclaredInput` all-false (idle) while continuing to sprint -> must flag Speed!
        let mut flagged = false;
        for t in 26..=40u64 {
            ts += 50_000;
            vel.z += speed_sprint;
            pos.z += vel.z;
            vel.z *= 0.6 * 0.91;
            let ctx = PlayerContext {
                declared_input: Some(crate::movement::DeclaredInput::default()),
                ..Default::default()
            };
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let evs = eng.on_move(pid, &world, &cm, &ctx, ts, None);
            if evs.iter().any(|e| e.check == CheckKind::Speed) {
                flagged = true;
                break;
            }
        }
        assert!(flagged, "moving at sprint speed while declaring idle PlayerInput must flag Speed");
    }

    #[test]
    fn protocol_775_declared_input_allows_pvp_strafe_key_edge_transition() {
        let world = FlatStone;
        let mut eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Alert,
            ..Default::default()
        });
        let pid = PlayerId(503);
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        eng.add_player(pid, pos, true);

        let mut vel = Vec3::ZERO;
        let speed_sprint = 0.13 * (0.216_000_02 / (0.6_f64 * 0.6 * 0.6));
        let mut ts = 1_000_000u64;
        // 10 ticks straight forward sprint, then 1 tick where MovePlayerPos reflects W+D
        // one tick before ServerboundPlayerInput updates from W-only.
        for t in 1..=12u64 {
            ts += 50_000;
            let (fwd, strafe) = if t == 11 { (1.0_f64, -1.0_f64) } else { (1.0_f64, 0.0_f64) };
            let len = (fwd * fwd + strafe * strafe).sqrt();
            let (nf, ns) = if len > 1.0 { (fwd / len, strafe / len) } else { (fwd, strafe) };
            // y_rot = 0 -> forward is +Z, left(+strafe) is +X, right(-strafe) is -X
            vel.x += ns * speed_sprint;
            vel.z += nf * speed_sprint;
            pos.x += vel.x;
            pos.z += vel.z;
            vel.x *= 0.6 * 0.91;
            vel.z *= 0.6 * 0.91;
            // Declared input lags by 1 tick on tick 11 (still forward-only)
            let ctx = PlayerContext {
                declared_input: Some(crate::movement::DeclaredInput {
                    forward: true,
                    sprint: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            let evs = eng.on_move(pid, &world, &cm, &ctx, ts, None);
            assert!(evs.is_empty(), "1-tick PvP strafe key-edge transition must not false-flag at tick {t}: {evs:?}");
        }
    }

    #[test]
    fn ping_pong_transaction_pins_antikb_deadline_to_ack_plus_3() {
        let world = FlatStone;
        let mut eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Alert,
            ..Default::default()
        });
        let pid = PlayerId(502);
        let origin = Vec3::new(0.5, 64.0, 0.5);
        eng.add_player(pid, origin, true);

        // Push transaction-pinned knockback at tick 10 (tx_id = 42), acked via Pong at tick 12.
        eng.push_velocity_tx(pid, Vec3::new(0.0, 0.4, 0.5), 10, Some(42));
        eng.ack_transaction(pid, 42, 12);

        let ctx = PlayerContext::default();
        let mut antikb_tick = None;
        for t in 12..=20u64 {
            let cm = ClientMove {
                pos: origin,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let evs = eng.on_move(pid, &world, &cm, &ctx, 1_000_000 + t * 50_000, None);
            if evs.iter().any(|e| e.check == CheckKind::AntiKb) {
                antikb_tick = Some(t);
                break;
            }
        }
        assert_eq!(
            antikb_tick,
            Some(15),
            "transaction-pinned KB acked at tick 12 must fire AntiKB at tick 15 (not wait 26 ticks)"
        );
        assert_eq!(eng.take_last_kb_ratio(pid), Some(0.0));
    }

    #[test]
    fn player_policy_override_enforces_silent_reach_clamp_and_category_exemption() {
        let world = FlatStone;
        let mut eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Shadow,
            ..Default::default()
        });
        let pid = PlayerId(503);
        let target = EntityId(900);
        eng.add_player(pid, Vec3::new(0.5, 64.0, 0.5), true);
        eng.record_entity_pose(target, 10, Aabb::new(0.2, 64.0, 3.65, 0.8, 65.8, 4.25));

        eng.set_player_policy(
            pid,
            PlayerPolicyOverride {
                mode: None,
                exemption_mask: 0,
                exemption_until_tick: 0,
                silent_reach_clamp: 2.95,
                silent_damage_scale: 1.0,
            },
        );
        let attack = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 12,
            creative: false,
            rtt_us: 20_000,
            max_reach: None,
        };
        let (evs, metrics, silent_cancel) =
            eng.on_attack_with_metrics(pid, target, &world, &attack, 2_000_000);
        assert!(evs.is_empty(), "3.05-ish hit under default slack does not hard-flag");
        let m = metrics.expect("metrics present");
        assert!(m.min_dist > 2.95 && m.min_dist <= 3.15, "min_dist={}", m.min_dist);
        assert!(silent_cancel, "silent_reach_clamp=2.95 must silently reject 3.05 reach");

        // Now exempt Movement (bit 0) until tick 50 -> extreme jump is suppressed cleanly.
        eng.set_player_policy(
            pid,
            PlayerPolicyOverride {
                exemption_mask: 1,
                exemption_until_tick: 50,
                ..Default::default()
            },
        );
        let jump = ClientMove {
            pos: Vec3::new(50.0, 64.0, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: true,
            sprinting: false,
            sneaking: false,
            tick: 20,
        };
        let evs2 = eng.on_move(pid, &world, &jump, &PlayerContext::default(), 2_500_000, None);
        assert!(evs2.is_empty(), "exempt movement category must suppress findings");
    }

    #[test]
    fn bedrock_tier_exempts_java_gcd_but_still_enforces_hard_reach_and_fly() {
        let world = FlatStone;
        let mut eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Alert,
            ..Default::default()
        });
        let pid = PlayerId(604);
        let target = EntityId(901);
        eng.add_player(pid, Vec3::new(0.5, 64.0, 0.5), true);
        eng.set_player_version(pid, ClientVersionProfile::from_client(777, 777, true));
        eng.record_entity_pose(target, 10, Aabb::new(0.2, 64.0, 5.5, 0.8, 65.8, 6.1));

        // 5-block reach still flags even with Bedrock slack (3.0 + 0.35 + 0.20 < 4.7).
        let far_attack = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 12,
            creative: false,
            rtt_us: 20_000,
            max_reach: None,
        };
        let (evs, _, _) = eng.on_attack_with_metrics(pid, target, &world, &far_attack, 1_000_000);
        assert!(
            evs.iter().any(|e| e.check == CheckKind::Reach),
            "Bedrock tier must still flag impossible 5-block reach: {evs:?}"
        );

        // Non-GCD smooth synthetic rotations during combat never fire AimAssist for Bedrock.
        for i in 0..40 {
            let ev = eng.on_rotation(pid, i as f32 * 0.137, (i as f32 * 0.071) % 30.0, 12 + i, 1_100_000 + i * 50_000);
            assert!(ev.is_none(), "Bedrock tier must exempt Java mouse-GCD AimAssist");
        }
    }

    #[test]
    fn bedrock_end_to_end_engine_timer_touch_combat_fly_phase_and_boatfly() {
        let world = FlatStone;
        let mut eng = AnticheatEngine::new(AnticheatConfig {
            mode: Mode::Alert,
            ..Default::default()
        });
        let pid_touch = PlayerId(701);
        let pid_mouse = PlayerId(702);
        let pid_java = PlayerId(703);
        let target = EntityId(950);

        eng.add_player(pid_touch, Vec3::new(0.5, 64.0, 0.5), true);
        eng.set_player_version(
            pid_touch,
            ClientVersionProfile::from_client_with_input(777, 777, true, true),
        );
        eng.add_player(pid_mouse, Vec3::new(0.5, 64.0, 0.5), true);
        eng.set_player_version(pid_mouse, ClientVersionProfile::from_client(777, 777, true));
        eng.add_player(pid_java, Vec3::new(0.5, 64.0, 0.5), true);
        // Attempting to enable touch on Java must stay false.
        eng.set_player_touch_input(pid_java, true);
        assert!(!eng.is_player_touch_input(pid_java));
        assert!(eng.is_player_touch_input(pid_touch));

        // 1. Touch off-center attack (dot = 0.87) allowed for Bedrock Touch, flagged as Hitbox for Mouse & Java.
        eng.record_entity_pose(target, 10, Aabb::new(0.2, 64.0, 2.2, 0.8, 65.8, 2.8));
        let yaw_087 = 0.87_f64.acos().to_degrees() as f32;
        let atk_087 = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 64.9, 0.5),
            y_rot: yaw_087,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let evs_touch = eng.on_attack(pid_touch, target, &world, &atk_087, 1_000_000);
        assert!(evs_touch.is_empty(), "Bedrock Touch off-center hit (dot=0.87) must be allowed: {evs_touch:?}");
        let evs_mouse = eng.on_attack(pid_mouse, target, &world, &atk_087, 1_000_000);
        assert!(
            evs_mouse.iter().any(|e| e.check == CheckKind::Hitbox),
            "Bedrock non-touch off-center hit (dot=0.87) must flag Hitbox: {evs_mouse:?}"
        );
        let evs_java = eng.on_attack(pid_java, target, &world, &atk_087, 1_000_000);
        assert!(
            evs_java.iter().any(|e| e.check == CheckKind::Hitbox),
            "Java off-center hit (dot=0.87) must flag Hitbox: {evs_java:?}"
        );

        // 2. Bedrock sustained 1.15x Timer over 600 ticks reliably flagged via `on_move`.
        let ctx = PlayerContext::default();
        let mut ts = 2_000_000_u64;
        let mut caught_timer = false;
        for t in 1..=600u64 {
            ts += 43_478; // 1.15x speedup
            let cm = ClientMove {
                pos: Vec3::new(0.5, 64.0, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let evs = eng.on_move(pid_mouse, &world, &cm, &ctx, ts, None);
            if evs.iter().any(|e| e.check == CheckKind::Timer) {
                caught_timer = true;
            }
        }
        assert!(caught_timer, "Bedrock sustained 1.15x Timer over 600 ticks must flag Timer in engine");

        // 3. Bedrock sustained Fly via `on_move` reliably flagged.
        let pid_fly = PlayerId(704);
        eng.add_player(pid_fly, Vec3::new(0.5, 70.0, 0.5), false);
        eng.set_player_version(pid_fly, ClientVersionProfile::from_client(777, 777, true));
        let mut caught_fly = false;
        for t in 1..=8u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0 + t as f64 * 0.4, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let evs = eng.on_move(pid_fly, &world, &cm, &ctx, 5_000_000 + t * 50_000, None);
            if evs.iter().any(|e| e.check == CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "Bedrock sustained Fly must flag Fly in engine");

        // 4. Bedrock BoatFly via `on_vehicle_move` reliably flagged.
        let pid_boat = PlayerId(705);
        eng.add_player(pid_boat, Vec3::new(0.5, 75.0, 0.5), false);
        eng.set_player_version(pid_boat, ClientVersionProfile::from_client(777, 777, true));
        let mut caught_boatfly = false;
        for t in 1..=6u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new(0.5, 75.0 + (t - 1) as f64 * 0.4, 0.5),
                pos: Vec3::new(0.5, 75.0 + t as f64 * 0.4, 0.5),
                half_extents: Vec3::new(0.700, 0.2275, 0.700),
                on_ground: false,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            let evs = eng.on_vehicle_move(pid_boat, &world, &inp, 6_000_000 + t * 50_000);
            if evs.iter().any(|e| e.check == CheckKind::BoatFly) {
                caught_boatfly = true;
            }
        }
        assert!(caught_boatfly, "Bedrock mid-air BoatFly must flag BoatFly in engine");
    }

    #[test]
    fn spider_vl_is_corroborated_capped_and_decays_like_fly() {
        struct WallStone;
        impl BlockGetter for WallStone {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                if pos.y <= 63 || (pos.x == 0 && pos.z == 1 && pos.y >= 64) {
                    state_from_name_and_props("minecraft:stone", &[]).unwrap()
                } else {
                    BlockState::AIR
                }
            }
        }

        let cfg = AnticheatConfig::default();
        assert_eq!(cfg.settings(CheckKind::Spider).decay_per_sec, 1.0);
        let mut engine = AnticheatEngine::new(cfg);
        let pid = PlayerId(42);
        engine.add_player(pid, Vec3::new(0.5, 64.5, 0.65), false);
        let ctx = PlayerContext::default();

        let mut first_spider = None;
        let mut max_vl = 0.0_f64;
        let mut saw_alert = false;
        let mut y = 64.5_f64;
        for tick in 1..=60u64 {
            y += 0.25;
            let cm = ClientMove {
                pos: Vec3::new(0.5, y, 0.65),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick,
            };
            let evs = engine.on_move(pid, &WallStone, &cm, &ctx, tick * 50_000, None);
            if tick <= 2 {
                assert!(evs.iter().all(|e| e.check != CheckKind::Spider));
            }
            if let Some(sp) = evs.iter().find(|e| e.check == CheckKind::Spider) {
                if tick == 3 {
                    assert_eq!(sp.action, Action::LogOnly);
                    assert!(sp.confidence < 1.0);
                    first_spider = Some((sp.vl, sp.confidence));
                    y += 0.25;
                    let dup_cm = ClientMove {
                        pos: Vec3::new(0.5, y, 0.65),
                        ..cm
                    };
                    let dup = engine.on_move(pid, &WallStone, &dup_cm, &ctx, tick * 50_000, None);
                    let d = dup.iter().find(|e| e.check == CheckKind::Spider).expect("same-tick rising wall move still emits Spider");
                    assert_eq!(d.vl, sp.vl);
                    assert_eq!(d.confidence, sp.confidence);
                    assert_eq!(d.action, Action::LogOnly);
                }
                if sp.action == Action::Alert {
                    saw_alert = true;
                    assert_eq!(sp.confidence, 1.0);
                }
                assert!(sp.vl <= 15.0, "Spider VL blew up past cap: {}", sp.vl);
                max_vl = max_vl.max(sp.vl);
            }
        }
        assert!(first_spider.is_some(), "expected Spider finding on tick 3");
        assert!(saw_alert, "expected corroborated Spider alerts");
        assert!(max_vl > 0.0 && max_vl <= 15.0);
        assert_eq!(engine.vl_of(pid, CheckKind::Spider, 60 * 50_000 + 20_000_000), 0.0);
    }
}
