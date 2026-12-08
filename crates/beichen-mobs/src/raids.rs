//! Raids — `{Raids,Raid,Raider}` (26.2).
//!
//! Layout: [`RaidsState`] is the per-level `SavedData` (`Raids`,
//! `<world>/data/minecraft/raids.dat`), [`Raid`] is one raid
//! (`Raid`), and the free functions below are the server seams
//! (the omen trigger, the raider hooks, the AI snapshots).
//!
//! Vanilla anchors:
//! - `Raids.tick` — `raids.dat` dirty cadence, gamerule gate, stopped removal.
//! - `Raids.createOrExtendRaid` (`Raids`): the occupied village
//!   POIs within 64 blocks average into the raid center, the raid omen is
//!   absorbed, `next_id` allocates.
//! - `Raid.tick` (`Raid`): center-chunk activity, the village
//!   keep-alive (`moveRaidCenterToNearbyVillageSection`), the 48000-tick
//!   timeout, the between-wave cooldown (300 ticks, shrinking boss-bar
//!   progress), the 5-attempt wave spawning, victory/defeat celebration
//!   (600 ticks) and the hero-of-the-village grant.
//! - `Raid.spawnGroup`/`joinRaid`/`findRandomSpawnPos` (`Raid`):
//!   the `RaiderType` table per difficulty, the leader's ominous banner, the
//!   ravager riders, and the boss-bar health denominator.
//! - `Raider` bookkeeping (`Raider`): `wave`, `canJoinRaid`,
//!   `RaidId`, `ticksOutsideRaid`, the captain drop, and the can-join-raid
//!   auto-attach.
//! - The omen flow (`BadOmenMobEffect`,
//!   `RaidOmenMobEffect`): `bad_omen` in a village converts to
//!   `raid_omen` (600 ticks, storing the position); its last tick creates or
//!   extends the raid.
//!
//! # Characterised deviations
//!
//! - Vanilla keeps live `Raider` object references in `groupRaiderMap`; the
//!   port stores entity ids. Raids that were loaded from disk rebuild the
//!   membership with one scan of the level's entity store on the first tick
//!   (`RaidId` in each raider's NBT is the vanilla mechanism, but the port's
//!   raw-NBT load path has no level access at that point).
//! - `level.isVillage` reads `ServerLevel.sectionsToVillage` (`ServerLevel
//!    Java`) straight off `PoiManager`'s section distance tracker
//!   (`PoiManager.sectionsToVillage`): the O(1) vanilla path, fed by POI
//!   add/remove/section load — the distances are Chebyshev in section space
//!   because the tracker steps the full 26-neighborhood.
//! - `Raid.random` (`RandomSource.create()`) is seeded from the server base
//!   seed and the raid id, so a seeded server replays; vanilla seeds it from
//!   entropy.
//! - `isPositionEntityTicking` maps onto chunk residency (the port keeps only
//!   fully generated chunks); `hasChunksAt(x±10, z±10)` is the 3×3 chunk
//!   radius around the spawn column.
//! - The advancement triggers (`RAID_OMEN`/`RAID_WIN`) and the two raid
//!   counters (`Stats.RAID_TRIGGER`, `Stats.RAID_WIN`) are awarded at their
//!   vanilla call sites.

use std::collections::BTreeMap;

use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::{DataComponent, ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_protocol::Encode;
use mc_random::GameRng;
use uuid::Uuid;

use beichen_player::entity::living::{MobData, MobVariant, RaiderState};
use beichen_player::entity::store::EntData;
use beichen_state::boss_bar::BossBar;
use crate::mobs::illager;
use crate::spawning;
use beichen_gameplay_world::{advancements, passengers};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_world::poi::{self, Occupancy};

/// `<world>/data/minecraft/raids.dat` (`Raids.RAID_FILE_ID`, `SavedDataStorage
/// .getDataFile`).
const RAID_FILE: &str = "minecraft/raids.dat";

/// `Raid.MAX_RAID_OMEN_LEVEL`/`getMaxRaidOmenLevel` (`Raid`).
pub const MAX_RAID_OMEN_LEVEL: i32 = 5;
/// `Raid.RAID_TIMEOUT_TICKS` (`Raid`).
const RAID_TIMEOUT_TICKS: i64 = 48000;
/// `Raid.VALID_RAID_RADIUS_SQR` (`Raid`) — `ServerLevel.getRaidAt`'s
/// 96-block search radius (`ServerLevel`).
pub const VALID_RAID_RADIUS_SQR: f64 = 9216.0;
/// `Raid.RAID_REMOVAL_THRESHOLD_SQR` (`Raid`).
const RAID_REMOVAL_THRESHOLD_SQR: f64 = 12544.0;
/// `Raid.MAX_NO_ACTION_TIME` (`Raid`).
pub const MAX_NO_ACTION_TIME: i32 = 2400;
/// `Raid.MAX_CELEBRATION_TICKS` (`Raid`).
const MAX_CELEBRATION_TICKS: i32 = 600;
/// `Raid.POST_RAID_TICK_LIMIT` (`Raid`).
const POST_RAID_TICK_LIMIT: i32 = 40;
/// `Raid.DEFAULT_PRE_RAID_TICKS` (`Raid`).
const DEFAULT_PRE_RAID_TICKS: i32 = 300;
/// `Raid.OUTSIDE_RAID_BOUNDS_TIMEOUT` (`Raid`).
const OUTSIDE_RAID_BOUNDS_TIMEOUT: i32 = 30;
/// `Raid.HERO_OF_THE_VILLAGE_DURATION` (`Raid`).
pub const HERO_OF_THE_VILLAGE_DURATION: i32 = 48000;
/// `Raid.NUM_SPAWN_ATTEMPTS` (`Raid`).
const NUM_SPAWN_ATTEMPTS: i32 = 5;
/// `Raid.ALLOW_SPAWNING_WITHIN_VILLAGE_SECONDS_THRESHOLD` (`Raid`).
const ALLOW_SPAWNING_WITHIN_VILLAGE_SECONDS_THRESHOLD: i32 = 7;
/// `Raid.getMaxRaidOmenLevel` (`Raid`) / omen levels above this are
/// clamped by `absorbRaidOmen`.

/// `Raid.RaidStatus` (`Raid`).
pub use beichen_state::misc_state::RaidStatus;


/// `Raid.RaiderType` (`Raid`) — the entity and its
/// `spawnsPerWaveBeforeBonus` table (index 0 unused, waves 1..=7).
pub use beichen_state::misc_state::RaiderType;


/// One raid (`Raid`). All ids in the group maps are entity ids.
pub use beichen_state::misc_state::Raid;

#[allow(dead_code)]
pub trait RaidExt: Sized {
    fn new(id: i32, center: BlockPos, difficulty: &str, rng_base: u64) -> Self;
    fn from_nbt(id: i32, tag: &Compound, rng_base: u64) -> Option<Self>;
    fn to_nbt(&self) -> Compound;
    fn health_of_living_raiders(&self, server: &beichen_state::ServerState) -> f32;
    fn has_more_waves(&self) -> bool;
    fn is_final_wave(&self) -> bool;
    fn has_bonus_wave(&self) -> bool;
    fn has_spawned_bonus_wave(&self) -> bool;
    fn should_spawn_bonus_group(&self) -> bool;
    fn should_spawn_group(&self) -> bool;
    fn default_num_spawns(&self, ty: RaiderType, wave: i32, is_bonus_wave: bool) -> i32;
    fn potential_bonus_spawns(
        &mut self,
        ty: RaiderType,
        wave: i32,
        difficulty: &str,
        is_bonus_wave: bool,
    ) -> i32;
    fn update_bossbar(&mut self, server: &beichen_state::ServerState);
    fn sync_bar_progress_ratio(&mut self);
    fn absorb_raid_omen(&mut self, server: &mut beichen_state::ServerState, player_eid: i32) -> bool;
    fn set_leader(&mut self, server: &mut beichen_state::ServerState, wave: i32, eid: i32);
    fn remove_leader(&mut self, wave: i32);
    fn add_wave_mob(&mut self, server: &beichen_state::ServerState, wave: i32, eid: i32, update_health: bool) -> bool;
    fn remove_from_raid(
        &mut self,
        server: &mut beichen_state::ServerState,
        eid: i32,
        remove_from_total_health: bool,
    );
    fn update_players(&mut self, server: &beichen_state::ServerState, level: LevelId, others: &BTreeMap<i32, Raid>);
    fn update_raiders(&mut self, server: &mut beichen_state::ServerState, level: LevelId);
    fn play_sound(&mut self, server: &beichen_state::ServerState, level: LevelId, sound_origin: BlockPos);
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level: LevelId,
        others: &BTreeMap<i32, Raid>,
        raids_rule: bool,
    );
    fn move_raid_center_to_nearby_village_section(&mut self, server: &mut beichen_state::ServerState, level: LevelId);
    fn valid_spawn_pos(&mut self, server: &mut beichen_state::ServerState, level: LevelId) -> Option<BlockPos>;
    fn find_random_spawn_pos(
        &mut self,
        server: &mut beichen_state::ServerState,
        level: LevelId,
        max_tries: i32,
    ) -> Option<BlockPos>;
    fn spawn_group(&mut self, server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos);
    fn join_raid(
        &mut self,
        server: &mut beichen_state::ServerState,
        level: LevelId,
        group_number: i32,
        eid: i32,
        pos: Option<BlockPos>,
        exists: bool,
    );
    fn add_hero_of_the_village(&mut self, uuid: Uuid);
}

impl RaidExt for Raid {
    /// `new Raid(center, difficulty)` (`Raid`).
    fn new(id: i32, center: BlockPos, difficulty: &str, rng_base: u64) -> Self {
        let seed_index = 0x7261_6964_0000_0000u64 | id as u64;
        let mut random = GameRng::stream(rng_base, seed_index);
        let mut bar = BossBar::new(
            Text::translatable("event.minecraft.raid"),
            up::BossBarColor::Red,
            up::BossBarOverlay::Notched10,
            up::BossBarProperties::default(),
        );
        // `Mth.createInsecureUUID(this.random)` (`Raid`).
        bar.id = BossBar::insecure_uuid(random.next_u64() as i64, random.next_u64() as i64);
        bar.progress = 0.0;
        Self {
            id,
            started: false,
            active: true,
            ticks_active: 0,
            raid_omen_level: 0,
            groups_spawned: 0,
            raid_cooldown_ticks: DEFAULT_PRE_RAID_TICKS,
            post_raid_ticks: 0,
            total_health: 0.0,
            num_groups: num_groups(difficulty),
            status: RaidStatus::Ongoing,
            center,
            heroes_of_the_village: Vec::new(),
            group_leaders: BTreeMap::new(),
            group_raiders: BTreeMap::new(),
            celebration_ticks: 0,
            wave_spawn_pos: None,
            bar,
            random,
            dirty: false,
        }
    }

