#[allow(unused_imports)]
use rustc_hash::FxHashMap;

#[allow(unused_imports)]
use mc_ai::brain::{MemoryModuleType, MemoryValue};
#[allow(unused_imports)]
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, Vec3};
#[allow(unused_imports)]
use mc_loot::{
    base_experience_reward, DamageSourceInfo, EntityEquipment, EntityFlagsState,
    EntityInfo, EquippedItem, LootContext,
};
#[allow(unused_imports)]
use mc_physics::{BlockGetter, Kinematics, StepKind};
#[allow(unused_imports)]
use mc_protocol::item::ItemStack;
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput};
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant;
#[allow(unused_imports)]
use rand::Rng;

#[allow(unused_imports)]
use beichen_combat::health::{self, McRand};
#[allow(unused_imports)]
use beichen_player::Player;
#[allow(unused_imports)]
use beichen_player::conn::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::living::{MobData, MobVariant};
#[allow(unused_imports)]
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt};
#[allow(unused_imports)]
use beichen_player::entity::store::{EntData, NonPlayerEntity, PhysicsWorld};
#[allow(unused_imports)]
use beichen_state::features::Feature;
#[allow(unused_imports)]
use beichen_state::level::{Level, LevelId};
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::LevelAccess as _;

#[allow(unused_imports)]
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::MobOps as _;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

/// Shared block-only [`mc_ai::MobWorld`] + [`mc_physics::BlockGetter`] view over one live
/// [`beichen_world::World`].
///
/// Consolidates the former per-module `BlockView`/`BlockWorld` adapters (`axolotl`,
/// `copper_golem`, `goat`, `long_jump`, `pets`, `sniffer`) into a single concrete type so
/// `mc-ai` pathfinding monomorphizes once instead of 6×.
pub struct SimpleMobWorld<'a> {
    pub world: &'a beichen_world::World,
    pub game_time: i64,
    pub rng: mc_ai::SimpleRng,
}

impl<'a> SimpleMobWorld<'a> {
    #[inline]
    pub fn new(world: &'a beichen_world::World, game_time: i64) -> Self {
        Self {
            world,
            game_time,
            rng: mc_ai::SimpleRng::new(game_time as u64),
        }
    }
}

impl BlockGetter for SimpleMobWorld<'_> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
        self.world.block_state(pos)
    }
}

impl MobWorld for SimpleMobWorld<'_> {
    #[inline]
    fn random(&mut self) -> &mut dyn RandomSource {
        &mut self.rng
    }
    #[inline]
    fn min_y(&self) -> i32 {
        self.world.range.min_y
    }
    #[inline]
    fn max_y(&self) -> i32 {
        self.world.range.max_y()
    }
    #[inline]
    fn game_time(&self) -> i64 {
        self.game_time
    }
}

// ---------------------------------------------------------------------------
// M1: the per-level `MobWorld` view + the AI body sync
// ---------------------------------------------------------------------------

/// Reusable AI scratch on `Server` — the per-level store-mob snapshot, the
/// swapped-out mob body and the deferred-action buffer. One instance serves
/// every mob tick (no per-mob allocation); the mob RNG is a [`MobRng`] over
/// the server's seeded game stream, drawn per mob tick.
pub struct MobAiScratch {
    /// `LevelId` the snapshot was built for (`u8::MAX` = none yet).
    pub(crate) snapshot_level: u8,
    /// `Server.tick_count` the snapshot was built at.
    pub(crate) snapshot_tick: u64,
    pub(crate) snapshot: Vec<EntityRef>,
    /// The level's boats (`AbstractBoat`), rebuilt with `snapshot`: boats are not mobs, so
    /// `FollowPlayerRiddenEntityGoal` reads them through `vehicles_in_box`.
    pub(crate) vehicles: Vec<EntityRef>,
    /// `(eid, x, z)` of pushable vehicles (boats and minecarts), indexed in `query` for
    /// `LivingEntity.pushEntities` / `maxEntityCramming`.
    pub(crate) pushable_vehicles: Vec<(i32, f64, f64)>,
    /// Llama caravan views of the level's llamas, rebuilt with `snapshot` and updated by
    /// the join/leave appliers (`Llama.joinCaravan` / `leaveCaravan`, `Llama`).
    pub(crate) llama_caravan: FxHashMap<i32, mc_ai::world::LlamaCaravanView>,
    /// Sparse `Entity.isAlliedTo` inputs collected with the mob snapshot.
    pub(crate) ally: ally::AllyTable,
    pub(crate) state: Box<PathMob>,
    pub(crate) actions: Vec<AiAction>,
    /// Mob activation index for `act_level` at `act_tick`
    /// (`ensure_activation_mobs`).
    pub(crate) act_level: u8,
    pub(crate) act_tick: u64,
    pub(crate) act_mobs: Vec<ActMob>,
    /// The non-mob store entities a spear can stab (`PiercingWeapon.canHitEntity`:
    /// end crystals, armour stands, interactions), indexed alongside `act_mobs`
    /// in the same per-tick pass (`ensure_activation_mobs`).
    pub(crate) hit_entities: Vec<ActMob>,
    /// Player activation index for `actp_level` at `actp_tick`
    /// (`ensure_activation_players`). Its own guard: the mob index stamps
    /// `act_level`/`act_tick` for the same tick, so sharing them starves
    /// this index.
    pub(crate) actp_level: u8,
    pub(crate) actp_tick: u64,
    pub(crate) act_players: Vec<ActPlayer>,
    /// Spatial index behind `LevelMobWorld`'s box and radius queries; its
    /// mob half follows `snapshot`, its player half follows `player_epoch`.
    pub(crate) query: query_index::MobQueryIndex,
    pub(crate) query_player_level: u8,
    pub(crate) query_player_tick: u64,
    /// Per-level `player_entity_colliders` candidates, indexed by
    /// `LevelId.0`: one stamped slot per level, so movement in alternating
    /// dimensions within a tick never rebuilds another level's slot (the
    /// single-slot mob snapshot thrashes on exactly that interleaving).
    pub(crate) collider_slots: Vec<ColliderCandidates>,
    /// Reused candidate buffer for `player_entity_colliders` (mobs first,
    /// then boats, in candidate order).
    pub(crate) collider_candidates: Vec<i32>,
    /// Touched players snapshotted before mob damage can run callbacks.
    pub(crate) player_touches: Vec<i32>,
    /// Bumped by every write that moves, revives, kills or changes the level
    /// of a player (`players_changed`); a stale player half is rebuilt before
    /// the next query.
    pub(crate) player_epoch: u64,
    /// Last-seen positions of the wardens' non-player anger suspects (`warden::tick_anger_management`).
    pub(crate) warden_seen: warden::SuspectSeen,
    /// Each villager's cached `NEAREST_LIVING_ENTITIES` stand-in for the partner searches, refreshed on the sensor cadence
    /// (`villagers::partner_candidates`). Pruned of removed villagers as it grows.
    pub(crate) villager_partners: FxHashMap<i32, villagers::PartnerList>,
    /// `villager_partners.len()` at which the next prune runs.
    pub(crate) villager_partners_prune_at: usize,
    /// Scratch buffers reused by `pushing::push_entities` across ticks.
    pub push_nearby: Vec<i32>,
    pub push_candidates: Vec<i32>,
    pub push_pushable: Vec<i32>,
    /// Villager job sites claimed by `>= 2` live villagers in `snapshot_level`
    /// at `snapshot_tick`, giving `poi_competitor_scan` an O(1) skip for uncontested sites.
    pub(crate) contested_job_sites: rustc_hash::FxHashSet<(i32, i32, i32)>,
    pub(crate) job_site_seen: rustc_hash::FxHashSet<(i32, i32, i32)>,
    /// Stage 3 Pass 3B persistent per-worker scratch pool and batch outputs
    /// (zero per-batch heap allocations, 1,200-tick HWM shrink).
    pub(crate) parallel_scratch: crate::mobs::parallel::MobWorkerScratchPool,
    pub(crate) parallel_batches: Vec<(usize, usize)>,
    pub(crate) parallel_outputs: Vec<crate::mobs::parallel::BatchOutput>,
    pub(crate) parallel_snapshots: crate::mobs::parallel::LevelParallelSnapshots,
    /// Per-level execution metrics from the most recent Tier 2 entity pass.
    pub last_tier2_stats: crate::mobs::parallel::Tier2EntityStats,
}

impl MobAiScratch {
    /// A player's position, life or level changed: the query index's player
    /// half is stale until the next [`ensure_mob_snapshot`].
    pub fn players_changed(&mut self) {
        self.player_epoch = self.player_epoch.wrapping_add(1);
    }
}

impl Default for MobAiScratch {
    fn default() -> Self {
        Self {
            snapshot_level: u8::MAX,
            snapshot_tick: u64::MAX,
            snapshot: Vec::new(),
            vehicles: Vec::new(),
            pushable_vehicles: Vec::new(),
            llama_caravan: FxHashMap::default(),
            ally: ally::AllyTable::default(),
            state: Box::default(),
            actions: Vec::new(),
            act_level: u8::MAX,
            act_tick: u64::MAX,
            act_mobs: Vec::new(),
            hit_entities: Vec::new(),
            actp_level: u8::MAX,
            actp_tick: u64::MAX,
            act_players: Vec::new(),
            query: query_index::MobQueryIndex::default(),
            query_player_level: u8::MAX,
            query_player_tick: u64::MAX,
            collider_slots: Vec::new(),
            collider_candidates: Vec::new(),
            player_touches: Vec::new(),
            player_epoch: 0,
            warden_seen: warden::SuspectSeen::default(),
            villager_partners: FxHashMap::default(),
            villager_partners_prune_at: 64,
            push_nearby: Vec::new(),
            push_candidates: Vec::new(),
            push_pushable: Vec::new(),
            contested_job_sites: rustc_hash::FxHashSet::default(),
            job_site_seen: rustc_hash::FxHashSet::default(),
            parallel_scratch: crate::mobs::parallel::MobWorkerScratchPool::new(0),
            parallel_batches: Vec::new(),
            parallel_outputs: Vec::new(),
            parallel_snapshots: crate::mobs::parallel::LevelParallelSnapshots::default(),
            last_tier2_stats: crate::mobs::parallel::Tier2EntityStats::default(),
        }
    }
}

/// `Mob.getRandom()` — the mob's own `Entity.random` stream
/// (`Entity`), a borrow adapter over the per-entity
/// [`beichen_player::entity::store::NonPlayerEntity::random`] state so the mc-ai
/// goal/control/sensor draws run on the entity's stream exactly like
/// vanilla (`this.random`), never on the shared game stream.
pub struct MobRng<'a>(pub &'a mut mc_random::GameRng);

impl RandomSource for MobRng<'_> {
    fn next_int(&mut self, bound: i32) -> i32 {
        self.0.next_int(bound)
    }
    fn next_float(&mut self) -> f32 {
        self.0.next_f32()
    }
    fn next_double(&mut self) -> f64 {
        self.0.next_f64()
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// `mc_ai::MobWorld` over one live level: blocks from the level `World`,
/// entities from the per-level store snapshot + the live player map. Box and
/// radius queries go through the per-tick [`query_index::MobQueryIndex`].
pub(crate) struct LevelMobWorld<'a> {
    pub(crate) level_id: LevelId,
    pub(crate) world: &'a beichen_world::World,
    pub(crate) players: &'a FxHashMap<i32, Player>,
    pub(crate) mobs: &'a [EntityRef],
    /// The level's boats (`AbstractBoat`), see [`MobAiScratch::vehicles`].
    pub(crate) vehicles: &'a [EntityRef],
    pub(crate) llama_caravan: &'a FxHashMap<i32, mc_ai::world::LlamaCaravanView>,
    /// The per-tick ally table (`ally.rs`): `Entity.isAlliedTo` against the mob
    /// this view serves.
    pub(crate) ally: &'a ally::AllyTable,
    /// The querying mob: `EntityRef::is_allied` is pair-accurate — allied with
    /// this entity (`Entity.isAlliedTo`, `Entity`).
    pub(crate) mob_eid: i32,
    pub(crate) mob_type: u16,
    pub(crate) query: &'a query_index::MobQueryIndex,
    pub(crate) difficulty: AiDifficulty,
    /// `Scoreboard` of the level's players: the owner's `canHarmPlayer` reads the team friendly-fire rule.
    pub(crate) scoreboard: &'a beichen_state::scoreboard::Scoreboard,
    /// `GameRules.PVP` (`ServerPlayer.canHarmPlayer`, `ServerPlayer`).
    pub(crate) pvp: bool,
    pub(crate) game_time: i64,
    pub(crate) mob_griefing: bool,
    /// `GameRules.UNIVERSAL_ANGER` (`HurtByTargetGoal`, `PiglinAi`, `NeutralMob`).
    pub(crate) universal_anger: bool,
    pub(crate) rng: mc_ai::SimpleRng,
    /// `ServerLevel.getRaids()` for the villager `SetRaidStatus`/
    /// `ResetRaidStatus` behaviors.
    pub(crate) raids: Option<&'a crate::raids::RaidsState>,
    /// The HOME POIs of the mob's section (`RaiderMoveThroughVillageGoal`,
    /// villager `LocateHidingPlace`).
    pub(crate) home_pois: &'a [BlockPos],
    /// `PoiManager.sectionsToVillage` for the iron golem's village goals
    /// (`MoveBackToVillageGoal`,
    /// `GolemRandomStrollInVillageGoal`).
    pub(crate) village_sections: &'a std::collections::HashMap<(i32, i32, i32), i32>,
    /// Occupied POIs around the golem, keyed by the section centre the
    /// `GolemRandomStrollInVillageGoal` search asks about.
    pub(crate) occupied_pois: &'a std::collections::HashMap<(i32, i32, i32), Vec<BlockPos>>,
    /// `(villager, player)` reputation pairs the `DefendVillageTargetGoal`
    /// reads (`Villager.getPlayerReputation`, `Villager`).
    pub(crate) villager_reputation: &'a std::collections::HashMap<(i32, i32), i32>,
    /// The villagers that `wantsToSpawnGolem` right now
    /// (`GolemRandomStrollInVillageGoal`).
    pub(crate) golem_wanters: &'a std::collections::HashSet<i32>,
    /// `Mob.getBrain().getMemory(PATH)` of the level's mobs, `(previous, next)` node per
    /// entity id (`InteractWithDoor.isMobComingThroughDoor`, `InteractWithDoor`).
    /// Filled only for a mob that remembers doors to close (`door_walker_view`).
    pub(crate) door_walkers: &'a std::collections::HashMap<i32, (Option<BlockPos>, BlockPos)>,
    /// `Villager.getSchedule`'s current activity (`Schedule.getActivityAt`).
    pub(crate) scheduled_activity: Option<mc_ai::brain::Activity>,
    /// `Merchant.getTradingPlayer()` of this mob (`AbstractVillager.getTradingPlayer`).
    pub(crate) trading_player: Option<i32>,
    /// The villager's offers for `ShowTradesToPlayer` (`villagers::trade_view`).
    pub(crate) display_offers: Vec<mc_ai::world::DisplayOffer>,
    /// The level's dimension (`Level.dimension`), for the dimension layer of the environment
    /// attributes the bee reads (`BEES_STAY_IN_HIVE`).
    pub(crate) dimension: &'a mc_protocol::Identifier,
    /// `level.isRaining()`: rain sets `BEES_STAY_IN_HIVE` (`WeatherAttributes`).
    pub(crate) raining: bool,
    /// Per-level Paper/Purpur knobs.
    pub(crate) knobs: &'a beichen_paper::Knobs,
    /// Whether server TPS is below Purpur's lagging threshold (19.0 TPS).
    pub(crate) server_lagging: bool,
}

