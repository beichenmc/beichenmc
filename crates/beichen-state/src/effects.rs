//! Typed append-only deferred mutation queue (`EffectQueue`) and mergeable
//! worker-local buffer (`EffectBatch`).
//!
//! Gameplay kernels and Stage 3 parallel workers push side-effects into an
//! `&mut EffectQueue` or worker-local `&mut EffectBatch` instead of mutating
//! `&mut Server` directly. At deterministic tick-phase boundaries the tick
//! thread merges worker batches in ascending `entity_slot` order and flushes
//! each buffer in exact vanilla order.

use std::borrow::Cow;

use bytes::Bytes;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_player::entity::store::RemovalCause;
use crate::misc_state::SoundSource;
use crate::level::{CrossLevelOp, LevelId};

/// Deferred `World::set_block` intent.
#[derive(Clone, Debug)]
pub struct BlockSetEffect {
    pub level: LevelId,
    pub pos: BlockPos,
    pub state: BlockState,
    pub flags: u32,
    pub cause: Option<i32>,
}

/// Deferred `Level::destroy_block` intent.
#[derive(Clone, Debug)]
pub struct BlockDestroyEffect {
    pub level: LevelId,
    pub pos: BlockPos,
    pub drop: bool,
    pub actor: Option<i32>,
}

/// Deferred `Level::blockEvent` broadcast (`ClientboundBlockEventPacket`).
#[derive(Clone, Copy, Debug)]
pub struct BlockEventEffect {
    pub level: LevelId,
    pub pos: BlockPos,
    pub b0: u8,
    pub b1: u8,
    pub block: Block,
}

/// Variant of a queued `ClientboundLevelEventPacket` broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelEventKind {
    /// Plain `Level.levelEvent(null, event, pos, data)` within 64 blocks.
    Plain { event: i32, pos: BlockPos, data: i32 },
    /// Sourced `ServerLevel.levelEvent(actor, event, pos, data)` — skips viewers
    /// hiding `actor` and (when `except == true`) skips `actor`'s own client.
    Sourced {
        event: i32,
        pos: BlockPos,
        data: i32,
        actor: i32,
        except: bool,
    },
    /// Server-wide `ServerLevel.globalLevelEvent(event, pos, data)`.
    Global { event: i32, pos: BlockPos, data: i32 },
}

/// Deferred `LevelEvent` packet tagged with its originating level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelEventEffect {
    pub level: LevelId,
    pub kind: LevelEventKind,
}

/// Deferred `GameEvent` vibration delivery.
#[derive(Clone, Copy, Debug)]
pub struct GameEventEffect {
    pub level: LevelId,
    pub event: beichen_world::game_event::GameEvent,
    pub pos: Vec3,
    pub source_eid: Option<i32>,
    pub block_state: Option<BlockState>,
}

/// Kind of deferred entity spawn.
#[derive(Clone, Debug)]
pub enum SpawnEntityKind {
    /// Block-originated spawn (`FallingBlock`, `PrimedTnt`, `Item`, etc.).
    BlockRequest(beichen_world::spawn::EntitySpawnRequest),
    /// Dropped item entity at `pos` (with or without `Block.popResource` scatter).
    ItemDrop {
        pos: Vec3,
        stack: ItemStack,
        scatter: bool,
    },
    /// Item entity deferred from `LevelCtx` when an `EventKind::ItemSpawn`
    /// listener is registered, so the hook runs with full `&mut ServerState`
    /// host access (including overflow drops).
    ItemSpawned {
        center: Vec3,
        stack: ItemStack,
        pickup_delay: i32,
        thrown: Option<Vec3>,
    },
    /// Deferred mob spawn intent.
    MobIntent {
        type_name: &'static str,
        feet: Vec3,
    },
}

/// Deferred entity spawn request tagged with its level.
#[derive(Clone, Debug)]
pub struct SpawnEntityEffect {
    pub level: LevelId,
    pub kind: SpawnEntityKind,
}

/// Deferred entity removal with its vanilla `RemovalCause`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoveEntityEffect {
    pub level: LevelId,
    pub eid: i32,
    pub cause: RemovalCause,
}

