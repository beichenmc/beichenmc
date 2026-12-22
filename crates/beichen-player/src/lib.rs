//! Player state (`ServerPlayer` subset) + the per-player outbound handle.

pub mod chunk_stream;
pub mod conn;
pub mod entity;
pub mod movement;
pub mod rotation;
pub mod save;
pub mod anger_management;
pub mod warden_spawn_tracker;
pub mod perms;
pub use perms::PermSnapshot;
use std::sync::Arc;

pub use beichen_menu::Inventory;

use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;

pub use chunk_stream::{BedrockChunkSender, BedrockPublisherUpdate, ChunkSender, TrackingView};
pub use conn::{ConnExt, KeepAliveState};
use beichen_net::{ConnHandle, Profile};

/// `GameType` ids on the wire (`ClientboundLoginPacket`/`GameType` enum).
pub const GAMEMODE_SURVIVAL: i32 = 0;
pub const GAMEMODE_CREATIVE: i32 = 1;
pub const GAMEMODE_ADVENTURE: i32 = 2;
pub const GAMEMODE_SPECTATOR: i32 = 3;

/// `Entity` shared-flags bit positions (`Entity`).
pub mod shared_flags {
    pub const ON_FIRE: u8 = 0x01;
    pub const SHIFT: u8 = 0x02;
    pub const SPRINTING: u8 = 0x08;
    pub const SWIMMING: u8 = 0x10;
    pub const INVISIBLE: u8 = 0x20;
    pub const GLOWING: u8 = 0x40;
    /// `MobEffects.INVISIBILITY` registry id (`minecraft:invisibility`) — the
    /// O(1) probe behind `INVISIBLE` in the per-entity metadata flush.
    pub const INVISIBILITY_EFFECT_ID: u16 = 13;
    /// `MobEffects.GLOWING` registry id (`minecraft:glowing`).
    pub const GLOWING_EFFECT_ID: u16 = 23;
    pub const FALL_FLYING: u8 = 0x80;
}

/// `net.minecraft.world.entity.Pose` ids (Pose).
pub mod pose {
    pub const STANDING: i32 = 0;
    pub const FALL_FLYING: i32 = 1;
    pub const SLEEPING: i32 = 2;
    pub const SWIMMING: i32 = 3;
    pub const SPIN_ATTACK: i32 = 4;
    pub const CROUCHING: i32 = 5;
    pub const LONG_JUMPING: i32 = 6;
    pub const DYING: i32 = 7;
    pub const CROAKING: i32 = 8;
    pub const USING_TONGUE: i32 = 9;
    pub const SITTING: i32 = 10;
    /// `Pose.ROARING` (`Pose`) — the warden's roar.
    pub const ROARING: i32 = 11;
    /// `Pose.SNIFFING` (`Pose`) — the warden's sniff.
    pub const SNIFFING: i32 = 12;
    /// `Pose.EMERGING` (`Pose`) — the warden digging its way out.
    pub const EMERGING: i32 = 13;
    /// `Pose.DIGGING` (`Pose`) — the warden digging back down.
    pub const DIGGING: i32 = 14;
    pub const SLIDING: i32 = 15;
    pub const SHOOTING: i32 = 16;
    pub const INHALING: i32 = 17;
}

/// Vanilla `minecraft:scale` attribute range (`Attributes.SCALE`).
pub const MIN_SCALE: f64 = 0.0625;
pub const MAX_SCALE: f64 = 16.0;

/// Scale-adjusted [`pose_eye_height`].
#[inline]
pub fn pose_eye_height_scaled(pose: i32, scale: f64) -> f64 {
    pose_eye_height(pose) * scale
}

/// `Avatar.POSE_DIMENSIONS` eye heights (`Avatar`) — what
/// `Entity.getEyeHeight(pose)` reports and therefore the origin of every
/// `Player.getEyePosition()` ray (`getPlayerPOVHitResult`, reach checks):
/// standing 1.62, sneaking 1.27, swimming/elytra/spin-attack 0.4, sleeping
/// 0.2. `Pose.LONG_JUMPING` is unmapped and falls back to the standing
/// dimensions (`getDefaultDimensions`'s default).
#[inline]
pub fn pose_eye_height(pose: i32) -> f64 {
    match pose {
        pose::CROUCHING => 1.27,
        pose::SWIMMING | pose::SPIN_ATTACK | pose::FALL_FLYING => 0.4,
        pose::SLEEPING => 0.2,
        _ => 1.62,
    }
}

/// Metadata indices for the Player class chain, in vanilla `defineId`
/// order: Entity (`Entity`) → LivingEntity (`LivingEntity`) →
/// Vanilla's `SynchedEntityData` shadow copy for a player's five core synced
/// entries, plus which of them have to go out on the next flush.
///
/// `SynchedEntityData.Items.packDirty` (`SynchedEntityData`) walks
/// every item, compares its value with the shadow, packs the ones that differ
/// and then adopts the new values. Keeping that comparison here means a tick
/// that only changed the air supply sends ONE entry instead of five, and the
/// pose is only sent when it actually becomes a different pose.
///
/// Fixed-size and `Copy`: no allocation per tick, and the per-tick cost is five
/// comparisons.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetaShadow {
    pub flags: i8,
    /// `DATA_LIVING_ENTITY_FLAGS` (`LivingEntity`, default 0 at
    /// ) — a stored byte, not a projection of `use_item_stack`/
    /// `auto_spin_attack_ticks`.
    pub living_flags: i8,
    pub pose: i32,
    pub health: f32,
    pub absorption: f32,
    pub air: i32,
    /// False until the first flush: before that, every entry is dirty (the
    /// client has no copy of them at all).
    pub sent: bool,
}

impl Default for MetaShadow {
    fn default() -> Self {
        MetaShadow { flags: 0, living_flags: 0, pose: 0, health: 0.0, absorption: 0.0, air: 0, sent: false }
    }
}

/// Avatar (`Avatar`: main hand, skin customisation) → Player
/// (`Player`). Values are the generated `mc_data::entity_data`
/// accessor ids (extracted from vanilla's `SynchedEntityData.defineId`
/// allocations), verified against the oracle's `set_entity_data` bytes
/// (health = index 9).
pub mod meta {
    pub const SHARED_FLAGS: u8 = mc_data::entity_data::Entity::DATA_SHARED_FLAGS_ID;
    pub const AIR_SUPPLY: u8 = mc_data::entity_data::Entity::DATA_AIR_SUPPLY_ID;
    pub const CUSTOM_NAME: u8 = mc_data::entity_data::Entity::DATA_CUSTOM_NAME;
    pub const CUSTOM_NAME_VISIBLE: u8 = mc_data::entity_data::Entity::DATA_CUSTOM_NAME_VISIBLE;
    pub const SILENT: u8 = mc_data::entity_data::Entity::DATA_SILENT;
    pub const NO_GRAVITY: u8 = mc_data::entity_data::Entity::DATA_NO_GRAVITY;
    pub const POSE: u8 = mc_data::entity_data::Entity::DATA_POSE;
    pub const TICKS_FROZEN: u8 = mc_data::entity_data::Entity::DATA_TICKS_FROZEN;
    // LivingEntity
    pub const LIVING_FLAGS: u8 = mc_data::entity_data::LivingEntity::DATA_LIVING_ENTITY_FLAGS;
    pub const HEALTH: u8 = mc_data::entity_data::LivingEntity::DATA_HEALTH_ID;
    pub const EFFECT_PARTICLES: u8 = mc_data::entity_data::LivingEntity::DATA_EFFECT_PARTICLES;
    pub const EFFECT_AMBIENCE: u8 = mc_data::entity_data::LivingEntity::DATA_EFFECT_AMBIENCE_ID;
    pub const ARROW_COUNT: u8 = mc_data::entity_data::LivingEntity::DATA_ARROW_COUNT_ID;
    pub const STINGER_COUNT: u8 = mc_data::entity_data::LivingEntity::DATA_STINGER_COUNT_ID;
    pub const SLEEPING_POS: u8 = mc_data::entity_data::LivingEntity::SLEEPING_POS_ID;
    // Avatar
    pub const MAIN_HAND: u8 = mc_data::entity_data::Avatar::DATA_PLAYER_MAIN_HAND;
    pub const MODE_CUSTOMISATION: u8 = mc_data::entity_data::Avatar::DATA_PLAYER_MODE_CUSTOMISATION;
    // Player
    pub const ABSORPTION: u8 = mc_data::entity_data::Player::DATA_PLAYER_ABSORPTION_ID;
    pub const SCORE: u8 = mc_data::entity_data::Player::DATA_SCORE_ID;
    pub const SHOULDER_PARROT_LEFT: u8 = mc_data::entity_data::Player::DATA_SHOULDER_PARROT_LEFT;
    pub const SHOULDER_PARROT_RIGHT: u8 = mc_data::entity_data::Player::DATA_SHOULDER_PARROT_RIGHT;
}


/// A `Send` snapshot of the entity that set [`Player::current_explosion_impact_pos`]
/// (`ServerPlayer.currentExplosionCause`). Vanilla keeps the `Entity` object reference alive;
/// the port's cause is normally a wind charge that is discarded at the end of its own tick,
/// before the fall the `fall_after_explosion` trigger fires on begins, so the predicate view is
/// captured at blast time. Only the fields the trigger's `EntityPredicate` can read are kept
/// (the entity is gone, so equipment/effects cannot be re-read).
#[derive(Clone, Copy, Debug, Default)]
pub struct ExplosionCause {
    /// `Entity.getType()` registry name.
    pub type_name: Option<&'static str>,
    /// `Entity.position()`.
    pub pos: Option<[f64; 3]>,
    /// `level().dimension()` resource name.
    pub dimension: Option<&'static str>,
    /// `entity instanceof LivingEntity`.
    pub is_living: bool,
}

/// `LivingEntity.SwingState` (`LivingEntity`): the running
/// swing's duration (`None` when idle) and its tick count. `baseTick` ticks it;
/// `start_if_able` refuses a new swing while the current one is in its first
/// half, which is what gates the `ClientboundSwingAnimationPacket` broadcast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SwingState {
    pub duration: Option<i32>,
    pub ticks: i32,
}

impl SwingState {
    /// `SwingState.startIfAble` (`LivingEntity`): `true` when the
    /// swing started and the broadcast should go out.
    pub fn start_if_able(&mut self, duration: i32) -> bool {
        if let Some(d) = self.duration {
            if self.ticks <= d / 2 && self.ticks > 0 {
                return false;
            }
        }
        self.duration = Some(duration);
        self.ticks = 0;
        true
    }

    /// `SwingState.tick` (`LivingEntity`): the swing ends once
    /// `ticks++ > durationTicks`.
    pub fn tick(&mut self) {
        if let Some(d) = self.duration {
            let old = self.ticks;
            self.ticks += 1;
            if old > d {
                self.duration = None;
            }
        }
    }
}

/// The `ClientInformation` fields the engine stores for the plugin API. `locale`,
/// `model_customisation` and `main_hand` live on [`Player`] beside the engine's own use of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientOptions {
    /// The raw `viewDistance` byte the client declared; the effective view distance is clamped
    /// to the server's (`Player::view`).
    pub view_distance: i8,
    /// `ChatVisiblity` ordinal: 0 full, 1 system, 2 hidden.
    pub chat_visibility: i32,
    pub chat_colors: bool,
    pub text_filtering: bool,
    pub allows_listing: bool,
    /// `ParticleStatus` ordinal: 0 all, 1 decreased, 2 minimal.
    pub particle_status: i32,
}