impl LevelMobWorld<'_> {
    /// A live (not dead) player of this level as an AI entity; `None` for any
    /// other player. The query index only supplies candidates; this is the
    /// live record the old full scan read.
    fn live_player(&self, eid: i32) -> Option<EntityRef> {
        self.players
            .get(&eid)
            .filter(|p| p.level == self.level_id && !p.dead)
            .map(player_entity_ref)
    }

    /// `this.isAlliedTo(candidate)` for the mob this view serves
    /// (`Entity.isAlliedTo`, `Entity`): the same team
    /// (`Entity.considersEntityAsAlly`), the `TamableAnimal` owner rule
    /// (`TamableAnimal`), and the `AbstractIllager`/`Evoker`/`Allay`
    /// overrides, all resolved by the per-tick ally table.
    fn allied_to_mob(&self, candidate: i32, candidate_type: u16) -> bool {
        self.ally.allied(self.mob_eid, self.mob_type, candidate, candidate_type)
    }

    /// Stamp the pair-accurate ally flag on a candidate snapshot
    /// (`TargetingConditions.test`, `TargetingConditions` reads it of the
    /// targeter/target pair).
    fn ally_patch(&self, e: &mut EntityRef) {
        e.is_allied = self.allied_to_mob(e.id, e.type_id);
    }
}

impl BlockGetter for LevelMobWorld<'_> {
    fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
        self.world.block_state(pos)
    }
}

impl MobWorld for LevelMobWorld<'_> {
    fn min_y(&self) -> i32 {
        self.world.range.min_y
    }
    fn max_y(&self) -> i32 {
        self.world.range.max_y()
    }
    fn game_time(&self) -> i64 {
        self.game_time
    }

    fn paper_sensor_rate(&self, mob_type: &str, sensor: &str) -> Option<i64> {
        let short = mob_type.strip_prefix("minecraft:").unwrap_or(mob_type);
        self.knobs
            .paper_world
            .tick_rates
            .sensor_rate(short, sensor)
            .map(i64::from)
    }

    fn update_pathfinding_on_block_update(&self) -> bool {
        self.knobs.paper_world.update_pathfinding_on_block_update
    }

    fn zombies_target_turtle_eggs(&self) -> bool {
        self.knobs.paper_world.zombies_target_turtle_eggs
    }

    fn dolphin_disable_treasure_searching(&self) -> bool {
        self.knobs.purpur.dolphin_disable_treasure_searching
    }

    fn zombie_aggressive_towards_villager(&self) -> bool {
        !self.server_lagging || self.knobs.purpur.zombie_aggressive_towards_villager_when_lagging
    }

    fn home_pois(&self) -> &[BlockPos] {
        self.home_pois
    }

    fn dimension_key(&self) -> u8 {
        self.level_id.0
    }

    fn door_walker_path(&self, id: i32) -> Option<(Option<BlockPos>, BlockPos)> {
        self.door_walkers.get(&id).copied()
    }

    fn scheduled_activity(&self) -> Option<mc_ai::brain::Activity> {
        self.scheduled_activity
    }

    fn trading_player(&self) -> Option<i32> {
        self.trading_player
    }

    fn display_offers(&self) -> &[mc_ai::world::DisplayOffer] {
        &self.display_offers
    }

    fn player_has_hero_of_the_village(&self, player: i32) -> bool {
        self.players
            .get(&player)
            .map(|p| {
                p.effects
                    .values()
                    .any(|i| i.effect_data().name == "minecraft:hero_of_the_village")
            })
            .unwrap_or(false)
    }

    fn hive_view(&self, pos: BlockPos) -> Option<mc_ai::world::HiveView> {
        self.world.beehive(pos).map(|h| mc_ai::world::HiveView {
            full: h.is_full(),
            near_fire: beichen_world::beehive::is_fire_nearby_with(|p| self.block_state(p), pos),
        })
    }

    fn is_raining(&self) -> bool {
        self.raining
    }

    fn bees_stay_in_hive(&self, pos: BlockPos) -> bool {
        let dimension = self.dimension.to_string();
        let biome = self.world.biome_at(pos).and_then(mc_world::biome_name).unwrap_or("minecraft:plains");
        beichen_world::environment::bees_stay_in_hive(
            &dimension,
            biome,
            self.world.level_dat.time_of_day.rem_euclid(24000),
            self.raining,
        )
    }

    /// `TamableAnimal.getOwner` in this level: the owner by UUID, with its sleep and place.
    fn owner_view(&self, owner: u128) -> Option<mc_ai::world::OwnerView> {
        self.players.values().find(|p| p.level == self.level_id && p.identity.uuid.as_u128() == owner).map(|p| {
            mc_ai::world::OwnerView {
                sleeping: p.sleeping_pos.is_some(),
                sleep_timer: p.sleep_timer,
                block: BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32),
                feet: p.pos,
                spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                flying: p.is_flying,
                last_hurt_by_mob: p.last_hurt_by_mob,
                last_hurt_mob: p.last_hurt_mob,
                // `owner.getLastDamageSource(100) != null && !is(NO_WOLF_RETALIATION)`
                // (`OwnerHurtByTargetGoal`): the stamp within 100 game ticks.
                damage_retaliable: p
                    .last_damage
                    .is_some_and(|(stamp, no_wolf)| !no_wolf && self.game_time - stamp <= 100),
                in_water: fluid_state(self.world, p.pos, 0.6).0,
                in_powder_snow: p.is_in_powder_snow,
                bb: (0.6, 1.8),
            }
        })
    }

    /// `TamableAnimal.getOwner` → the owner's entity id in this level (`TamableAnimal.isOwnedBy`).
    fn owner_eid(&self, owner: u128) -> Option<i32> {
        self.players.values().find(|p| p.level == self.level_id && p.identity.uuid.as_u128() == owner).map(|p| p.eid)
    }

    /// `Wolf.wantsToAttack`'s `playerOwner.canHarmPlayer(playerTarget)` (`Wolf`): `ServerPlayer.canHarmPlayer` is
    /// the pvp gamerule (`ServerPlayer`), then `Player.canHarmPlayer`'s team rule (`Player`).
    /// An owner or target that is not a player of this level can harm.
    fn owner_can_harm(&self, owner: u128, target: &EntityRef) -> bool {
        if !target.is_player {
            return true;
        }
        let Some(owner) = self.players.values().find(|p| p.level == self.level_id && p.identity.uuid.as_u128() == owner)
        else {
            return true;
        };
        let Some(target) = self.players.get(&target.id) else { return true };
        self.pvp && self.scoreboard.can_harm(&owner.identity.name, &target.identity.name)
    }

    /// `ChestBlockEntity.getOpenCount(level, pos) >= 1` (`Cat` `CatSitOnBlockGoal.isValidTarget`):
    /// a player of this level has the chest open.
    fn chest_open(&self, pos: BlockPos) -> bool {
        self.players.values().any(|p| {
            p.level == self.level_id
                && p.open_menu.as_ref().is_some_and(|m| match &m.kind {
                    beichen_menu::MenuKind::Chest { pos: a, pos2, .. } => *a == pos || *pos2 == Some(pos),
                    _ => false,
                })
        })
    }

    /// `EnvironmentAttributes.CAT_WAKING_UP_GIFT_CHANCE` at the level's time of day (`Cat`).
    fn cat_waking_up_gift_chance(&self, _pos: BlockPos) -> f32 {
        beichen_world::environment::cat_waking_up_gift_chance(self.world.level_dat.time_of_day.rem_euclid(24000))
    }

    /// `ServerLevel.getRaidAt` → `Raids.getNearbyRaid(pos, 9216)`
    /// (`Raids`): the nearest active raid within 96 blocks.
    fn nearby_raid(&self, pos: BlockPos) -> Option<mc_ai::world::RaidView> {
        let state = self.raids?;
        let mut best: Option<&crate::raids::Raid> = None;
        let mut best_d = crate::raids::VALID_RAID_RADIUS_SQR;
        for raid in state.raids.values() {
            if !raid.is_active() {
                continue;
            }
            let center = raid.center();
            let dx = (center.x - pos.x) as f64;
            let dy = (center.y - pos.y) as f64;
            let dz = (center.z - pos.z) as f64;
            let d = dx * dx + dy * dy + dz * dz;
            if d < best_d {
                best_d = d;
                best = Some(raid);
            }
        }
        best.map(|raid| mc_ai::world::RaidView {
            active: raid.is_active(),
            first_wave_spawned: raid.has_first_wave_spawned(),
            between_waves: raid.is_between_waves(),
            stopped: raid.is_stopped(),
            victory: raid.is_victory(),
            loss: raid.is_loss(),
        })
    }

    /// Players are read live (they are not in the entity store); store mobs
    /// come from the per-level snapshot taken at the start of the level tick
    /// (so a mob sees its siblings at their pre-tick positions — documented
    /// divergence, `Level.getEntities` is live in vanilla). The candidates are
    /// the cells the sphere's square overlaps (`LevelEntityGetter.get(AABB)`),
    /// so the cost follows the local population, not the level's.
    /// `PoiManager.sectionsToVillage` (`PoiManager`), from the
    /// map the server filled before the brain tick.
    fn sections_to_village(&self, section: mc_ai::world::SectionPos) -> i32 {
        self.village_sections
            .get(&(section.x, section.y, section.z))
            .copied()
            .unwrap_or(7)
    }

    /// `PoiManager.getInRange(p -> true, sectionCenter, 8, IS_OCCUPIED)`
    /// (`GolemRandomStrollInVillageGoal`).
    fn pois_in_range(&self, center: BlockPos, radius: i32) -> Vec<BlockPos> {
        // The goal always asks with a section centre, which is the map key.
        let key = (center.x, center.y, center.z);
        let _ = radius;
        self.occupied_pois.get(&key).cloned().unwrap_or_default()
    }

    /// `Villager.wantsToSpawnGolem` (`Villager`).
    fn villager_wants_golem(&self, villager: i32) -> bool {
        self.golem_wanters.contains(&villager)
    }

    /// `Villager.getPlayerReputation` (`Villager`).
    fn player_villager_reputation(&self, villager: i32, player: i32) -> i32 {
        self.villager_reputation
            .get(&(villager, player))
            .copied()
            .unwrap_or(0)
    }

    fn nearby_entities(&self, origin: Vec3, range: f64) -> Vec<EntityRef> {
        let r = range.abs();
        let r2 = range * range;
        let mut out = Vec::new();
        self.query.collect(
            (origin.x - r, origin.z - r),
            (origin.x + r, origin.z + r),
            self.mobs,
            |eid| self.live_player(eid),
            |e| e.distance_to_sqr(origin) <= r2,
            &mut out,
        );
        for e in out.iter_mut() {
            self.ally_patch(e);
        }
        out
    }

    /// `ServerEntityGetter.getNearestPlayer` scans the level's player list.
    /// When `range` is finite, query `MobQueryIndex` first so distant players
    /// and out-of-range coordinates are skipped before building `EntityRef`.
    fn for_each_player(&self, origin: Vec3, range: f64, visit: &mut dyn FnMut(&EntityRef)) {
        if range.is_finite() {
            let r2 = range * range;
            self.query.visit_players(
                (origin.x - range, origin.z - range),
                (origin.x + range, origin.z + range),
                |eid, px, pz| {
                    let dx = origin.x - px;
                    let dz = origin.z - pz;
                    if dx * dx + dz * dz > r2 {
                        return;
                    }
                    let Some(player) = self.players.get(&eid) else { return };
                    if player.level != self.level_id || player.dead {
                        return;
                    }
                    let dy = origin.y - player.pos.y;
                    if dx * dx + dy * dy + dz * dz <= r2 {
                        let mut r = player_entity_ref(player);
                        self.ally_patch(&mut r);
                        visit(&r);
                    }
                },
            );
            return;
        }
        for player in self.players.values() {
            if player.level == self.level_id && !player.dead {
                let mut r = player_entity_ref(player);
                self.ally_patch(&mut r);
                visit(&r);
            }
        }
    }

    /// `Level.getEntitiesOfClass(cls, AABB)` over the cells the box overlaps: an entity is in when its bounding box
    /// intersects `center ± (dx, dy, dz)` (`EntitySection.getEntities`, `EntitySection`). The cell walk is widened
    /// by the candidate margin, since the entity's box reaches past its position.
    fn entities_in_box(&self, center: Vec3, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
        let m = mc_ai::world::ENTITY_SEARCH_MARGIN;
        let mut out = Vec::new();
        self.query.collect(
            (center.x - dx - m, center.z - dz - m),
            (center.x + dx + m, center.z + dz + m),
            self.mobs,
            |eid| self.live_player(eid),
            |e| mc_ai::world::entity_box_meets(e, center, dx, dy, dz),
            &mut out,
        );
        // The ally flag is the targeter/target pair (`TargetingConditions`),
        // so it cannot ride the shared snapshot: stamp it per candidate here
        // (integer compares against the per-tick table, `ally.rs`).
        for e in out.iter_mut() {
            self.ally_patch(e);
        }
        out
    }

    /// `Level.getEntitiesOfClass(AbstractBoat.class, AABB)`: the level's boats, by the same bounding-box test as
    /// [`Self::entities_in_box`].
    fn vehicles_in_box(&self, center: Vec3, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
        self.vehicles
            .iter()
            .filter(|e| mc_ai::world::entity_box_meets(e, center, dx, dy, dz))
            .copied()
            .collect()
    }

    /// `Level.getEntity(id)`: a player of this level (dead or alive, as
    /// before), else the first snapshot entry with that id.
    fn entity_ref(&self, id: i32) -> Option<EntityRef> {
        if let Some(p) = self.players.get(&id) {
            if p.level == self.level_id {
                let mut r = player_entity_ref(p);
                self.ally_patch(&mut r);
                return Some(r);
            }
        }
        let mut r = self.query.mob_index(id).and_then(|i| self.mobs.get(i)).copied()?;
        self.ally_patch(&mut r);
        Some(r)
    }

    /// The player is in another level or no longer online.
    fn player_left_level(&self, id: i32) -> bool {
        !self.players.get(&id).is_some_and(|p| p.level == self.level_id)
    }

    /// A mob that is no longer in this level's snapshot (unloaded with its chunk, discarded, or moved to
    /// another level, which re-creates it under a new id).
    fn mob_removed(&self, id: i32) -> bool {
        self.query.mob_index(id).is_none()
    }

    /// `Llama.caravanHead` / `caravanTail` / `isLeashed` of a llama (`Llama`).
    fn llama_caravan(&self, id: i32) -> Option<mc_ai::world::LlamaCaravanView> {
        self.llama_caravan.get(&id).copied()
    }

    /// `ServerLevel.findNearestMapStructure(tag, from, radius, false)` through the level's
    /// generator (`Dolphin`), the `locate` path `eye_of_ender` uses.
    fn nearest_map_structure(&self, tag: &str, from: BlockPos, radius: i32) -> Option<BlockPos> {
        let generator = self.world.generator.as_ref()?;
        beichen_gameplay_world::maps::locate::find_nearest_map_structure(
            generator,
            &|_: mc_data::math::ChunkPos, _: &str| false,
            from,
            tag,
            radius,
            false,
        )
        .map(|located| located.pos)
    }

    /// `Entity.getControllingPassenger()` of a vehicle: the first player riding it.
    fn controlling_player_of(&self, vehicle: i32) -> Option<i32> {
        self.players
            .iter()
            .find(|(_, p)| p.level == self.level_id && p.vehicle == Some(vehicle))
            .map(|(id, _)| *id)
    }

    /// `Enderman.isBeingStaredBy(player)` (`Enderman`) for a player of this level, against the enderman at
    /// `feet` with gaze height `gaze_y`: the gaze disguise, then `LivingEntity.isLookingAtMe` over the level's blocks.
    fn is_being_stared_by(&self, player: i32, feet: Vec3, gaze_y: f64) -> bool {
        let Some(p) = self.players.get(&player).filter(|p| p.level == self.level_id) else { return false };
        enderman::stares(&beichen_player::entity::store::PhysicsWorld { world: self.world }, feet, gaze_y, p)
    }

    /// `Entity.hasMovedHorizontallyRecently` (`Entity`), `isPassenger` and
    /// `getDirection` (`Entity`) of a player of this level.
    fn player_follow_view(&self, id: i32) -> Option<mc_ai::world::PlayerFollowView> {
        let p = self.players.get(&id).filter(|p| p.level == self.level_id)?;
        let s = p.last_known_speed;
        Some(mc_ai::world::PlayerFollowView {
            pos: p.pos,
            is_passenger: p.vehicle.is_some(),
            moved_horizontally: (s.x * s.x + s.z * s.z).sqrt() > 9.999999747378752e-6,
            y_rot: p.y_rot,
        })
    }

    /// `Entity.isSwimming()` for a player of this level: the `SWIMMING` shared-flag bit.
    fn player_is_swimming(&self, id: i32) -> bool {
        self.players.get(&id).is_some_and(|p| {
            p.level == self.level_id
                && p.shared_flag_bits & beichen_player::shared_flags::SWIMMING != 0
        })
    }

    /// `LivingEntity.hasLineOfSight` (`LivingEntity`):
    /// `ClipContext.Block.COLLIDER` / `Fluid.NONE`, miss = visible.
    fn has_line_of_sight(&self, from: Vec3, to: Vec3) -> bool {
        mc_physics::clip_blocks(
            from,
            to,
            self,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
        .is_none()
    }

    /// `Level.clip(ClipContext(from, to, ClipContext.Block.OUTLINE, ClipContext.Fluid.NONE, enderman))` read as
    /// `result.getBlockPos().equals(target)` (`Enderman`). `None` is a miss: vanilla returns
    /// `BlockHitResult.miss(to, ..., BlockPos.containing(to))`, whose cell is the target. The target block is not an
    /// obstruction to its own pickup, and the outline shape (not the collider) decides what the ray hits.
    fn can_reach_block_outline(&self, from: Vec3, to: Vec3, target: BlockPos) -> bool {
        match mc_physics::clip_blocks(
            from,
            to,
            self,
            mc_physics::ShapeMode::Outline,
            mc_physics::FluidMode::None,
        ) {
            None => true,
            Some(hit) => hit.pos == target,
        }
    }

    /// `Level.canSeeSky(BlockPos)` — `pos.y >= getHeight(MOTION_BLOCKING)`.
    fn can_see_sky(&self, pos: BlockPos) -> bool {
        world_can_see_sky(self.world, pos)
    }

    /// `ChunkAccess.getHeight(MOTION_BLOCKING, x, z)` —
    /// `firstAvailable(x & 15, z & 15) - 1` (`ChunkAccess`).
    fn motion_blocking_height(&self, x: i32, z: i32) -> i32 {
        match self.world.chunk(mc_data::math::ChunkPos::new(x >> 4, z >> 4)) {
            Some(lc) => {
                lc.chunk.motion_blocking_first_available((x & 15) as usize, (z & 15) as usize) - 1
            }
            None => self.min_y(),
        }
    }

    /// `Monster.getWalkTargetValue` (`Monster`):
    /// `-level.getPathfindingCostFromLightLevels(pos)` where
    /// `getPathfindingCostFromLightLevels = getLightLevelDependentMagicValue
    /// (pos) - 0.5` (`Level:...`) — strolling monsters prefer the dark.
    fn walk_target_value(&self, pos: BlockPos) -> f32 {
        0.5 - light_level_dependent_magic_value(self.world, pos) as f32
    }

    fn difficulty(&self) -> AiDifficulty {
        self.difficulty
    }
    fn mob_griefing(&self) -> bool {
        self.mob_griefing
    }
    fn universal_anger(&self) -> bool {
        self.universal_anger
    }
    fn random(&mut self) -> &mut dyn RandomSource {
        &mut self.rng
    }
}