    /// `Raid.MAP_CODEC` decode (`Raid`).
    fn from_nbt(id: i32, tag: &Compound, rng_base: u64) -> Option<Self> {
        let started = bool_of(tag, "started")?;
        let active = bool_of(tag, "active")?;
        let ticks_active = num(tag, "ticks_active")? as i64;
        let raid_omen_level = num(tag, "raid_omen_level")? as i32;
        let groups_spawned = num(tag, "groups_spawned")? as i32;
        let raid_cooldown_ticks = num(tag, "cooldown_ticks")? as i32;
        let post_raid_ticks = num(tag, "post_raid_ticks")? as i32;
        let total_health = num(tag, "total_health")? as f32;
        let num_groups = num(tag, "group_count")? as i32;
        let status = match tag.get("status") {
            Some(Tag::String(s)) => RaidStatus::parse(s)?,
            _ => return None,
        };
        let center = read_block_pos(tag.get("center")?)?;
        let mut heroes = Vec::new();
        if let Some(Tag::List(list)) = tag.get("heroes_of_the_village") {
            for t in list.iter() {
                if let Some(uuid) = beichen_player::entity::nbt::read_uuid(Some(t)) {
                    heroes.push(uuid);
                }
            }
        }
        let seed_index = 0x7261_6964_0000_0000u64 | id as u64;
        let mut random = GameRng::stream(rng_base, seed_index);
        let mut bar = BossBar::new(
            Text::translatable("event.minecraft.raid"),
            up::BossBarColor::Red,
            up::BossBarOverlay::Notched10,
            up::BossBarProperties::default(),
        );
        bar.id = BossBar::insecure_uuid(random.next_u64() as i64, random.next_u64() as i64);
        bar.progress = 0.0;
        let mut raid = Self {
            id,
            started,
            active,
            ticks_active,
            raid_omen_level,
            groups_spawned,
            raid_cooldown_ticks,
            post_raid_ticks,
            total_health,
            num_groups,
            status,
            center,
            heroes_of_the_village: heroes,
            group_leaders: BTreeMap::new(),
            group_raiders: BTreeMap::new(),
            celebration_ticks: 0,
            wave_spawn_pos: None,
            bar,
            random,
            dirty: false,
        };
        if raid.is_started() && !raid.is_over() {
            raid.sync_bar_progress_ratio();
        }
        Some(raid)
    }