/// What `health::reconcile_attributes` derived a player's transient attribute modifiers from, and the
/// set it derived. A reconcile whose inputs are unchanged reuses `desired` instead of rebuilding it from
/// item components and enchantments.
pub struct AttributeInputs {
    /// Equipped stacks: head, chest, legs, feet, offhand, then the selected hotbar stack (mainhand).
    pub equipped: [Option<mc_protocol::item::ItemStack>; 6],
    pub sprinting: bool,
    pub creative: bool,
    pub effects: Vec<mc_rules::effects::MobEffectInstance>,
    pub active_location: Vec<mc_rules::enchant::ActiveLocation>,
    /// The enchantment registry the enchantment-driven modifiers were derived with. `/reload` replaces it, which re-derives them.
    pub enchantments: std::sync::Arc<mc_rules::enchant::Enchantments>,
    /// The transient modifiers those inputs imply, in application order.
    pub desired: Vec<(
        &'static mc_rules::attributes::AttributeDef,
        mc_rules::attributes::AttributeModifier,
    )>,
}

/// Per-tick movement & look input for a server-side virtual player (bot).
#[derive(Debug, Clone, Copy, Default)]
pub struct BotInput {
    /// Forward (+1.0) / backward (-1.0) movement axis.
    pub forward: f32,
    /// Left (+1.0) / right (-1.0) strafe axis (vanilla `xxa`).
    pub strafe: f32,
    pub jump: bool,
    pub sprint: bool,
    pub sneak: bool,
    pub yaw: f32,
    pub pitch: f32,
}