/// Deferred damage application against a mob or player.
#[derive(Clone, Copy, Debug)]
pub struct DamageIntent {
    pub level: LevelId,
    pub victim_eid: i32,
    pub source_type: &'static str,
    pub attacker_eid: Option<i32>,
    pub amount: f32,
    pub knockback: Option<Vec3>,
}

/// Deferred heal against a mob or player.
#[derive(Clone, Copy, Debug)]
pub struct HealIntent {
    pub level: LevelId,
    pub eid: i32,
    pub amount: f32,
}

/// Operation on a living entity's status effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusEffectOp {
    Add {
        effect_id: u16,
        duration: i32,
        amplifier: u8,
        ambient: bool,
        show_particles: bool,
        show_icon: bool,
    },
    Remove {
        effect_id: u16,
    },
    Clear,
}

/// Deferred status-effect mutation on an entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusEffectIntent {
    pub level: LevelId,
    pub eid: i32,
    pub op: StatusEffectOp,
}

/// Deferred equipment-slot sync broadcast bitmask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EquipmentSyncEffect {
    pub level: LevelId,
    pub eid: i32,
    pub slot_mask: u8,
}

/// Deferred positional sound broadcast.
#[derive(Clone, Debug)]
pub struct SoundEffect {
    pub level: LevelId,
    pub pos: Vec3,
    pub sound: Cow<'static, str>,
    pub source: SoundSource,
    pub volume: f32,
    pub pitch: f32,
    pub actor: Option<i32>,
    pub except: Option<i32>,
}

/// Deferred particle burst broadcast.
#[derive(Clone, Copy, Debug)]
pub struct ParticleEffect {
    pub level: LevelId,
    pub kind: &'static str,
    pub pos: Vec3,
    pub delta: Vec3,
    pub speed: f32,
    pub count: i32,
    pub actor: Option<i32>,
}

/// Deferred `ClientboundEntityEventPacket` status byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityEventEffect {
    pub level: LevelId,
    pub eid: i32,
    pub status: u8,
}

/// Recipient scope for a pre-encoded deferred packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketAudience {
    AllInLevel(LevelId),
    SinglePlayer(i32),
    EntityTrackers { eid: i32, include_self: bool },
}

/// Deferred pre-encoded packet broadcast.
#[derive(Clone, Debug)]
pub struct PacketOutEffect {
    pub audience: PacketAudience,
    pub packet_id: i32,
    pub payload: Bytes,
}

/// Deferred non-blocking plugin event notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginEventIntent {
    EntityRemove { eid: i32, cause: RemovalCause },
    Custom { tag: &'static str, eid: i32 },
}

/// Deferred entity-tracker dirty mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackerDirtyEffect {
    pub level: LevelId,
    pub eid: i32,
    pub moved_chunk: bool,
    pub sync_pos: bool,
    pub sync_vel: bool,
}