    /// `Raid.MAP_CODEC` encode.
    fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        tag.put_bool("started", self.started);
        tag.put_bool("active", self.active);
        tag.put_long("ticks_active", self.ticks_active);
        tag.put_int("raid_omen_level", self.raid_omen_level);
        tag.put_int("groups_spawned", self.groups_spawned);
        tag.put_int("cooldown_ticks", self.raid_cooldown_ticks);
        tag.put_int("post_raid_ticks", self.post_raid_ticks);
        tag.put_float("total_health", self.total_health);
        tag.put_int("group_count", self.num_groups);
        tag.put_str("status", self.status.name());
        tag.put_int_array("center", vec![self.center.x, self.center.y, self.center.z]);
        tag.put_list(
            "heroes_of_the_village",
            List::from_vec(
                self.heroes_of_the_village
                    .iter()
                    .map(|u| Tag::IntArray(uuid_int_array(*u)))
                    .collect(),
            ),
        );
        tag
    }

    /// `Raid.getHealthOfLivingRaiders` (`Raid`): the summed health of the raiders in
    /// `groupRaiderMap`. A dead raider adds nothing: its health is 0 once it is dead, as in vanilla.
    fn health_of_living_raiders(&self, server: &beichen_state::ServerState) -> f32 {
        let mut health = 0.0;
        for raiders in self.group_raiders.values() {
            for eid in raiders {
                if let Some(e) = server.entity_of(*eid)
                    && let EntData::Mob(mob) = &e.data
                    && !mob.living.is_dead_or_dying()
                {
                    health += mob.living.health;
                }
            }
        }
        health
    }

    fn has_more_waves(&self) -> bool {
        if self.has_bonus_wave() {
            !self.has_spawned_bonus_wave()
        } else {
            !self.is_final_wave()
        }
    }

    fn is_final_wave(&self) -> bool {
        self.groups_spawned == self.num_groups
    }

    fn has_bonus_wave(&self) -> bool {
        self.raid_omen_level > 1
    }

    fn has_spawned_bonus_wave(&self) -> bool {
        self.groups_spawned > self.num_groups
    }

    fn should_spawn_bonus_group(&self) -> bool {
        self.is_final_wave() && self.total_raiders_alive() == 0 && self.has_bonus_wave()
    }

    /// `Raid.shouldSpawnGroup` (`Raid`).
    fn should_spawn_group(&self) -> bool {
        self.raid_cooldown_ticks == 0
            && (self.groups_spawned < self.num_groups || self.should_spawn_bonus_group())
            && self.total_raiders_alive() == 0
    }

    /// `Raid.getDefaultNumSpawns` (`Raid`).
    fn default_num_spawns(&self, ty: RaiderType, wave: i32, is_bonus_wave: bool) -> i32 {
        let table = ty.spawns_per_wave();
        let idx = if is_bonus_wave { self.num_groups } else { wave };
        table[idx.clamp(0, 7) as usize]
    }

    /// `Raid.getPotentialBonusSpawns` (`Raid`).
    fn potential_bonus_spawns(
        &mut self,
        ty: RaiderType,
        wave: i32,
        difficulty: &str,
        is_bonus_wave: bool,
    ) -> i32 {
        let is_easy = difficulty == "easy";
        let is_normal = difficulty == "normal";
        let bonus = match ty {
            RaiderType::Vindicator | RaiderType::Pillager => {
                if is_easy {
                    self.random.next_int(2)
                } else if is_normal {
                    1
                } else {
                    2
                }
            }
            RaiderType::Evoker => return 0,
            RaiderType::Witch => {
                if is_easy || wave <= 2 || wave == 4 {
                    return 0;
                }
                1
            }
            RaiderType::Ravager => {
                if !is_easy && is_bonus_wave {
                    1
                } else {
                    0
                }
            }
        };
        if bonus > 0 {
            self.random.next_int(bonus + 1)
        } else {
            0
        }
    }

    /// `Raid.updateBossbar` (`Raid`).
    fn update_bossbar(&mut self, server: &beichen_state::ServerState) {
        if self.total_health <= 0.0 {
            return;
        }
        let progress = (self.health_of_living_raiders(server) / self.total_health).clamp(0.0, 1.0);
        self.bar.set_progress(server.players(), progress);
    }

    fn sync_bar_progress_ratio(&mut self) {
        if self.total_health > 0.0 {
            // A reloaded raid has no live health scan yet; the next tick's
            // `updateRaiders`/`updateBossbar` corrects it.
            self.bar.progress = self.bar.progress.clamp(0.0, 1.0);
        }
    }

    /// `Raid.absorbRaidOmen` (`Raid`).
    fn absorb_raid_omen(&mut self, server: &mut beichen_state::ServerState, player_eid: i32) -> bool {
        let amplifier = server
            .players().players
            .get(&player_eid)
            .and_then(|p| {
                p.effects
                    .values()
                    .find(|i| i.effect_data().name == "minecraft:raid_omen")
                    .map(|i| i.amplifier)
            });
        let Some(amplifier) = amplifier else { return false };
        self.raid_omen_level =
            (self.raid_omen_level + amplifier + 1).clamp(0, MAX_RAID_OMEN_LEVEL);
        if !self.has_first_wave_spawned() {
            // `player.awardStat(Stats.RAID_TRIGGER)` (`Raid`).
            beichen_gameplay_world::statistics::award_raid_trigger(server, player_eid);
            advancements::trigger(
                server,
                player_eid,
                &mc_advancements::Event::PlayerOnly {
                    kind: mc_advancements::TriggerKind::VoluntaryExile,
                },
            );
        }
        true
    }

    /// `Raid.setLeader` (`Raid`): the ominous banner on the
    /// head plus the 2.0 drop chance.
    fn set_leader(&mut self, server: &mut beichen_state::ServerState, wave: i32, eid: i32) {
        self.group_leaders.insert(wave, eid);
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            if let Some(banner) = ominous_banner_item() {
                mob.living.equipment[beichen_player::entity::living::SLOT_HEAD] = banner;
            }
            mob.living.drop_chances[beichen_player::entity::living::SLOT_HEAD] = 2.0;
            if let Some(r) = raider_mut(mob) {
                r.patrol_leader = true;
            }
        }
        self.dirty = true;
    }

    fn remove_leader(&mut self, wave: i32) {
        self.group_leaders.remove(&wave);
        self.dirty = true;
    }

    /// `Raid.addWaveMob` (`Raid`) — the port de-duplicates by
    /// entity id; vanilla keyed the set by UUID.
    fn add_wave_mob(&mut self, server: &beichen_state::ServerState, wave: i32, eid: i32, update_health: bool) -> bool {
        let entry = self.group_raiders.entry(wave).or_default();
        if entry.contains(&eid) {
            return true;
        }
        entry.push(eid);
        if update_health
            && let Some(e) = server.entity_of(eid)
            && let EntData::Mob(mob) = &e.data
        {
            self.total_health += mob.living.health;
        }
        self.update_bossbar(server);
        self.dirty = true;
        true
    }

    /// `Raid.removeFromRaid` (`Raid`).
    fn remove_from_raid(
        &mut self,
        server: &mut beichen_state::ServerState,
        eid: i32,
        remove_from_total_health: bool,
    ) {
        let mut wave = None;
        for (w, raiders) in self.group_raiders.iter_mut() {
            if let Some(i) = raiders.iter().position(|r| *r == eid) {
                raiders.remove(i);
                wave = Some(*w);
                break;
            }
        }
        let Some(_wave) = wave else { return };
        if remove_from_total_health
            && let Some(e) = server.entity_of(eid)
            && let EntData::Mob(mob) = &e.data
        {
            self.total_health -= mob.living.health;
        }
        // `raider.setCurrentRaid(null)`.
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
            && let Some(r) = raider_mut(mob)
        {
            r.raid_id = None;
        }
        self.update_bossbar(server);
        self.dirty = true;
    }

    /// `Raid.updatePlayers` (`Raid`).
    fn update_players(&mut self, server: &beichen_state::ServerState, level: LevelId, others: &BTreeMap<i32, Raid>) {
        let mut new_players: Vec<i32> = Vec::new();
        for (&eid, p) in server.players().players.iter() {
            if p.level != level || p.dead {
                continue;
            }
            let pos = block_pos_of(p.pos);
            if nearest_active_raid(others, Some(self), pos) == Some(self.id) {
                new_players.push(eid);
            }
        }
        let current = self.bar.players.clone();
        for eid in &new_players {
            if !current.contains(eid) {
                self.bar.add_player(server.players(), *eid);
            }
        }
        for eid in &current {
            if !new_players.contains(eid) {
                self.bar.remove_player(server.players(), *eid);
            }
        }
    }

    /// `Raid.updateRaiders` (`Raid`).
    fn update_raiders(&mut self, server: &mut beichen_state::ServerState, level: LevelId) {
        let mut remove: Vec<(i32, i32, bool)> = Vec::new();
        for (&wave, raiders) in self.group_raiders.iter() {
            for eid in raiders {
                let Some(e) = server.entity_of(*eid) else {
                    remove.push((*eid, wave, false));
                    continue;
                };
                let pos = block_pos_of(e.pos);
                if e.removed || e.level != level || dist_sqr(self.center, pos) >= RAID_REMOVAL_THRESHOLD_SQR
                {
                    remove.push((*eid, wave, false));
                    continue;
                }
                if e.tick_count > 600 {
                    let EntData::Mob(mob) = &e.data else {
                        remove.push((*eid, wave, false));
                        continue;
                    };
                    let (no_action_time, ticks_outside, leader) =
                        (mob.no_action_time, raider_ticks_outside(mob), raider(mob).map(|r| r.patrol_leader).unwrap_or(false));
                    let in_village = is_village(server, level, pos);
                    if !in_village && no_action_time > MAX_NO_ACTION_TIME {
                        let ticks = ticks_outside.saturating_add(1);
                        let too_long = ticks >= OUTSIDE_RAID_BOUNDS_TIMEOUT;
                        if let Some(e) = server.entity_of_mut(*eid)
                            && let EntData::Mob(mob) = &mut e.data
                            && let Some(r) = raider_mut(mob)
                        {
                            r.ticks_outside_raid = ticks;
                        }
                        if too_long {
                            remove.push((*eid, wave, leader));
                        }
                    }
                }
            }
        }
        for (eid, wave, leader) in remove {
            self.remove_from_raid(server, eid, true);
            if leader {
                self.remove_leader(wave);
            }
        }
    }

    /// `Raid.playSound` (`Raid`) — the raid horn, positioned 13
    /// blocks from the raid toward each listener's x/z.
    fn play_sound(&mut self, server: &beichen_state::ServerState, level: LevelId, sound_origin: BlockPos) {
        let seed = self.random.next_u64() as i64;
        let raid_loc = Vec3::new(
            sound_origin.x as f64 + 0.5,
            sound_origin.y as f64,
            sound_origin.z as f64 + 0.5,
        );
        for (&eid, p) in server.players().players.iter() {
            if p.level != level {
                continue;
            }
            let dx = raid_loc.x - p.pos.x;
            let dz = raid_loc.z - p.pos.z;
            let dist = (dx * dx + dz * dz).sqrt();
            let in_raid = self.bar.players.contains(&eid);
            if dist <= 64.0 || in_raid {
                let (x3, z3) = if dist > 1.0e-4 {
                    (
                        p.pos.x + 13.0 / dist * dx,
                        p.pos.z + 13.0 / dist * dz,
                    )
                } else {
                    (p.pos.x, p.pos.z)
                };
                let mut body = Vec::with_capacity(32);
                wp::Sound {
                    sound: SoundEvent::named("minecraft:event.raid.horn"),
                    // `Raid`: `new ClientboundSoundPacket(RAID_HORN,
                    // SoundSource.NEUTRAL, …)` — the horn is NEUTRAL, not MASTER.
                    source: 6,
                    x: (x3 * 8.0) as i32,
                    y: (p.pos.y * 8.0) as i32,
                    z: (z3 * 8.0) as i32,
                    volume: 64.0,
                    pitch: 1.0,
                    seed,
                }
                .encode(&mut body);
                p.conn.send_shared(wp::Sound::ID, bytes::Bytes::from(body));
            }
        }
    }

    /// `Raid.tick` (`Raid`).
    fn tick(
        &mut self,
        server: &mut beichen_state::ServerState,
        level: LevelId,
        others: &BTreeMap<i32, Raid>,
        raids_rule: bool,
    ) {
        if self.is_stopped() {
            return;
        }
        if !raids_rule {
            self.stop(server.players());
            return;
        }
        if self.status == RaidStatus::Ongoing {
            let old_active = self.active;
            self.active = chunk_loaded(server, level, self.center);
            if spawning::difficulty_is_peaceful(server) {
                self.stop(server.players());
                return;
            }
            if old_active != self.active {
                self.bar.set_visible(server.players(), self.active);
            }
            if !self.active {
                return;
            }
            if !is_village(server, level, self.center) {
                self.move_raid_center_to_nearby_village_section(server, level);
            }
            if !is_village(server, level, self.center) {
                if self.groups_spawned > 0 {
                    self.status = RaidStatus::Loss;
                } else {
                    self.stop(server.players());
                }
            }
            self.ticks_active += 1;
            if self.ticks_active >= RAID_TIMEOUT_TICKS {
                self.stop(server.players());
                return;
            }
            let raiders_alive = self.total_raiders_alive();
            if raiders_alive == 0 && self.has_more_waves() {
                if self.raid_cooldown_ticks <= 0 {
                    if self.raid_cooldown_ticks == 0 && self.groups_spawned > 0 {
                        self.raid_cooldown_ticks = DEFAULT_PRE_RAID_TICKS;
                        self.bar
                            .set_name(server.players(), Text::translatable("event.minecraft.raid"));
                        return;
                    }
                } else {
                    let has_cached = self.wave_spawn_pos.is_some();
                    let mut should_try = !has_cached && self.raid_cooldown_ticks % 5 == 0;
                    if let Some(pos) = self.wave_spawn_pos
                        && !chunk_loaded(server, level, pos)
                    {
                        should_try = true;
                    }
                    if should_try {
                        self.wave_spawn_pos = self.valid_spawn_pos(server, level);
                    }
                    if self.raid_cooldown_ticks == DEFAULT_PRE_RAID_TICKS
                        || self.raid_cooldown_ticks % 20 == 0
                    {
                        self.update_players(server, level, others);
                    }
                    self.raid_cooldown_ticks -= 1;
                    let progress = ((DEFAULT_PRE_RAID_TICKS - self.raid_cooldown_ticks) as f32
                        / DEFAULT_PRE_RAID_TICKS as f32)
                        .clamp(0.0, 1.0);
                    self.bar.set_progress(server.players(), progress);
                }
            }
            if self.ticks_active % 20 == 0 {
                self.update_players(server, level, others);
                self.update_raiders(server, level);
                if raiders_alive > 0 && raiders_alive <= 2 {
                    let mut name = Text::translatable("event.minecraft.raid");
                    name.extra.push(Text::literal(" - "));
                    name.extra.push(Text::translatable_with(
                        "event.minecraft.raid.raiders_remaining",
                        vec![Text::literal(raiders_alive.to_string())],
                    ));
                    self.bar.set_name(server.players(), name);
                } else {
                    self.bar
                        .set_name(server.players(), Text::translatable("event.minecraft.raid"));
                }
            }
            let mut sound_played = false;
            let mut attempt = 0;
            while self.should_spawn_group() {
                let spawn_pos = self
                    .wave_spawn_pos
                    .or_else(|| self.find_random_spawn_pos(server, level, 20));
                if let Some(pos) = spawn_pos {
                    self.started = true;
                    self.spawn_group(server, level, pos);
                    if !sound_played {
                        self.play_sound(server, level, pos);
                        sound_played = true;
                    }
                } else {
                    attempt += 1;
                }
                if attempt > NUM_SPAWN_ATTEMPTS {
                    self.stop(server.players());
                    break;
                }
            }
            if self.is_started() && !self.has_more_waves() && raiders_alive == 0 {
                if self.post_raid_ticks < POST_RAID_TICK_LIMIT {
                    self.post_raid_ticks += 1;
                } else {
                    self.status = RaidStatus::Victory;
                    self.heroes_of_the_village.clone().iter().for_each(|uuid| {
                        let Some(eid) = server
                            .players().players
                            .iter()
                            .find(|(_, p)| p.identity.uuid == *uuid)
                            .map(|(eid, _)| *eid)
                        else {
                            return;
                        };
                        let Some(eff) =
                            mc_rules::effects::MobEffect::from_name("minecraft:hero_of_the_village")
                        else {
                            return;
                        };
                        if server
                            .players().players
                            .get(&eid)
                            .map(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
                            .unwrap_or(true)
                        {
                            return;
                        }
                        beichen_combat::health::apply_effect(
                            server,
                            eid,
                            mc_rules::effects::MobEffectInstance::with_details(
                                eff,
                                HERO_OF_THE_VILLAGE_DURATION,
                                self.raid_omen_level - 1,
                                false,
                                false,
                                true,
                            ),
                        );
                        // `playerHero.awardStat(Stats.RAID_WIN)`
                        // (`Raid`).
                        beichen_gameplay_world::statistics::award_raid_win(server, eid);
                        advancements::trigger(
                            server,
                            eid,
                            &mc_advancements::Event::PlayerOnly {
                                kind: mc_advancements::TriggerKind::HeroOfTheVillage,
                            },
                        );
                    });
                }
            }
            self.dirty = true;
        } else if self.is_over() {
            self.celebration_ticks += 1;
            if self.celebration_ticks >= MAX_CELEBRATION_TICKS {
                self.stop(server.players());
                return;
            }
            if self.celebration_ticks % 20 == 0 {
                self.update_players(server, level, others);
                self.bar.set_visible(server.players(), true);
                if self.is_victory() {
                    self.bar.set_progress(server.players(), 0.0);
                    self.bar.set_name(
                        server.players(),
                        Text::translatable("event.minecraft.raid.victory.full"),
                    );
                } else {
                    self.bar.set_name(
                        server.players(),
                        Text::translatable("event.minecraft.raid.defeat.full"),
                    );
                }
            }
        }
    }

    /// `Raid.moveRaidCenterToNearbyVillageSection` (`Raid`).
    ///
    /// Deviation: one POI scan over the 5×5×5-section cube instead of 125
    /// cached section probes — the POI sections inside the cube are the only
    /// candidates that can be a village center, and the nearest one's section
    /// center wins.
    fn move_raid_center_to_nearby_village_section(&mut self, server: &mut beichen_state::ServerState, level: LevelId) {
        let center = self.center;
        let radius = 2 * 16 + 15;
        let found = server
            .level_mut(level)
            .poi
            .get_in_square(|t: &'static beichen_world::poi::PoiTypeDef| poi::is_village(t.name), center, radius, Occupancy::IsOccupied);
        let mut best: Option<BlockPos> = None;
        let mut best_dist = f64::MAX;
        for (pos, _) in found {
            let candidate = BlockPos::new(
                (pos.x >> 4) * 16 + 8,
                (pos.y >> 4) * 16 + 8,
                (pos.z >> 4) * 16 + 8,
            );
            // `sectionsToVillage(candidate) <= 1` — the candidate section must
            // itself be a village section (a POI in it or next to it).
            if !is_village(server, level, candidate) {
                continue;
            }
            let d = dist_sqr(candidate, center);
            if d < best_dist {
                best_dist = d;
                best = Some(candidate);
            }
        }
        if let Some(pos) = best {
            self.center = pos;
            self.dirty = true;
        }
    }

    /// `Raid.getValidSpawnPos` (`Raid`).
    fn valid_spawn_pos(&mut self, server: &mut beichen_state::ServerState, level: LevelId) -> Option<BlockPos> {
        self.find_random_spawn_pos(server, level, 8)
    }

    /// `Raid.findRandomSpawnPos` (`Raid`).
    fn find_random_spawn_pos(
        &mut self,
        server: &mut beichen_state::ServerState,
        level: LevelId,
        max_tries: i32,
    ) -> Option<BlockPos> {
        let seconds_remaining = self.raid_cooldown_ticks / 20;
        let how_far = 0.22 * seconds_remaining as f32 - 0.24;
        let start_angle = self.random.next_f32() * 6.2831855;
        for i in 0..max_tries {
            let angle = start_angle + 3.1415927 * i as f32 / 8.0;
            let spawn_x = self.center.x
                + (mc_rules::mth::cos(f64::from(angle)) * 32.0 * how_far).floor() as i32
                + self.random.next_int(3) * how_far.floor() as i32;
            let spawn_z = self.center.z
                + (mc_rules::mth::sin(f64::from(angle)) * 32.0 * how_far).floor() as i32
                + self.random.next_int(3) * how_far.floor() as i32;
            let spawn_y = world_surface_y(server, level, spawn_x, spawn_z);
            if (spawn_y - self.center.y).abs() <= 96 {
                let pos = BlockPos::new(spawn_x, spawn_y, spawn_z);
                if !is_village(server, level, pos) || seconds_remaining <= ALLOW_SPAWNING_WITHIN_VILLAGE_SECONDS_THRESHOLD
                {
                    if chunks_at(server, level, spawn_x - 10, spawn_z - 10, spawn_x + 10, spawn_z + 10)
                        && chunk_loaded(server, level, pos)
                        && (spawn_position_ok(server, level, pos)
                            || snow_over_air(server, level, pos))
                    {
                        return Some(pos);
                    }
                }
            }
        }
        None
    }

    /// `Raid.spawnGroup` (`Raid`).
    fn spawn_group(&mut self, server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
        let mut leader_set = false;
        let group_number = self.groups_spawned + 1;
        self.total_health = 0.0;
        let difficulty = server.core().config.difficulty.clone();
        let is_bonus_group = self.should_spawn_bonus_group();
        for ty in RaiderType::VALUES {
            let num_spawns = self.default_num_spawns(ty, group_number, is_bonus_group)
                + self.potential_bonus_spawns(ty, group_number, &difficulty, is_bonus_group);
            let mut ravagers_spawned = 0;
            for _ in 0..num_spawns {
                let enchant_odds = self.enchant_odds();
                let Some(eid) =
                    spawn_raid_member(server, level, ty.entity_name(), pos, self.id, group_number, enchant_odds)
                else {
                    break;
                };
                if !leader_set && ty.can_be_leader() {
                    self.set_leader(server, group_number, eid);
                    leader_set = true;
                }
                self.join_raid(server, level, group_number, eid, Some(pos), false);
                if ty == RaiderType::Ravager {
                    let riding = if group_number == num_groups("normal") {
                        Some("minecraft:pillager")
                    } else if group_number >= num_groups("hard") {
                        if ravagers_spawned == 0 {
                            Some("minecraft:evoker")
                        } else {
                            Some("minecraft:vindicator")
                        }
                    } else {
                        None
                    };
                    ravagers_spawned += 1;
                    if let Some(name) = riding
                        && let Some(reid) =
                            spawn_raid_member(server, level, name, pos, self.id, group_number, enchant_odds)
                    {
                        self.join_raid(server, level, group_number, reid, Some(pos), false);
                        passengers::mount(server, reid, eid);
                    }
                }
            }
        }
        self.wave_spawn_pos = None;
        self.groups_spawned += 1;
        self.update_bossbar(server);
        self.dirty = true;
    }

    /// `Raid.joinRaid` (`Raid`).
    fn join_raid(
        &mut self,
        server: &mut beichen_state::ServerState,
        level: LevelId,
        group_number: i32,
        eid: i32,
        pos: Option<BlockPos>,
        exists: bool,
    ) {
        let added = self.add_wave_mob(server, group_number, eid, true);
        if !added {
            return;
        }
        let _ = level;
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
            && let Some(r) = raider_mut(mob)
        {
            r.raid_id = Some(self.id);
            r.wave = group_number;
            r.can_join_raid = true;
            r.ticks_outside_raid = 0;
        }
        if !exists && let Some(pos) = pos {
            // `setPos(pos.x + 0.5, pos.y + 1.0, pos.z + 0.5)` +
            // `setOnGround(true)` — the spawn helper already placed the mob
            // feet at that spot (`spawn_raid_member`).
            if let Some(e) = server.entity_of_mut(eid) {
                e.on_ground = true;
            }
            let _ = pos;
        }
    }

    /// `Raid.addHeroOfTheVillage` (`Raid`).
    fn add_hero_of_the_village(&mut self, uuid: Uuid) {
        if !self.heroes_of_the_village.contains(&uuid) {
            self.heroes_of_the_village.push(uuid);
            self.dirty = true;
        }
    }
}

/// `Raid.getNumGroups` (`Raid`).
pub fn num_groups(difficulty: &str) -> i32 {
    match difficulty {
        "peaceful" => 0,
        "easy" => 3,
        "normal" => 5,
        "hard" => 7,
        _ => 5,
    }
}

/// `Raids` — the per-level saved data (`Raids`).
pub use beichen_state::misc_state::RaidsState;


#[allow(dead_code)]
pub trait RaidsStateExt: Sized {
    fn from_nbt(tag: &Compound, rng_base: u64) -> Option<Self>;
    fn to_nbt(&self) -> Compound;
    fn get(&self, id: i32) -> Option<&Raid>;
    fn get_mut(&mut self, id: i32) -> Option<&mut Raid>;
    fn nearby_raid(&self, pos: BlockPos, max_dist_sqr: f64) -> Option<i32>;
    fn unique_id(&mut self) -> i32;
    fn tick(&mut self, server: &mut beichen_state::ServerState, level: LevelId, raids_rule: bool);
}

impl RaidsStateExt for RaidsState {

    fn from_nbt(tag: &Compound, rng_base: u64) -> Option<Self> {
        let next_id = num(tag, "next_id")? as i32;
        let tick = num(tag, "tick")? as i32;
        let mut state = Self {
            raids: BTreeMap::new(),
            next_id,
            tick,
            dirty: false,
            needs_member_rebuild: true,
        };
        if let Some(Tag::List(list)) = tag.get("raids") {
            for entry in list.iter() {
                let Tag::Compound(raid_tag) = entry else { continue };
                let id = num(raid_tag, "id")? as i32;
                if let Some(raid) = Raid::from_nbt(id, raid_tag, rng_base) {
                    state.raids.insert(id, raid);
                }
            }
        }
        Some(state)
    }

    fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        let raids: Vec<Tag> = self
            .raids
            .iter()
            .map(|(id, raid)| {
                let mut entry = raid.to_nbt();
                entry.put_int("id", *id);
                Tag::Compound(entry)
            })
            .collect();
        // `Raids.CODEC` (`Raids`) is
        // `RaidWithId.CODEC.listOf().optionalFieldOf("raids", List.of())`: an
        // EMPTY list is the default and vanilla omits the key, so writing
        // `raids: []` makes every world that has never had a raid differ from
        // vanilla's save for no reason.
        if !raids.is_empty() {
            tag.put_list("raids", List::from_vec(raids));
        }
        tag.put_int("next_id", self.next_id);
        tag.put_int("tick", self.tick);
        tag
    }

    fn get(&self, id: i32) -> Option<&Raid> {
        self.raids.get(&id)
    }

    fn get_mut(&mut self, id: i32) -> Option<&mut Raid> {
        self.raids.get_mut(&id)
    }


    /// `Raids.getNearbyRaid` (`Raids`).
    fn nearby_raid(&self, pos: BlockPos, max_dist_sqr: f64) -> Option<i32> {
        let mut closest = None;
        let mut closest_dist = max_dist_sqr;
        for (id, raid) in self.raids.iter() {
            let d = dist_sqr(raid.center, pos);
            if raid.is_active() && d < closest_dist {
                closest = Some(*id);
                closest_dist = d;
            }
        }
        closest
    }

    /// `Raids.getUniqueId` (`Raids`).
    fn unique_id(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }

    /// `Raids.tick` (`Raids`).
    fn tick(&mut self, server: &mut beichen_state::ServerState, level: LevelId, raids_rule: bool) {
        self.tick += 1;
        if self.needs_member_rebuild {
            self.needs_member_rebuild = false;
            rebuild_members(server, level, self);
        }
        let ids: Vec<i32> = self.raids.keys().copied().collect();
        for id in ids {
            if !raids_rule
                && let Some(raid) = self.raids.get_mut(&id)
            {
                raid.stop(server.players());
            }
            let stopped = self.raids.get(&id).map(|r| r.is_stopped()).unwrap_or(true);
            if stopped {
                self.raids.remove(&id);
                self.dirty = true;
                continue;
            }
            let Some(mut raid) = self.raids.remove(&id) else { continue };
            raid.tick(server, level, &self.raids, raids_rule);
            if raid.dirty {
                self.dirty = true;
                raid.dirty = false;
            }
            if raid.is_stopped() {
                self.dirty = true;
            } else {
                self.raids.insert(id, raid);
            }
        }
        if self.tick % 200 == 0 {
            self.dirty = true;
        }
    }
}