/// Entity-side state for a connected player (keyed by entity id).
pub struct Player {
    pub conn: Arc<ConnHandle>,
    pub identity: Profile,
    /// The net conn id (`NetEvent::Join.conn`) for close bookkeeping.
    pub conn_id: beichen_net::ConnId,
    /// Network entity id (`Entity.entityCounter`).
    pub eid: i32,
    /// `Entity.random` (`Entity`) — the player's own per-entity
    /// random stream (`Player` draw `enchantmentSeed` from
    /// it). Vanilla seeds `RandomSource.create()` from entropy; the port
    /// seeds it from the server base seed and the eid (`GameRng::stream`
    /// over `Server::rng_base`) so a seeded server replays exactly.
    pub random: mc_random::GameRng,
    /// `ServerPlayer.serverLevel` — the level this player is in
    /// (`Server::levels` index; `LevelId::OVERWORLD` until a dimension
    /// change). `EntityTracker::can_track` refuses cross-level pairing.
    pub level: beichen_world::LevelId,
    /// `Player.lastDeathLocation` (`Player`,
    /// `ServerPlayer`): `GlobalPos.of(dimension, blockPosition())` at
    /// the moment of death, carried in `ClientboundRespawnPacket` so the
    /// client can point the death screen / recovery compass at it.
    pub last_death_location: Option<mc_protocol::packets::play_clientbound_world::GlobalPos>,
    pub pos: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub horizontal_collision: bool,
    /// `Entity.deltaMovement` — the value the server SENDS as the player's
    /// `Motion` (`ClientboundSetEntityMotion`, `ServerEntity.sendChanges`'s
    /// `hurtMarked`/`needsSync` tails, `ServerEntity`).
    ///
    /// This is NOT the move validator's yardstick. Vanilla's
    /// `ServerGamePacketListenerImpl.handleMovePlayer` reads
    /// `player.getDeltaMovement()` for `expectedDist`, which happens to be the
    /// same field, but the two roles diverge the moment an external impulse
    /// (a push, a shove) lands between the client's predicted move and the
    /// server's comparison: the client never gets that impulse into the packet
    /// it already sent, so charging it to `expectedDist` rejects a legal walk.
    /// [`Self::expected_dist`] is the validator's copy; keep them separate.
    pub delta: Vec3,
    /// The move validator's `expectedDist` — what `play.rs` compares the
    /// client's claimed displacement against (`moved too quickly`).
    ///
    /// Seeded from the same impulses that write [`Self::delta`] (knockback,
    /// explosions, pushes), because vanilla's `expectedDist` is
    /// `deltaMovement.lengthSqr()` at the moment the packet arrives. It is
    /// DECAYED on the tick boundary, not by the `travelInAir` friction tail, so
    /// a push that lands after the client's packet cannot retroactively
    /// invalidate it.
    pub expected_dist: Vec3,
    /// `Abilities.flying` as the server sees it — updated by
    /// `ServerboundPlayerAbilitiesPacket` (`flying = isFlying && mayfly`,
    /// ServerGamePacketListenerImpl) and reset on gamemode
    /// changes (`ServerPlayer.setGameMode` re-derives spectator flight).
    /// `Player.travel` reads it for the `* 0.6` vertical-drag branch.
    pub is_flying: bool,
    /// `Abilities.mayfly` set through the plugin API (`player.setAllowFlight`):
    /// `None` is the gamemode's own rule (creative and spectator fly). A
    /// gamemode change clears it, as Bukkit's `setGameMode` re-derives
    /// `mayfly`.
    pub may_fly: Option<bool>,
    /// `Abilities.flyingSpeed` (vanilla 0.05; the plugin API reports Bukkit's
    /// scale, which is twice this).
    pub fly_speed: f32,
    /// `ServerGamePacketListenerImpl` teleport gating.
    pub awaiting_teleport: i32,
    /// Position the client must confirm (`awaitingPositionFromClient`).
    pub awaiting_pos: Option<Vec3>,
    pub awaiting_teleport_time: u64,
    /// `firstGood*`/`lastGood*` — vanilla move-sanity anchors
    /// (ServerGamePacketListenerImpl).
    pub first_good: Vec3,
    pub last_good: Vec3,
    /// Client is past `GameEvent 13` (`markClientLoaded` / `player_loaded`).
    pub client_loaded: bool,
    /// `ServerGamePacketListenerImpl.waitingForRespawn`
    /// (`ServerGamePacketListenerImpl`). Set by
    /// `markClientUnloadedAfterDeath` (`ServerPlayer` →
    /// `ServerGamePacketListenerImpl`); cleared by
    /// `restartClientLoadTimerAfterRespawn`.
    pub waiting_for_respawn: bool,
    /// Port artifact: ticks a death respawn has waited for its target chunks (the respawn config's chunk and the
    /// shared spawn's) to load. `None` = no respawn is waiting. Vanilla resolves the respawn position with
    /// synchronous chunk loads (`ServerPlayer.findRespawnPositionAndUseSpawnBlock` → `getBlockState`), which the
    /// async chunk IO cannot do, so `respawn_killed` requests the loads and the dead-player tick retries it.
    pub respawn_chunk_wait: Option<u16>,
    /// `clientLoadedTimeoutTimer` — counted down each tick; movement gates on
    /// `hasClientLoaded` = `!waitingForRespawn && clientLoadedTimeoutTimer <= 0`
    /// (`ServerGamePacketListenerImpl`). 60-tick fallback so a
    /// missing `player_loaded` never deadlocks the client.
    pub client_load_timeout: i32,
    /// Pending delayed burp countdown (ticks) for Purpur `player.burp-delay`.
    pub burp_delay_ticks: i32,
    /// Pitch to use when `burp_delay_ticks` reaches 0.
    pub burp_pitch: f32,
    /// `ServerGamePacketListenerImpl.nextChatIndex`: next `PlayerChat`
    /// globalIndex this connection receives (starts at 0, +1 per message).
    pub next_chat_index: i32,
    /// `knownMovePacketCount`).
    pub received_move_packet_count: i32,
    /// `receivedPositionThisTick` (`ServerGamePacketListenerImpl`): cleared by `ClientTickEnd`.
    pub received_position_this_tick: bool,
    pub known_move_packet_count: i32,
    /// Vertical displacement to the support hit during this tick's travel.
    /// Block contact sees it; packet-owned coordinates and fall distance do not.
    pub step_contact_dy: f64,
    pub gamemode: i32,
    /// `ServerPlayerGameMode.previousGameModeForPlayer` (`ServerPlayerGameMode`): the mode the player had before the last
    /// change, `None` until the first change. Saved as `previousPlayerGameType` and sent on `Login`.
    pub previous_gamemode: Option<i32>,
    /// `requestedViewDistance` (client_information clamped at config).
    pub requested_view_distance: i32,
    /// Effective = min(requested, server) — `ChunkMap.getPlayerViewDistance`
    /// clamps to `2..=serverViewDistance` (ChunkMap).
    pub view: TrackingView,
    pub chunk_sender: ChunkSender,
    /// Whether the view requested chunks on the last tick (`chunk_stream::view_loads_chunks`); a regained load
    /// requests the whole view (`ChunkMap.move`, ChunkMap).
    pub view_loads: bool,
    pub keepalive: KeepAliveState,
    /// Last player-driven action (vanilla `lastActionTime`), for `player-idle-timeout`.
    pub last_action: std::time::Instant,
    pub inventory: Inventory,
    /// `ServerPlayer.enderChestInventory` — the `PlayerEnderChestContainer`,
    /// 27 slots persisted in player data (`EnderItems` list).
    pub ender_items: [mc_protocol::item::Slot; 27],
    /// `Player.postEffects` (`Player`): ids added by `/posteffect`, in list order.
    pub post_effects: Vec<mc_protocol::Identifier>,
    /// `ServerPlayer.postEffectsDirty` (`ServerPlayer`): starts true so the first tick sends.
    pub post_effects_dirty: bool,
    // --- synched entity data snapshot (SharedFlags + Pose + health etc.) ---
    pub shared_flag_bits: u8,
    pub pose: i32,
    /// A plugin-held pose (`player.set-forced-pose`, GSit's `/lay` and `/crawl`): while set,
    /// `Player.updatePlayerPose` takes it instead of the desired pose and skips the fit checks, so
    /// the box, the eye and every viewer's metadata follow it. Not saved; the plugin clears it.
    pub forced_pose: Option<i32>,
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
    /// `ServerPlayer.lastSentHealth` / `lastSentFood` / `lastFoodSaturationZero`
    /// (`ServerPlayer`) — the sent-values `sync_health_if_changed`
    /// compares against. The health default is vanilla's `-1.0E8F` sentinel, so
    /// the first tick always sends.
    pub last_sent_health: f32,
    pub last_sent_food: i32,
    pub last_sent_sat_zero: bool,
    pub xp_progress: f32,
    pub xp_level: i32,
    pub xp_total: i32,
    /// The player's score: the synced `DATA_SCORE_ID` value (`Player.getScore`, `Player.increaseScore`,
    /// `Player`), which the experience gain adds to (`Player.giveExperiencePoints`).
    pub score: i32,
    /// The `player_position` relative mask of the last teleport this player was
    /// given (`ServerGamePacketListenerImpl.teleport`'s `Set<Relative>`,
    /// ). Read by `teleport_mask_for_test` so a test can assert what
    /// the command layer decided; the wire value is the same number.
    pub last_teleport_relatives: i32,
    /// `Entity.hurtMarked` — resend velocity after hurt; the move validator's first-move grace reads it and clears it.
    pub hurt_marked: bool,
    /// `Entity.syncVelocity` (`markHurt`, `Entity`): the victim's velocity tail leaves on the next
    /// tracker pass (`ServerEntity.sendChanges`) and clears it. A move does not touch it.
    pub velocity_sync: bool,
    /// `Entity.fallDistance` — a `double` in vanilla (`Entity`);
    /// `f32` accumulation drops the `+1e-6` epsilon margin of
    /// `calculateFallDamage` and loses a heart on exact-block falls.
    pub fall_distance: f64,
    /// `Entity.moveDist`/`nextStep` (`Entity`) — the
    /// `GameEvent.STEP` emission cadence (`applyMovementEmissionAndPlaySound`,
    /// ).
    pub step: beichen_world::game_event::StepTracker,
    /// `ServerPlayer` experience-consumed flag for the current death
    /// (`LivingEntity.skipDropExperience`, `LivingEntity`).
    pub experience_consumed: bool,
    /// Sneak/sprint live input flags (PlayerInput).
    pub input_shift: bool,
    /// `Entity.firstTick` for the waypoint code (`LivingEntity.makeWaypointConnectionWith`,
    /// `LivingEntity`): true from the join until the player's first tick.
    pub first_tick: bool,
    /// `LivingEntity.locatorBarIcon` (`LivingEntity`): the player's waypoint style and colour,
    /// kept across leave and rejoin.
    pub locator_icon: mc_protocol::packets::tracked_waypoint::WaypointIcon,
    /// Set by a team join or leave (`ServerScoreboard.updatePlayerWaypoint`); the next player tick re-makes this
    /// player's connections as a transmitter (`waypoints::tick_player`).
    pub waypoint_remake: bool,
    /// The block cell the player last right-clicked, with the server tick it
    /// happened on. Vanilla `ServerPlayerGameMode.useItemOn` ends a block
    /// click with no `useItem` call of its own, but CraftBukkit fires
    /// `PlayerInteractEvent` with `getClickedBlock()` for both the
    /// RIGHT_CLICK_BLOCK and the RIGHT_CLICK_AIR packet
    /// (`ServerGamePacketListenerImpl`, then the client's own
    /// `use_item`); the pair is what lets the `ItemUse` seam report the same
    /// `clickedBlock` the Java listeners read. Same-tick reads only, and the
    /// state is resolved by the reader so a click costs one `BlockPos` write.
    pub last_use_on: Option<(BlockPos, u64)>,
    pub input_sprint: bool,
    /// Full `ServerboundPlayerInputPacket` (`Input` record) flags — the
    /// vehicle control inputs (`Player.getLastClientInput`).
    /// `Input`: forward/backward/left/right/jump/shift/sprint.
    pub input_forward: bool,
    pub input_backward: bool,
    pub input_left: bool,
    pub input_right: bool,
    pub input_jump: bool,
    /// Declared key state from the first real `ServerboundPlayerInput`
    /// (`None` until one arrives). This is the anticheat's exact-input
    /// source: sprint commands write `input_sprint`/the `SPRINTING`
    /// flag (the actual sprinting state) and must never overwrite the
    /// declared sprint key held here.
    pub declared_input: Option<movement::PlayerDeclaredInput>,
    /// Accepted movement packet buffered to the client-tick boundary
    /// (`ClientTickEnd`) for modern Java clients; `None` for
    /// legacy/Bedrock clients (evaluated immediately), after a flush,
    /// and after a teleport ack invalidates it.
    pub ac_pending_move: Option<movement::AcPendingMove>,
    /// Spare buffer holding the last accepted move's solid entity
    /// colliders (from the move physics sweep) until play.rs takes
    /// them into that move's anticheat snapshot — no second entity
    /// query at evaluation time.
    pub ac_move_colliders: Vec<mc_data::math::Aabb>,
    /// The client has sent at least one `ClientTickEnd` (modern Java,
    /// protocol 768+): its movement packets arrive in per-tick
    /// batches ending with that packet, so the anticheat feed
    /// synchronizes to it. Latches for the session.
    pub ac_seen_client_tick_end: bool,
    /// `ServerGamePacketListenerImpl.lastVehicle` — the root
    /// vehicle captured each `tickPlayer`; `handleMoveVehicle` only accepts
    /// a packet whose vehicle matches this.
    pub last_vehicle: Option<i32>,
    /// `vehicleFirstGood*` — the vehicle position at the last
    /// player tick (the moved-too-quickly budget).
    pub vehicle_first_good: Vec3,
    /// `vehicleLastGood*` — the vehicle position accepted the
    /// previous packet.
    pub vehicle_last_good: Vec3,
    /// `ServerGamePacketListenerImpl.vehiclePositionLastResetAt` — the tick of the last
    /// `ClientboundMoveVehiclePacket` reset sent for a vehicle this player does not control
    /// (`ServerGamePacketListenerImpl`); a repeat waits 20 ticks unless the packet
    /// is more than one block from the vehicle.
    pub vehicle_position_last_reset_at: i32,
    /// `LivingEntity.activeLocationDependentEnchantments` (all slots): the
    /// `location_changed` effects currently active, with the attribute
    /// modifiers they added (`EnchantmentHelper.runLocationChangedEffects`).
    pub active_location: Vec<mc_rules::enchant::ActiveLocation>,
    /// The inputs `health::reconcile_attributes` last derived the transient modifier set from, with that
    /// set (`None` until the first reconcile).
    pub attr_inputs: Option<Box<AttributeInputs>>,
    /// `LivingEntity.lastPos` — the block position at the last location pass
    /// (`LivingEntity.baseTick`, `LivingEntity`).
    pub last_block_pos: Option<mc_data::math::BlockPos>,
    /// `clientIsFloating` (`ServerGamePacketListenerImpl`) +
    /// `aboveGroundTickCount` — the anti-fly kick counters for a
    /// player on foot. `clientIsFloating` is set by the move handler when a
    /// claim hovers without support; the tick then increments the counter and
    /// kicks past `getMaximumFlyingTicks`.
    pub client_is_floating: bool,
    pub above_ground_tick_count: i32,
    /// `clientVehicleIsFloating` + `aboveGroundVehicleTickCount`
    ///  — the same pair for a ridden vehicle.
    pub client_vehicle_is_floating: bool,
    pub above_ground_vehicle_tick_count: i32,
    /// `Entity.vehicle` — the entity this player rides (`None` = on foot).
    /// Maintained by `gameplay::passengers::{mount, dismount}` and mirrored
    /// in the vehicle's `passengers` list; cleared on death/quit/vehicle
    /// removal by `gameplay::passengers::tick_riders`.
    pub vehicle: Option<i32>,
    /// `Entity.passengers` for a player vehicle
    /// (`ChickenFightScen`'s `target.addPassenger(clicker)`
    /// — a player rides another player). Mirrored from the
    /// entity-side passenger list; `gameplay::passengers`
    /// maintains it for player vehicles.
    pub passengers: Vec<i32>,
    /// `Entity.boardingCooldown` (`Entity`) — set to 60 by
    /// `removePassenger`, gates `canRide` for the next second.
    pub boarding_cooldown: i32,
    /// Chat/command spam budgets — the `TickThrottler.count` pair of
    /// `chatSpamThrottler`/`commandSpamThrottler`
    /// (`ServerGamePacketListenerImpl`, 26.2): +20 per
    /// delivered chat / dispatched chat command, -1 per tick
    /// (`TickThrottler`).
    pub chat_spam_count: i32,
    pub command_spam_count: i32,
    /// Creative drop budget (`dropSpamThrottler = TickThrottler(20, 1480)`, `ServerGamePacketListenerImpl`).
    pub drop_throttle: conn::TickThrottler,
    /// ClientInformation (locale etc.).
    pub locale: String,
    /// `ClientInformation.modelCustomisation`: the skin-part bitmask the client
    /// sent, synced as `Avatar` DATA_PLAYER_MODE_CUSTOMISATION (16). Vanilla's
    /// default is every part shown (0x7F).
    pub model_customisation: u8,
    /// `HumanoidArm` id of `ClientInformation.mainHand`, synced as `Avatar`
    /// DATA_PLAYER_MAIN_HAND (15): 0 left, 1 right.
    pub main_hand: i32,
    /// `minecraft:brand` the client sent during configuration
    /// (`NetEvent::Join.brand`; Paper's `player.getClientBrandName()`).
    pub brand: Option<String>,
    /// The `ClientInformation` fields beyond `locale`, `model_customisation` and `main_hand`.
    pub client_options: ClientOptions,
    /// Plugin-message channels the client registered (`minecraft:register`, less `unregister`).
    pub plugin_channels: std::collections::BTreeSet<String>,
    /// The handshake the client sent: the host and port it typed, and its protocol version.
    pub handshake: beichen_net::Handshake,
    /// Entities this viewer does not track (`Player#hideEntity`): see `Player::hides_entity`.
    pub hidden_entities: rustc_hash::FxHashSet<i32>,
    /// Subjects (entity ids) whose tab-list entry this viewer does not get: `Server::set_tab_hidden`.
    /// The subject's own entry is never hidden from itself.
    pub hidden_tab_entries: rustc_hash::FxHashSet<i32>,
    /// Presentation-only skin mask (`skin-mask.set-skin-hidden`): while
    /// set, this player's outgoing player-info entries carry NO
    /// `textures` property, so viewers render the default skin. The
    /// authoritative `identity.properties` are never touched, so
    /// clearing the flag restores the real textures on the next entry.
    pub skin_hidden: bool,
    /// Per-viewer bypass for presentation-only skin masking
    /// (`skin-mask-bypass.set-skin-mask-bypass`): while set, outgoing
    /// player-info entries sent to THIS viewer retain real `textures` even
    /// for subjects with `skin_hidden == true`.
    pub skin_mask_bypass: bool,
    /// `Server::set_hidden_by_default` for this player: a flagged player (a vanished staff member) is no enemy of any
    /// mob, so no mob acquires it as a target (`player_entity_ref`). Kept in step with the server's set.
    pub hidden_by_default: bool,
    /// The viewers a plugin's silent container open is narrowed to (`container-open` `silent`),
    /// kept from the open to its close: the close reaches the same viewers, and the lid and the
    /// vibration source stay as silent as the open. `None` for an ordinary open.
    pub container_silent_viewers: Option<Vec<i32>>,
    /// Command paths this viewer does not see (`commands.hide-node`): literal names from the root.
    /// See `command::viewer_hide`.
    pub hidden_command_paths: Vec<Vec<String>>,
    /// Last tick we sent `set_time` (vanilla resends every 20 ticks —
    /// `ServerPlayer.tick`).
    pub last_sent_tick: u64,
    /// Set when the player's chunk position changed since the last
    /// `update_view` pass.
    pub moved_chunk: bool,
    /// Op level (0-4).
    pub op_level: u8,
    /// Synced-data changed since last tick (flags/pose/health). A fast-path
    /// gate only: the entries actually put on the wire are decided by
    /// [`MetaShadow`], which is vanilla's `SynchedEntityData` shadow copy.
    pub meta_dirty: bool,
    /// `SynchedEntityData.DataItem`'s shadow value for the five core entries
    /// plus the dirty set. Vanilla's packer sends only the items whose value
    /// differs from the shadow (`SynchedEntityData.packDirty`,
    /// `SynchedEntityData`), so a tick that only moves the air
    /// supply must not resend the pose; sending the whole pack every time was
    /// the swim DIFF (an observer saw `pose=SWIMMING` repeated on every
    /// underwater tick, where vanilla sends it once).
    pub meta_shadow: crate::MetaShadow,
    /// Held/equipment changed since last tick; the tick flush (`server.rs`) sends
    /// `SetEquipment` only when this is set, and only for `equipment_changed` slots.
    pub equipment_dirty: bool,
    /// Slots whose stack changed since the last `SetEquipment` flush, in
    /// `last_equipment` order (main hand, offhand, feet, legs, chest, head). OR-ed by
    /// `collect_equipment_changes` and cleared by the flush, so a change found by any
    /// collect call is sent once. Vanilla `handleEquipmentChanges` sends only the
    /// `changedItems` slots (LivingEntity).
    pub equipment_changed: [bool; 6],
    /// `LivingEntity.lastEquipmentItems` (LivingEntity): the six equipment
    /// stacks (main hand, offhand, feet, legs, chest, head) as the last tick saw them.
    pub last_equipment: [mc_protocol::item::Slot; 6],
    /// Currently open non-inventory container (`Player.containerMenu` when
    /// it's not `inventoryMenu`); `None` = container id 0 (inventory menu).
    pub open_menu: Option<beichen_menu::Menu>,
    /// `containerCounter` — next container id for opened menus, cycles
    /// 1..=100 (`ServerPlayer.nextContainerCounter`, ServerPlayer).
    pub container_counter: i32,
    /// `enchantmentSeed` — random int per player, refreshed on enchant use
    /// (`Player.enchantmentSeed`, readAdditionalSaveData XpSeed).
    pub enchantment_seed: i32,
    /// Active mob effects — `LivingEntity.activeEffects` keyed by synced
    /// `mob_effect` id (`LivingEntity`).
    pub effects: mc_rules::effects::EffectMap,
    /// `ServerPlayer.raidOmenPosition` (`ServerPlayer`, set by
    /// `BadOmenMobEffect` and consumed by `RaidOmenMobEffect`). Transient —
    /// vanilla keeps it on the `ServerPlayer` only.
    pub raid_omen_position: Option<mc_data::math::BlockPos>,
    /// `LivingEntity.attributes` — rebuilt by `gameplay::health::
    /// refresh_attributes` on equipment/effect changes.
    pub attributes: mc_rules::attributes::AttributeMap,
    /// `FoodData` (food/food.rs) — `food`/`saturation` above stay synced as
    /// the wire-facing copies; `food_data` drives the vanilla tick.
    pub food_data: mc_rules::food::FoodData,
    /// `FoodData.exhaustionLevel` mirror for cheap reads.
    pub exhaustion: f32,
    /// `absorptionAmount` (Player extras meta index 15).
    pub absorption: f32,
    /// `isDeadOrDying` — `die()` ran; cleared on respawn.
    pub dead: bool,
    /// `ServerPlayer.disconnected` (`hasDisconnected`): set once the connection is being torn down,
    /// so `AbstractContainerMenu.dropOrPlaceInInventory` drops stacks instead of returning them.
    pub disconnected: bool,
    /// `Entity.tickCount` of this player — the player's own age. Vanilla
    /// `ServerLevel.tickNonPassenger` (`ServerLevel`) bumps it once per
    /// server tick, after `ServerPlayer.doTick` ran for that tick; it starts at
    /// 0 on join and on respawn (a new `ServerPlayer` object). Read by the
    /// `tickCount`-keyed paths: infinite mob effects (`MobEffectInstance`)
    /// and `ServerPlayer.tickRegeneration` (`ServerPlayer`).
    pub tick_count: i32,
    /// `LivingEntity.damageCooldownTime` (`LivingEntity`) — hurt-window countdown.
    pub damage_cooldown_time: i32,
    /// `LivingEntity.arrowCount`, `stingerCount` and their removal countdowns (`LivingEntity`).
    pub stuck: crate::entity::living::StuckCounts,
    /// `LivingEntity.lastHurt` — previous hit's dealt damage.
    pub last_hurt: f32,
    /// `Entity.airSupply` metadata mirror.
    pub air_supply: i32,
    /// Ticks at `airSupply <= -20` — drowning cadence.
    pub drowning_ticks: i32,
    /// The `(visible effect ids in map order, all-ambient flag)` pair that
    /// the last `EFFECT_PARTICLES` + `EFFECT_AMBIENCE` queue carried —
    /// `SynchedEntityData.set` only dirties on a value change
    /// (`SynchedEntityData`), so
    /// `update_invisibility_status`'s per-tick call must not re-queue the
    /// same metadata every tick. `None` before the first push.
    pub effect_particles_shadow: Option<(Vec<i32>, bool)>,
    /// `Entity.crystalSoundIntensity` (`Entity`): the amethyst step chime's loudness, decayed between chimes.
    pub crystal_sound_intensity: f32,
    /// `Entity.lastCrystalSoundPlayTick` (`Entity`): the tick of the last amethyst step chime.
    pub last_crystal_sound_tick: i32,
    /// `Entity.fireTicks` — remaining burn time.
    pub fire_ticks: i32,
    /// `Entity.ticksFrozen` (`Entity`; NBT `TicksFrozen`) — the
    /// powder-snow freeze buildup (`InsideBlockEffectType.FREEZE`,
    /// `InsideBlockEffectType`).
    pub ticks_frozen: i32,
    /// `Entity.isInPowderSnow` (`Entity`) — set by this tick's
    /// powder-snow `entityInside` scan, consumed by the freezing section
    /// (`LivingEntity`).
    pub is_in_powder_snow: bool,
    /// `Entity.stuckSpeedMultiplier` (`Entity`) — set by
    /// `makeStuckInBlock` (`Entity`), consumed by the next
    /// `Entity.move` (`Entity`).
    pub stuck_speed_multiplier: mc_data::math::Vec3,
    /// `ExperienceOrb.playerTouch` → `takeXpDelay` (`Player.takeXpDelay`).
    pub xp_pickup_delay: i32,
    /// `ServerPlayerGameMode.gameTicks` (`ServerPlayerGameMode`): the
    /// server game-mode tick counter the destroy-progress maths uses.
    pub game_ticks: i32,
    /// `ServerPlayerGameMode.isDestroyingBlock` with the two
    /// progress-tracking block positions (`destroyPos`, `destroyProgressStart`).
    pub destroying: Option<mc_data::math::BlockPos>,
    pub destroy_start_tick: i32,
    /// `ServerPlayerGameMode.hasDelayedDestroy`/`delayedDestroyPos`/
    /// `delayedTickStart` — a STOP whose progress fell short keeps
    /// going for a few more ticks.
    pub delayed_destroy: Option<(mc_data::math::BlockPos, i32)>,
    /// `ServerPlayerGameMode.lastSentState`: the last `stage` byte
    /// sent for the current destroy, so it only resends on a change.
    pub last_sent_destroy_state: i32,
    /// `ServerPlayerGameMode.destroyDirection`: the face the player is
    /// digging from, set by `START_DESTROY_BLOCK` and
    /// `CHANGE_DESTROY_DIRECTION` (26.3's new ordinal 1) and used by the break
    /// `levelEvent`. `Direction.DOWN` = 0.
    pub destroy_direction: i32,
    /// Set when xp fields changed since last `sync_xp`.
    pub xp_dirty: bool,
    /// `Player.lastLevelUpTime` (Player): the `tickCount` of the last level-up sound. Throttles the
    /// `entity.player.levelup` sound to one per 100 ticks (`giveExperienceLevels`, Player).
    pub last_level_up_tick: i32,
    /// Level-up sound volume queued by `health::give_xp`; `tick_player` broadcasts it and clears it.
    pub pending_level_up_volume: Option<f32>,
    /// Queued `EntityDataItem`s appended by gameplay code — drained by
    /// `player_tick`'s metadata flush (health.rs pushes effects/absorption).
    pub meta_queue: Vec<EntityDataItem>,
    /// Pre-reset fall distance captured on landing (`move_player` writes
    /// it before zeroing `fall_distance`) — `health::tick_fall` consumes it.
    pub last_fall_distance: f64,
    /// Fall distance associated with the last `minecraft:fall` hurt —
    /// `health::tick_fall` sets it before `hurt_player`; `die` reads it for the
    /// `FALL_VARIANTS` message (`CombatTracker.getMostSignificantFall` — the
    /// tracker is `Player::combat` now, this stays as the landing snapshot).
    pub last_hurt_fall_distance: f64,
    /// `LivingEntity.combatTracker` (`LivingEntity`) — the recorded
    /// hits and the in-combat/taking-damage timers behind the death message.
    pub combat: mc_rules::combat_tracker::CombatTracker,
    /// `LivingEntity.lastHurtByMob` + `lastHurtByMobTimestamp` (`LivingEntity`,
    /// `resolveMobResponsibleForDamage`): the living attacker and the tick it hit.
    /// Read by the pets' owner-hurt goals (`OwnerHurtByTargetGoal`, `SitWhenOrderedToGoal`).
    pub last_hurt_by_mob: Option<(i32, i32)>,
    /// `LivingEntity.lastHurtMob` + `lastHurtMobTimestamp` (`Player`): the living
    /// target the player last hit. Read by `OwnerHurtTargetGoal`.
    pub last_hurt_mob: Option<(i32, i32)>,
    /// `LivingEntity.lastDamageSource` / `lastDamageStamp` (`LivingEntity`): the
    /// game time of the last successful hit, and whether its source is `#no_wolf_retaliation`.
    pub last_damage: Option<(i64, bool)>,
    /// `LivingEntity.lastClimbablePos` (`Entity`) — the block the entity
    /// last climbed, read by `FallLocation.getCurrentFallLocation`.
    pub last_climbable: Option<mc_data::math::BlockPos>,
    /// Container-0 2x2 craft grid backing (`locals[1..5]` of the transient
    /// inventory menu — persisted on the player so multi-click crafts keep
    /// their inputs; the result slot recomputes via `slots_changed`).
    pub craft_grid: [mc_protocol::item::Slot; 4],
    /// Container-0 craft result backing (`locals[0]` of the transient
    /// inventory menu — persisted alongside `craft_grid` so the result slot
    /// survives the container-0 diff sync). Wire slots 0..4 diff against
    /// `inventory.remote_slots[0..5]` like every other slot (vanilla
    /// `synchronizeSlotToRemote`, AbstractContainerMenu).
    pub craft_result: mc_protocol::item::Slot,
    /// `ServerPlayer.respawnConfig` (`ServerPlayer`) — the mode's
    /// `setRespawnLocation` or a spawn-block use (bed/anchor) writes it;
    /// `health::respawn` resolves it through
    /// `findRespawnPositionAndUseSpawnBlock` (the config's dimension level,
    /// `respawnPoint` preferred over the level spawn).
    pub respawn_point: Option<RespawnConfig>,
    /// `LivingEntity.getSleepingPos` (`SLEEPING_POS_ID`, `LivingEntity:
    /// 3750-3764`) — the bed this player lies in; `Some` = `isSleeping()`.
    /// Written only by `gameplay::sleep`.
    pub sleeping_pos: Option<BlockPos>,
    /// `Player.sleepCounter` (`Player`) — ticks spent in the bed
    /// (capped at 100 while asleep), then the 110-tick wind-down.
    pub sleep_timer: i32,
    /// `ServerPlayer.getStats()` (`ServerPlayer`) — the minimal
    /// `ServerStatsCounter` (`beichen_world::stats`): `time_since_rest` (the
    /// phantom spawner's insomnia timer) and `time_since_death`.
    pub stats: beichen_world::stats::ServerStatsCounter,