/// Rare serial residual hooks drained on the tick thread.
#[derive(Clone, Copy, Debug)]
pub enum PostEntityHook {
    /// Creaking protector crumble particles + optional death sound (`Creaking.tearDown`).
    CreakingTeardown {
        level: LevelId,
        center: Vec3,
        feet: Vec3,
        spread: Vec3,
        actor: Option<i32>,
        pitch: Option<f32>,
    },
    /// Hanging entity displaced by a moving piston (`BlockAttachedEntity.move`).
    PendingHangingMove { level: LevelId, eid: i32 },
    /// Farmland trample deferred from landing physics.
    FarmlandTrample {
        level: LevelId,
        pos: BlockPos,
        fall_distance: f64,
        eid: i32,
    },
    /// Mob conversion (e.g. zombie villager / drowned / piglin).
    EntityConversion {
        level: LevelId,
        eid: i32,
        target_type: &'static str,
    },
    /// Mob fall landing (`farmland_fall_on` + `cause_fall_damage_mob` + `HIT_GROUND`).
    MobLanding {
        level: LevelId,
        eid: i32,
        fall_distance: f64,
        land_on: BlockState,
        below: BlockPos,
    },
    /// Deferred walking/swimming/splash step sounds from parallel mob travel.
    MobStepSounds {
        eid: i32,
        effect_pos: BlockPos,
        effect: BlockState,
        walk: bool,
        swim: bool,
        splash: bool,
    },
    /// Deferred `stepOn` block callback for magma/redstone ore/slime/turtle egg/sculk.
    MobBlockStepOn {
        level: LevelId,
        eid: i32,
        on_pos: BlockPos,
        state: BlockState,
        pos: Vec3,
        delta: Vec3,
    },
    /// Undead head-slot helmet durability damage in sunlight (`Mob.burnUndead`).
    MobHeadSunDamage { eid: i32, dmg: i32 },
    /// `AgeableMob.ageBoundaryReached` on baby→adult crossing (e.g. turtle scute gift).
    MobAgeBoundary { eid: i32 },
    /// Equipment attribute reconciliation when one or more equipment slots changed.
    MobEquipmentReconcile { eid: i32 },
    /// Final death-animation tick (`POOF`, slime split, on-death mob effects, removal).
    MobDeathComplete {
        level: LevelId,
        eid: i32,
        protector_teardown: bool,
    },
    /// Per-type `post_travel` hook that requires world/server access (villager POI/restock,
    /// slime touch/jump, enderman teleport, snow golem trail, warden listener, etc.).
    MobPostTravel { eid: i32 },
    /// `BasePressurePlateBlock.entityInside`.
    PressurePlateTrigger {
        level: LevelId,
        eid: i32,
        pos: BlockPos,
    },
    /// `TripWireBlock.entityInside`.
    TripwireTrigger { level: LevelId, pos: BlockPos },
    /// `ButtonBlock.entityInside`.
    ButtonTrigger { level: LevelId, pos: BlockPos },
    /// `DetectorRailBlock.entityInside`.
    DetectorRailTrigger { level: LevelId, pos: BlockPos },
    /// `BigDripleafBlock.entityInside` tilt trigger.
    BigDripleafTilt {
        level: LevelId,
        pos: BlockPos,
        feet_y: f64,
        on_ground: bool,
    },
    /// `HopperBlock.entityInside` pull check.
    HopperEntityInside {
        level: LevelId,
        eid: i32,
        pos: BlockPos,
    },
    /// `HoneyBlock.maybeDoSlideEffects` 1/5 sound roll on `Level.random`.
    HoneySlideSound { level: LevelId, pos: Vec3 },
    /// `BubbleColumnBlock` upward/downward surface particle broadcast.
    BubbleColumnParticles { level: LevelId, pos: BlockPos },
    /// Environmental damage on any store entity (mob or non-mob like item/armor stand).
    EnvDamage {
        level: LevelId,
        eid: i32,
        source_type: &'static str,
        amount: f32,
    },
    /// `ItemEntity` merge check when another item sits in the nearby cell.
    ItemMergeCheck {
        level: LevelId,
        eid: i32,
        lifespan: i32,
    },
    /// `ItemEntity` player pickup scan when a player is within pickup reach.
    ItemPlayerPickup { level: LevelId, eid: i32 },
    /// `ExperienceOrb` periodic 20-tick merge scan.
    OrbMergeScan { level: LevelId, eid: i32 },
    /// Stuck arrow player pickup scan when a player is within reach.
    ArrowPickup { level: LevelId, eid: i32 },
    /// `FallingBlockEntity` landing tick (block placement / anvil damage / frogspawn crush).
    FallingBlockLand { level: LevelId, eid: i32 },
    /// Burning entity inside a water/powder-snow cauldron cell.
    LayeredCauldronDouse { level: LevelId, eid: i32 },
    /// Bell resonation end (`BellBlockEntity.makeRaidersGlow`): queued by
    /// the scheduled bell tick, which runs before `ENTITIES`, and drained
    /// after every entity has ticked — vanilla's block-entity order — so
    /// the 60-tick glow is not decremented on its application tick.
    BellGlow { level: LevelId, pos: BlockPos },
}