/// The rebuild after a disk load: every started raid re-registers the raiders
/// whose saved `RaidId` names it.
fn rebuild_members(server: &mut beichen_state::ServerState, level: LevelId, state: &mut RaidsState) {
    if state.raids.is_empty() {
        return;
    }
    let mut found: Vec<(i32, i32, i32, bool)> = Vec::new();
    {
        let store = &server.level(level).entities;
        for e in store.iter() {
            let EntData::Mob(mob) = &e.data else { continue };
            let Some(r) = raider(mob) else { continue };
            if let Some(id) = r.raid_id
                && state.raids.contains_key(&id)
            {
                found.push((id, r.wave, e.eid, r.patrol_leader));
            }
        }
    }
    for (id, wave, eid, leader) in found {
        if let Some(raid) = state.raids.get_mut(&id) {
            let _ = raid.add_wave_mob(server, wave, eid, false);
            if leader {
                raid.group_leaders.insert(wave, eid);
            }
        }
    }
}

/// `Raids.canJoinRaid` (`Raids`): alive, `canJoinRaid()` set, and no action
/// for at most 2400 ticks.
pub fn can_join_raid(mob: &MobData) -> bool {
    let Some(r) = raider(mob) else { return false };
    if !r.can_join_raid {
        return false;
    }
    !mob.living.is_dead_or_dying() && mob.no_action_time <= MAX_NO_ACTION_TIME
}

/// The shared `Raider` bookkeeping of a mob variant (`None` = not a raider).
pub fn raider(mob: &MobData) -> Option<&RaiderState> {
    match &mob.variant {
        MobVariant::Vindicator { raider, .. }
        | MobVariant::Pillager { raider, .. }
        | MobVariant::Evoker { raider, .. }
        | MobVariant::Illusioner { raider, .. }
        | MobVariant::Witch { raider, .. }
        | MobVariant::Ravager { raider, .. } => Some(raider),
        _ => None,
    }
}

/// Mutable [`raider`].
pub fn raider_mut(mob: &mut MobData) -> Option<&mut RaiderState> {
    match &mut mob.variant {
        MobVariant::Vindicator { raider, .. }
        | MobVariant::Pillager { raider, .. }
        | MobVariant::Evoker { raider, .. }
        | MobVariant::Illusioner { raider, .. }
        | MobVariant::Witch { raider, .. }
        | MobVariant::Ravager { raider, .. } => Some(raider),
        _ => None,
    }
}

/// `Raider.requiresCustomPersistence` (`Raider`):
/// `super.requiresCustomPersistence() || getCurrentRaid() != null`. The `Mob`
/// half (`isPassenger() || isLeashed()`) is the despawn check's own term.
pub fn requires_custom_persistence(mob: &MobData) -> bool {
    raider(mob).is_some_and(|r| r.raid_id.is_some())
}

fn raider_ticks_outside(mob: &MobData) -> i32 {
    raider(mob).map(|r| r.ticks_outside_raid).unwrap_or(0)
}

/// `Raid.getOminousBannerInstance` (`Raid`) — the port's banner
/// is a plain white banner (see the module docs).
pub fn is_ominous_banner(stack: &ItemStack) -> bool {
    stack.item.name() == "minecraft:white_banner"
}

/// `Raider.isCaptain` (`Raider`).
pub fn is_captain(mob: &MobData) -> bool {
    let Some(r) = raider(mob) else { return false };
    if !r.patrol_leader {
        return false;
    }
    is_ominous_banner(&mob.living.equipment[beichen_player::entity::living::SLOT_HEAD])
}

// ---------------------------------------------------------------------------
// Level state, loading and the server seams
// ---------------------------------------------------------------------------

/// `ServerLevel.getRaids()` — lazily loads `<world>/data/minecraft/raids.dat`.
pub fn state(server: &mut beichen_state::ServerState, level: LevelId) -> &mut RaidsState {
    if server.level(level).raids.is_none() {
        load(server, level);
    }
    server.level_mut(level).raids.as_mut().expect("just loaded")
}

/// Read `raids.dat` into `Level.raids` (a missing/unparseable file starts
/// fresh and is marked dirty, `SavedDataStorage.readSavedData` semantics).
pub fn load(server: &mut beichen_state::ServerState, level: LevelId) {
    let path = server.level(level).data_dir.join(RAID_FILE);
    let rng_base = server.rng_base();
    let loaded = std::fs::read(&path).ok().and_then(|bytes| {
        let (_name, root) = mc_nbt::read_gzip_named(&bytes).ok()?;
        let data = root.get_compound("data")?;
        RaidsState::from_nbt(data, rng_base)
    });
    let state = loaded.unwrap_or_else(|| {
        tracing::debug!("raids: no usable data file, starting fresh");
        RaidsState::new()
    });
    server.level_mut(level).raids = Some(state);
}

/// Write `raids.dat` when dirty (`Raids.setDirty` + the autosave/stop paths).
pub fn save(server: &mut beichen_state::ServerState, level: LevelId) {
    let path = server.level(level).data_dir.join(RAID_FILE);
    let Some(state) = server.level_mut(level).raids.as_mut() else { return };
    if !state.dirty {
        return;
    }
    let mut root = Compound::new();
    root.insert("data", Tag::Compound(state.to_nbt()));
    root.put_int("DataVersion", mc_world::DATA_VERSION);
    state.dirty = false;
    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!("raids: encode failed: {e}");
            return;
        }
    };
    beichen_world::fswriter::write_atomic(path, bytes, "raids");
}