/// Config difficulty string → `mc_ai::Difficulty`.
pub(crate) fn difficulty_of(config: &beichen_net::config::Config) -> AiDifficulty {
    match config.difficulty.as_str() {
        "peaceful" => AiDifficulty::Peaceful,
        "normal" => AiDifficulty::Normal,
        "hard" => AiDifficulty::Hard,
        _ => AiDifficulty::Easy,
    }
}

/// Registry ids `player_entity_ref` needs for every player snapshot (one per mob
/// AI query): resolved once instead of two string registry searches per call.
pub(crate) static INVISIBILITY_EFFECT_ID: std::sync::LazyLock<u16> =
    std::sync::LazyLock::new(|| health::effect_id("minecraft:invisibility"));
pub(crate) static PLAYER_ENTITY_TYPE_ID: std::sync::LazyLock<u16> = std::sync::LazyLock::new(|| {
    mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:player").unwrap_or(0) as u16
});

/// `Player.canBeSeenAsEnemy` (`Player`): `!abilities.invulnerable && canBeSeenByAnyone()`. A creative
/// player is invulnerable and a spectator or dead player is never seen (`LivingEntity.canBeSeenByAnyone`,
/// `LivingEntity`), so the nearest-target search never picks any of them (`TargetingConditions.test`,
/// `TargetingConditions`). A `hidden_by_default` player (a vanished staff member) is no enemy either: the
/// port's convention for every mob targeting path.
pub fn player_can_be_seen_as_enemy(p: &Player) -> bool {
    p.gamemode != beichen_player::GAMEMODE_SPECTATOR
        && p.gamemode != beichen_player::GAMEMODE_CREATIVE
        && !p.dead
        && !p.hidden_by_default
}

/// `Player` → `EntityRef` snapshot (positions are feet-based, like
/// `Entity.position()`; the AI box uses the 0.6x1.8 player dimensions).
pub fn player_entity_ref(p: &Player) -> EntityRef {
    let invisible = p.effects.contains_key(&*INVISIBILITY_EFFECT_ID);
    let main = p
        .inventory
        .slots
        .get(36 + p.inventory.selected as usize)
        .and_then(|s| s.0.as_ref())
        .map(|s| s.item)
        .unwrap_or(mc_data::item::Item::AIR);
    let off = p
        .inventory
        .slots
        .get(45)
        .and_then(|s| s.0.as_ref())
        .map(|s| s.item)
        .unwrap_or(mc_data::item::Item::AIR);
    // Player menu slot 5: the helmet (armor slots 5-8, the `InventoryMenu` layout).
    let head = p
        .inventory
        .slots
        .get(5)
        .and_then(|s| s.0.as_ref())
        .map(|s| s.item)
        .unwrap_or(mc_data::item::Item::AIR);
    // Player menu slots 5-8: the four humanoid armor slots (`LivingEntity.getArmorCoverPercentage`).
    let armor_cover = armor_cover_percentage(
        [5usize, 6, 7, 8].map(|i| p.inventory.slots.get(i).and_then(|s| s.0.as_ref()).is_some()),
    );
    EntityRef {
        id: p.eid,
        pos: p.pos,
        eye_y: p.pos.y + beichen_player::pose_eye_height(p.pose),
        is_player: true,
        is_alive: !p.dead && p.health > 0.0,
        can_be_seen_by_anyone: p.gamemode != beichen_player::GAMEMODE_SPECTATOR && !p.dead,
        // `Player.canBeSeenAsEnemy` (`player_can_be_seen_as_enemy`).
        can_be_seen_as_enemy: player_can_be_seen_as_enemy(p),
        invisible,
        // `LivingEntity.getVisibilityPercent` (`LivingEntity`, 26.3): the discrete
        // (sneaking) and invisibility factors, the latter scaled by the armor cover
        // (`getArmorCoverPercentage`).
        // `isDiscrete` is the synced shift shared flag, not the raw input bit.
        visibility_percent: effects::visibility_percent(
            is_discrete_flag(p.shared_flag_bits),
            invisible,
            armor_cover,
        ),
        mob_visibility: head_mob_visibility(head),
        is_spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        is_allied: false,
        cat_resting: false,
        llama_strength: None,
        type_id: *PLAYER_ENTITY_TYPE_ID,
        tame: None,
        type_name: "minecraft:player",
        health: p.health,
        is_creative: p.gamemode == beichen_player::GAMEMODE_CREATIVE,
        // `Entity.isDiscrete()`: a sneaking (crouching) player (`Fox`).
        discrete: p.pose == beichen_player::pose::CROUCHING,
        has_last_hurt_mob: p.last_hurt_mob.is_some_and(|(_, ts)| ts < p.tick_count + 600),
        target_id: None,
        main_hand: main,
        off_hand: off,
        armor: armor_items(p),
        x_rot: p.x_rot,
        y_rot: p.y_rot,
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
    }
}

/// The player's armor items in `EquipmentSlotGroup.ARMOR` order
/// (head→feet; inventory slots 5-8).
pub(crate) fn armor_items(p: &Player) -> [mc_data::item::Item; 4] {
    let slot = |i: usize| {
        p.inventory
            .slots
            .get(i)
            .and_then(|s| s.0.as_ref())
            .map(|s| s.item)
            .unwrap_or(mc_data::item::Item::AIR)
    };
    [slot(5), slot(6), slot(7), slot(8)]
}

/// Half the loaded entity's vertical box: a mob's own live dims (baby/size
/// scaling), the registry default for everything else.
pub(crate) fn loaded_half_y(e: &beichen_player::entity::nbt::LoadedEntity) -> f64 {
    match &e.data {
        EntData::Mob(mob) => f64::from(mob.dims().1) / 2.0,
        _ => Kinematics::default_half_extents(e.data.kind().type_name()).y,
    }
}

/// `NonPlayerEntity` + `MobData` → `EntityRef` snapshot for the AI world.
/// `TamableAnimal.isTame()` and `getOwner()`'s uuid for a tamable mob (wolf, cat, parrot). `None`
/// for every other mob (`Wolf.wantsToAttack` reads it, `Wolf`).
pub fn tame_state_of(mob: &MobData) -> Option<(bool, Option<u128>)> {
    match &mob.variant {
        MobVariant::Wolf { tame, owner, .. }
        | MobVariant::Cat { tame, owner, .. }
        | MobVariant::Parrot { tame, owner, .. } => Some((*tame, owner.map(|u| u.as_u128()))),
        _ => None,
    }
}

pub(crate) fn store_mob_entity_ref(e: &NonPlayerEntity, mob: &MobData) -> EntityRef {
    static INVISIBILITY_ID: std::sync::LazyLock<u16> =
        std::sync::LazyLock::new(|| health::effect_id("minecraft:invisibility"));
    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    let invisible = !mob.living.effects.is_empty()
        && mob.living.effects.contains_key(&*INVISIBILITY_ID);
    EntityRef {
        id: e.eid,
        pos: feet,
        eye_y: feet.y + mob.eye_height() as f64,
        is_player: false,
        is_alive: !e.removed && !mob.living.dead && mob.living.health > 0.0,
        can_be_seen_by_anyone: !mob.living.dead && mob.living.health > 0.0,
        can_be_seen_as_enemy: !mob.living.dead && mob.living.health > 0.0,
        invisible,
        // `LivingEntity.getVisibilityPercent` (`LivingEntity`, 26.3): mobs are never
        // discrete, so only the invisibility factor (scaled by the armor cover) and the head's
        // `mob_visibility` apply.
        visibility_percent: effects::visibility_percent(false, invisible, mob_armor_cover(mob)),
        mob_visibility: head_mob_visibility(
            mob.living.equipment[beichen_player::entity::living::SLOT_HEAD].item,
        ),
        is_spectator: false,
        is_allied: false,
        cat_resting: matches!(
            mob.variant,
            MobVariant::Cat { lying: true, .. } | MobVariant::Cat { relaxed: true, .. }
        ),
        llama_strength: match mob.variant {
            MobVariant::Llama { strength, .. } => Some(strength),
            _ => None,
        },
        type_id: mob.type_id(),
        tame: tame_state_of(mob),
        type_name: mob.type_name(),
        health: mob.living.health,
        is_creative: false,
        discrete: false,
        has_last_hurt_mob: mob.living.last_hurt_mob.is_some_and(|(_, ts)| ts < e.tick_count + 600),
        target_id: mob.ai.state.target.as_ref().map(|t| t.id),
        main_hand: mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].item,
        off_hand: mob.living.equipment[beichen_player::entity::living::SLOT_OFFHAND].item,
        armor: [
            mob.living.equipment[beichen_player::entity::living::SLOT_HEAD].item,
            mob.living.equipment[beichen_player::entity::living::SLOT_CHEST].item,
            mob.living.equipment[beichen_player::entity::living::SLOT_LEGS].item,
            mob.living.equipment[beichen_player::entity::living::SLOT_FEET].item,
        ],
        x_rot: e.x_rot,
        y_rot: e.y_rot,
        age: mob.age,
        is_baby: mob_is_baby(mob),
        is_in_love: mob.in_love > 0,
        is_panicking: mob.ai.state.is_panicking,
        hoglin_can_be_hunted: match &mob.variant {
            MobVariant::Hoglin { cannot_be_hunted, .. } => !*cannot_be_hunted && mob.age >= 0,
            _ => false,
        },
        item: None,
        can_attack: true,
        bb_width: w,
        bb_height: h,
        // `Sheep.getColor() == DyeColor.BLUE` (id 11) — the evoker's wololo
        // selector (`Evoker`).
        sheep_blue: matches!(mob.variant, MobVariant::Sheep { color: 11, .. }),
        item_has_pickup_delay: false,
        item_in_water: false,
    }
}