/// Named phase flushes mirroring vanilla tick ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseFlushKind {
    /// Sounds, creaking teardowns, and level events queued before `BLOCK_UPDATES`
    /// (leaves `block_events` queued for `LEVEL_EVENT_FLUSH`).
    LevelEventsBeforeBlockUpdates,
    /// Sounds, creaking teardowns, `block_events`, and level events (`LEVEL_EVENT_FLUSH`).
    LevelEventsAndBlockEvents,
    /// Moving-piston displaced hanging-entity breaks.
    PendingHangingMoves,
    /// Block-originated entity spawns (`ENTITIES` spawn drain).
    SpawnRequests,
    /// Deferred entity simulation intents (damage, heals, removals, sounds, etc.).
    EntityEffects,
    /// Deferred cross-level player/entity moves (`CROSS_LEVEL`).
    CrossLevel,
}

/// Worker-local append-only effect buffer with identical SoA layout to [`EffectQueue`].
/// Reused across ticks via [`Self::clear`] (retaining heap capacity).
#[derive(Default)]
pub struct EffectBatch {
    pub block_sets: Vec<BlockSetEffect>,
    pub block_destroys: Vec<BlockDestroyEffect>,
    pub block_events: Vec<BlockEventEffect>,
    pub level_events: Vec<LevelEventEffect>,
    pub game_events: Vec<GameEventEffect>,
    pub spawns: Vec<SpawnEntityEffect>,
    pub removals: Vec<RemoveEntityEffect>,
    pub damage: Vec<DamageIntent>,
    pub heals: Vec<HealIntent>,
    pub status_effects: Vec<StatusEffectIntent>,
    pub equipment_syncs: Vec<EquipmentSyncEffect>,
    pub sounds: Vec<SoundEffect>,
    pub particles: Vec<ParticleEffect>,
    pub entity_events: Vec<EntityEventEffect>,
    pub packets: Vec<PacketOutEffect>,
    pub plugin_events: Vec<PluginEventIntent>,
    pub cross_level: Vec<CrossLevelOp>,
    pub tracker_dirty: Vec<TrackerDirtyEffect>,
    pub post_hooks: Vec<PostEntityHook>,
}

/// Server-wide append-only deferred mutation queue owned by [`crate::server::Server`].
#[derive(Default)]
pub struct EffectQueue {
    pub block_sets: Vec<BlockSetEffect>,
    pub block_destroys: Vec<BlockDestroyEffect>,
    pub block_events: Vec<BlockEventEffect>,
    pub level_events: Vec<LevelEventEffect>,
    pub game_events: Vec<GameEventEffect>,
    pub spawns: Vec<SpawnEntityEffect>,
    pub removals: Vec<RemoveEntityEffect>,
    pub damage: Vec<DamageIntent>,
    pub heals: Vec<HealIntent>,
    pub status_effects: Vec<StatusEffectIntent>,
    pub equipment_syncs: Vec<EquipmentSyncEffect>,
    pub sounds: Vec<SoundEffect>,
    pub particles: Vec<ParticleEffect>,
    pub entity_events: Vec<EntityEventEffect>,
    pub packets: Vec<PacketOutEffect>,
    pub plugin_events: Vec<PluginEventIntent>,
    pub cross_level: Vec<CrossLevelOp>,
    pub tracker_dirty: Vec<TrackerDirtyEffect>,
    pub post_hooks: Vec<PostEntityHook>,
    /// Batched `(player_eid, from, to)` moves collected during `pump_events` for
    /// guests opting into `beichenmc:tick-batch@0.1.0` (`on-tick-batch`).
    pub move_batch: Vec<(i32, Vec3, Vec3)>,
    /// Batched `ServerboundClientTickEndPacket` player eids collected during
    /// `pump_events` for guests opting into `beichenmc:tick-batch@0.1.0`.
    pub client_tick_ends: Vec<i32>,
}