/// `ServerLevel.tick` → `Raids.tick` for every loaded level
/// (`ServerLevel`). Registered in the ENTITIES phase behind
/// `Feature::Raids`.
pub fn tick(server: &mut beichen_state::ServerState) {
    if !server.core().features.contains(beichen_state::features::Feature::Raids) {
        return;
    }
    let raids_rule = beichen_world::gamerules::get_int(&server.core().gamerules, "raids") != 0;
    for i in 0..server.worlds().levels.len() {
        if server.worlds().levels[i].raids.is_none() && !raids_rule {
            // Nothing to stop and nothing to load.
            continue;
        }
        let lid = server.worlds().levels[i].id;
        if server.worlds().levels[i].raids.is_none() && server.worlds().levels[i].entities.iter().next().is_none() {
            // Fresh, empty level: no file to mirror until a raid exists, but
            // the boot-time state load keeps `raids.dat` semantics simple.
            load(server, lid);
        } else if server.worlds().levels[i].raids.is_none() {
            load(server, lid);
        }
        let Some(mut state) = server.level_mut(lid).raids.take() else { continue };
        state.tick(server, lid, raids_rule);
        server.level_mut(lid).raids = Some(state);
    }
}

/// `Raids.getOrCreateRaid` (`Raids`), with the map insert of
/// `createOrExtendRaid` (`Raids`): the active raid within 96 blocks of `center` is reused, otherwise a new raid
/// centred on `center` takes the next unique id. Returns the id of the raid.
fn get_or_create_raid(state: &mut RaidsState, center: BlockPos, difficulty: &str, rng_base: u64) -> i32 {
    if let Some(id) = state.nearby_raid(center, VALID_RAID_RADIUS_SQR) {
        return id;
    }
    let id = state.unique_id();
    state.raids.insert(id, Raid::new(id, center, difficulty, rng_base));
    id
}

/// The centre of the village POIs (`Raids.createOrExtendRaid`, `Raids`): the
/// coordinate totals scaled in doubles by `1.0 / count`, then floored per axis by `BlockPos.containing`. A negative mean
/// rounds down, where an integer division would round toward zero.
fn raid_center_of(totals: [i64; 3], count: i64) -> BlockPos {
    let scale = 1.0 / count as f64;
    BlockPos::new(
        (totals[0] as f64 * scale).floor() as i32,
        (totals[1] as f64 * scale).floor() as i32,
        (totals[2] as f64 * scale).floor() as i32,
    )
}

/// `Raids.createOrExtendRaid` (`Raids`).
pub fn create_or_extend_raid(
    server: &mut beichen_state::ServerState,
    player_eid: i32,
    raid_position: BlockPos,
) -> Option<i32> {
    let level = server.player_level(player_eid);
    let spectator = server
        .players().players
        .get(&player_eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
        .unwrap_or(true);
    if spectator {
        return None;
    }
    if beichen_world::gamerules::get_int(&server.core().gamerules, "raids") == 0 {
        return None;
    }
    // `CAN_START_RAID` at the raid position (`Raids`): the nether's dimension type sets it
    // false (`DimensionTypes`), the registered default is true.
    let dimension = server.level(level).dimension.to_string();
    let biome = crate::spawning::biome_name_at(server, level, raid_position);
    if !beichen_world::environment::can_start_raid(&dimension, biome) {
        return None;
    }
    let mut count = 0i64;
    let mut totals = [0i64; 3];
    {
        let pois = server.level_mut(level).poi.get_in_range(
            |t: &'static beichen_world::poi::PoiTypeDef| poi::is_village(t.name),
            raid_position,
            64,
            Occupancy::IsOccupied,
        );
        for (pos, _) in pois {
            totals[0] += pos.x as i64;
            totals[1] += pos.y as i64;
            totals[2] += pos.z as i64;
            count += 1;
        }
    }
    let raid_center = if count > 0 {
        raid_center_of(totals, count)
    } else {
        raid_position
    };
    let rng_base = server.rng_base();
    let difficulty = server.core().config.difficulty.clone();
    let mut state = take_state(server, level);
    let id = get_or_create_raid(&mut state, raid_center, &difficulty, rng_base);
    {
        let raid = state.raids.get_mut(&id)?;
        if !raid.is_started() || raid.raid_omen_level() < MAX_RAID_OMEN_LEVEL {
            raid.absorb_raid_omen(server, player_eid);
        }
    }
    state.dirty = true;
    put_state(server, level, state);
    Some(id)
}

/// `ServerLevel.getRaidAt` (`ServerLevel`) — the raid whose
/// center is within 96 blocks (`Raid.VALID_RAID_RADIUS_SQR`).
pub fn get_raid_at(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<i32> {
    state(server, level).nearby_raid(pos, VALID_RAID_RADIUS_SQR)
}

/// `Raids.get` through the server (loads the level's data on demand).
pub fn get(server: &mut beichen_state::ServerState, level: LevelId, id: i32) -> Option<&Raid> {
    state(server, level).get(id)
}

/// Borrow the level's state out of the level for a server-facing mutation
/// (the level cannot stay borrowed while the raid calls back into `Server`).
fn take_state(server: &mut beichen_state::ServerState, level: LevelId) -> RaidsState {
    if server.level(level).raids.is_none() {
        load(server, level);
    }
    server.level_mut(level).raids.take().expect("just loaded")
}

fn put_state(server: &mut beichen_state::ServerState, level: LevelId, state: RaidsState) {
    server.level_mut(level).raids = Some(state);
}

/// Run `f` with the raid's state and full server access; the raid is put back
/// unless it stopped.
fn with_raid_mut<R>(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    id: i32,
    f: impl FnOnce(&mut Raid, &mut beichen_state::ServerState) -> R,
) -> Option<R> {
    let mut state = take_state(server, level);
    let mut raid = state.raids.remove(&id)?;
    let out = f(&mut raid, server);
    if raid.dirty {
        state.dirty = true;
    }
    if !raid.is_stopped() {
        state.raids.insert(id, raid);
    } else {
        state.dirty = true;
    }
    put_state(server, level, state);
    Some(out)
}

/// The nearest active raid among `others` plus `this` (`Raids.getNearbyRaid`).
fn nearest_active_raid(
    others: &BTreeMap<i32, Raid>,
    this: Option<&Raid>,
    pos: BlockPos,
) -> Option<i32> {
    let mut best: Option<(i32, f64)> = None;
    if let Some(this) = this {
        let d = dist_sqr(this.center, pos);
        if this.is_active() && d < VALID_RAID_RADIUS_SQR {
            best = Some((this.id, d));
        }
    }
    for (id, raid) in others.iter() {
        let d = dist_sqr(raid.center, pos);
        if raid.is_active() && d < VALID_RAID_RADIUS_SQR && best.map_or(true, |(_, bd)| d < bd) {
            best = Some((*id, d));
        }
    }
    best.map(|(id, _)| id)
}

/// `ServerLevel.isRaided(pos)` (`ServerLevel`) — an active raid's
/// center is inside 96 blocks (`getRaidAt` → `Raids.getNearbyRaid(pos, 9216)`,
/// `Raids`). `Vindicator.customServerAiStep`
/// (`Vindicator`) drives `setCanOpenDoors` from it, and the
/// vindicator's two door goals gate on `Raider.hasActiveRaid`
/// (`Vindicator`, `AbstractIllager`).
pub fn is_raided(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    get_raid_at(server, level, pos).is_some()
}

/// `ServerLevel.isVillage(pos)` (`ServerLevel`).
pub fn is_village(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    is_close_to_village(server, level, pos, 1)
}

/// `ServerLevel.isCloseToVillage(pos, sectionDistance)`
/// (`ServerLevel`).
pub fn is_close_to_village(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    section_distance: i32,
) -> bool {
    if section_distance > 6 {
        return false;
    }
    sections_to_village(server, level, pos) <= section_distance
}

/// `ServerLevel.sectionsToVillage` (`ServerLevel`) — a plain
/// read of `PoiManager`'s incremental `SectionDistanceTracker`
/// (`PoiManager.sectionsToVillage`, `PoiManager`), which the POI store
/// feeds on every section change. No scan, no cache: the tracker's per-node
/// answer is the vanilla answer.
pub fn sections_to_village(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> i32 {
    let key = poi::sec_node(pos.x >> 4, pos.y >> 4, pos.z >> 4);
    server.level_mut(level).poi.sections_to_village(key)
}

// ---------------------------------------------------------------------------
// Raider seams called from the mob tick and the death path
// ---------------------------------------------------------------------------

/// `Raider.aiStep`'s raid block (`Raider`), run once per raider
/// tick before the AI step: without a raid, a joinable raider joins the raid
/// at its position every 20 ticks; with a raid, a player/iron-golem target
/// resets `noActionTime`.
pub fn raider_ai_step(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, can_join, raid_id, game_time, pos, target) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let Some(r) = raider(mob) else { return };
        let level = e.level;
        (
            level,
            !mob.living.is_dead_or_dying() && r.can_join_raid,
            r.raid_id,
            server.level(level).world_ticks.game_time(),
            block_pos_of(e.pos),
            mob.ai.state.target.clone(),
        )
    };
    if !can_join {
        return;
    }
    if let Some(rid) = raid_id {
        let missing = server
            .level(level)
            .raids
            .as_ref()
            .and_then(|r| r.get(rid))
            .is_some_and(|raid| {
                raid.is_active()
                    && !raid.group_raiders.values().any(|v| v.contains(&eid))
            });
        if missing {
            let (wave, leader) = server
                .entity_of(eid)
                .and_then(|e| match &e.data {
                    EntData::Mob(mob) => raider(mob).map(|r| (r.wave, r.patrol_leader)),
                    _ => None,
                })
                .unwrap_or((1, false));
            with_raid_mut(server, level, rid, |raid, server| {
                let _ = raid.add_wave_mob(server, wave, eid, false);
                if leader {
                    raid.group_leaders.insert(wave, eid);
                }
            });
        }
        // `target.is(EntityTypes.PLAYER) || target.is(EntityTypes.IRON_GOLEM)`
        // → `noActionTime = 0` (`Raider`).
        //
        // The comparison runs through `Mob.getTarget()`, i.e. `asValidTarget`
        // (`Mob`): a creative or spectator player is not a
        // target at all, so it must not reset the idle counter — otherwise a
        // raider that has been standing idle behind a spectator never reaches
        // `Raid.updateRaiders`' `noActionTime > 2400` arm
        // (`Raid`).
        let live_target = target.filter(|t| {
            !(t.is_player
                && server
                    .players().players
                    .get(&t.id)
                    .map(|p| {
                        p.gamemode == beichen_player::GAMEMODE_CREATIVE
                            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
                    })
                    .unwrap_or(false))
        });
        if let Some(t) = live_target
            && (t.is_player || t.type_name == "minecraft:iron_golem")
        {
            if let Some(e) = server.entity_of_mut(eid)
                && let EntData::Mob(mob) = &mut e.data
            {
                mob.no_action_time = 0;
            }
        }
        return;
    }
    if game_time % 20 != 0 {
        return;
    }
    let Some(raid_id) = get_raid_at(server, level, pos) else { return };
    let eligible = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(mob) if can_join_raid(mob)))
        .unwrap_or(false);
    if !eligible {
        return;
    }
    with_raid_mut(server, level, raid_id, |raid, server| {
        let wave = raid.groups_spawned();
        raid.join_raid(server, level, wave, eid, None, true);
    });
}