/// `NonPlayerEntity` boat (`AbstractBoat`) → `EntityRef` for the boat list. A boat is not
/// living and cannot be attacked by goal targeting (`can_attack` false); its box is the
/// boat's wire box at its feet position.
pub(crate) fn boat_entity_ref(e: &NonPlayerEntity, type_id: u16) -> EntityRef {
    let feet = e.feet_pos();
    let half = Kinematics::default_half_extents(e.kind.type_name());
    EntityRef {
        id: e.eid,
        pos: feet,
        eye_y: feet.y,
        is_player: false,
        is_alive: true,
        can_be_seen_by_anyone: false,
        can_be_seen_as_enemy: false,
        invisible: false,
        visibility_percent: 0.0,
        mob_visibility: None,
        is_spectator: false,
        is_allied: false,
        cat_resting: false,
        llama_strength: None,
        type_id,
        tame: None,
        type_name: e.kind.type_name(),
        health: 1.0,
        is_creative: false,
        discrete: false,
        has_last_hurt_mob: false,
        target_id: None,
        main_hand: mc_data::item::Item::AIR,
        off_hand: mc_data::item::Item::AIR,
        armor: [mc_data::item::Item::AIR; 4],
        x_rot: 0.0,
        y_rot: e.y_rot,
        age: 0,
        is_baby: false,
        is_in_love: false,
        is_panicking: false,
        hoglin_can_be_hunted: false,
        item: None,
        can_attack: false,
        bb_width: half.x as f32 * 2.0,
        bb_height: half.y as f32 * 2.0,
        sheep_blue: false,
        item_has_pickup_delay: false,
        item_in_water: false,
    }
}

/// Every item's `minecraft:mob_visibility` component (26.3 `items.json`), read from the item's
/// default components. Vanilla `MobVisibility.CODEC` (`MobVisibility`): a holder set
/// of entity types (`targeting_entity_types`, one id or a list) and a float `visibility`. The
/// shipped data lists at most two mobs per item, the width of `MobVisibility.targeting`.
pub(crate) static MOB_VISIBILITY: std::sync::LazyLock<Vec<(mc_data::item::Item, mc_ai::world::MobVisibility)>> =
    std::sync::LazyLock::new(|| {
        (0..mc_data::item::Item::count())
            .filter_map(|id| {
                let item = mc_data::item::Item(id as u16);
                let components = item.components_snbt()?;
                // Only the few items that carry the component are parsed.
                if !components.contains("minecraft:mob_visibility") {
                    return None;
                }
                let patch = mc_nbt::snbt::parse_compound(components)
                    .expect("items.json components parse as SNBT");
                let Some(mc_nbt::Tag::Compound(mv)) = patch.get("minecraft:mob_visibility") else {
                    panic!("{}: minecraft:mob_visibility is not a compound", item.name());
                };
                let names: Vec<&str> = match mv.get("targeting_entity_types") {
                    Some(mc_nbt::Tag::String(name)) => vec![name.as_str()],
                    Some(mc_nbt::Tag::List(list)) => list
                        .iter()
                        .map(|tag| match tag {
                            mc_nbt::Tag::String(name) => name.as_str(),
                            _ => panic!("{}: targeting_entity_types lists a non-string", item.name()),
                        })
                        .collect(),
                    _ => panic!("{}: targeting_entity_types is neither an id nor a list", item.name()),
                };
                assert!(
                    names.len() <= 2,
                    "{}: MobVisibility holds two targets, the data lists {}",
                    item.name(),
                    names.len()
                );
                let mut targeting = [None; 2];
                for (slot, name) in targeting.iter_mut().zip(names) {
                    let ty = mc_data::entity::EntityType::from_name(name)
                        .unwrap_or_else(|| panic!("{}: unknown entity type {name}", item.name()));
                    *slot = Some(ty.0);
                }
                let Some(mc_nbt::Tag::Float(visibility)) = mv.get("visibility") else {
                    panic!("{}: mob_visibility.visibility is not a float", item.name());
                };
                Some((
                    item,
                    mc_ai::world::MobVisibility { targeting, visibility: f64::from(*visibility) },
                ))
            })
            .collect()
    });

/// `LivingEntity.getVisibilityPercent`'s head-slot `mob_visibility` lookup (`LivingEntity`).
/// The head slot's stack is checked whatever its item, so any item carrying the component applies.
pub fn head_mob_visibility(head: mc_data::item::Item) -> Option<mc_ai::world::MobVisibility> {
    if head == mc_data::item::Item::AIR {
        return None;
    }
    MOB_VISIBILITY.iter().find(|(item, _)| *item == head).map(|(_, mv)| *mv)
}

/// `LivingEntity.getArmorCoverPercentage` (`LivingEntity`): the share of the four
/// humanoid armor slots that hold an item.
pub fn armor_cover_percentage(worn: [bool; 4]) -> f32 {
    worn.iter().filter(|w| **w).count() as f32 / 4.0
}

/// `getArmorCoverPercentage` for a mob, over its feet, legs, chest and head equipment.
pub(crate) fn mob_armor_cover(mob: &MobData) -> f32 {
    use beichen_player::entity::living::{SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS};
    armor_cover_percentage(
        [SLOT_FEET, SLOT_LEGS, SLOT_CHEST, SLOT_HEAD].map(|i| !mob.living.equipment[i].is_empty()),
    )
}

/// `GiveGiftToHero.getLootTableToThrow` (`GiveGiftToHero`):
/// babies use `BABY_VILLAGER_GIFT`, adults their profession's table, and
/// anything without a gift entry falls back to `UNEMPLOYED_GIFT`.
pub(crate) fn villager_gift_table(mob: &MobData) -> &'static str {
    let MobVariant::Villager { profession, .. } = &mob.variant else {
        return "";
    };
    if mob.age < 0 {
        return "minecraft:gameplay/hero_of_the_village/baby_gift";
    }
    match profession.as_str() {
        "minecraft:armorer" => "minecraft:gameplay/hero_of_the_village/armorer_gift",
        "minecraft:butcher" => "minecraft:gameplay/hero_of_the_village/butcher_gift",
        "minecraft:cartographer" => {
            "minecraft:gameplay/hero_of_the_village/cartographer_gift"
        }
        "minecraft:cleric" => "minecraft:gameplay/hero_of_the_village/cleric_gift",
        "minecraft:farmer" => "minecraft:gameplay/hero_of_the_village/farmer_gift",
        "minecraft:fisherman" => "minecraft:gameplay/hero_of_the_village/fisherman_gift",
        "minecraft:fletcher" => "minecraft:gameplay/hero_of_the_village/fletcher_gift",
        "minecraft:leatherworker" => {
            "minecraft:gameplay/hero_of_the_village/leatherworker_gift"
        }
        "minecraft:librarian" => "minecraft:gameplay/hero_of_the_village/librarian_gift",
        "minecraft:mason" => "minecraft:gameplay/hero_of_the_village/mason_gift",
        "minecraft:shepherd" => "minecraft:gameplay/hero_of_the_village/shepherd_gift",
        "minecraft:toolsmith" => "minecraft:gameplay/hero_of_the_village/toolsmith_gift",
        "minecraft:weaponsmith" => "minecraft:gameplay/hero_of_the_village/weaponsmith_gift",
        _ => "minecraft:gameplay/hero_of_the_village/unemployed_gift",
    }
}

/// `AgeableMob.isBaby()` / the type's own synched baby flag
/// (`Piglin.isBaby`, `Zoglin.isBaby`).
pub fn mob_is_baby(mob: &MobData) -> bool {
    match &mob.variant {
        MobVariant::Zoglin { baby } => *baby,
        v => v.is_baby() || mob.age < 0,
    }
}

/// `Zombie.SPEED_MODIFIER_BABY` / `Piglin.SPEED_MODIFIER_BABY` (`Zombie`,
/// `Piglin`): the transient `minecraft:baby` modifier, `ADD_MULTIPLIED_BASE`
/// by `amount` (+0.5 for the zombie family, +0.2 for piglins). `setBaby` removes the
/// old copy before it adds (`Zombie`), so the add is idempotent.
pub fn add_baby_speed_modifier(mob: &mut MobData, amount: f64) {
    use mc_rules::attributes::{AttributeModifier, ModifierOp, MOVEMENT_SPEED};
    let speed = mob.living.attributes.ensure(&MOVEMENT_SPEED);
    speed.remove_modifier("minecraft:baby");
    speed.add_transient_modifier(AttributeModifier {
        id: "minecraft:baby".into(),
        amount,
        operation: ModifierOp::AddMultipliedBase,
    });
}

/// Cell edge (blocks) of the activation index: with the largest activation
/// range (48) plus the 0.6 inflation, a query spans at most a 3x3 cell block.
pub(crate) const ACT_CELL: f64 = 64.0;

/// Half the player's bounding-box width (`EntityType`: the 0.6
/// default dimension `Player` uses). The activation boxes are the player box
/// inflated by the category range.
pub(crate) const ACT_PLAYER_HALF_WIDTH: f64 = 0.3;

/// A live player in the activation index: its cell when the tick's index was
/// built, and its eid for the live re-check.
#[derive(Clone, Copy)]
pub(crate) struct ActPlayer {
    pub(crate) cell: (i32, i32),
    pub(crate) eid: i32,
}

/// A store mob in the activation index: its cell when the tick's index was
/// built, and its eid for the live re-check (activation only fires while the
/// entity is still a mob of that level).
#[derive(Clone, Copy)]
pub(crate) struct ActMob {
    pub(crate) cell: (i32, i32),
    pub(crate) eid: i32,
}

pub(crate) fn act_cell(v: f64) -> i32 {
    (v / ACT_CELL).floor() as i32
}

/// Build the activation index for `level` once per tick: non-dead players,
/// bucketed by cell and sorted by cell. Reuses `MobAiScratch`'s buffer. The
/// snapshot is taken at the start of the entity phase (`activate_entities`),
/// matching Paper's once-per-tick player boxes.
pub(crate) fn ensure_activation_players(server: &mut beichen_state::ServerState, level: LevelId) {
    let tick = server.core().tick_count;
    let (_, worlds, players_dom, _) = server.state_split_mut();
    let players = &players_dom.players;
    let mob_ai = worlds.mob_ai.get_mut::<MobAiScratch>().expect("MobAiScratch");
    // Own guard: `ensure_activation_mobs` stamps `act_level`/`act_tick` for
    // the same tick, so sharing them would leave this index empty.
    if mob_ai.actp_level == level.0 && mob_ai.actp_tick == tick {
        return;
    }
    mob_ai.actp_level = level.0;
    mob_ai.actp_tick = tick;
    mob_ai.act_players.clear();
    for p in players.values() {
        if p.level == level && !p.dead {
            mob_ai.act_players.push(ActPlayer {
                cell: (act_cell(p.pos.x), act_cell(p.pos.z)),
                eid: p.eid,
            });
        }
    }
    mob_ai.act_players.sort_unstable_by_key(|a| a.cell);
}

/// The mob variants `Entity.canBeCollidedWith` answers true for
/// (`Shulker`, `HappyGhast`): the only mobs `player_entity_colliders`
/// collects. Liveness and the happy-ghast still test stay live checks in
/// that query; this predicate only decides candidacy.
pub(crate) fn is_collider_mob_variant(variant: &MobVariant) -> bool {
    matches!(variant, MobVariant::Shulker { .. } | MobVariant::HappyGhast { .. })
}

/// One level's player-collider candidates, stamped with the tick whose
/// store walk filled them (`u64::MAX` = never).
///
/// Boats (`AbstractBoat`, `EntityKind::Boat` like the snapshot's vehicle
/// list) and collider mobs (shulkers, happy ghasts) in store order, with
/// the mobs' walk-time x/z for the narrowing below. A slot is rebuilt at
/// most once per level per tick: by the cheap collider-only walk in
/// [`ensure_collider_candidates`], or for free by `ensure_mob_snapshot`'s
/// walk for the same level and tick. Movement packets in alternating
/// dimensions therefore keep every level's candidates — the old path went
/// through the single-slot snapshot, whose level stamp flipped on every
/// dimension switch and rebuilt the whole snapshot each time.
pub(crate) struct ColliderCandidates {
    tick: u64,
    /// `(eid, x, z)` of the level's shulkers and happy ghasts at walk time,
    /// in store (snapshot) order.
    mobs: Vec<(i32, f64, f64)>,
    /// The level's boat eids at walk time, in store order.
    boats: Vec<i32>,
}

impl Default for ColliderCandidates {
    // Implemented manually only to spell the never-built stamp; the derived
    // `tick: 0` would read as built for tick 0.
    fn default() -> Self {
        Self { tick: u64::MAX, mobs: Vec::new(), boats: Vec::new() }
    }
}

impl ColliderCandidates {
    fn is_current(&self, tick: u64) -> bool {
        self.tick == tick
    }

    /// Restart the walk: stamp `tick` and drop the previous level's entries.
    fn begin_walk(&mut self, tick: u64) {
        self.tick = tick;
        self.mobs.clear();
        self.boats.clear();
    }

    /// Record one store entity if it can ever be a player collider. Dead
    /// mobs and not-still happy ghasts are recorded too: the live filter in
    /// `player_entity_colliders` decides, exactly as it did over the
    /// snapshot's candidates.
    fn push_entity(&mut self, e: &NonPlayerEntity) {
        match &e.data {
            EntData::Boat(_) => {
                if matches!(e.kind, beichen_player::entity::store::EntityKind::Boat(_)) {
                    self.boats.push(e.eid);
                }
            }
            EntData::Mob(mob) if is_collider_mob_variant(&mob.variant) => {
                self.mobs.push((e.eid, e.pos.x, e.pos.z));
            }
            _ => {}
        }
    }