macro_rules! impl_effect_pushers {
    ($ty:ident $(, extra_clear: |$self_c:ident| $clear_body:block, extra_empty: |$self_e:ident| $empty_expr:expr, extra_len: |$self_l:ident| $len_expr:expr, extra_cap: |$self_cap:ident| $cap_expr:expr, extra_shrink: |$self_s:ident, $target:ident| $shrink_body:block )?) => {
        impl $ty {
            /// Clear all queued intents while retaining allocated capacities.
            pub fn clear(&mut self) {
                self.block_sets.clear();
                self.block_destroys.clear();
                self.block_events.clear();
                self.level_events.clear();
                self.game_events.clear();
                self.spawns.clear();
                self.removals.clear();
                self.damage.clear();
                self.heals.clear();
                self.status_effects.clear();
                self.equipment_syncs.clear();
                self.sounds.clear();
                self.particles.clear();
                self.entity_events.clear();
                self.packets.clear();
                self.plugin_events.clear();
                self.cross_level.clear();
                self.tracker_dirty.clear();
                self.post_hooks.clear();
                $(
                    let $self_c = self;
                    $clear_body
                )?
            }

            /// True when every buffer is empty.
            pub fn is_empty(&self) -> bool {
                self.block_sets.is_empty()
                    && self.block_destroys.is_empty()
                    && self.block_events.is_empty()
                    && self.level_events.is_empty()
                    && self.game_events.is_empty()
                    && self.spawns.is_empty()
                    && self.removals.is_empty()
                    && self.damage.is_empty()
                    && self.heals.is_empty()
                    && self.status_effects.is_empty()
                    && self.equipment_syncs.is_empty()
                    && self.sounds.is_empty()
                    && self.particles.is_empty()
                    && self.entity_events.is_empty()
                    && self.packets.is_empty()
                    && self.plugin_events.is_empty()
                    && self.cross_level.is_empty()
                    && self.tracker_dirty.is_empty()
                    && self.post_hooks.is_empty()
                    $(&& { let $self_e = self; $empty_expr })?
            }

            /// Total queued intent count across every typed buffer.
            pub fn total_len(&self) -> usize {
                self.block_sets.len()
                    + self.block_destroys.len()
                    + self.block_events.len()
                    + self.level_events.len()
                    + self.game_events.len()
                    + self.spawns.len()
                    + self.removals.len()
                    + self.damage.len()
                    + self.heals.len()
                    + self.status_effects.len()
                    + self.equipment_syncs.len()
                    + self.sounds.len()
                    + self.particles.len()
                    + self.entity_events.len()
                    + self.packets.len()
                    + self.plugin_events.len()
                    + self.cross_level.len()
                    + self.tracker_dirty.len()
                    + self.post_hooks.len()
                    $(+ { let $self_l = self; $len_expr })?
            }

            /// Sum of allocated element capacities across every typed buffer.
            pub fn total_capacity(&self) -> usize {
                self.block_sets.capacity()
                    + self.block_destroys.capacity()
                    + self.block_events.capacity()
                    + self.level_events.capacity()
                    + self.game_events.capacity()
                    + self.spawns.capacity()
                    + self.removals.capacity()
                    + self.damage.capacity()
                    + self.heals.capacity()
                    + self.status_effects.capacity()
                    + self.equipment_syncs.capacity()
                    + self.sounds.capacity()
                    + self.particles.capacity()
                    + self.entity_events.capacity()
                    + self.packets.capacity()
                    + self.plugin_events.capacity()
                    + self.cross_level.capacity()
                    + self.tracker_dirty.capacity()
                    + self.post_hooks.capacity()
                    $(+ { let $self_cap = self; $cap_expr })?
            }

            /// Shrink all inner buffers to `target` when `total_capacity() > 4 * hwm_total`.
            pub fn shrink_if_oversized(&mut self, hwm_total: usize) -> bool {
                if self.total_capacity() <= hwm_total.saturating_mul(4) {
                    return false;
                }
                let target = hwm_total.saturating_mul(2);
                self.block_sets.shrink_to(target);
                self.block_destroys.shrink_to(target);
                self.block_events.shrink_to(target);
                self.level_events.shrink_to(target);
                self.game_events.shrink_to(target);
                self.spawns.shrink_to(target);
                self.removals.shrink_to(target);
                self.damage.shrink_to(target);
                self.heals.shrink_to(target);
                self.status_effects.shrink_to(target);
                self.equipment_syncs.shrink_to(target);
                self.sounds.shrink_to(target);
                self.particles.shrink_to(target);
                self.entity_events.shrink_to(target);
                self.packets.shrink_to(target);
                self.plugin_events.shrink_to(target);
                self.cross_level.shrink_to(target);
                self.tracker_dirty.shrink_to(target);
                self.post_hooks.shrink_to(target);
                $(
                    let $self_s = self;
                    let $target = target;
                    $shrink_body
                )?
                true
            }

            #[inline]
            pub fn push_level_event(
                &mut self,
                level: LevelId,
                event: i32,
                pos: BlockPos,
                data: i32,
                actor: Option<i32>,
            ) {
                let kind = match actor {
                    Some(actor) => LevelEventKind::Sourced {
                        event,
                        pos,
                        data,
                        actor,
                        except: false,
                    },
                    None => LevelEventKind::Plain { event, pos, data },
                };
                self.level_events.push(LevelEventEffect { level, kind });
            }

            #[inline]
            pub fn push_player_level_event(
                &mut self,
                level: LevelId,
                player: i32,
                event: i32,
                pos: BlockPos,
                data: i32,
            ) {
                self.level_events.push(LevelEventEffect {
                    level,
                    kind: LevelEventKind::Sourced {
                        event,
                        pos,
                        data,
                        actor: player,
                        except: true,
                    },
                });
            }

            #[inline]
            pub fn push_global_level_event(
                &mut self,
                level: LevelId,
                event: i32,
                pos: BlockPos,
                data: i32,
            ) {
                self.level_events.push(LevelEventEffect {
                    level,
                    kind: LevelEventKind::Global { event, pos, data },
                });
            }

            #[inline]
            pub fn push_block_event(
                &mut self,
                level: LevelId,
                pos: BlockPos,
                b0: u8,
                b1: u8,
                block: Block,
            ) {
                self.block_events
                    .push(BlockEventEffect { level, pos, b0, b1, block });
            }

            #[inline]
            #[allow(clippy::too_many_arguments)]
            pub fn push_sound(
                &mut self,
                level: LevelId,
                pos: Vec3,
                sound: impl Into<Cow<'static, str>>,
                source: SoundSource,
                volume: f32,
                pitch: f32,
                actor: Option<i32>,
            ) {
                self.sounds.push(SoundEffect {
                    level,
                    pos,
                    sound: sound.into(),
                    source,
                    volume,
                    pitch,
                    actor,
                    except: None,
                });
            }

            #[inline]
            pub fn push_spawn_request(
                &mut self,
                level: LevelId,
                req: beichen_world::spawn::EntitySpawnRequest,
            ) {
                self.spawns.push(SpawnEntityEffect {
                    level,
                    kind: SpawnEntityKind::BlockRequest(req),
                });
            }

            #[inline]
            pub fn push_removal(&mut self, level: LevelId, eid: i32, cause: RemovalCause) {
                self.removals
                    .push(RemoveEntityEffect { level, eid, cause });
            }

            #[inline]
            pub fn push_damage(
                &mut self,
                level: LevelId,
                victim_eid: i32,
                source_type: &'static str,
                attacker_eid: Option<i32>,
                amount: f32,
                knockback: Option<Vec3>,
            ) {
                self.damage.push(DamageIntent {
                    level,
                    victim_eid,
                    source_type,
                    attacker_eid,
                    amount,
                    knockback,
                });
            }

            #[inline]
            pub fn push_heal(&mut self, level: LevelId, eid: i32, amount: f32) {
                self.heals.push(HealIntent { level, eid, amount });
            }

            #[inline]
            pub fn push_cross_level(&mut self, op: CrossLevelOp) {
                self.cross_level.push(op);
            }

            #[inline]
            pub fn push_block_destroy(
                &mut self,
                level: LevelId,
                pos: BlockPos,
                drop: bool,
                actor: Option<i32>,
            ) {
                self.block_destroys.push(BlockDestroyEffect {
                    level,
                    pos,
                    drop,
                    actor,
                });
            }

            #[inline]
            pub fn push_game_event(
                &mut self,
                level: LevelId,
                event: beichen_world::game_event::GameEvent,
                pos: Vec3,
                source_eid: Option<i32>,
                block_state: Option<BlockState>,
            ) {
                self.game_events.push(GameEventEffect {
                    level,
                    event,
                    pos,
                    source_eid,
                    block_state,
                });
            }

            #[inline]
            pub fn push_status_effect(&mut self, level: LevelId, eid: i32, op: StatusEffectOp) {
                self.status_effects
                    .push(StatusEffectIntent { level, eid, op });
            }

            #[inline]
            pub fn push_equipment_sync(&mut self, level: LevelId, eid: i32, slot_mask: u8) {
                self.equipment_syncs.push(EquipmentSyncEffect {
                    level,
                    eid,
                    slot_mask,
                });
            }

            #[inline]
            #[allow(clippy::too_many_arguments)]
            pub fn push_particle(
                &mut self,
                level: LevelId,
                kind: &'static str,
                pos: Vec3,
                delta: Vec3,
                speed: f32,
                count: i32,
                actor: Option<i32>,
            ) {
                self.particles.push(ParticleEffect {
                    level,
                    kind,
                    pos,
                    delta,
                    speed,
                    count,
                    actor,
                });
            }

            #[inline]
            pub fn push_entity_event(&mut self, level: LevelId, eid: i32, status: u8) {
                self.entity_events
                    .push(EntityEventEffect { level, eid, status });
            }

            #[inline]
            pub fn push_tracker_dirty(
                &mut self,
                level: LevelId,
                eid: i32,
                moved_chunk: bool,
                sync_pos: bool,
                sync_vel: bool,
            ) {
                self.tracker_dirty.push(TrackerDirtyEffect {
                    level,
                    eid,
                    moved_chunk,
                    sync_pos,
                    sync_vel,
                });
            }

            #[inline]
            pub fn push_post_hook(&mut self, hook: PostEntityHook) {
                self.post_hooks.push(hook);
            }

            #[inline]
            pub fn push_creaking_teardown(
                &mut self,
                level: LevelId,
                center: Vec3,
                feet: Vec3,
                spread: Vec3,
                actor: Option<i32>,
                pitch: Option<f32>,
            ) {
                self.post_hooks.push(PostEntityHook::CreakingTeardown {
                    level,
                    center,
                    feet,
                    spread,
                    actor,
                    pitch,
                });
            }

            /// Queue a piston-displaced hanging entity break (deduplicated per `(level, eid)`).
            #[inline]
            pub fn push_pending_hanging_move(&mut self, level: LevelId, eid: i32) {
                let already = self.post_hooks.iter().any(|h| {
                    matches!(
                        h,
                        PostEntityHook::PendingHangingMove { level: l, eid: e }
                            if *l == level && *e == eid
                    )
                });
                if !already {
                    self.post_hooks
                        .push(PostEntityHook::PendingHangingMove { level, eid });
                }
            }
        }
    };
}