    /// `LivingEntity.useItem` — the stack captured by `startUsingItem`
    /// (`gameplay::items`). `None` = not using.
    pub use_item_stack: Option<mc_protocol::item::ItemStack>,
    /// `LivingEntity.DATA_LIVING_ENTITY_FLAGS` (`LivingEntity`,
    /// defined to `0`): STORED entity data, not a projection of
    /// the use/spin state. Written only through
    /// [`Player::set_living_entity_flag`], which is
    /// `LivingEntity.setLivingEntityFlag` (`LivingEntity`):
    /// bit 1 = `isUsingItem`, bit 2 = `getUsedItemHand() == OFF_HAND`
    /// (survives `stopUsingItem`, which clears only bit 1), bit 4 =
    /// `isAutoSpinAttack` (`Player`, cleared by
    /// `checkAutoSpinAttack`, `LivingEntity`).
    pub living_flags: i8,
    /// `LivingEntity.usedItemHand` — 0 = main hand, 1 = off hand
    /// (stored in living-flags bit 2).
    pub use_item_hand: u8,
    /// `LivingEntity.useItemRemaining` — ticks until
    /// `completeUsingItem`/`updateUsingItem` fires.
    pub use_item_remaining: i32,
    /// `ServerGamePacketListenerImpl.ackBlockChangesUpTo` — the highest
    /// block-action sequence received since the last flush (`-1` = none).
    /// Flushed once per tick AFTER the tick's block updates
    /// (`ServerGamePacketListenerImpl.tick()`), so the client never
    /// reverts a prediction the server already confirmed with a block change.
    pub block_changed_ack_pending: i32,
    /// `ItemCooldowns` — cooldown-group key → ticks remaining
    /// (`use_cooldown` component groups + axe shield-disable).
    pub item_cooldowns: std::collections::HashMap<String, i32>,
    /// `Player.attackStrengthTicker` — ticks since the last attack
    /// (`getAttackStrengthScale` input for melee cooldown).
    pub attack_strength_ticks: i32,
    /// `LivingEntity.swingState` (`LivingEntity`), ticked in
    /// `baseTick` and consulted by `LivingEntity.swing` (`LivingEntity`).
    pub swing_state: SwingState,
    /// `LivingEntity.autoSpinAttackTicks` (`LivingEntity`) — the
    /// riptide spin-attack countdown armed by `startAutoSpinAttack`
    /// (`Player`) and ticked by the per-tick sweep.
    pub auto_spin_attack_ticks: i32,
    /// `LivingEntity.autoSpinAttackDmg` (`LivingEntity`) — the
    /// precomputed spin damage (`TridentItem` passes 8.0F); cleared when
    /// the ticks run out (`LivingEntity`).
    pub auto_spin_attack_dmg: f32,
    /// `LivingEntity.autoSpinAttackItemStack` (`LivingEntity`) —
    /// the weapon `Player.getWeaponItem` reports while spinning
    /// (`Player`); cleared with the ticks.
    pub auto_spin_attack_stack: Option<mc_protocol::item::ItemStack>,
    /// `LivingEntity.currentImpulseImpactPos` (`LivingEntity`) — the
    /// impact point of the current impulse (a mace smash, `MaceItem`).
    /// While set, fall damage is measured from it (`causeFallDamage`,
    /// `LivingEntity`).
    pub impulse_impact: Option<Vec3>,
    /// `LivingEntity.currentImpulseContextResetGraceTime` (`LivingEntity`)
    /// — ticks the impulse context survives a landing that is not damaging.
    pub impulse_grace: i32,
    /// The box the spin sweep starts from — vanilla's `beforeTravelBox`
    /// (`LivingEntity`) is the box before `travel()`;
    /// players travel on move packets, so the port keeps the previous spin
    /// tick's position and sweeps its box up to the current one.
    pub auto_spin_prev_pos: Vec3,
    /// `LivingEntity.fallFlyTicks` (`LivingEntity`) — ticks spent
    /// gliding. Cleared the moment the flag drops (`LivingEntity:
    /// 2850-2854`) and read by `updateFallFlying`'s durability/game-event
    /// cadence, which keys on `fallFlyTicks + 1`.
    pub fall_fly_ticks: i32,
    /// `ServerPlayer.camera` (`ServerPlayer`) — the entity the
    /// spectator view is attached to. `None` is vanilla's `null`, which
    /// `getCamera()` maps to the player itself (`ServerPlayer`).
    pub camera: Option<i32>,
    /// `Entity.lastKnownSpeed` (`Entity`) — the position
    /// delta `computeSpeed` stores at the top of `Entity.baseTick`. Read by
    /// `KineticWeapon.getMotion` (`KineticWeapon`) for the spear
    /// charge's speed gates, ×20 to blocks/second.
    pub last_known_speed: Vec3,
    /// `Entity.lastKnownPosition` (`Entity`) — the anchor
    /// `computeSpeed` subtracts, and `reapplyPosition` nulls
    /// (`Entity`). `None` before the first tick.
    pub last_known_position: Option<Vec3>,
    /// `LivingEntity.recentKineticEnemies` (`LivingEntity`)
    /// — eid → the game tick it was last stabbed, refreshed by
    /// `LivingEntity.startUsingItem` when the item carries
    /// `kinetic_weapon` (`LivingEntity`) and read by
    /// `wasRecentlyStabbed` for the per-target `contact_cooldown_ticks`.
    pub recent_kinetic_enemies: std::collections::HashMap<i32, i64>,
    /// `Player.lastItemInMainHand` — main-hand item seen last tick; a
    /// changed *item* (not count) resets `attackStrengthTicker`.
    pub last_mainhand_item: Option<mc_data::item::Item>,
    /// `ItemStack.getUseDuration` of `use_item_stack` captured at
    /// `startUsingItem` — `getTicksUsingItem` = `duration - remaining`.
    pub use_item_duration: i32,
    /// The permission snapshot a permission guest published through
    /// `perms.set-player-perms` (`plugins/luckperms`). `None` = nothing
    /// published (or no writer loaded): every consumer falls back to
    /// `op_level`. Gameplay only reads the pointer; the snapshot is immutable
    /// once built (`Arc`), so the tick thread holds no locks.
    pub perms: Option<std::sync::Arc<crate::perms::PermSnapshot>>,
    /// `Entity.portalCooldown` — ticks before this entity may use a portal
    /// again (`Entity`); `setPortalCooldown` uses
    /// `getDimensionChangingDelay` (players: 10, `Player`;
    /// non-players: 300, `Entity`).
    pub portal_cooldown: i32,
    /// `Entity.portalProcess` (`PortalProcessor`) — the portal the
    /// player stands in right now, or `None`. Tick order mirrors
    /// `Entity.baseTick` → `handlePortal` (`Entity`).
    pub portal_process: Option<PortalProcess>,
    /// `ServerPlayer.seenCredits` (`ServerPlayer`).
    pub seen_credits: bool,
    /// `ServerPlayer.wonGame` (`ServerPlayer`): set when the end
    /// credits are shown (`showEndCredits`, `ServerPlayer`)
    /// and cleared by the `PERFORM_RESPAWN` client command
    /// (`ServerGamePacketListenerImpl`). Not saved.
    pub won_game: bool,
    /// `ServerPlayer.spawnExtraParticlesOnFall` (ServerPlayer): set by a mace smash, cleared by the next landing that
    /// sends the extra block particles (ServerPlayer). Saved as `spawn_extra_particles_on_fall`.
    pub spawn_extra_particles_on_fall: bool,
    /// Latest HMAC-authenticated Linux kernel `TCP_INFO` snapshot pushed by the edge proxy on `beichen:tcp_info`.
    pub edge_tcp_telemetry: Option<beichen_net::EdgeTcpTelemetry>,
    /// HMAC-authenticated real client protocol/platform metadata pushed by the edge proxy on `beichen:client_meta`.
    pub edge_client_meta: Option<beichen_net::EdgeClientMeta>,
    /// Monotonic counter for `ClientboundPing` / `ServerboundPong` anticheat transaction barriers.
    pub ac_ping_seq: i32,
    /// In-flight `(tx_id, sent_tick)` transaction pings awaiting `ServerboundPlay::Pong`.
    pub ac_pending_pings: std::collections::VecDeque<(i32, u64)>,
    /// `ServerPlayer.enteredNetherPosition` — overworld position when this
    /// player last entered the nether (`DistanceTrigger` `nether_travel`
    /// input; cleared when the player is not in the nether,
    /// `ServerPlayer`).
    pub entered_nether_position: Option<Vec3>,
    /// `ServerPlayer.startingToFallPosition` — where the current fall began
    /// (`trackStartFallingPosition`, `ServerPlayer`); consumed by
    /// `resetFallDistance`'s `fall_from_height` trigger.
    pub starting_to_fall_position: Option<Vec3>,
    /// `ServerPlayer.enteredLavaOnVehiclePosition` (`ServerPlayer`) — the position the
    /// ridden vehicle entered lava at (`trackEnteredOrExitedLavaOnVehicle`); the
    /// `RIDE_ENTITY_IN_LAVA` trigger fires from it every tick the vehicle stays in lava.
    pub entered_lava_on_vehicle_position: Option<Vec3>,
    /// `ServerPlayer.currentExplosionImpactPos` (`ServerPlayer`) — where the last blast
    /// that touched the player went off (`onExplosionHit`); persisted as
    /// `last_explosion_impact_pos`.
    pub current_explosion_impact_pos: Option<Vec3>,
    /// `ServerPlayer.currentExplosionCause` (`ServerPlayer`) — the entity whose blast
    /// recorded [`Player::current_explosion_impact_pos`] (not persisted in vanilla). Captured as
    /// a [`ExplosionCause`] snapshot because the cause (a wind charge) is discarded before the
    /// fall the trigger fires on begins.
    pub current_explosion_cause: Option<ExplosionCause>,
    /// `ServerPlayer.levitationStartPos` (`ServerPlayer`) — set when a
    /// levitation effect starts, cleared when it is removed (
    /// ).
    pub levitation_start_pos: Option<Vec3>,
    /// `ServerPlayer.levitationStartTime` (`ServerPlayer`) — the tick the
    /// effect started; `LEVITATION` fires with `tickCount - startTime`.
    pub levitation_start_time: i32,
    /// `ServerPlayer.shoulderEntityLeft` (`ServerPlayer`) — the
    /// `ShoulderEntityLeft` compound of the parrot riding the left shoulder
    /// (`ShoulderRidingEntity.setEntityOnShoulder` → `Player.setEntityOnShoulder`,
    /// `ShoulderRidingEntity`, `ServerPlayer`). The
    /// parrot entity is REMOVED while it rides; this tag is the whole parrot.
    pub shoulder_entity_left: Option<mc_nbt::Compound>,
    /// `ServerPlayer.shoulderEntityRight` (`ServerPlayer`).
    pub shoulder_entity_right: Option<mc_nbt::Compound>,
    /// `ServerPlayer.timeEntitySatOnShoulder` (`ServerPlayer`) — the
    /// `level.getGameTime()` a parrot landed; `removeEntitiesOnShoulder` only
    /// respawns it once 20 ticks have passed.
    pub time_entity_sat_on_shoulder: i64,
    /// `ServerPlayer.wardenSpawnTracker` (`ServerPlayer`) — the
    /// sculk-shrieker warning ladder (`WardenSpawnTracker`), ticked from
    /// `ServerPlayer.tick` and persisted as the `warden_spawn_tracker`
    /// player-NBT compound (`ServerPlayer`).
    pub warden_spawn_tracker: warden_spawn_tracker::WardenSpawnTracker,
    /// `Player.fishing` (`Player`) — the player's live
    /// `FishingHook` (an eid here), updated by
    /// `FishingHook.updateOwnerInfo` on spawn/removal (`FishingHook:
    /// 541-546`). Drives the rod's cast-vs-retrieve branch in
    /// `FishingRodItem.use` (`FishingRodItem`).
    pub fishing: Option<i32>,
    /// Tab-list display name the mode last set (`player.setPlayerListName`;
    /// `None` = the default name). Authority for this player's ADD_PLAYER
    /// entries (`Server::info_entry_add`), so a `/vanish` reappear restores the
    /// name viewers last saw. Written only through `Server::set_tablist_name`,
    /// which also sends UPDATE_DISPLAY_NAME. Vanilla slot:
    /// `ServerPlayer.getTabListDisplayName` (ServerPlayer).
    pub tablist_name: Option<Text>,
    /// The mode's chat identity for this player — the chat-type name argument
    /// (`GameMode::chat_name`, `ChatListener.formatGlobalChat`), written by a
    /// WASM guest through `player.set-chat-name` because the
    /// `chat_name` hook takes `&self` and cannot call back into a guest.
    /// `None` = the profile name vanilla sends. Read once per delivered chat
    /// line by `GameMode::chat_name`/`chat::speaker_of`, never per tick.
    pub chat_name: Option<Text>,
    /// Guest-published name component for advancement announcements (R132).
    pub advancement_name: Option<Text>,
    /// The guest plugin that published `advancement_name`. The override applies only while that guest is enabled: a guest a trap
    /// disabled stops speaking for the player, and the vanilla name stands again.
    pub advancement_guest: Option<String>,
    /// Last rounded health score sent to the `HealthScore` edge
    /// (`ServerPlayer.lastRecordedHealthAndAbsorption`, vanilla keeps the
    /// sum; the rounded value is what the criterion shows). `None` = never
    /// reported, so the first tick after join reports.
    pub health_score: Option<i32>,
    /// `Entity.tags` / `entityTags()` (`Entity`): the scoreboard tags `/tag` edits,
    /// persisted as the player-data `Tags` list. `Entity.addTag` refuses past 1024 entries.
    pub tags: Vec<String>,
    /// True when this player is a server-side virtual player (bot) controlled
    /// in-process or through `beichenmc:bot@0.1.0` rather than a real client socket.
    pub is_bot: bool,
    /// Current per-tick movement & look input for a virtual bot player.
    pub bot_input: BotInput,
    /// Jump cooldown ticks for a virtual bot player.
    pub bot_jump_cooldown: i32,
}