/// `Raider.hurtServer`'s boss-bar refresh (`Raider`).
pub fn on_raider_hurt(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, raid_id) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let Some(r) = raider(mob) else { return };
        (e.level, r.raid_id)
    };
    let Some(raid_id) = raid_id else { return };
    with_raid_mut(server, level, raid_id, |raid, server| {
        raid.update_bossbar(server);
    });
}

/// `Raider.die` (`Raider`): leader removal, the hero grant for a
/// player kill, and the group-map removal. Runs before the generic death
/// drops.
pub fn on_raider_died(server: &mut beichen_state::ServerState, eid: i32, killer: Option<i32>) {
    let (level, raid_id, wave, leader, captain) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let Some(r) = raider(mob) else { return };
        (e.level, r.raid_id, r.wave, r.patrol_leader, is_captain(mob))
    };
    if let Some(raid_id) = raid_id {
        with_raid_mut(server, level, raid_id, |raid, server| {
            if leader {
                raid.remove_leader(wave);
            }
            if let Some(killer) = killer
                && let Some(uuid) = server.players().players.get(&killer).map(|p| p.identity.uuid)
            {
                raid.add_hero_of_the_village(uuid);
            }
            raid.remove_from_raid(server, eid, false);
        });
    }
    // Project rule (pre-1.21 vanilla): a raid captain killed by a player
    // applies Bad Omen I for 120000 ticks. 26.2's `Raider.die`
    // (`Raider`) no longer does this — the ominous-bottle drop
    // below replaced it — but the milestone asks for the classic effect, so
    // the port keeps it on top of the bottle.
    if captain
        && let Some(killer) = killer
        && server.players().players.contains_key(&killer)
        && let Some(effect) = mc_rules::effects::MobEffect::from_name("minecraft:bad_omen")
    {
        beichen_combat::health::apply_effect(
            server,
            killer,
            mc_rules::effects::MobEffectInstance::with_details(effect, 120_000, 0, false, true, true),
        );
    }
}

/// The per-tick AI snapshot fields a raider's goals read
/// (`Raider.getCurrentRaid`/`hasActiveRaid`/`isVillage(blockPosition())`).
#[derive(Clone, Copy, Debug, Default)]
pub struct RaidSnapshot {
    /// `getCurrentRaid() != null`.
    pub has_raid: bool,
    /// `hasActiveRaid()` — the raid exists and `isActive()`.
    pub active: bool,
    /// `getCurrentRaid().isOver()`.
    pub over: bool,
    /// `getCurrentRaid().isLoss()` (`RaiderCelebration.canUse`).
    pub loss: bool,
    /// `getCurrentRaid().getCenter()`.
    pub center: Option<BlockPos>,
    /// `level.isVillage(mob.blockPosition())`.
    pub in_village: bool,
    /// `raid.getLeader(wave) != null && leader.isAlive()`
    /// (`Raider`).
    pub has_live_leader: bool,
    /// The raider's section when the raid is active — the HOME-POI cache key
    /// the mob tick borrows for `RaiderMoveThroughVillageGoal`. `None` for
    /// non-raiders and inactive raids (the goal cannot run then).
    pub home_section: Option<(i32, i32, i32)>,
}