impl_effect_pushers!(EffectBatch);
impl_effect_pushers!(
    EffectQueue,
    extra_clear: |s| {
        s.move_batch.clear();
        s.client_tick_ends.clear();
    },
    extra_empty: |s| s.move_batch.is_empty() && s.client_tick_ends.is_empty(),
    extra_len: |s| s.move_batch.len() + s.client_tick_ends.len(),
    extra_cap: |s| s.move_batch.capacity() + s.client_tick_ends.capacity(),
    extra_shrink: |s, target| {
        s.move_batch.shrink_to(target);
        s.client_tick_ends.shrink_to(target);
    }
);

impl EffectQueue {
    /// Drain all intents from `batch` into `self` in exact insertion order,
    /// leaving `batch` empty with its allocated capacities preserved.
    pub fn merge_from(&mut self, batch: &mut EffectBatch) {
        self.block_sets.append(&mut batch.block_sets);
        self.block_destroys.append(&mut batch.block_destroys);
        self.block_events.append(&mut batch.block_events);
        self.level_events.append(&mut batch.level_events);
        self.game_events.append(&mut batch.game_events);
        self.spawns.append(&mut batch.spawns);
        self.removals.append(&mut batch.removals);
        self.damage.append(&mut batch.damage);
        self.heals.append(&mut batch.heals);
        self.status_effects.append(&mut batch.status_effects);
        self.equipment_syncs.append(&mut batch.equipment_syncs);
        self.sounds.append(&mut batch.sounds);
        self.particles.append(&mut batch.particles);
        self.entity_events.append(&mut batch.entity_events);
        self.packets.append(&mut batch.packets);
        self.plugin_events.append(&mut batch.plugin_events);
        self.cross_level.append(&mut batch.cross_level);
        self.tracker_dirty.append(&mut batch.tracker_dirty);
        self.post_hooks.append(&mut batch.post_hooks);
    }