/// `ServerPlayer.RespawnConfig` (`ServerPlayer`): a
/// `LevelData.RespawnData` (`GlobalPos` dimension + pos + yaw/pitch) plus
/// the `forced` flag (`/spawnpoint` and mode spawn-location writes set it —
/// a forced config bypasses the spawn-block validity checks on respawn,
/// `SetSpawnCommand`).
///
/// `angle` is `RespawnData.yaw` and `pitch` is `RespawnData.pitch`; both are
/// carried so a `/spawnpoint` rotation survives to the respawn
/// (`ServerPlayer.findRespawnAndUseSpawnBlock`, ServerPlayer).
#[derive(Clone, Debug, PartialEq)]
pub struct RespawnConfig {
    /// `respawnData.globalPos().pos()`.
    pub pos: BlockPos,
    /// `respawnData.globalPos().dimension()` — dimension id
    /// (`minecraft:the_nether`).
    pub dimension: String,
    /// `respawnData.yaw()` — the look-at yaw of the spawn block.
    pub angle: f32,
    /// `respawnData.pitch()` — the look-at pitch the respawn is given.
    pub pitch: f32,
    /// `ServerPlayer.RespawnConfig.forced` — ignores spawn-block validity
    /// (`/spawnpoint` shape) when true.
    pub forced: bool,
}