    /// Refill from one store walk over `entities`, skipping removed
    /// entities like the snapshot build does.
    fn refill<'a>(&mut self, tick: u64, entities: impl Iterator<Item = &'a NonPlayerEntity>) {
        self.begin_walk(tick);
        for e in entities {
            if !e.removed {
                self.push_entity(e);
            }
        }
    }

    /// Candidate eids for `area` in the old snapshot path's order: collider
    /// mobs whose walk-time position lies within the 4-block margin the
    /// query index's `collect_mob_eids` applied to snapshot positions (in
    /// snapshot order), then every boat (the old code appended the level's
    /// whole boat list unfiltered). The caller re-reads each candidate
    /// live, so a position one tick old costs a test, never a wrong answer.
    fn collect_eids(&self, area: &Aabb, out: &mut Vec<i32>) {
        const MARGIN: f64 = 4.0;
        let (min_x, max_x, min_z, max_z) =
            (area.min_x - MARGIN, area.max_x + MARGIN, area.min_z - MARGIN, area.max_z + MARGIN);
        for &(eid, x, z) in &self.mobs {
            if (min_x..=max_x).contains(&x) && (min_z..=max_z).contains(&z) {
                out.push(eid);
            }
        }
        out.extend(self.boats.iter().copied());
    }
}

/// The collider slot for `level` when it was built at `tick` (`None` = the
/// caller must walk the level's store).
pub(crate) fn collider_slot_current<'a>(
    slots: &'a [ColliderCandidates],
    level: LevelId,
    tick: u64,
) -> Option<&'a ColliderCandidates> {
    slots.get(level.0 as usize).filter(|slot| slot.is_current(tick))
}

/// Build `level`'s collider slot for this tick when it is stale, with a
/// collider-only store walk: no snapshot `EntityRef`s, no query-index
/// rebuild, no ally pass — the per-movement cost the snapshot path paid on
/// every dimension switch drops to one cheap scan per level per tick.
pub(crate) fn ensure_collider_candidates(
    server: &mut beichen_state::ServerState,
    level: LevelId,
) {
    let tick = server.core().tick_count;
    if collider_slot_current(&server.mob_ai().collider_slots, level, tick).is_some() {
        return;
    }
    let idx = level.0 as usize;
    // Take the slot out first: `server.level` immutably borrows `server`,
    // which would conflict with the `&mut` take (the snapshot build's pattern).
    let mut slot = {
        let slots = &mut server.mob_ai_mut().collider_slots;
        if slots.len() <= idx {
            slots.resize_with(idx + 1, ColliderCandidates::default);
        }
        std::mem::take(&mut slots[idx])
    };
    slot.refill(tick, server.level(level).entities.iter());
    server.mob_ai_mut().collider_slots[idx] = slot;
}

/// Rebuild the per-level store-mob snapshot at most once per level per tick
/// (first mob of the level pays for it; the buffer keeps its capacity).
pub fn ensure_mob_snapshot(server: &mut beichen_state::ServerState, level_id: LevelId) {
    if server.mob_ai_mut().snapshot_level == level_id.0 && server.mob_ai_mut().snapshot_tick == server.core().tick_count
    {
        refresh_query_players(server, level_id);
        return;
    }
    server.mob_ai_mut().snapshot.clear();
    server.mob_ai_mut().snapshot_level = level_id.0;
    server.mob_ai_mut().snapshot_tick = server.core().tick_count;
    // Collect only entities with ally inputs while walking the mob snapshot.
    let mut ally = std::mem::take(&mut server.mob_ai_mut().ally);
    ally.begin(server, level_id);
    // Take the buffers out first: `server.level` immutably borrows `server`,
    // which would conflict with the `&mut` take.
    let mut out = std::mem::take(&mut server.mob_ai_mut().snapshot);
    let mut vehicles = std::mem::take(&mut server.mob_ai_mut().vehicles);
    vehicles.clear();
    let mut pushable_vehicles = std::mem::take(&mut server.mob_ai_mut().pushable_vehicles);
    pushable_vehicles.clear();
    let mut caravan = std::mem::take(&mut server.mob_ai_mut().llama_caravan);
    caravan.clear();
    let mut contested_job_sites = std::mem::take(&mut server.mob_ai_mut().contested_job_sites);
    contested_job_sites.clear();
    let mut job_site_seen = std::mem::take(&mut server.mob_ai_mut().job_site_seen);
    job_site_seen.clear();
    // Player-collider candidates ride this scan: the store walk below stamps
    // this level's collider slot for this tick, so a movement query after the
    // snapshot reads the same candidate set the snapshot path would have
    // (including anything spawned since an earlier collider-only walk).
    let collider_idx = level_id.0 as usize;
    {
        let slots = &mut server.mob_ai_mut().collider_slots;
        if slots.len() <= collider_idx {
            slots.resize_with(collider_idx + 1, ColliderCandidates::default);
        }
    }
    let mut collider_slot = std::mem::take(&mut server.mob_ai_mut().collider_slots[collider_idx]);
    collider_slot.begin_walk(server.mob_ai_mut().snapshot_tick);
    // Item entities' registry id, looked up once per rebuild (not per item).
    let item_type_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:item").unwrap_or(0) as u16;
    let pool = server.tier2().pool_arc();
    let entries = server.level(level_id).entities.entries();
    if let Some(pool) = pool.as_deref()
        && entries.len() >= 512
        && pool.num_threads() > 1
    {
        struct SnapshotSlice {
            refs: Vec<EntityRef>,
            collider_mobs: Vec<(i32, f64, f64)>,
            collider_boats: Vec<i32>,
            vehicles: Vec<EntityRef>,
            pushable_vehicles: Vec<(i32, f64, f64)>,
            caravan: Vec<(i32, mc_ai::world::LlamaCaravanView)>,
            job_sites: Vec<(i32, i32, i32)>,
            ally_slots: Vec<usize>,
        }
        let world = &server.level(level_id).world;
        let has_teams = ally.has_entity_teams();
        let num_slices = pool.num_threads().min(entries.len().div_ceil(256)).max(1);
        let slice_len = entries.len().div_ceil(num_slices);
        let slices: Vec<SnapshotSlice> = pool.map_indexed(num_slices, |si| {
            let start = si * slice_len;
            let end = (start + slice_len).min(entries.len());
            let slice = &entries[start..end];
            let mut refs = Vec::with_capacity(slice.len());
            let mut collider_mobs = Vec::new();
            let mut collider_boats = Vec::new();
            let mut slice_vehicles = Vec::new();
            let mut slice_pushable = Vec::new();
            let mut slice_caravan = Vec::new();
            let mut slice_job_sites = Vec::new();
            let mut ally_slots = Vec::new();
            let physics_world = beichen_world::state::CachedWorld4x4::new(world);
            for (local_i, e) in slice.iter().enumerate() {
                if e.removed {
                    continue;
                }
                if has_teams || crate::mobs::shared::ally::entity_may_have_ally(e) {
                    ally_slots.push(start + local_i);
                }
                match &e.data {
                    EntData::Mob(mob) => {
                        refs.push(store_mob_entity_ref(e, mob));
                        if is_collider_mob_variant(&mob.variant) {
                            collider_mobs.push((e.eid, e.pos.x, e.pos.z));
                        }
                        match &mob.variant {
                            MobVariant::Llama { .. } | MobVariant::TraderLlama { .. } => {
                                slice_caravan.push((
                                    e.eid,
                                    mc_ai::world::LlamaCaravanView {
                                        head: mob.ai.state.llama_caravan_head,
                                        has_tail: mob.ai.state.llama_caravan_tail.is_some(),
                                        leashed: mob.leash.as_ref().is_some_and(|l| l.holder.is_some()),
                                    },
                                ));
                            }
                            MobVariant::Villager {
                                job_site: Some(site),
                                ..
                            } if !mob.living.dead => {
                                slice_job_sites.push(*site);
                            }
                            _ => {}
                        }
                    }
                    EntData::Boat(_) => {
                        if let beichen_player::entity::store::EntityKind::Boat(type_id) = e.kind {
                            slice_vehicles.push(boat_entity_ref(e, type_id));
                            collider_boats.push(e.eid);
                        }
                        slice_pushable.push((e.eid, e.pos.x, e.pos.z));
                    }
                    EntData::Minecart(_) | EntData::MinecartTnt { .. } => {
                        slice_pushable.push((e.eid, e.pos.x, e.pos.z));
                    }
                    EntData::Item { stack, pickup_delay, .. } => {
                        let half = mc_physics::Kinematics::default_half_extents("minecraft:item");
                        let feet = Vec3::new(e.pos.x, e.pos.y - half.y as f64, e.pos.z);
                        refs.push(EntityRef {
                            id: e.eid,
                            pos: feet,
                            eye_y: feet.y + 0.25,
                            is_player: false,
                            is_alive: true,
                            can_be_seen_by_anyone: false,
                            can_be_seen_as_enemy: false,
                            invisible: false,
                            visibility_percent: 0.0,
                            mob_visibility: None,
                            is_spectator: false,
                            is_allied: false,
                            cat_resting: false,
                            llama_strength: None,
                            type_id: item_type_id,
                            tame: None,
                            type_name: "minecraft:item",
                            health: 1.0,
                            is_creative: false,
                            discrete: false,
                            has_last_hurt_mob: false,
                            target_id: None,
                            main_hand: stack.item,
                            off_hand: mc_data::item::Item::AIR,
                            armor: [mc_data::item::Item::AIR; 4],
                            x_rot: 0.0,
                            y_rot: 0.0,
                            age: 0,
                            is_baby: false,
                            is_in_love: false,
                            is_panicking: false,
                            hoglin_can_be_hunted: false,
                            item: Some(stack.item),
                            can_attack: false,
                            bb_width: 0.25,
                            bb_height: 0.25,
                            sheep_blue: false,
                            item_has_pickup_delay: *pickup_delay > 0,
                            item_in_water: mc_physics::fluid::is_in_water(
                                mc_data::math::Aabb::new(
                                    feet.x - ITEM_HALF_W,
                                    feet.y,
                                    feet.z - ITEM_HALF_W,
                                    feet.x + ITEM_HALF_W,
                                    feet.y + 0.25,
                                    feet.z + ITEM_HALF_W,
                                ),
                                &physics_world,
                            ),
                        });
                    }
                    _ => {}
                }
            }
            SnapshotSlice {
                refs,
                collider_mobs,
                collider_boats,
                vehicles: slice_vehicles,
                pushable_vehicles: slice_pushable,
                caravan: slice_caravan,
                job_sites: slice_job_sites,
                ally_slots,
            }
        });
        let total_refs: usize = slices.iter().map(|s| s.refs.len()).sum();
        out.reserve(total_refs);
        for slice in slices {
            for slot in slice.ally_slots {
                ally.record_entity(server, &entries[slot]);
            }
            out.extend(slice.refs);
            collider_slot.mobs.extend(slice.collider_mobs);
            collider_slot.boats.extend(slice.collider_boats);
            vehicles.extend(slice.vehicles);
            pushable_vehicles.extend(slice.pushable_vehicles);
            for (eid, view) in slice.caravan {
                caravan.insert(eid, view);
            }
            for site in slice.job_sites {
                if !job_site_seen.insert(site) {
                    contested_job_sites.insert(site);
                }
            }
        }
    } else {
        // `Entity.isInWater` for dolphin-item targeting: the item box against the level's water.
        let physics_world = beichen_world::state::CachedWorld4x4::new(&server.level(level_id).world);
        for e in entries {
            if e.removed {
                continue;
            }
            ally.record_entity(server, e);
            match &e.data {
                EntData::Mob(mob) => {
                    out.push(store_mob_entity_ref(e, mob));
                    if is_collider_mob_variant(&mob.variant) {
                        collider_slot.mobs.push((e.eid, e.pos.x, e.pos.z));
                    }
                    match &mob.variant {
                        MobVariant::Llama { .. } | MobVariant::TraderLlama { .. } => {
                            caravan.insert(
                                e.eid,
                                mc_ai::world::LlamaCaravanView {
                                    head: mob.ai.state.llama_caravan_head,
                                    has_tail: mob.ai.state.llama_caravan_tail.is_some(),
                                    leashed: mob.leash.as_ref().is_some_and(|l| l.holder.is_some()),
                                },
                            );
                        }
                        MobVariant::Villager {
                            job_site: Some(site),
                            ..
                        } if !mob.living.dead => {
                            if !job_site_seen.insert(*site) {
                                contested_job_sites.insert(*site);
                            }
                        }
                        _ => {}
                    }
                }
                // Boats (`AbstractBoat`) are not mobs: they ride their own list so the mob queries
                // stay mob-only, and `FollowPlayerRiddenEntityGoal` reads them via `vehicles_in_box`.
                EntData::Boat(_) => {
                    if let beichen_player::entity::store::EntityKind::Boat(type_id) = e.kind {
                        vehicles.push(boat_entity_ref(e, type_id));
                        collider_slot.boats.push(e.eid);
                    }
                    pushable_vehicles.push((e.eid, e.pos.x, e.pos.z));
                }
                EntData::Minecart(_) | EntData::MinecartTnt { .. } => {
                    pushable_vehicles.push((e.eid, e.pos.x, e.pos.z));
                }
                // Item entities ride the snapshot for the brain sensors
                // (`NearestItemSensor`); they are marked non-living/non-attackable
                // so goal targeting (`TargetingConditions`) never picks them.
                EntData::Item { stack, pickup_delay, .. } => {
                    let half = mc_physics::Kinematics::default_half_extents("minecraft:item");
                    let feet = Vec3::new(e.pos.x, e.pos.y - half.y as f64, e.pos.z);
                    out.push(EntityRef {
                        id: e.eid,
                        pos: feet,
                        eye_y: feet.y + 0.25,
                        is_player: false,
                        is_alive: true,
                        can_be_seen_by_anyone: false,
                        can_be_seen_as_enemy: false,
                        invisible: false,
                        visibility_percent: 0.0,
                        mob_visibility: None,
                        is_spectator: false,
                        is_allied: false,
                        cat_resting: false,
                        llama_strength: None,
                        type_id: item_type_id,
                        tame: None,
                        type_name: "minecraft:item",
                        health: 1.0,
                        is_creative: false,
                        discrete: false,
                        has_last_hurt_mob: false,
                        target_id: None,
                        main_hand: stack.item,
                        off_hand: mc_data::item::Item::AIR,
                        armor: [mc_data::item::Item::AIR; 4],
                        x_rot: 0.0,
                        y_rot: 0.0,
                        age: 0,
                        is_baby: false,
                        is_in_love: false,
                        is_panicking: false,
                        hoglin_can_be_hunted: false,
                        item: Some(stack.item),
                        can_attack: false,
                        bb_width: 0.25,
                        bb_height: 0.25,
                        sheep_blue: false,
                        item_has_pickup_delay: *pickup_delay > 0,
                        item_in_water: mc_physics::fluid::is_in_water(
                            mc_data::math::Aabb::new(
                                feet.x - ITEM_HALF_W,
                                feet.y,
                                feet.z - ITEM_HALF_W,
                                feet.x + ITEM_HALF_W,
                                feet.y + 0.25,
                                feet.z + ITEM_HALF_W,
                            ),
                            &physics_world,
                        ),
                    });
                }
                _ => {}
            }
        }
    }
    server.mob_ai_mut().ally = ally;
    server.mob_ai_mut().snapshot = out;
    server.mob_ai_mut().contested_job_sites = contested_job_sites;
    server.mob_ai_mut().job_site_seen = job_site_seen;
    server.mob_ai_mut().vehicles = vehicles;
    server.mob_ai_mut().pushable_vehicles = pushable_vehicles;
    server.mob_ai_mut().llama_caravan = caravan;
    server.mob_ai_mut().collider_slots[collider_idx] = collider_slot;
    // The query index mirrors this snapshot (mob half) and the level's live
    // players (player half), so every sensor box query reads one structure.
    let MobAiScratch { snapshot, query, pushable_vehicles, .. } = server.mob_ai_mut();
    if let Some(pool) = pool.as_deref() {
        query.rebuild_mobs_parallel(&snapshot[..], pool);
    } else {
        query.rebuild_mobs(&snapshot[..]);
    }
    query.rebuild_vehicles(&pushable_vehicles[..]);
    refresh_query_players(server, level_id);
}