/// Fill [`RaidSnapshot`] for one mob (called from the mob-tick snapshot build).
pub fn snapshot(server: &mut beichen_state::ServerState, eid: i32) -> RaidSnapshot {
    let (level, raid_id, wave, pos) = {
        let Some(e) = server.entity_of(eid) else { return RaidSnapshot::default() };
        let EntData::Mob(mob) = &e.data else { return RaidSnapshot::default() };
        let Some(r) = raider(mob) else { return RaidSnapshot::default() };
        (e.level, r.raid_id, r.wave, block_pos_of(e.pos))
    };
    let mut out = RaidSnapshot { has_raid: raid_id.is_some(), ..Default::default() };
    let mut leader = None;
    if let Some(id) = raid_id
        && let Some(raid) = get(server, level, id)
    {
        out.active = raid.is_active();
        out.over = raid.is_over();
        out.loss = raid.is_loss();
        out.center = Some(raid.center());
        leader = raid.leader_of(wave);
    }
    out.has_live_leader = leader
        .map(|lid| {
            server
                .entity_of(lid)
                .map(|e| {
                    !e.removed
                        && matches!(&e.data, EntData::Mob(m) if !m.living.is_dead_or_dying())
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if out.has_raid {
        out.in_village = is_village(server, level, pos);
    }
    if out.active {
        out.home_section = Some(ensure_home_pois(
            server,
            level,
            (pos.x >> 4, pos.y >> 4, pos.z >> 4),
        ));
    }
    out
}

/// `Raider.currentRaid.getGroupsSpawned()` for the `joinRaid` auto-attach call
/// in the AI snapshot path.
pub fn current_raid_groups(server: &mut beichen_state::ServerState, eid: i32) -> Option<(LevelId, i32, i32)> {
    let (level, raid_id) = {
        let e = server.entity_of(eid)?;
        let EntData::Mob(mob) = &e.data else { return None };
        let r = raider(mob)?;
        (e.level, r.raid_id?)
    };
    let raid = get(server, level, raid_id)?;
    Some((level, raid_id, raid.groups_spawned()))
}

/// `Raid.getOminousBannerInstance` (`Raid`): a white banner carrying
/// `Raid.getBannerComponentPatch` (`Raid`) — the eight ominous pattern layers, the
/// pattern tooltip hidden, the translatable name `block.minecraft.ominous_banner`, uncommon rarity.
/// The pickup goal and the leader equipment both use it.
pub fn ominous_banner_item() -> Option<ItemStack> {
    let item = mc_data::item::Item::from_name("minecraft:white_banner")?;
    // `(BannerPattern, DyeColor id)` in `addIfRegistered` order (`Raid`).
    const LAYERS: [(&str, i32); 8] = [
        ("minecraft:rhombus", 9),
        ("minecraft:stripe_bottom", 8),
        ("minecraft:stripe_center", 7),
        ("minecraft:border", 8),
        ("minecraft:stripe_middle", 15),
        ("minecraft:half_horizontal", 8),
        ("minecraft:circle", 8),
        ("minecraft:border", 15),
    ];
    let mut layers = Vec::with_capacity(LAYERS.len());
    for (pattern, color) in LAYERS {
        // `banner_pattern` is data-driven (not in `registries.json`): its wire id is the synced index.
        layers.push((i32::from(mc_data::synced::entry_id("minecraft:banner_pattern", pattern)?), color));
    }
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    patch.set(mc_data::components::BANNER_PATTERNS, DataComponent::BannerPatterns(layers));
    // `TooltipDisplay.DEFAULT.withHidden(BANNER_PATTERNS, true)` (`Raid`).
    patch.set(mc_data::components::TOOLTIP_DISPLAY,
        DataComponent::TooltipDisplay {
            hide_tooltip: false,
            hidden_components: vec![mc_protocol::item::component_id("banner_patterns")?],
            split_lines: true,
        },
    );
    // `OMINOUS_BANNER_PATTERN_NAME` (`Raid`).
    patch.set(mc_data::components::ITEM_NAME,
        DataComponent::Component(Box::new(Text::translatable("block.minecraft.ominous_banner"))),
    );
    // `Rarity.UNCOMMON` (`Raid`).
    patch.set(mc_data::components::RARITY, DataComponent::Rarity(1));
    Some(ItemStack { item, count: 1, patch })
}

/// The raider type names (`Raider` and its ported subclasses) — the
/// `#minecraft:raiders` tag. One definition, in `mc-ai`, because the goal
/// runtime needs it too (`TargetKind::Raiders`, the witch's heal selector).
pub fn is_raider_type(name: &str) -> bool {
    mc_ai::goals::is_raider_type(name)
}

/// `PathfindToRaidGoal.recruitNearby` (`PathfindToRaidGoal`):
/// every raider inside `inflate(16)` with no active raid and
/// `Raids.canJoinRaid` joins this raider's raid at the current wave.
pub fn recruit_raid_nearby(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, raid_id, center) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let Some(r) = raider(mob) else { return };
        let Some(raid_id) = r.raid_id else { return };
        (e.level, raid_id, e.pos)
    };
    let active = get(server, level, raid_id).map(|r| r.is_active()).unwrap_or(false);
    if !active {
        return;
    }
    // `!mob.hasActiveRaid()` — a raider already in an active raid stays put.
    let active_raids: Vec<i32> = server
        .level(level)
        .raids
        .as_ref()
        .map(|s| {
            s.raids
                .iter()
                .filter(|(_, raid)| raid.is_active())
                .map(|(id, _)| *id)
                .collect()
        })
        .unwrap_or_default();
    // `getEntitiesOfClass(Raider.class, bb.inflate(16.0), …)`.
    let candidates: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && e.eid != eid)
        .filter(|e| {
            (e.pos.x - center.x).abs() <= 16.0
                && (e.pos.y - center.y).abs() <= 16.0
                && (e.pos.z - center.z).abs() <= 16.0
        })
        .filter_map(|e| {
            let EntData::Mob(mob) = &e.data else { return None };
            let r = raider(mob)?;
            if !is_raider_type(mob.type_name()) {
                return None;
            }
            let has_active = r
                .raid_id
                .map(|other| active_raids.contains(&other))
                .unwrap_or(false);
            if has_active || !can_join_raid(mob) {
                return None;
            }
            Some(e.eid)
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    with_raid_mut(server, level, raid_id, |raid, server| {
        let wave = raid.groups_spawned();
        for raider in candidates {
            raid.join_raid(server, level, wave, raider, None, true);
        }
    });
}

/// `Raider.pickUpItem`'s raid-leader arm (`Raider`): equip the
/// pursued ominous banner, drop the previous head item per its drop chance,
/// discard the item entity and register the raider as the wave's leader.
pub fn pick_up_raid_banner(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    let (level, raid_id, wave, drop_chance, head) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let Some(r) = raider(mob) else { return };
        let Some(raid_id) = r.raid_id else { return };
        (
            e.level,
            raid_id,
            r.wave,
            mob.living.drop_chances[beichen_player::entity::living::SLOT_HEAD],
            mob.living.equipment[beichen_player::entity::living::SLOT_HEAD].clone(),
        )
    };
    let Some(stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
        EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else {
        return;
    };
    if !is_ominous_banner(&stack) {
        return;
    }
    let active = get(server, level, raid_id).map(|r| r.is_active()).unwrap_or(false);
    if !active {
        return;
    }
    // `hasRaidLeader` — any registered leader blocks the pickup.
    let has_leader = get(server, level, raid_id)
        .and_then(|raid| raid.leader_of(wave))
        .is_some();
    if has_leader {
        return;
    }
    // `if (!current.isEmpty() && max(random.nextFloat() - 0.1F, 0.0F) < dropChance) spawnAtLocation(current)`.
    if !head.is_empty() {
        let roll = server.entity_random(eid).map(|r| r.next_f32()).unwrap_or(1.0);
        if (roll - 0.1).max(0.0) < drop_chance {
            // `Raider`: `spawnAtLocation(level, current)` at the raider's feet, its own level.
            let _ = crate::entities::spawn_at_location(server, eid, head);
        }
    }
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.equipment[beichen_player::entity::living::SLOT_HEAD] = stack;
    }
    // `this.take(entity, itemStack.getCount())` + `entity.discard()`.
    crate::entities::remove_entity(server, item_eid);
    let _ = with_raid_mut(server, level, raid_id, |raid, server| {
        raid.set_leader(server, wave, eid);
        // `this.setPatrolLeader(true)` (`Raider`).
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
            && let Some(r) = raider_mut(mob)
        {
            r.patrolling = true;
        }
    });
    crate::mobs::broadcast_mob_equipment(server, eid);
}

/// `ServerLevel.getRaidAt(pos)` as the brain-side view
/// (`SetRaidStatus`/`ResetRaidStatus`, `Raider` no-op).
pub fn nearby_raid_view(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<mc_ai::RaidView> {
    let id = get_raid_at(server, level, pos)?;
    let raid = get(server, level, id)?;
    Some(mc_ai::RaidView {
        active: raid.is_active(),
        first_wave_spawned: raid.has_first_wave_spawned(),
        between_waves: raid.is_between_waves(),
        stopped: raid.is_stopped(),
        victory: raid.is_victory(),
        loss: raid.is_loss(),
    })
}

/// The HOME POI list a raider's village walk chooses from
/// (`RaiderMoveThroughVillageGoal.hasSuitablePoi`, `Raider`).
/// The list is the section's `getInRange(HOME, 48)` result, cached for 20
/// ticks on the level so a raider crowd reuses one POI scan.
pub fn ensure_home_pois(server: &mut beichen_state::ServerState, level: LevelId, section: (i32, i32, i32)) -> (i32, i32, i32) {
    let now = server.core().tick_count;
    let fresh = server
        .level(level)
        .home_pois
        .get(&section)
        .map(|(_, t)| now.saturating_sub(*t) < 20)
        .unwrap_or(false);
    if !fresh {
        let center = BlockPos::new(
            section.0 * 16 + 8,
            section.1 * 16 + 8,
            section.2 * 16 + 8,
        );
        // The goal filters the slice to the vanilla 48-block sphere around
        // the *mob*, which can sit up to one section (11.1 blocks) off the
        // section center this scan is anchored on; 48 + 12 covers it.
        let pois = server.level_mut(level).poi.get_in_range(
            |t: &'static beichen_world::poi::PoiTypeDef| t.name == "minecraft:home",
            center,
            64,
            Occupancy::Any,
        );
        let positions: Vec<BlockPos> = pois.into_iter().map(|(p, _)| p).collect();
        let cache = &mut server.level_mut(level).home_pois;
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(section, (positions, now));
    }
    section
}

/// `GiveGiftToHero.throwGift` (`GiveGiftToHero`) — roll the
/// profession's gift table and throw each stack at the player
/// (`BehaviorUtils.throwItem`, `BehaviorUtils`).
pub fn give_gift(server: &mut beichen_state::ServerState, eid: i32, player: i32, table: &str) {
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    // `GiveGiftToHero` → `dropFromGiftLootTable(…, throwItem)`: the gift leaves the hand at `getEyeY() - 0.3`
    // above the entity's FEET (`BehaviorUtils.throwItem`, `handYDistanceFromEye` 0.3). The loot `ORIGIN` is
    // `this.position()` (`LivingEntity`), the feet.
    let feet = e.feet_pos();
    let eye = match &e.data {
        beichen_player::entity::store::EntData::Mob(m) => f64::from(m.eye_height()),
        _ => 1.62,
    };
    let origin = Vec3::new(feet.x, feet.y + eye - 0.3, feet.z);
    let Some(target) = server.players().players.get(&player).map(|p| p.pos) else { return };
    let Some(victim_info) = crate::mobs::mob_entity_info(server, eid) else { return };
    let attacker_info = crate::mobs::player_entity_info(server, player);
    let Some(entry) = mc_loot::LootTables::vanilla().ok().and_then(|t| t.get(table)) else {
        return;
    };
    // `dropFromGiftLootTable` → `LootTable.getRandomItems(params)` (LivingEntity): the table's
    // named sequence, else the level random.
    let sequence = mc_loot::named_table_random_sequence(table);
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let loot_ctx = mc_loot::LootContext {
        interacting_entity: None,
        item_modifiers: Some(&server.core().item_modifiers),
        environment: None,
        bundle_set_contents: Some(&beichen_gameplay_world::containers::loot_bundle_set_contents),
        entity_components: None,
        block_state: None,
        tool: None,
        this_entity: Some(&victim_info),
        target_entity: None,
        attacker: attacker_info.as_ref(),
        direct_attacker: attacker_info.as_ref(),
        attacking_player: attacker_info.as_ref(),
        damage_source: None,
        origin: Some([feet.x, feet.y, feet.z]),
        explosion_radius: None,
        block_entity_components: None,
        dynamic_drop: None,
        block_at: None,
        block_at_pos: None,
        biome_at: None,
        structures_at: None,
        dimension: None,
        luck: 0.0,
        // `LootContextParamSets.GIFT` does not list `ADDITIONAL_COST_COMPONENT_ALLOWED`.
        additional_cost_component_allowed: false,
        enchantment_level: 0,
        keep_inventory: false,
        exploration_map: None,
    };
    let drops = mc_loot::eval_table_with_enchantments(entry, &loot_ctx, &server.core().enchantments, &mut stream.rng());
    server.put_loot_stream(level, stream);
    // `BehaviorUtils.throwItem(thrower, item, target.position())` (`BehaviorUtils`): the
    // velocity is `normalize(target - thrower.position()) * 0.3` per axis from the thrower's FEET, the
    // hand is at `getEyeY() - 0.3` (the origin), and the item keeps `setDefaultPickUpDelay()` (10).
    let dir = Vec3::new(target.x - feet.x, target.y - feet.y, target.z - feet.z);
    let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
    let vel = if len < 1.0e-5 {
        Vec3::new(0.0, 0.0, 0.0)
    } else {
        Vec3::new(dir.x / len * 0.3, dir.y / len * 0.3, dir.z / len * 0.3)
    };
    for stack in drops {
        if !stack.is_empty() {
            let _ = crate::entities::spawn_item_entity_overwritten(server, level, origin, vel, stack, 10);
        }
    }
}

// ---------------------------------------------------------------------------
// The omen flow (`BadOmenMobEffect` -> `RaidOmenMobEffect` -> raid)
// ---------------------------------------------------------------------------

/// `BadOmenMobEffect.applyEffectTick` (`BadOmenMobEffect`), run
/// from the player effect tick before the generic engine pass (the effect's
/// world logic needs the level and the POI manager). A conversion removes the
/// bad omen (`applyEffectTick` returns false) and installs the 600-tick raid
/// omen plus its stored position.
pub fn bad_omen_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, amplifier) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let Some(inst) = p
            .effects
            .values()
            .find(|i| i.effect_data().name == "minecraft:bad_omen")
        else {
            return;
        };
        (p.level, block_pos_of(p.pos), inst.amplifier)
    };
    if server
        .players().players
        .get(&eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
        .unwrap_or(true)
        || spawning::difficulty_is_peaceful(server)
        || !is_village(server, level, pos)
    {
        return;
    }
    // `raid == null || raid.getRaidOmenLevel() < raid.getMaxRaidOmenLevel()`.
    let room = match get_raid_at(server, level, pos) {
        Some(id) => get(server, level, id)
            .map(|r| r.raid_omen_level() < MAX_RAID_OMEN_LEVEL)
            .unwrap_or(true),
        None => true,
    };
    if !room {
        return;
    }
    if let Some(eff) = mc_rules::effects::MobEffect::from_name("minecraft:raid_omen") {
        beichen_combat::health::apply_effect(
            server,
            eid,
            mc_rules::effects::MobEffectInstance::with_details(eff, 600, amplifier, false, true, true),
        );
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.raid_omen_position = Some(pos);
    }
    beichen_combat::health::remove_effect(
        server,
        eid,
        mc_rules::effects::MobEffect::from_name("minecraft:bad_omen").map(|e| e.id).unwrap_or(0),
    );
}

/// `RaidOmenMobEffect.applyEffectTick` (`RaidOmenMobEffect`) — the
/// effect's last tick creates or extends the raid at the stored position.
pub fn raid_omen_expired(server: &mut beichen_state::ServerState, eid: i32) {
    let pos = server.players().players.get(&eid).and_then(|p| p.raid_omen_position);
    if let Some(pos) = pos {
        create_or_extend_raid(server, eid, pos);
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.raid_omen_position = None;
    }
}

/// The effect id of `minecraft:raid_omen` (34) — `mc_rules` registry.
pub fn raid_omen_effect_id() -> u16 {
    mc_rules::effects::MobEffect::from_name("minecraft:raid_omen")
        .map(|e| e.id)
        .unwrap_or(34)
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// The `RaidId`-carrying spawn path: `EntityType.create(level, EVENT)` with
/// the raid's own finalize (no patrol-leader roll — `EVENT` is excluded by
/// `PatrollingMonster.finalizeSpawn`).
fn spawn_raid_member(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: BlockPos,
    raid_id: i32,
    wave: i32,
    enchant_odds: f32,
) -> Option<i32> {
    let feet = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 1.0, pos.z as f64 + 0.5);
    let eid = crate::mobs::spawn_mob_with_reason(server, level, name, feet, "raid")?;
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        // `finalizeSpawn(..., EVENT, null)` → `Raider.finalizeSpawn` ->
        // `setCanJoinRaid(!isWitch || reason != NATURAL)` = true for EVENT.
        illager::finalize_spawn(mob, false);
        if let Some(r) = raider_mut(mob) {
            r.can_join_raid = true;
        }
        mob.persistence_required = true;
    }
    // `applyRaidBuffs(level, wave, false)` (`Raid`): the main-hand
    // axe/crossbow comes from `finalize_spawn`, then the per-type override
    // rolls the raid enchantment providers.
    apply_raid_buffs(server, level, eid, raid_id, wave, enchant_odds);
    Some(eid)
}

/// `LootRng` over the raider's own `Entity.random` stream — the `random`
/// argument `applyRaidBuffs` hands `enchantItemFromProvider`
/// (`Vindicator`, `Pillager`).
struct EntityLootRng<'a>(&'a mut mc_random::GameRng);

impl mc_loot::LootRng for EntityLootRng<'_> {
    fn next_f32(&mut self) -> f32 {
        self.0.next_f32()
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        self.0.next_int(bound)
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// `Raid.joinRaid`'s `raider.applyRaidBuffs(level, groupNumber, false)`
/// (`Raid`) — `Raider.applyRaidBuffs(ServerLevel, int wave, boolean)`: the
/// empty base (`Raider`) with the `Vindicator`
/// (`Vindicator`) and `Pillager` (`Pillager`)
/// overrides; `Evoker`, `Witch` (`Witch`) and
/// `Ravager` (`Ravager`) have empty overrides.
///
/// Both overrides draw `this.random.nextFloat() <= raid.getEnchantOdds()` and
/// then `EnchantmentHelper.enchantItemFromProvider` with one of the
/// `VanillaEnchantmentProviders.RAID_*` entries. The provider write replaces
/// the main-hand stack (the vindicator builds a fresh `IRON_AXE`, the pillager
/// enchants the crossbow it already holds).
pub fn apply_raid_buffs(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    raid_id: i32,
    wave: i32,
    enchant_odds: f32,
) {
    let (kind, pos) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (mob.type_name(), block_pos_of(e.pos))
    };
    let num_normal = num_groups("normal");
    let num_easy = num_groups("easy");
    // `w1 > raid.getNumGroups(Difficulty.NORMAL)` (vindicator) /
    // `w1 > getNumGroups(NORMAL)` → POST_WAVE_5, `> getNumGroups(EASY)` →
    // POST_WAVE_3 (pillager).
    let provider = match kind {
        "minecraft:vindicator" => Some(if wave > num_normal {
            "minecraft:raid/vindicator_post_wave_5"
        } else {
            "minecraft:raid/vindicator"
        }),
        "minecraft:pillager" => {
            if wave > num_normal {
                Some("minecraft:raid/pillager_post_wave_5")
            } else if wave > num_easy {
                Some("minecraft:raid/pillager_post_wave_3")
            } else {
                // `provider == null` → no enchantment at all, even on a hit.
                None
            }
        }
        _ => return,
    };
    let _ = raid_id;
    // `boolean shouldEnchant = this.random.nextFloat() <= raid.getEnchantOdds();`
    let should_enchant = {
        let Some(rng) = server.entity_random(eid) else { return };
        rng.next_f32() <= enchant_odds
    };
    if !should_enchant {
        return;
    }
    let Some(provider) = provider else { return };
    // `level.getCurrentDifficultyAt(this.blockPosition())`'s
    // `getSpecialMultiplier` (`DifficultyInstance`).
    let special_multiplier =
        spawning::difficulty_instance(server, level, pos).special_multiplier();
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    // The provider's `random` argument is the raider's own stream.
    let mut rng = EntityLootRng(&mut e.random);
    let slot = beichen_player::entity::living::SLOT_MAINHAND;
    let mut stack = mob.living.equipment[slot].clone();
    mc_loot::enchant_item_from_provider(&mut stack, provider, special_multiplier, &mut rng);
    mob.living.equipment[slot] = stack;
}