/// `Entity.portalProcess` (`PortalProcessor`) — the portal an entity is
/// standing in, which portal it is, where it entered, the accumulated time
/// and whether the entity was inside it this tick.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PortalProcess {
    pub kind: PortalKind,
    /// `entryPosition`.
    pub entry: BlockPos,
    /// `portalTime` — ticks accumulated inside the portal.
    pub time: i32,
    /// `insidePortalThisTick`.
    pub inside_this_tick: bool,
}

/// The portal block a `PortalProcess` belongs to (`PortalProcessor`'s
/// `Portal` object identity; only the block class matters).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PortalKind {
    Nether,
    End,
    /// `EndGatewayBlock implements Portal` (`EndGatewayBlock`): the
    /// block entity's teleport cooldown, not a dimension change, gates the
    /// trip.
    EndGateway,
}

impl PortalProcess {
    /// `new PortalProcessor(portal, pos)` — fresh process, inside this tick.
    pub fn new(kind: PortalKind, entry: BlockPos) -> Self {
        Self { kind, entry, time: 0, inside_this_tick: true }
    }

    /// `PortalProcessor.processPortalTeleportation`: consumes the
    /// inside-this-tick flag, decaying `portalTime` by 4 when the entity
    /// left the portal. Returns true when the portal should transport.
    /// `allowed_to_teleport` mirrors `Entity.canUsePortal(false)` gated by
    /// `isAllowedToEnterPortal`.
    pub fn process(&mut self, allowed_to_teleport: bool, transition_time: i32) -> bool {
        if !self.inside_this_tick {
            self.time = (self.time - 4).max(0);
            return false;
        }
        self.inside_this_tick = false;
        if !allowed_to_teleport {
            return false;
        }
        // Vanilla compares the pre-increment `portalTime` with the transition
        // time and then advances it (so a 0-tick portal fires on the first
        // inside tick and a survival portal fires on its 81st inside tick).
        let fire = self.time >= transition_time;
        self.time += 1;
        fire
    }

    /// `PortalProcessor.hasExpired`.
    pub fn has_expired(&self) -> bool {
        self.time <= 0
    }

    /// `Destination::Deferred` on an End gateway (`dimension/portal.rs`): the
    /// gateway cooldown consumed on entry stops `set_as_inside_portal` from
    /// re-arming the trip, so the process re-raises its inside flag and the
    /// destination is retried next tick while the traveller stays in the gateway.
    /// Other portals retry through `set_as_inside_portal` and are left alone.
    pub fn retry_next_tick(&mut self) {
        if self.kind == PortalKind::EndGateway {
            self.inside_this_tick = true;
        }
    }

    /// The traveller left the gateway during a deferred trip: clear the retry
    /// flag so the process decays and expires.
    pub fn release_retry(&mut self) {
        if self.kind == PortalKind::EndGateway {
            self.inside_this_tick = false;
        }
    }
}

/// The protocol version that identifies the *client at the edge*, given the
/// three backend-visible candidates:
///
/// 1. `meta` — the HMAC-authenticated `beichen:client_meta` the edge proxy
///    pushes after login, carrying the real pre-translation protocol. Only
///    a payload verified against the shared proxy secret is ever stored
///    (see the server's ingestion path), never a bare client plugin
///    message, so this outranks everything below. A non-positive value is
///    a proxy bug sentinel and is ignored.
/// 2. `bedrock_protocol` — the negotiated wire protocol of a *direct*
///    native Bedrock session (`ConnHandle::bedrock_meta`), whose synthetic
///    Java handshake would otherwise report the server's own version.
/// 3. `handshake` — the protocol declared in the session handshake. Exact
///    for a direct Java connection (that is what was negotiated with this
///    backend); behind a translating proxy without (2) it is the proxy's
///    own backend-facing protocol until the signed meta arrives.
pub fn effective_protocol_version(
    handshake: i32,
    bedrock_protocol: Option<i32>,
    meta: Option<beichen_net::EdgeClientMeta>,
) -> i32 {
    if let Some(meta) = meta
        && meta.protocol_version > 0
    {
        return meta.protocol_version;
    }
    if let Some(protocol) = bedrock_protocol
        && protocol > 0
    {
        return protocol;
    }
    handshake
}

impl Player {
    /// The client protocol at the edge for this session: signed proxy
    /// metadata when present, else the direct session's negotiated
    /// protocol (Bedrock wire version for native Bedrock, handshake
    /// version otherwise). See [`effective_protocol_version`].
    pub fn effective_client_protocol_version(&self) -> i32 {
        effective_protocol_version(
            self.handshake.protocol_version,
            self.conn.bedrock_meta().map(|meta| meta.bedrock_protocol),
            self.edge_client_meta,
        )
    }

    /// `Entity.setAsInsidePortal` (`Entity`): on cooldown →
    /// `setPortalCooldown()` (refresh the cooldown and return, arming
    /// nothing); otherwise (re)start or update the portal process.
    ///
    /// The cooldown refresh while the box still touches a portal cell is
    /// vanilla: a traveller on cooldown must step out of the portal for the
    /// cooldown to decay, it is not a stuck process.
    pub fn set_as_inside_portal(&mut self, kind: PortalKind, pos: BlockPos) {
        if self.portal_cooldown > 0 {
            self.portal_cooldown = dimension_changing_delay(true);
        } else if self.portal_process.map(|p| p.kind) != Some(kind) {
            self.portal_process = Some(PortalProcess::new(kind, pos));
        } else if let Some(p) = self.portal_process.as_mut() {
            if !p.inside_this_tick {
                p.entry = pos;
                p.inside_this_tick = true;
            }
        }
    }
}


/// `Entity.getDimensionChangingDelay` for players — `Player`
/// returns 10; `Entity` returns 300 for anything else.
pub fn dimension_changing_delay(is_player: bool) -> i32 {
    if is_player { 10 } else { 300 }
}

/// `HumanoidArm` id for a `ClientInformation.mainHand` VarInt: LEFT (0) when the
/// client asks for left, otherwise RIGHT (1), the vanilla default.
pub fn humanoid_arm_id(main_hand: i32) -> i32 {
    if main_hand == 0 { 0 } else { 1 }
}

impl Player {
    /// Whether the player is currently sprinting (`Entity.isSprinting()`,
    /// authoritative `shared_flags::SPRINTING` bit rather than raw keyboard `input_sprint`).
    #[inline]
    pub fn is_sprinting(&self) -> bool {
        (self.shared_flag_bits & shared_flags::SPRINTING) != 0
    }

    /// Whether the player is currently sneaking (`Entity.isShiftKeyDown()`,
    /// authoritative `shared_flags::SHIFT` bit rather than raw `input_shift`).
    #[inline]
    pub fn is_sneaking(&self) -> bool {
        (self.shared_flag_bits & shared_flags::SHIFT) != 0
    }

    /// Whether the player's resolved pose is `Pose::CROUCHING` (`Entity.isCrouching()`).
    #[inline]
    pub fn is_crouching(&self) -> bool {
        self.pose == pose::CROUCHING
    }

    /// Effective `minecraft:scale` attribute clamped to vanilla bounds.
    #[inline]
    pub fn scale(&self) -> f64 {
        let s = self.attributes.value_now("scale");
        if s.is_finite() && s > 0.0 {
            s.clamp(MIN_SCALE, MAX_SCALE)
        } else {
            1.0
        }
    }

    /// Current pose- and scale-dependent bounding box (`Entity.getBoundingBox()`).
    #[inline]
    pub fn bounding_box(&self) -> mc_data::math::Aabb {
        movement::player_box_scaled(self.pose, self.pos, self.scale())
    }