/// The solid entity hulls a player moves against: `EntityGetter.getEntityCollisions(player, area)`
/// (`EntityGetter`) with the predicate `NO_SPECTATORS.and(player::canCollideWith)`. Each hull is the entity's
/// live box (`Entity.getBoundingBox`), appended to `out` when it meets `area`.
///
/// `Entity.canCollideWith(other)` is `other.canBeCollidedWith(player) && !isPassengerOfSameVehicle(other)`
/// (`Entity`). `canBeCollidedWith` answers true for boats (`AbstractBoat`), for alive
/// shulkers (`Shulker`) and for adult happy ghasts holding still (`HappyGhast`; the
/// `isVehicle() && other instanceof HappyGhast` arm is false for a player, leaving `isOnStillTimeout`).
/// Every other entity, and every player, answers false (`Entity`).
///
/// Candidates come from the level's own [`ColliderCandidates`] slot (see
/// [`ensure_collider_candidates`]): collider mobs within the query index's
/// 4-block narrowing margin, then every boat — the same set and order the
/// snapshot path produced, without building (or thrashing) the snapshot.
/// Players are skipped, since a player is never a collider here. Every
/// candidate is read live and box-tested, so a walk-time position one tick
/// old costs a test, never a wrong answer. The cost is the level's collider
/// candidates, not its entity population.
pub fn player_entity_colliders(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    player: i32,
    area: Aabb,
    out: &mut Vec<Aabb>,
) {
    use mc_physics::AabbExt;
    if area.size() < 1.0E-7 {
        return;
    }
    let area = area.inflated(1.0E-7, 1.0E-7, 1.0E-7);
    // Per-level slot, built at most once per level per tick (and refreshed
    // by `ensure_mob_snapshot`'s own walk): alternating dimensions within a
    // tick reuse every level's candidates instead of rebuilding the
    // single-slot snapshot on each switch.
    ensure_collider_candidates(server, level);
    let mut candidates = std::mem::take(&mut server.mob_ai_mut().collider_candidates);
    candidates.clear();
    if let Some(slot) = server.mob_ai().collider_slots.get(level.0 as usize) {
        slot.collect_eids(&area, &mut candidates);
    }
    let root = beichen_gameplay_world::vehicle::root_vehicle(server, player);
    for &eid in &candidates {
        if eid == player || server.players().players.contains_key(&eid) {
            continue;
        }
        let Some(e) = server.entity_of(eid) else { continue };
        if e.removed || e.level != level {
            continue;
        }
        let solid = match &e.data {
            EntData::Boat(_) => true,
            EntData::Mob(m) => {
                !m.living.dead
                    && match &m.variant {
                        MobVariant::Shulker { .. } => true,
                        MobVariant::HappyGhast { .. } => m.age >= 0 && happy_ghast::is_on_still_timeout(m),
                        _ => false,
                    }
            }
            _ => false,
        };
        if !solid || beichen_gameplay_world::vehicle::root_vehicle(server, eid) == root {
            continue;
        }
        let hull = match &e.data {
            EntData::Mob(m) => {
                let (w, h) = m.dims();
                let (w, h) = (f64::from(w), f64::from(h));
                let c = e.pos;
                Aabb::new(c.x - w / 2.0, c.y - h / 2.0, c.z - w / 2.0, c.x + w / 2.0, c.y + h / 2.0, c.z + w / 2.0)
            }
            _ => beichen_gameplay_world::vehicle::entity_aabb_of(e.kind, e.pos),
        };
        if hull.intersects(&area) {
            out.push(hull);
        }
    }
    server.mob_ai_mut().collider_candidates = candidates;
}

/// A tick or level switch also invalidates the player half; position writes within a tick bump the epoch.
pub(crate) fn refresh_query_players(server: &mut beichen_state::ServerState, level_id: LevelId) {
    let (core, worlds, players_dom, _) = server.state_split_mut();
    let players = &players_dom.players;
    let mob_ai = worlds.mob_ai.get_mut::<MobAiScratch>().expect("MobAiScratch");
    let tick_count = &core.tick_count;
    let epoch = mob_ai.player_epoch;
    if mob_ai.query_player_level == level_id.0
        && mob_ai.query_player_tick == *tick_count
        && mob_ai.query.players_current(players.len(), epoch)
    {
        return;
    }
    mob_ai.query_player_level = level_id.0;
    mob_ai.query_player_tick = *tick_count;
    mob_ai.query.rebuild_players(
        players.len(),
        epoch,
        players
            .values()
            .filter(|p| p.level == level_id)
            .map(|p| (p.eid, p.pos, !p.dead)),
    );
}

/// Players whose feet x/z are inside the bounds, in the old full scan's map order.
/// Like `Level.getEntities` (`EntityGetter`), the caller still applies its exact shape
/// and eligibility tests. Pass widened x/z bounds when testing a player's box instead of feet.
pub fn find_nearby_player<R>(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    lo: (f64, f64),
    hi: (f64, f64),
    mut visit: impl FnMut(&Player, &beichen_state::level::Level) -> Option<R>,
) -> Option<R> {
    find_nearby_player_position(server, level, lo, hi, |eid, _, _, server| {
        let p = server.players().players.get(&eid)?;
        if p.level != level {
            return None;
        }
        visit(p, server.level(level))
    })
}

/// Visit the stored x/z before resolving the live player. Proximity tests can reject a candidate
/// from these coordinates without doing a player-map lookup.
pub fn find_nearby_player_position<R>(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    lo: (f64, f64),
    hi: (f64, f64),
    mut visit: impl FnMut(i32, f64, f64, &beichen_state::ServerState) -> Option<R>,
) -> Option<R> {
    refresh_query_players(server, level);
    server.mob_ai().query.find_player(lo, hi, |eid, x, z| visit(eid, x, z, server))
}

/// The volatile `NonPlayerEntity` fields `sync_mob_body` reads, copied before
/// `e.data` is borrowed mutably.
pub(crate) struct LiveEntitySync {
    pub(crate) eid: i32,
    pub(crate) tick_count: i32,
    pub(crate) on_ground: bool,
    pub(crate) y_rot: f32,
    pub(crate) x_rot: f32,
    pub(crate) remaining_fire_ticks: i32,
    /// `Entity.getDeltaMovement()` — the goal/control pass reads the
    /// entity's live velocity (`GhastLookGoal` faces it,
    /// `GhastMoveControl` adds to it, `LeapAtTargetGoal` mixes it).
    pub(crate) vel: Vec3,
    /// `Entity.isNoGravity()` — `DATA_NO_GRAVITY`, entity DATA and therefore
    /// persistent (`Entity`).
    pub(crate) no_gravity: bool,
    /// `Entity.isPassenger()` — `TamableAnimal.unableToMoveToOwner` (`TamableAnimal`).
    pub(crate) is_passenger: bool,
}

/// Refresh the volatile `PathMob` fields from the live entity + world before
/// the goal tick. The persistent fields (home, malus table, follow range,
/// movement speed, baby flag, rotation speeds) are set at spawn.