fn block_pos_of(pos: Vec3) -> BlockPos {
    BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32)
}

fn dist_sqr(a: BlockPos, b: BlockPos) -> f64 {
    let dx = (a.x - b.x) as f64;
    let dy = (a.y - b.y) as f64;
    let dz = (a.z - b.z) as f64;
    dx * dx + dy * dy + dz * dz
}

/// `Level.hasChunkAt` (`Level`) — the port keeps only fully
/// generated chunks, so residency is the check.
fn chunk_loaded(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    server
        .level(level)
        .world
        .chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))
        .is_some()
}

fn chunks_at(server: &beichen_state::ServerState, level: LevelId, x0: i32, z0: i32, x1: i32, z1: i32) -> bool {
    let c0 = ChunkPos::new(x0 >> 4, z0 >> 4);
    let c1 = ChunkPos::new(x1 >> 4, z1 >> 4);
    for cx in c0.x..=c1.x {
        for cz in c0.z..=c1.z {
            if server.level(level).world.chunk(ChunkPos::new(cx, cz)).is_none() {
                return false;
            }
        }
    }
    true
}

/// `Level.getHeight(Heightmap.Types.WORLD_SURFACE, x, z)` (`Level`)
/// — `ChunkAccess.getHeight` is `firstAvailable - 1`, the `Level` wrapper adds
/// the 1 back, so the height is the first-available row (the feet row).
fn world_surface_y(server: &beichen_state::ServerState, level: LevelId, x: i32, z: i32) -> i32 {
    server
        .level(level)
        .world
        .chunk(ChunkPos::new(x >> 4, z >> 4))
        .map(|c| c.chunk.surface_first_available((x & 15) as usize, (z & 15) as usize))
        .unwrap_or(server.level(level).spec.min_y)
}

/// `SpawnPlacementTypes.ON_GROUND.isSpawnPositionOk` for the ravager: a solid
/// spawnable top face below and two replaceable blocks at the feet/head
/// (`SpawnPlacementTypes`).
fn spawn_position_ok(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let world = &server.level(level).world;
    let below = world.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z));
    let feet = world.block_state(pos);
    let head = world.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z));
    below.physics().solid && feet.physics().replaceable && head.physics().replaceable
}

/// `level.getBlockState(spawnPos.below()).is(Blocks.SNOW) && level
/// .getBlockState(spawnPos).isAir()` (`Raid`).
fn snow_over_air(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let world = &server.level(level).world;
    world.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z)).block().name()
        == "minecraft:snow_block"
        && world.block_state(pos).block().name() == "minecraft:air"
}

fn num(tag: &Compound, key: &str) -> Option<f64> {
    match tag.get(key)? {
        Tag::Byte(v) => Some(*v as f64),
        Tag::Short(v) => Some(*v as f64),
        Tag::Int(v) => Some(*v as f64),
        Tag::Long(v) => Some(*v as f64),
        Tag::Float(v) => Some(*v as f64),
        Tag::Double(v) => Some(*v),
        _ => None,
    }
}

fn bool_of(tag: &Compound, key: &str) -> Option<bool> {
    match tag.get(key)? {
        Tag::Byte(v) => Some(*v != 0),
        _ => None,
    }
}

fn read_block_pos(tag: &Tag) -> Option<BlockPos> {
    match tag {
        Tag::IntArray(v) if v.len() == 3 => Some(BlockPos::new(v[0], v[1], v[2])),
        Tag::List(list) => {
            if list.len() != 3 {
                return None;
            }
            let mut out = [0i32; 3];
            for (i, t) in list.iter().enumerate() {
                match t {
                    Tag::Int(v) => out[i] = *v,
                    _ => return None,
                }
            }
            Some(BlockPos::new(out[0], out[1], out[2]))
        }
        _ => None,
    }
}

/// `UUIDUtil.uuidToIntArray` (`UUIDUtil`).
fn uuid_int_array(uuid: Uuid) -> Vec<i32> {
    let (hi, lo) = uuid.as_u64_pair();
    vec![
        (hi >> 32) as i32,
        hi as i32,
        (lo >> 32) as i32,
        lo as i32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raider_type_table_matches_vanilla() {
        // `Raid.RaiderType` (`Raid`).
        assert_eq!(RaiderType::Vindicator.spawns_per_wave(), [0, 0, 2, 0, 1, 4, 2, 5]);
        assert_eq!(RaiderType::Evoker.spawns_per_wave(), [0, 0, 0, 0, 0, 1, 1, 2]);
        assert_eq!(RaiderType::Pillager.spawns_per_wave(), [0, 4, 3, 3, 4, 4, 4, 2]);
        assert_eq!(RaiderType::Witch.spawns_per_wave(), [0, 0, 0, 0, 3, 0, 0, 1]);
        assert_eq!(RaiderType::Ravager.spawns_per_wave(), [0, 0, 0, 1, 0, 1, 0, 2]);
    }

    #[test]
    fn num_groups_per_difficulty() {
        assert_eq!(num_groups("peaceful"), 0);
        assert_eq!(num_groups("easy"), 3);
        assert_eq!(num_groups("normal"), 5);
        assert_eq!(num_groups("hard"), 7);
    }

    #[test]
    fn raid_nbt_round_trip() {
        let mut raid = Raid::new(7, BlockPos::new(10, 70, -20), "normal", 42);
        raid.started = true;
        raid.ticks_active = 99;
        raid.raid_omen_level = 3;
        raid.groups_spawned = 2;
        raid.total_health = 12.5;
        raid.status = RaidStatus::Victory;
        raid.add_hero_of_the_village(Uuid::from_u128(0x1234_5678_9abc_def0));
        let tag = raid.to_nbt();
        let back = Raid::from_nbt(7, &tag, 42).expect("round-trip parses");
        assert!(back.started);
        assert_eq!(back.ticks_active, 99);
        assert_eq!(back.raid_omen_level, 3);
        assert_eq!(back.groups_spawned, 2);
        assert_eq!(back.total_health, 12.5);
        assert_eq!(back.status, RaidStatus::Victory);
        assert_eq!(back.center, BlockPos::new(10, 70, -20));
        assert_eq!(back.heroes_of_the_village.len(), 1);
        assert_eq!(
            Tag::Compound(back.to_nbt()).to_snbt(),
            Tag::Compound(tag).to_snbt()
        );
    }

    #[test]
    fn raids_state_nbt_round_trip() {
        let mut state = RaidsState::new();
        state.raids.insert(3, Raid::new(3, BlockPos::new(1, 2, 3), "hard", 1));
        state.next_id = 9;
        state.tick = 400;
        let tag = state.to_nbt();
        let back = RaidsState::from_nbt(&tag, 1).expect("parses");
        assert_eq!(back.next_id, 9);
        assert_eq!(back.tick, 400);
        assert_eq!(back.raids.len(), 1);
        assert_eq!(back.raids.values().next().unwrap().num_groups, 7);
    }

    #[test]
    fn boss_bonus_spawn_rules() {
        // `getPotentialBonusSpawns` (`Raid`) — evokers never get
        // a bonus; witches only from wave 3 except 4; ravagers only on a bonus
        // wave above easy.
        let mut raid = Raid::new(1, BlockPos::ZERO, "hard", 7);
        for _ in 0..20 {
            assert_eq!(raid.potential_bonus_spawns(RaiderType::Evoker, 5, "hard", true), 0);
            assert_eq!(raid.potential_bonus_spawns(RaiderType::Witch, 2, "hard", true), 0);
            assert_eq!(raid.potential_bonus_spawns(RaiderType::Witch, 4, "hard", true), 0);
            assert!(raid.potential_bonus_spawns(RaiderType::Ravager, 5, "hard", true) <= 1);
            assert_eq!(raid.potential_bonus_spawns(RaiderType::Ravager, 5, "easy", true), 0);
        }
    }
}

// ---------------------------------------------------------------------------
// `/raid` hooks (RaidCommand)
// ---------------------------------------------------------------------------

/// The figures `/raid check` prints (RaidCommand.check).
pub struct RaidReport {
    pub groups_spawned: i32,
    pub omen_level: i32,
    pub raiders_alive: i32,
    pub health_alive: f32,
    pub total_health: f32,
}

/// `Raid.getRaidOmenLevel` (Raid).
pub fn omen_level(server: &mut beichen_state::ServerState, level: LevelId, id: i32) -> Option<i32> {
    with_raid_mut(server, level, id, |raid, _| raid.raid_omen_level())
}

/// `Raid.setRaidOmenLevel` (Raid), applied to the level's stored raid.
pub fn set_omen_level(server: &mut beichen_state::ServerState, level: LevelId, id: i32, omen: i32) {
    if let Some(r) = state(server, level).get_mut(id) {
        r.raid_omen_level = omen;
    }
}

/// `RaidCommand.check`'s counts for raid `id`.
pub fn report(server: &mut beichen_state::ServerState, level: LevelId, id: i32) -> Option<RaidReport> {
    with_raid_mut(server, level, id, |raid, server| RaidReport {
        groups_spawned: raid.groups_spawned(),
        omen_level: raid.raid_omen_level(),
        raiders_alive: raid.total_raiders_alive(),
        health_alive: raid.health_of_living_raiders(server),
        total_health: raid.total_health(),
    })
}

/// `Raid.stop` (`RaidCommand.stop`).
pub fn stop(server: &mut beichen_state::ServerState, level: LevelId, id: i32) {
    with_raid_mut(server, level, id, |raid, server| raid.stop(server.players()));
}

/// Every raider of raid `id` (`Raid.getAllRaiders`), for `/raid glow`.
pub fn raider_eids(server: &mut beichen_state::ServerState, level: LevelId, id: i32) -> Vec<i32> {
    with_raid_mut(server, level, id, |raid, _| raid.group_raiders().values().flatten().copied().collect())
        .unwrap_or_default()
}

/// `RaidCommand.spawnLeader`: a pillager that is a patrol leader wearing the
/// ominous banner. The banner goes on after `finalize_spawn` so the leader state
/// it creates is the one that gets the flag.
pub fn spawn_leader(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3) -> Option<i32> {
    let eid = crate::mobs::spawn_mob_with_reason(server, level, "minecraft:pillager", pos, "command")?;
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        illager::finalize_spawn(mob, false);
        if let Some(r) = raider_mut(mob) {
            r.patrol_leader = true;
        }
        if let Some(banner) = ominous_banner_item() {
            mob.living.equipment[beichen_player::entity::living::SLOT_HEAD] = banner;
        }
    }
    Some(eid)
}

#[cfg(test)]
mod raid_centre_tests {
    use super::*;

    #[test]
    fn a_negative_village_mean_floors_instead_of_truncating() {
        // `posTotals.scale(1.0 / count)` then `BlockPos.containing` (`Raids`): -7 / 2 is -3.5, which floors to -4.
        let c = raid_center_of([-7, 6, -7], 2);
        assert_eq!((c.x, c.y, c.z), (-4, 3, -4));
    }

    #[test]
    fn a_positive_village_mean_floors_the_plain_average() {
        // 7 / 3 is 2.33, which floors to 2 (`Raids`).
        let c = raid_center_of([7, 9, 0], 3);
        assert_eq!((c.x, c.y, c.z), (2, 3, 0));
    }
}