    /// Current pose- and scale-dependent eye height above feet (`Entity.getEyeHeight()`).
    #[inline]
    pub fn eye_height(&self) -> f64 {
        pose_eye_height_scaled(self.pose, self.scale())
    }

    /// Current eye Y coordinate (`Entity.getEyeY()`).
    #[inline]
    pub fn eye_y(&self) -> f64 {
        self.pos.y + self.eye_height()
    }

    /// Current eye position (`Entity.getEyePosition()`).
    #[inline]
    pub fn eye_pos(&self) -> Vec3 {
        Vec3::new(self.pos.x, self.eye_y(), self.pos.z)
    }

    /// `ServerGamePacketListenerImpl.hasClientLoaded`
    /// (`ServerGamePacketListenerImpl`):
    /// `!waitingForRespawn && clientLoadedTimeoutTimer <= 0`.
    /// `PlayerLoaded` / the 60-tick fallback zero the timer;
    /// `BYPASSES_INVULNERABILITY` does **not** skip this gate
    /// (`ServerPlayer.isInvulnerableTo`, `ServerPlayer`).
    pub fn has_client_loaded(&self) -> bool {
        !self.waiting_for_respawn && self.client_load_timeout <= 0
    }

    /// Buffer an accepted move for the client-tick-boundary anticheat
    /// flush, returning any superseded pending move (a withheld
    /// `ClientTickEnd` flushes the stale move first, in order).
    pub fn store_ac_pending_move(
        &mut self,
        mv: movement::AcPendingMove,
    ) -> Option<movement::AcPendingMove> {
        self.ac_pending_move.replace(mv)
    }

    /// Take the buffered anticheat move, if any (tick-end flush).
    pub fn take_ac_pending_move(&mut self) -> Option<movement::AcPendingMove> {
        self.ac_pending_move.take()
    }

    /// Mark the `ABSORPTION` entry for the next metadata flush (`health.rs` calls
    /// after absorption changes). The flush diffs it against `MetaShadow` (the
    /// player meta flush in `server.rs`), so a hit that leaves absorption where it
    /// was sends nothing, as `SynchedEntityData.set` does (`SynchedEntityData`).
    /// Queueing the entry here as well sent a redundant `17:float 0` on every hit
    /// and a duplicate key whenever absorption changed.
    pub fn sync_meta_absorption(&mut self) {
        self.meta_dirty = true;
    }

    /// `ServerPlayer.updateOptions` → `SynchedEntityData.set` for the `Avatar`
    /// skin-part and main-hand entries. `main_hand` is the raw `ClientInformation`
    /// VarInt. Only a changed value is queued, so a settings packet that leaves
    /// both alone sends nothing; the tick flush (`server.rs` `player_tick`)
    /// delivers the queued items to the viewers and to the player itself.
    pub fn update_client_model_options(&mut self, skin_parts: u8, main_hand: i32) {
        let arm = humanoid_arm_id(main_hand);
        if skin_parts == self.model_customisation && arm == self.main_hand {
            return;
        }
        if skin_parts != self.model_customisation {
            self.model_customisation = skin_parts;
            self.meta_queue.push(EntityDataItem::new(
                meta::MODE_CUSTOMISATION,
                EntityDataValue::Byte(skin_parts as i8),
            ));
        }
        if arm != self.main_hand {
            self.main_hand = arm;
            self.meta_queue.push(EntityDataItem::new(meta::MAIN_HAND, EntityDataValue::HumanoidArm(arm)));
        }
        self.meta_dirty = true;
    }

    /// The `Avatar` entries a freshly built `ServerPlayer` carries. Its constructor calls
    /// `updateOptions` (`ServerPlayer`, body), which `set`s
    /// `DATA_PLAYER_MODE_CUSTOMISATION` and `DATA_PLAYER_MAIN_HAND`. A non-default value is dirty
    /// from birth, so the first `ServerEntity.sendDirtyEntityData` (`ServerEntity`)
    /// sends it to the player as well as to its viewers. Vanilla never pairs a player with itself
    /// (`ChunkMap.TrackedEntity.updatePlayer`, `ChunkMap`), so this queue is the only way
    /// the owner learns its own skin parts. Call it on join and on a death respawn, where the
    /// client drops its copy of the entity data (`PlayerList`: `dataToKeep` is 0 or 1,
    /// never with `KEEP_ENTITY_DATA`).
    pub fn queue_client_model_options(&mut self) {
        if self.model_customisation != 0 {
            self.meta_queue.push(EntityDataItem::new(
                meta::MODE_CUSTOMISATION,
                EntityDataValue::Byte(self.model_customisation as i8),
            ));
        }
        if self.main_hand != 1 {
            self.meta_queue.push(EntityDataItem::new(meta::MAIN_HAND, EntityDataValue::HumanoidArm(self.main_hand)));
        }
        self.meta_dirty = true;
    }
}

impl Player {
    /// `ChunkMap.isChunkTracked` (ChunkMap): in the tracking
    /// view and not still pending. Vanilla's `!chunkSender.isPending` is
    /// equivalent to "the chunk has actually been written" *only after*
    /// `updatePlayerStatus` has marked the whole view pending
    /// (`ChunkMap` then `1122-1131`). We key off `seen`
    /// (populated when `sendNextChunks` dequeues a chunk,
    /// PlayerChunkSender) so a brand-new player whose pending
    /// set is still empty is not treated as already tracking — otherwise
    /// `add_entity` is sent before the chunk and the client drops it.
    pub fn is_chunk_tracked(&self, pos: ChunkPos) -> bool {
        self.view.contains(pos.x, pos.z) && self.chunk_sender.seen.contains(&pos)
    }

    /// Chunk position of `pos`.
    pub fn chunk_pos(&self) -> ChunkPos {
        ChunkPos::new(self.pos.x.floor() as i32 >> 4, self.pos.z.floor() as i32 >> 4)
    }

    /// `LivingEntity.setLivingEntityFlag` (`LivingEntity`):
    /// read-modify-write the STORED `DATA_LIVING_ENTITY_FLAGS` byte.
    /// `SynchedEntityData.set` only marks the entry dirty when the value
    /// actually changes, so the per-tick diff against [`MetaShadow`] sends
    /// nothing for a write that keeps the byte. Callers are exactly the
    /// vanilla ones: `startUsingItem`, `stopUsingItem`
    /// (bit 1 only — bit 2 stays), `startAutoSpinAttack`
    /// (`Player`) and `checkAutoSpinAttack`.
    pub fn set_living_entity_flag(&mut self, flag: i8, value: bool) {
        let current = self.living_flags;
        let next = if value { current | flag } else { current & !flag };
        if next != current {
            self.living_flags = next;
            self.meta_dirty = true;
        }
    }

    /// Non-default entity metadata for the `set_entity_data` that pairs an
    /// entity (`ServerEntity.sendPairingData`, `ServerEntity`):
    /// vanilla sends `trackedDataValues`, which is
    /// `SynchedEntityData.getNonDefaultValues()` — every entry whose value
    /// differs from its `defineSynchedData` default — and skips the packet
    /// entirely when that list is empty (`trackedDataValues == null`). A
    /// default state therefore carries NO metadata packet, and an entry like
    /// `DATA_POSE` only appears when the pose is not `STANDING`.
    ///
    /// The defaults are the `define` calls in `Entity`,
    /// `LivingEntity`, `Avatar` and
    /// `Player`; entries this port never writes
    /// (`CUSTOM_NAME`, `CUSTOM_NAME_VISIBLE`, `SILENT`, `NO_GRAVITY`,
    /// `SHOULDER_PARROT_*`) can only ever
    /// hold their defaults, so they are omitted outright.
    ///
    /// (This was `packAll` — every entry, defaults included — which put
    /// `6:pose` on the wire for every pairing where vanilla sends nothing;
    /// measured against the 26.3 oracle on the spectator->survival edge.)
    pub fn full_metadata(&self) -> Vec<EntityDataItem> {
        let mut out = Vec::with_capacity(22);
        if self.shared_flag_bits != 0 {
            out.push(EntityDataItem::new(meta::SHARED_FLAGS, EntityDataValue::Byte(self.shared_flag_bits as i8)));
        }
        // `DATA_AIR_SUPPLY_ID` defaults to `getMaxAirSupply()` = 300
        // (`Entity`, `Entity.getMaxAirSupply`).
        if self.air_supply != 300 {
            out.push(EntityDataItem::new(meta::AIR_SUPPLY, EntityDataValue::Int(self.air_supply)));
        }
        if self.pose != crate::pose::STANDING {
            out.push(EntityDataItem::new(meta::POSE, EntityDataValue::Pose(self.pose)));
        }
        if self.ticks_frozen != 0 {
            out.push(EntityDataItem::new(meta::TICKS_FROZEN, EntityDataValue::Int(self.ticks_frozen)));
        }
        // `LivingEntity.DATA_LIVING_ENTITY_FLAGS` (`LivingEntity`,
        // default 0) is stored entity data: emit it only when
        // `setLivingEntityFlag` has written a non-default
        // byte, exactly like `SynchedEntityData.getNonDefaultValues`.
        if self.living_flags != 0 {
            out.push(EntityDataItem::new(meta::LIVING_FLAGS, EntityDataValue::Byte(self.living_flags)));
        }
        // `LivingEntity.updateSynchronizedMobEffectParticles` runs only when
        // the effect map is non-empty, and `removeEffectParticles` touches
        // only the particle list (`LivingEntity`) —
        // so `DATA_EFFECT_AMBIENCE_ID` keeps its last computed value and
        // `DATA_EFFECT_PARTICLES` is the empty (default) list for a
        // spectator or a cleared map. `effect_particles_shadow` is the
        // same pair the tick path last queued
        // (`health::update_invisibility_status`).
        if let Some((colours, ambient)) = &self.effect_particles_shadow {
            if !colours.is_empty() {
                let particles: Vec<mc_protocol::metadata::ParticleOptions> = colours
                    .iter()
                    .map(|&colour| {
                        // `MobEffect.createParticleOptions` (`MobEffect`): the instance's own tint, computed by
                        // `health::update_invisibility_status` (`ARGB.color` with alpha 38 when ambient).
                        mc_protocol::metadata::ParticleOptions::named(
                            "minecraft:entity_effect",
                            mc_protocol::metadata::ParticleData::Color(colour),
                        )
                    })
                    .collect();
                out.push(EntityDataItem::new(meta::EFFECT_PARTICLES, EntityDataValue::Particles(particles)));
            }
            if *ambient {
                out.push(EntityDataItem::new(meta::EFFECT_AMBIENCE, EntityDataValue::Boolean(true)));
            }
        }
        // `LivingEntity.DATA_ARROW_COUNT_ID` / `DATA_STINGER_COUNT_ID` (12/13) are stored entity data
        // (`LivingEntity`); a count of 0 is the default and is omitted.
        if self.stuck.arrows != 0 {
            out.push(EntityDataItem::new(meta::ARROW_COUNT, EntityDataValue::Int(self.stuck.arrows)));
        }
        if self.stuck.stingers != 0 {
            out.push(EntityDataItem::new(meta::STINGER_COUNT, EntityDataValue::Int(self.stuck.stingers)));
        }
        // `DATA_HEALTH_ID` defaults to 1.0F (`LivingEntity`).
        if self.health != 1.0 {
            out.push(EntityDataItem::new(meta::HEALTH, EntityDataValue::Float(self.health)));
        }
        if let Some(bp) = self.sleeping_pos {
            out.push(EntityDataItem::new(meta::SLEEPING_POS, EntityDataValue::OptionalBlockPos(Some(bp))));
        }
        // `Avatar`: the default hand is `HumanoidArm.RIGHT` (wire id 1).
        let arm = humanoid_arm_id(self.main_hand);
        if arm != 1 {
            out.push(EntityDataItem::new(meta::MAIN_HAND, EntityDataValue::HumanoidArm(arm)));
        }
        if self.model_customisation != 0 {
            out.push(EntityDataItem::new(meta::MODE_CUSTOMISATION, EntityDataValue::Byte(self.model_customisation as i8)));
        }
        if self.absorption != 0.0 {
            out.push(EntityDataItem::new(meta::ABSORPTION, EntityDataValue::Float(self.absorption)));
        }
        if self.score != 0 {
            out.push(EntityDataItem::new(meta::SCORE, EntityDataValue::Int(self.score)));
        }
        out
    }
}