/// `Mob.getMaxFallDistance` (`Mob`), with `Creeper.getMaxFallDistance` (`Creeper`)
/// overriding it: the drop `WalkNodeEvaluator` refuses below (`WalkNodeEvaluator`). Without a target
/// it is `getComfortableFallDistance(0)` = 3. With a target a mob allows `health - 0.33 * maxHealth` less the
/// `(3 - difficulty) * 4` term, clamped at 0, and a creeper allows `health - 1`; `getComfortableFallDistance(d)`
/// is `floor(d + 3)` (`LivingEntity`).
pub(crate) fn max_fall_distance(mob: &mut MobData, has_target: bool, difficulty: AiDifficulty) -> i32 {
    if !has_target {
        return 3;
    }
    let health = mob.living.health;
    if matches!(mob.variant, MobVariant::Creeper { .. }) {
        return ((health - 1.0) + 3.0).floor() as i32;
    }
    let mut sacrifice = (health - mob.living.max_health() * 0.33) as i32;
    sacrifice -= (3 - difficulty.id()) * 4;
    sacrifice.max(0) + 3
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_mob_body(
    state: &mut PathMob,
    world: &beichen_world::World,
    e: &LiveEntitySync,
    mob: &mut MobData,
    feet: Vec3,
    w: f32,
    h: f32,
    rain: bool,
    difficulty_effective: f32,
    difficulty: AiDifficulty,
    raid: crate::raids::RaidSnapshot,
) {
    // `Entity.xo`/`zo`: the previous tick's position feeds
    // `BodyRotationControl`'s moving check (`pos - xo`/`pos - zo`).
    state.xo = state.pos.x;
    state.zo = state.pos.z;
    state.pos = feet;
    // `Slime.getSize()` and the magma-cube kind the cube goals read (`PathMob.slime_size`,
    // `slime_is_magma`); other mobs keep the defaults.
    (state.slime_size, state.slime_is_magma) = match &mob.variant {
        MobVariant::Slime { size, .. } => (*size, false),
        MobVariant::MagmaCube { size, .. } => (*size, true),
        _ => (1, false),
    };
    state.bb_width = w;
    state.bb_height = h;
    state.on_ground = e.on_ground;
    state.y_rot = e.y_rot;
    state.x_rot = e.x_rot;
    // `y_head_rot` and `y_body_rot` are persistent body state: `LookControl`
    // turns the head and `BodyRotationControl` drives the body toward it.
    // Re-seeding the body yaw from `e.y_rot` each tick wiped that progress.
    state.eid = e.eid;
    state.tick_count = e.tick_count;
    state.type_id = mob.type_id();
    // `mob.getNavigation()` — the goals reach the navigation's overrides through
    // the mob in vanilla, and `FlyingPathNavigation.isStableDestination`
    // (`FlyingPathNavigation`) is one of them. The util helpers only
    // get a `&PathMob`, so the kind rides along.
    state.nav_kind = mob.ai.navigation.kind;
    state.is_baby = mob_is_baby(mob);
    state.age = mob.age;
    // `Pufferfish.inflateCounter`/`deflateTimer` (`Pufferfish`) read and written by `PufferfishPuffGoal`.
    if let MobVariant::Pufferfish { inflate_counter, deflate_timer, .. } = mob.variant {
        state.pufferfish_inflate_counter = inflate_counter;
        state.pufferfish_deflate_timer = deflate_timer;
    }
    // `SulfurCube.pickupTimer <= 0` (`SulfurCube`) — the search
    // goal's item-pickup gate.
    state.cube_pickup_ready = match &mob.variant {
        MobVariant::SulfurCube { pickup_timer, .. } => *pickup_timer <= 0,
        _ => true,
    };
    // `Animal.isInLove()` (`Animal`) — `BreedGoal.canUse`
    // (`BreedGoal`) and the partner filter both read it.
    state.is_in_love = mob.in_love > 0;
    state.no_action_time = mob.no_action_time;
    // `Squid.movementVector` (`Squid`) read by the squid goals.
    state.squid_movement_vector = match mob.variant {
        MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => motion.movement_vector,
        _ => mc_data::math::Vec3::ZERO,
    };
    state.is_on_fire = e.remaining_fire_ticks > 0;
    // `Entity.getDeltaMovement()` — the goals/controls read the live
    // velocity (vanilla `this.deltaMovement`); the port's write-back
    // (`e.vel = state.delta_movement`) only fires when a goal changed it.
    state.delta_movement = e.vel;
    state.main_hand = mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].item;
    state.off_hand = mob.living.equipment[beichen_player::entity::living::SLOT_OFFHAND].item;
    state.head_item = mob.living.equipment[beichen_player::entity::living::SLOT_HEAD].item;
    state.can_pick_up_loot = mob.can_pick_up_loot;
    // Spawn-resolved indices avoid name scans; each instance caches its value
    // until its base/modifiers or clamp settings change (vanilla getValue).
    state.movement_speed = mob.attr_idx.movement_speed(&mob.living.attributes);
    state.follow_range = mob.attr_idx.follow_range(&mob.living.attributes);
    // `Attributes.FLYING_SPEED` — the flying move controls scale their
    // impulses by it (`GhastMoveControl.tick`, `PhantomMoveControl`).
    state.flying_speed = mob.attr_idx.flying_speed(&mob.living.attributes);
    state.max_up_step = mob.attr_idx.step_height(&mob.living.attributes) as f32;
    // `Entity.setNoGravity` writes `DATA_NO_GRAVITY` (`Entity`),
    // entity DATA — it persists between ticks. The per-tick scratch copy must
    // therefore start from the stored value, not from `false`: a
    // `FlyingMoveControl` with `hoversInPlace = true` never clears it while
    // idle (`FlyingMoveControl`), so resetting it here made an idle
    // bee or allay drop out of the air.
    state.no_gravity = e.no_gravity;
    // NB: `is_using_item` / `use_item_ticks` / `use_item` are part of the
    // persistent body that `mob_ai_step` swaps into `state` — they must NOT be
    // re-seeded from `mob.ai.state` here: after that swap `mob.ai.state` holds
    // the PREVIOUS tick's scratch copy, so reading it would clobber live state
    // (a skeleton would restart its bow draw every tick and never fire).
    // `Entity.horizontalCollision` persists from the previous tick's `move`
    // into this tick's goal pass (`Spider.tick` reads it, `DoorInteractGoal`
    // gates on it, `PhantomMoveControl` reads it) — it is written by `travel`.
    state.horizontal_collision = mob.horizontal_collision;
    // `Ravager.hasLineOfSight` (`Ravager`): a stunned or
    // roaring Ravager sees nothing.
    state.line_of_sight_blocked = matches!(
        mob.variant,
        MobVariant::Ravager { stunned_tick, roar_tick, .. } if stunned_tick > 0 || roar_tick > 0
    );
    state.swinging = false;
    state.difficulty_effective = difficulty_effective;
    // `Mob.getMaxFallDistance` (`Mob`): the drop the path finder accepts is read from the
    // target this body carries (`WalkNodeEvaluator`).
    state.max_fall_distance = max_fall_distance(mob, state.target.is_some(), difficulty);
    // `Raider` raid view (`Raider.getCurrentRaid`/`hasActiveRaid`/`isVillage`,
    // `RaiderCelebration`, `ObtainRaidLeaderBannerGoal`,
    // `RaiderMoveThroughVillageGoal`). `celebrating` is the persisted variant
    // mirror of `DATA_IS_CELEBRATING`; the AI writes it back through
    // `AiAction::SetCelebrating`.
    state.has_raid = raid.has_raid;
    state.raid_active = raid.active;
    state.raid_over = raid.over;
    state.raid_loss = raid.loss;
    state.raid_center = raid.center;
    state.raid_in_village = raid.in_village;
    state.raid_has_live_leader = raid.has_live_leader;
    state.celebrating = crate::raids::raider(mob)
        .map(|r| r.celebrating)
        .unwrap_or(false);
    // `GiveGiftToHero.getLootTableToThrow` (`GiveGiftToHero`).
    state.villager_gift_table = villager_gift_table(mob);
    state.villager_bone_meal = villagers::bone_meal_stock(mob);
    // `HarvestFarmland`'s profession gate and `Villager.hasFarmSeeds`
    // (`Villager`); `SecondaryPoiSensor`'s block set
    // (`VillagerProfession.secondaryPoi`, `VillagerProfession`).
    state.villager_is_farmer = villagers::is_farmer(mob);
    state.villager_has_farm_seeds = villagers::has_farm_seeds(mob);
    state.villager_secondary_blocks = villagers::secondary_poi_blocks(mob);
    // One lower-box sample supplies water height, lava contact and climbable.
    // Do not retain it across travel or deferred block writes.
    let (in_water, fluid_height, in_lava, feet_state) =
        sample_mob_fluids_full(&PhysicsWorld { world }, feet, w, h);
    // `LivingEntity.onClimbable()` (`LivingEntity`): the
    // spider family overrides it with the synched climb flag
    // (`Spider`); everything else checks the `#climbable` block
    // tag at the entity's block position.
    state.on_climbable = match spider::on_climbable(mob) {
        Some(climbing) => climbing,
        None => feet_state.is_in_tag("minecraft:climbable"),
    };
    // `Entity.getLightLevelDependentMagicValue()` (`Entity`) samples at the EYE:
    // `BlockPos.containing(getX(), getEyeY(), getZ())`. Read by the spider's target gate
    // (`Spider`) and by `Enderman.customServerAiStep`.
    state.light_level_magic = light_level_dependent_magic_value(world, eye_block_pos(state.pos, state.eye_y()))
        as f32;
    // --- M5 illager / guardian / shulker / golem family mirrors -----------
    // The synched/authoritative copies live on the `MobVariant`; the goals read
    // these mirrors (`SpellcasterIllager.spellCastingTickCount`,
    // `PatrollingMonster`'s patrol fields, `Vindicator.isJohnny`, the vex's
    // charge/bound origin/owner, `Evoker.wololoTarget`).
    state.has_invisibility = mob
        .living
        .effects
        .contains_key(&health::effect_id("minecraft:invisibility"));
    // `WanderingTrader.getWanderTarget()` (`WanderingTrader`) —
    // the variant field is the authority (`WanderToPositionGoal`).
    state.wander_target = match &mob.variant {
        MobVariant::WanderingTrader { wander_target, .. } => *wander_target,
        _ => None,
    };
    match &mob.variant {
        MobVariant::Evoker { spell_casting_tick_count, current_spell, raider }
        | MobVariant::Illusioner { spell_casting_tick_count, current_spell, raider } => {
            state.spell_casting_tick_count = *spell_casting_tick_count;
            state.current_spell = *current_spell;
            state.patrolling = raider.patrolling;
            state.patrol_leader = raider.patrol_leader;
            state.patrol_target = raider.patrol_target;
        }
        MobVariant::Vindicator { johnny, raider } => {
            state.johnny = *johnny;
            state.patrolling = raider.patrolling;
            state.patrol_leader = raider.patrol_leader;
            state.patrol_target = raider.patrol_target;
        }
        MobVariant::Pillager { raider, .. } => {
            state.patrolling = raider.patrolling;
            state.patrol_leader = raider.patrol_leader;
            state.patrol_target = raider.patrol_target;
        }
        MobVariant::Vex { charging, bound_origin, owner, .. } => {
            state.vex_charging = *charging;
            state.vex_bound_origin = *bound_origin;
            state.owner_id = *owner;
        }
        _ => {}
    }

    state.in_water = in_water;
    // `Entity.isInLiquid()` (`Entity`, 26.3):
    // `isInWater() || isInLava()`. It used to mirror `in_water` only, which
    // made every `isInLiquid` gate blind to lava — the cube mobs' swim goals
    // among them (`AbstractCubeMob`), which 26.3 moved from
    // `isInWater() || isInLava()` onto this predicate.
    state.in_liquid = in_water || in_lava;
    state.in_lava = in_lava;
    state.fluid_height = fluid_height;
    state.fluid_jump_threshold = if (h as f64 * 0.85) < 0.4 { 0.0 } else { 0.4 };
    // `Entity.isInWaterOrRain`: water contact or rain at a sky-visible spot.
    state.in_water_or_rain = in_water
        || (rain
            && world_can_see_sky(
                world,
                BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32),
            ));
    // `Level.isBrightOutside` (`Level`): `skyDarken < 4`.
    state.is_bright_outside = sky_darken_world(world) < 4;
    // `Entity.isAlive()` — `!isRemoved() && !isDeadOrDying()`, the
    // `TradeWithPlayerGoal.canUse` gate (`TradeWithPlayerGoal`).
    // `hurt_marked` (`Entity.syncVelocity`, `Entity`) and
    // `last_damage_panics` are PERSISTENT body fields (the `mem::swap` keeps
    // them): `hurt_mob` writes both and the tick's own epilogue clears/expires
    // them, so they must not be re-seeded here.
    state.is_alive = !mob.living.is_dead_or_dying();
    // `LivingEntity.hurtTime` (`LivingEntity`; `wasHurtRecently()`,
    // ), read by the `TradeWithPlayerGoal` and
    // `LookAndFollowTradingPlayerSink` gates and the Phantom sweep
    // (`Phantom`). `hurtServer` sets it to 10 (`LivingEntity`)
    // and the tick decrements it (`LivingEntity`).
    state.hurt_time = mob.living.hurt_time;
    // `BreathAirGoal.canUse` reads the air counter (`BreathAirGoal`).
    state.air_supply = mob.living.air_supply;
}

/// Refresh a live mob's persistent AI body for a one-shot host request, through
/// the same [`sync_mob_body`] the per-tick path uses.
///
/// The plugin surface (`entity.move-to`) runs between ticks and must read the
/// live values a vanilla `mob.getNavigation().createPath(...)` would: follow
/// range, step height, dimensions, position, navigation kind and the world
/// handle. A hand-picked subset of those fields is a second convention that
/// drifts (it did: `follow_range` stayed 0 for a mob that had not ticked yet,
/// so `max_path_length` was 0 and every path request failed), so the host calls
/// this instead. The scratch body is swapped in and out the same way the goal
/// pass does, which also keeps the borrows disjoint.
///
/// False for an unknown id or a non-mob entity.
pub fn sync_ai_body_for_host(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some(level_id) = server.entity_of(eid).map(|e| e.level) else { return false };
    let rain = server.core().weather_rain;
    let difficulty = difficulty_of(&server.core().config);
    let raid_snap = crate::raids::snapshot(server, eid);
    let li = level_id.0 as usize;
    let beichen_state::domains::WorldSet { levels, mob_ai, .. } = server.worlds_mut();
    let mob_ai = mob_ai.get_mut::<MobAiScratch>().expect("MobAiScratch");
    let Some(level) = levels.get_mut(li) else { return false };
    let world: &beichen_world::World = &level.world;
    let Some(e) = level.entities.get_mut(eid) else { return false };
    let live = LiveEntitySync {
        eid: e.eid,
        tick_count: e.tick_count(),
        on_ground: e.on_ground,
        y_rot: e.y_rot,
        x_rot: e.x_rot,
        remaining_fire_ticks: e.remaining_fire_ticks,
        vel: e.vel,
        no_gravity: e.no_gravity,
        is_passenger: e.vehicle.is_some(),
    };
    let EntData::Mob(mob) = &mut e.data else { return false };
    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    let MobAiScratch { state, .. } = mob_ai;
    std::mem::swap(state, &mut mob.ai.state);
    sync_mob_body(state, world, &live, mob, feet, w, h, rain, 0.0, difficulty, raid_snap);
    std::mem::swap(state, &mut mob.ai.state);
    true
}

/// Water presence in the entity's lower blocks + the water surface height
/// above the feet (`Entity.getFluidHeight(FluidTags.WATER)`).
pub fn fluid_state(world: &beichen_world::World, feet: Vec3, width: f32) -> (bool, f32) {
    let (in_water, height, _) = sample_mob_fluids(&PhysicsWorld { world }, feet, width);
    (in_water, height)
}

/// Same lower two-block water query as `fluid_state`, but each cell is read
/// once and its state is reused for the surface calculation. The feet cell
/// is also returned for the lava/climbable predicates in the body snapshot.
pub(crate) fn sample_mob_fluids<G: BlockGetter>(world: &G, feet: Vec3, width: f32) -> (bool, f32, mc_data::block::BlockState) {
    let (in_water, height, _, feet_state) = sample_mob_fluids_full(world, feet, width, 1.0);
    (in_water, height, feet_state)
}

/// Same lower two-block query as [`sample_mob_fluids`], also returning whether
/// the mob's deflated bounding box overlaps lava (not just the single center
/// cell, which misses wide mobs such as hoglins at lava edges). Reads the exact
/// same cells as [`sample_mob_fluids`] with zero extra world lookups.
pub(crate) fn sample_mob_fluids_full<G: BlockGetter>(
    world: &G,
    feet: Vec3,
    width: f32,
    height: f32,
) -> (bool, f32, bool, mc_data::block::BlockState) {
    let hw = width as f64 * 0.5;
    let hw_in = (hw - 0.001).max(0.0);
    let min_x = feet.x - hw_in;
    let max_x = feet.x + hw_in;
    let min_z = feet.z - hw_in;
    let max_z = feet.z + hw_in;
    let min_y = feet.y + 0.001;
    let max_y = feet.y + height as f64 - 0.001;
    let x0 = (feet.x - hw).floor() as i32;
    let x1 = (feet.x + hw - 1.0e-7).floor() as i32;
    let z0 = (feet.z - hw).floor() as i32;
    let z1 = (feet.z + hw - 1.0e-7).floor() as i32;
    let y0 = feet.y.floor() as i32;
    let center = BlockPos::new(feet.x.floor() as i32, y0, feet.z.floor() as i32);
    let feet_state = world.block_state(center);
    let mut in_water = false;
    let mut in_lava = false;
    let mut water_height = 0.0f64;
    for x in x0..=x1 {
        let cell_in_x = (x as f64) < max_x && (x as f64 + 1.0) > min_x;
        for z in z0..=z1 {
            let cell_in_xz = cell_in_x && (z as f64) < max_z && (z as f64 + 1.0) > min_z;
            let pos = BlockPos::new(x, y0, z);
            let lower = if pos == center { feet_state } else { world.block_state(pos) };
            let upper = world.block_state(BlockPos::new(x, y0 + 1, z));
            for (dy, st) in [lower, upper].into_iter().enumerate() {
                let phys = st.physics();
                if cell_in_xz && !in_lava && mc_ai::world::is_lava_fluid(phys.fluid_type) {
                    let cy = y0 + dy as i32;
                    if (cy as f64) < max_y {
                        let depth = if dy == 0
                            && mc_ai::world::is_lava_fluid(upper.physics().fluid_type)
                        {
                            1.0
                        } else if phys.has_fluid {
                            f64::from((phys.fluid_amount as f32 / 9.0).clamp(0.0, 1.0))
                        } else {
                            0.0
                        };
                        if cy as f64 + depth >= min_y {
                            in_lava = true;
                        }
                    }
                }
                if !mc_ai::world::is_water_state(st) {
                    continue;
                }
                in_water = true;
                let depth = if !phys.has_fluid {
                    0.0
                } else {
                    let above = if dy == 0 {
                        upper
                    } else {
                        world.block_state(BlockPos::new(x, y0 + 2, z))
                    }.physics();
                    if above.has_fluid && mc_physics::same_fluid_family(above.fluid_type, phys.fluid_type) {
                        1.0
                    } else {
                        // `FlowingFluid.getOwnHeight` is `(float)amount / 9.0F`, the same float the
                        // physics `fluid_height_at` returns.
                        f64::from((phys.fluid_amount as f32 / 9.0).clamp(0.0, 1.0))
                    }
                };
                water_height = water_height.max(y0 as f64 + dy as f64 + depth);
            }
        }
    }
    (in_water, (water_height - feet.y).max(0.0) as f32, in_lava, feet_state)
}