    /// Merge `(order_key, EffectBatch)` pairs into `self` in ascending `order_key`
    /// order (preserving bit-exact equivalence with single-threaded entity iteration).
    pub fn merge_ordered(&mut self, batches: &mut [(usize, EffectBatch)]) {
        batches.sort_by_key(|(key, _)| *key);
        for (_, batch) in batches.iter_mut() {
            self.merge_from(batch);
        }
    }
}

// Compile-time `Send` check so `EffectQueue` and `EffectBatch` can cross
// scoped worker threads (e.g. `level_parallel` and Stage 3's `Tier2Pool`).
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<EffectQueue>();
    assert_send::<EffectBatch>();
};


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_ordered_replays_in_ascending_slot_order() {
        let mut b2 = EffectBatch::default();
        b2.push_heal(LevelId::OVERWORLD, 20, 2.0);
        b2.push_sound(
            LevelId::OVERWORLD,
            Vec3::new(2.0, 64.0, 0.0),
            "minecraft:entity.cow.ambient",
            SoundSource::Neutral,
            1.0,
            1.0,
            None,
        );

        let mut b0 = EffectBatch::default();
        b0.push_heal(LevelId::OVERWORLD, 10, 1.0);
        b0.push_sound(
            LevelId::OVERWORLD,
            Vec3::new(0.0, 64.0, 0.0),
            "minecraft:entity.pig.ambient",
            SoundSource::Neutral,
            1.0,
            1.0,
            None,
        );

        let mut b1 = EffectBatch::default();
        b1.push_removal(LevelId::OVERWORLD, 15, RemovalCause::Despawn);

        let mut batches = vec![(2usize, b2), (0usize, b0), (1usize, b1)];
        let mut q = EffectQueue::default();
        q.merge_ordered(&mut batches);

        let heal_eids: Vec<i32> = q.heals.iter().map(|h| h.eid).collect();
        assert_eq!(heal_eids, vec![10, 20]);
        let sound_names: Vec<&str> = q.sounds.iter().map(|s| s.sound.as_ref()).collect();
        assert_eq!(
            sound_names,
            vec!["minecraft:entity.pig.ambient", "minecraft:entity.cow.ambient"]
        );
        assert_eq!(q.removals.len(), 1);
        assert_eq!(q.removals[0].eid, 15);
        assert!(batches.iter().all(|(_, b)| b.is_empty()));
    }

    #[test]
    fn clear_retains_allocated_capacity() {
        let mut b = EffectBatch::default();
        for i in 0..32 {
            b.push_heal(LevelId::OVERWORLD, i, 1.0);
            b.push_level_event(LevelId::OVERWORLD, 2001, BlockPos::new(i, 64, 0), 1, None);
        }
        let heal_cap = b.heals.capacity();
        let le_cap = b.level_events.capacity();
        assert!(heal_cap >= 32 && le_cap >= 32);

        b.clear();
        assert!(b.is_empty());
        assert_eq!(b.heals.capacity(), heal_cap);
        assert_eq!(b.level_events.capacity(), le_cap);
    }

    #[test]
    fn level_event_order_preserves_interleaved_plain_and_sourced() {
        let mut q = EffectQueue::default();
        let pos = BlockPos::new(1, 64, 2);
        q.push_level_event(LevelId::OVERWORLD, 1000, pos, 0, None);
        q.push_player_level_event(LevelId::OVERWORLD, 7, 2001, pos, 42);
        q.push_level_event(LevelId::OVERWORLD, 1001, pos, 0, Some(9));
        q.push_level_event(LevelId::OVERWORLD, 1002, pos, 0, None);

        assert_eq!(q.level_events.len(), 4);
        assert!(matches!(q.level_events[0].kind, LevelEventKind::Plain { event: 1000, .. }));
        assert!(matches!(
            q.level_events[1].kind,
            LevelEventKind::Sourced { event: 2001, actor: 7, except: true, .. }
        ));
        assert!(matches!(
            q.level_events[2].kind,
            LevelEventKind::Sourced { event: 1001, actor: 9, except: false, .. }
        ));
        assert!(matches!(q.level_events[3].kind, LevelEventKind::Plain { event: 1002, .. }));
    }
}