/// `PowderSnowBlock.canEntityWalkOnPowderSnow` (PowderSnowBlock:
/// 139-144): `getItemBySlot(FEET).is(Items.LEATHER_BOOTS)`. Armor slots
/// are head→feet (0..3) in `Inventory::armor`, so feet = index 3.
pub fn can_walk_on_powder_snow(p: &Player) -> bool {
    p.inventory.armor(3).0.as_ref().is_some_and(|s| s.item.name() == "minecraft:leather_boots")
}

/// Degrees → packed byte (`Mth.packDegrees` = `floor(f * 256 / 360)`,
/// `Mth`; `Angle::from_degrees` in `mc-protocol` is the same
/// quantization and the wire type used by hand-built packets).
#[inline]
pub fn pack_degrees(f: f32) -> u8 {
    (f * 256.0 / 360.0).floor() as i32 as u8
}

/// Player-side impls that touch the network handle.
impl Player {
    /// `player_abilities` packet reflecting the current gamemode
    /// (`PlayerAbilities` fields). `ServerPlayer.setGameMode` also
    /// re-derives `abilities.flying` (spectator → flying, else false);
    /// the mirrored `is_flying` is recomputed here so `Player.travel`'s
    /// flying branch sees the same flag.
    pub fn update_abilities(&mut self) {
        let creative = self.gamemode == crate::GAMEMODE_CREATIVE;
        let spectator = self.gamemode == crate::GAMEMODE_SPECTATOR;
        let may_fly = spectator || self.may_fly.unwrap_or(creative);
        self.is_flying = spectator || (may_fly && self.is_flying);
        self.conn.send(wp::PlayerAbilities::ID, &wp::PlayerAbilities {
            invulnerable: creative || spectator,
            flying: self.is_flying,
            can_fly: may_fly,
            instabuild: creative,
            flying_speed: self.fly_speed,
            walking_speed: 0.1,
        });
    }

    /// `container_set_content` — full inventory resync for container 0.
    /// Wire slots 0..5 carry the persisted craft result + 2x2 grid (their
    /// `Inventory.slots` flats are unused; `Menu::inventory` maps them to
    /// `Backing::Local`).
    pub fn sync_inventory(&mut self) {
        // `AbstractContainerMenu.incrementStateId` (AbstractContainerMenu):
        // `stateId = stateId + 1 & 32767`. A send without the mask hands the client
        // an id we would never accept back, forcing a needless full resync per click.
        self.inventory.state_id = (self.inventory.state_id + 1) & 32767;
        self.inventory.dirty.clear();
        let mut items = self.inventory.slots.to_vec();
        items[0] = self.craft_result.clone();
        for (i, g) in self.craft_grid.iter().enumerate() {
            items[i + 1] = g.clone();
        }
        // `sendAllDataToRemote` forces every remote to what it sent, and
        // `remoteCarried` with it; without this the next container-0 diff would
        // consider the whole inventory unsynced and resend it.
        for (i, stack) in items.iter().enumerate() {
            if i < self.inventory.remote_slots.len() {
                match &stack.0 {
                    Some(st) => self.inventory.remote_slots[i].force(st),
                    None => self.inventory.remote_slots[i].force_empty(),
                }
            }
        }
        match &self.inventory.carried.0 {
            Some(st) => self.inventory.remote_carried.force(st),
            None => self.inventory.remote_carried.force_empty(),
        }
        self.conn.send(wp::ContainerSetContent::ID, &wp::ContainerSetContent {
            container_id: 0,
            state_id: self.inventory.state_id,
            items,
            carried: self.inventory.carried.clone(),
        });
    }

    /// `set_health` (health + food + saturation).
    pub fn sync_health(&self) {
        self.conn.send(wp::SetHealth::ID, &wp::SetHealth {
            health: self.health,
            food: self.food,
            saturation: self.saturation,
        });
    }

    /// `ServerPlayer.doTick`'s gated health send (`ServerPlayer`):
    ///
    /// ```java
    /// if (this.getHealth() != this.lastSentHealth
    ///    || this.lastSentFood != this.foodData.getFoodLevel()
    ///    || this.foodData.getSaturationLevel() == 0.0F != this.lastFoodSaturationZero) {
    ///    this.connection.send(new ClientboundSetHealthPacket(...));
    /// ```
    ///
    /// Saturation is compared only against ZERO, so a saturation change within
    /// the non-zero range does not resend — which is why vanilla sends no
    /// `set_health` during a golden apple's regeneration, and why the `eat`
    /// packet_diff scenario caught ours as an extra `update_health`. Returns
    /// whether a packet went out and records the new sent-values.
    pub fn sync_health_if_changed(&mut self) -> bool {
        let sat_zero = self.saturation == 0.0;
        if self.health == self.last_sent_health
            && self.last_sent_food == self.food
            && self.last_sent_sat_zero == sat_zero
        {
            return false;
        }
        self.sync_health();
        self.last_sent_health = self.health;
        self.last_sent_food = self.food;
        self.last_sent_sat_zero = sat_zero;
        true
    }

    /// `set_experience`.
    pub fn sync_xp(&mut self) {
        self.conn.send(wp::SetExperience::ID, &wp::SetExperience {
            progress: self.xp_progress,
            level: self.xp_level,
            total: self.xp_total,
        });
        self.xp_dirty = false;
    }

    /// Flush `xp_dirty` when an XP mutation has not yet been synced to the client.
    pub fn sync_xp_if_dirty(&mut self) -> bool {
        if !self.xp_dirty {
            return false;
        }
        self.sync_xp();
        true
    }
}

#[cfg(test)]
mod swing_state_tests {
    use super::SwingState;

    /// `SwingState.startIfAble` (`LivingEntity`): a restart is
    /// refused while the current swing is in its first half (`ticks <= d / 2`,
    /// `ticks > 0`) and accepted once it passes the midpoint.
    #[test]
    fn start_if_able_refuses_restart_in_first_half() {
        let mut s = SwingState::default();
        assert!(s.start_if_able(6));
        s.tick();
        assert!(!s.start_if_able(6), "ticks 1 is inside the first half");
        for _ in 0..3 {
            s.tick();
        }
        assert!(s.start_if_able(6), "ticks 4 is past the midpoint");
        assert_eq!(s.ticks, 0);
    }

    /// `SwingState.tick` (`LivingEntity`): the swing ends on the
    /// tick where `ticks++ > durationTicks` holds, so a 6-tick swing is idle
    /// after eight ticks and a new swing then starts at once.
    #[test]
    fn swing_ends_after_duration_and_restarts_freely() {
        let mut s = SwingState::default();
        assert!(s.start_if_able(6));
        for _ in 0..7 {
            s.tick();
        }
        assert_eq!(s.duration, Some(6));
        s.tick();
        assert_eq!(s.duration, None);
        assert!(s.start_if_able(6));
    }
}

#[cfg(test)]
mod portal_retry_tests {
    use super::*;

    fn gateway_entry() -> BlockPos {
        BlockPos::new(100, 49, 0)
    }

    /// A deferred End-gateway trip keeps firing while the traveller stays in the gateway: the cooldown
    /// consumed on entry blocks `set_as_inside_portal`, so the retry flag is what re-arms the next tick.
    #[test]
    fn a_deferred_gateway_trip_retries_while_the_traveller_stays_in() {
        let mut p = PortalProcess::new(PortalKind::EndGateway, gateway_entry());
        assert!(p.process(true, 0));
        p.retry_next_tick();
        assert!(p.process(true, 0));
    }

    /// Leaving the gateway during the deferred trip drops it: the process decays and expires.
    #[test]
    fn leaving_the_gateway_drops_the_deferred_trip() {
        let mut p = PortalProcess::new(PortalKind::EndGateway, gateway_entry());
        assert!(p.process(true, 0));
        p.retry_next_tick();
        p.release_retry();
        assert!(!p.process(true, 0));
        assert!(p.has_expired());
    }

    /// The retry flag is for End gateways only; a deferred nether trip re-arms through `set_as_inside_portal`.
    #[test]
    fn the_retry_flag_does_not_touch_other_portals() {
        let mut p = PortalProcess::new(PortalKind::Nether, gateway_entry());
        assert!(p.process(true, 0));
        p.retry_next_tick();
        assert!(!p.process(true, 0));
    }
}

#[cfg(test)]
mod effective_protocol_tests {
    use super::effective_protocol_version;
    use beichen_net::EdgeClientMeta;

    fn meta(protocol_version: i32) -> EdgeClientMeta {
        EdgeClientMeta {
            protocol_version,
            is_bedrock: false,
            translator_kind: 2,
        }
    }

    /// Direct Java connection: no proxy meta, no Bedrock session — the
    /// handshake is what was negotiated with this backend, so it is exact.
    #[test]
    fn a_direct_java_handshake_is_the_answer_without_meta() {
        assert_eq!(effective_protocol_version(769, None, None), 769);
        assert_eq!(effective_protocol_version(778, None, None), 778);
    }

    /// Behind the translating proxy the backend handshake reads the
    /// proxy's own backend-facing protocol (778 for every client); the
    /// signed meta carries the real client (769/774/778) and wins.
    #[test]
    fn signed_proxy_meta_outranks_the_backend_handshake() {
        assert_eq!(effective_protocol_version(778, None, Some(meta(769))), 769);
        assert_eq!(effective_protocol_version(778, None, Some(meta(774))), 774);
        assert_eq!(effective_protocol_version(778, None, Some(meta(778))), 778);
    }

    /// A direct native Bedrock session reports its negotiated Bedrock
    /// wire protocol instead of the synthetic Java handshake version.
    #[test]
    fn a_direct_bedrock_session_reports_its_wire_protocol() {
        assert_eq!(effective_protocol_version(778, Some(944), None), 944);
    }

    /// Signed meta still wins over a Bedrock session when a proxy pushes
    /// it (a Geyser-bridged client reaches the backend as Java, so the
    /// bedrock arm is normally absent there — precedence is belt-and-braces).
    #[test]
    fn signed_meta_outranks_direct_bedrock_too() {
        assert_eq!(effective_protocol_version(778, Some(944), Some(meta(769))), 769);
    }

    /// The zero/negative sentinels never leak through: an absent meta with
    /// a bogus bedrock value, and a bogus meta, both fall back cleanly.
    #[test]
    fn non_positive_candidates_fall_back() {
        assert_eq!(effective_protocol_version(769, Some(0), None), 769);
        assert_eq!(effective_protocol_version(769, None, Some(meta(0))), 769);
        assert_eq!(effective_protocol_version(769, Some(-1), Some(meta(-5))), 769);
    }
}