/// `Entity.baseTick` → `updateFluidInteraction` sets `isInWater` (and the lava flag) every tick, NoAI or not
/// (`Entity`). A NoAI mob skips the AI snapshot, so this refreshes the fluid fields the snapshot would
/// have written (`sync_mob_body`'s fluid block). The activation water arm reads `in_water`
/// (`ActivationRange.checkEntityImmunities`, Paper entity activation range).
pub(crate) fn refresh_fluid_state(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let Some((feet, w, h)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => {
            let (w, h) = m.dims();
            Some((Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z), w, h))
        }
        _ => None,
    }) else {
        return;
    };
    let world = &server.level(level).world;
    let (in_water, fluid_height, in_lava, _feet_state) =
        sample_mob_fluids_full(&PhysicsWorld { world }, feet, w, h);
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.in_water = in_water;
            mob.ai.state.in_lava = in_lava;
            mob.ai.state.in_liquid = in_water || in_lava;
            mob.ai.state.fluid_height = fluid_height;
        }
    }
}


/// `Entity.getFluidHeight(FluidTags.LAVA)` (`isInShallowFluid`, `LivingEntity`): the highest lava surface
/// over the cells of the body's box in its two lower blocks, measured above the feet (the cells `fluid_state` reads for
/// water). A fluid-free box gives 0.
pub(crate) fn lava_fluid_height<G: mc_physics::BlockGetter>(getter: &G, feet: Vec3, width: f32) -> f32 {
    let hw = width as f64 * 0.5;
    let x0 = (feet.x - hw).floor() as i32;
    let x1 = (feet.x + hw - 1.0e-7).floor() as i32;
    let z0 = (feet.z - hw).floor() as i32;
    let z1 = (feet.z + hw - 1.0e-7).floor() as i32;
    let y0 = feet.y.floor() as i32;
    let mut height = 0.0f64;
    for x in x0..=x1 {
        for y in y0..=y0 + 1 {
            for z in z0..=z1 {
                let pos = BlockPos::new(x, y, z);
                if !mc_ai::world::is_lava_fluid(getter.block_state(pos).physics().fluid_type) {
                    continue;
                }
                let surface = y as f64 + getter.fluid_height_at(pos);
                if surface > height {
                    height = surface;
                }
            }
        }
    }
    (height - feet.y).max(0.0) as f32
}

/// `Entity.isInWaterOrRain` read straight off the level (no AI state): water
/// in the mob's lower blocks, or rain at a sky-visible feet block. Used by
/// `isSensitiveToWater` paths that run in `aiStep` even for `NoAI` mobs.
pub fn in_water_or_rain(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    let world = &server.level(e.level).world;
    fluid_state(world, feet, w).0
        || (server.core().weather_rain
            && world_can_see_sky(
                world,
                BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32),
            ))
}

/// [`beichen_world::weather::is_raining_at`] against a bare `&World` (the
/// `LevelAccess` wrapper is only needed for the climate table, which the
/// function reads from a static).
pub(crate) fn is_raining_at_world(
    world: &beichen_world::World,
    raining: bool,
    pos: BlockPos,
    sea_level: i32,
) -> bool {
    if !raining || !world_can_see_sky(world, pos) {
        return false;
    }
    let Some(biome) = world.biome_at(pos) else { return false };
    let Some(climate) = mc_worldgen::biome_source::biome_climates().get(biome as usize) else {
        return false;
    };
    climate.has_precipitation
        && !mc_worldgen::feature::climate::cold_enough_to_snow(biome, pos.x, pos.y, pos.z, sea_level)
}

/// Test seam for [`mob_in_rain`].
pub fn mob_in_rain_for_test(server: &beichen_state::ServerState, eid: i32) -> bool {
    mob_in_rain(server, eid)
}

/// `Entity.isInRain` (`Entity`) for a mob: `isRainingAt` at the
/// feet block or at the bounding box's top cell. Distinct from
/// [`in_water_or_rain`], which is the WATER-contact predicate some effects
/// read; this one is the pure rain test `Entity.move` uses to clear fire.
pub fn mob_in_rain(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let level = e.level;
    let (raining, sea) = {
        let l = server.level(level);
        (l.world.weather.raining, l.spec.sea_level)
    };
    if !raining {
        return false;
    }
    let h = match &e.data {
        EntData::Mob(mob) => {
            let (_w, h) = mob.dims();
            h as f64
        }
        _ => 0.0,
    };
    let feet_y = e.pos.y - h / 2.0;
    let feet = BlockPos::new(
        e.pos.x.floor() as i32,
        feet_y.floor() as i32,
        e.pos.z.floor() as i32,
    );
    let top = BlockPos::new(feet.x, (feet_y + h).floor() as i32, feet.z);
    // `Level.isRainingAt` reduces to rain && canSeeSky && biome precipitation;
    // for a mob already inside `raining` this is the sky gate + biome check.
    let world = &server.level(level).world;
    is_raining_at_world(world, raining, feet, sea)
        || is_raining_at_world(world, raining, top, sea)
}

/// `Level.canSeeSky(pos)` — the `MOTION_BLOCKING` heightmap column check.
pub fn world_can_see_sky(world: &beichen_world::World, pos: BlockPos) -> bool {
    match world.chunk(mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4)) {
        Some(lc) => {
            let hm = mc_world::heightmap::HeightmapKind::MotionBlocking as usize;
            lc.chunk.heightmaps[hm].first_available((pos.x & 15) as usize, (pos.z & 15) as usize)
                <= pos.y
        }
        None => false,
    }
}

/// `Level.skyDarken` (`Level`) — `(int)(15 -
/// environmentAttributes SKY_LIGHT_LEVEL)`. Mirrors the keyframe math in
/// `gameplay::spawning::sky_darken` (the shared day timeline).
pub(crate) fn sky_darken_world(world: &beichen_world::World) -> i32 {
    crate::spawning::sky_darken_of(world)
}

/// `LevelReader.getLightLevelDependentMagicValue(pos)` (`LevelReader`): `v = maxLocalRawBrightness / 15`,
/// `curved = v / (4 - 3v)`, then `Mth.lerp(ambientLight, curved, 1)` (`Mth`) = `curved + ambient * (1 - curved)`.
/// The Nether's `ambientLight` of 0.1 lifts the dark end too: a block with no light reads 0.1, not 0.
pub(crate) fn light_level_dependent_magic_value(world: &beichen_world::World, pos: BlockPos) -> f64 {
    let raw = crate::spawning::max_local_raw_brightness_of(world, pos);
    magic_value_of(raw, world.ambient_light) as f64
}

/// The float arithmetic of [`light_level_dependent_magic_value`]: vanilla's `v`, `curved` and `lerp` are all `float`.
pub(crate) fn magic_value_of(raw: i32, ambient_light: f32) -> f32 {
    let v = raw as f32 / 15.0;
    let curved = v / (4.0 - 3.0 * v);
    curved + ambient_light * (1.0 - curved)
}

#[cfg(test)]
mod discrete_flag_tests {
    use super::is_discrete_flag;

    #[test]
    fn discrete_reads_the_shift_shared_flag_only() {
        assert!(is_discrete_flag(beichen_player::shared_flags::SHIFT));
        assert!(is_discrete_flag(beichen_player::shared_flags::SHIFT | beichen_player::shared_flags::ON_FIRE));
        assert!(!is_discrete_flag(beichen_player::shared_flags::SPRINTING));
        assert!(!is_discrete_flag(0));
    }
}

/// `Entity.isDiscrete()` (`Entity`, `isShiftKeyDown`): the synced `SHIFT` shared flag,
/// which drops while flying/sleeping/riding even when the raw shift input is held.
fn is_discrete_flag(shared_flag_bits: u8) -> bool {
    (shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0
}

#[cfg(test)]
mod magic_value_tests {
    use super::magic_value_of;

    /// Overworld (`ambientLight` 0): the curve alone. Nether (`dimension_type/the_nether.json`, `ambient_light` 0.1): a
    /// dark block reads 0.1 and full light still reads 1. The helper before the ambient input returned 0 for raw 0.
    #[test]
    fn nether_light_magic_lifts_the_dark_end_to_the_ambient_light() {
        assert_eq!(magic_value_of(0, 0.0), 0.0);
        assert_eq!(magic_value_of(15, 0.0), 1.0);
        assert_eq!(magic_value_of(0, 0.1), 0.1);
        assert_eq!(magic_value_of(15, 0.1), 1.0);
        assert!((magic_value_of(12, 0.1) - 0.55).abs() < 1e-6);
    }
}

/// `BlockPos.containing(x, y, z)` for the eye point `(feet.x, eye_y, feet.z)` (`Entity`).
pub(crate) fn eye_block_pos(feet: Vec3, eye_y: f64) -> BlockPos {
    BlockPos::new(feet.x.floor() as i32, eye_y.floor() as i32, feet.z.floor() as i32)
}

#[cfg(test)]
mod eye_block_pos_tests {
    use super::*;

    /// `Entity.getLightLevelDependentMagicValue` samples `BlockPos.containing(getX(), getEyeY(), getZ())`: a
    /// zombie at y=64 with eye 1.74 above its feet reads block y=65, not its feet block y=64.
    #[test]
    fn light_magic_samples_the_eye_block_not_the_feet_block() {
        let feet = Vec3::new(10.5, 64.0, -3.25);
        assert_eq!(eye_block_pos(feet, 64.0 + 1.74), BlockPos::new(10, 65, -4));
        assert_eq!(eye_block_pos(feet, 64.0), BlockPos::new(10, 64, -4));
    }
}

#[cfg(test)]
mod collider_candidate_tests {
    use super::*;

    /// Only shulkers and happy ghasts can be mob colliders; a plain ghast
    /// (same family, different `canBeCollidedWith`) must not ride along.
    #[test]
    fn variant_predicate_only_shulker_and_happy_ghast() {
        assert!(is_collider_mob_variant(&MobVariant::Shulker {
            attach_face: 0,
            peek: 0,
            color: 0,
            peek_amount: 0.0,
        }));
        assert!(is_collider_mob_variant(&MobVariant::HappyGhast {
            leash_holder: false,
            stays_still: true,
            still_timeout: 0,
        }));
        assert!(!is_collider_mob_variant(&MobVariant::Ghast {
            charging: false,
            explosion_power: 1,
        }));
        assert!(!is_collider_mob_variant(&MobVariant::Cod { from_bucket: false }));
    }

    /// The old snapshot path's candidate selection, written independently:
    /// snapshot mobs inside the 4-block margin around the area (snapshot
    /// order — the query index emits ascending snapshot keys), then the
    /// whole boat list.
    fn reference_collect(mobs: &[(i32, f64, f64)], boats: &[i32], area: Aabb) -> Vec<i32> {
        const MARGIN: f64 = 4.0;
        let mut out: Vec<i32> = mobs
            .iter()
            .filter(|&&(_, x, z)| {
                x >= area.min_x - MARGIN
                    && x <= area.max_x + MARGIN
                    && z >= area.min_z - MARGIN
                    && z <= area.max_z + MARGIN
            })
            .map(|&(eid, _, _)| eid)
            .collect();
        out.extend(boats.iter().copied());
        out
    }

    #[test]
    fn collect_matches_snapshot_reference_on_random_slots() {
        // Deterministic xorshift stream: the slots are random but reproducible.
        struct Rng(u64);
        impl Rng {
            fn next_u64(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn span(&mut self, lo: f64, hi: f64) -> f64 {
                lo + (hi - lo) * ((self.next_u64() >> 11) as f64 / (1u64 << 53) as f64)
            }
            fn below(&mut self, n: usize) -> usize {
                (self.next_u64() % n as u64) as usize
            }
        }
        let mut rng = Rng(0xC011_1DE5);
        for _ in 0..80 {
            let mut slot = ColliderCandidates::default();
            slot.begin_walk(3);
            // Non-monotonic eids: any accidental sorting or eid-order emission fails.
            for i in 0..rng.below(60) {
                let x = rng.span(-300.0, 300.0);
                let z = rng.span(-300.0, 300.0);
                slot.mobs.push(((i as i32 * 37) % 101 - 50, x, z));
            }
            for i in 0..rng.below(12) {
                slot.boats.push(7 - i as i32);
            }
            for _ in 0..40 {
                let (cx, cz) = (rng.span(-300.0, 300.0), rng.span(-300.0, 300.0));
                let (hx, hz) = (rng.span(0.0, 120.0), rng.span(0.0, 120.0));
                let area = Aabb::new(cx - hx, 0.0, cz - hz, cx + hx, 4.0, cz + hz);
                let mut got = Vec::new();
                slot.collect_eids(&area, &mut got);
                assert_eq!(got, reference_collect(&slot.mobs, &slot.boats, area), "area {area:?}");
            }
        }
    }

    /// The margin edge is inclusive (the query index's `in_margin` test),
    /// a mob past it is dropped even though boats never are, and boats
    /// always follow the mobs regardless of eid order.
    #[test]
    fn margin_boundary_is_inclusive_and_boats_come_last() {
        let mut slot = ColliderCandidates::default();
        slot.begin_walk(1);
        slot.mobs.push((30, 14.0, 5.0));
        slot.mobs.push((31, 14.000_001, 5.0));
        slot.mobs.push((32, 5.0, -4.0));
        slot.boats.push(1);
        let mut got = Vec::new();
        slot.collect_eids(&Aabb::new(0.0, 0.0, 0.0, 10.0, 2.0, 10.0), &mut got);
        assert_eq!(got, [30, 32, 1]);
    }

    /// Alternating-dimension microprobe: while movement switches levels
    /// inside one tick, each level pays exactly one walk — the regression
    /// this cache exists to kill was one full snapshot rebuild per switch.
    #[test]
    fn alternating_levels_keep_their_own_stamped_slots() {
        // A fresh slot is never current, and an out-of-range level has no slot.
        assert!(!ColliderCandidates::default().is_current(0));
        assert!(collider_slot_current(&[], LevelId(0), 0).is_none());

        let mut slots: Vec<ColliderCandidates> = (0..3).map(|_| ColliderCandidates::default()).collect();
        slots[0].boats.push(9); // a stale entry the level's walk must drop
        let mut walks = 0;
        let sequence = [LevelId(0), LevelId(1), LevelId(0), LevelId(1), LevelId(2), LevelId(0), LevelId(1)];
        for level in sequence {
            if collider_slot_current(&slots, level, 7).is_none() {
                walks += 1;
                slots[level.0 as usize].begin_walk(7);
            }
        }
        assert_eq!(walks, 3, "one walk per level per tick, not one per dimension switch");
        assert!(slots[0].boats.is_empty(), "the walk dropped the stale entry");
        assert!(collider_slot_current(&slots, LevelId(1), 7).is_some());

        // The next tick rebuilds each level independently: refreshing level
        // 0 leaves level 2 stamped at the old tick.
        slots[0].begin_walk(8);
        assert!(collider_slot_current(&slots, LevelId(0), 8).is_some());
        assert!(collider_slot_current(&slots, LevelId(2), 7).is_some());
        assert!(collider_slot_current(&slots, LevelId(2), 8).is_none());
    }
}

