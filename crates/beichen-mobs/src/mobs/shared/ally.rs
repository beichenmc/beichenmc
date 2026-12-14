//! `Entity.isAlliedTo` (`Entity`) as a per-tick table for the
//! mob AI candidate scans: `TargetGoal.canContinueToUse` (`TargetGoal`)
//! and the combat `TargetingConditions.test` (`TargetingConditions`)
//! refuse a target the attacker is allied with, and `TamableAnimal`'s override
//! (`TamableAnimal`) makes a pet allied with its owner and with
//! everyone its owner is allied with (the owner's teammates).
//!
//! The AI snapshot records only scoreboard members and entities with special
//! ally rules. Ordinary mobs need no entry, UUID formatting or scoreboard
//! lookup. Per-candidate checks use entity ids and snapshot-local team keys.

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use crate::entities::scoreboard_name;
use beichen_state::level::LevelId;
use beichen_state::scoreboard::Scoreboard;
use rustc_hash::FxHashMap;
use uuid::Uuid;

/// `EntityTypes.PLAYER` protocol id, for root-owner type lookups.
pub fn player_type_id() -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:player").unwrap_or(0) as u16
}

/// One entity's ally inputs, resolved for the whole tick.
#[derive(Clone, Copy, Debug, Default)]
struct AllyEntry {
    /// Its own team or, for a tamed animal without a team, its owner's team
    /// (`TamableAnimal.getTeam`, `TamableAnimal`). 0 = no team.
    team: usize,
    /// `OwnableEntity.getRootOwner` (`OwnableEntity`) for Vex or a
    /// tamed animal. The current pet representation resolves only players.
    root_owner: Option<(i32, u16)>,
    tamed: bool,
    /// `Allay`'s `LIKED_PLAYER` memory, resolved in this level (`Allay`).
    liked_player: Option<i32>,
}

/// The `#minecraft:illager` entity-type tag (`AbstractIllager.considersEntityAsAlly`
/// checks `ILLAGER_FRIENDS`, which is exactly this tag, `tags/entity_type/
/// illager_friends.json`).
fn is_illager_type_id(type_id: u16) -> bool {
    type_id_of::ILLAGER_IDS.contains(&type_id)
}

mod type_id_of {
    use std::sync::LazyLock;

    /// Protocol ids of `#minecraft:illager` (`tags/entity_type/illager.json`):
    /// evoker, illusioner, pillager, vindicator.
    pub static ILLAGER_IDS: LazyLock<[u16; 4]> = LazyLock::new(|| {
        [
            "minecraft:evoker",
            "minecraft:illusioner",
            "minecraft:pillager",
            "minecraft:vindicator",
        ]
        .map(|n| mc_data::registry::protocol_id("minecraft:entity_type", n).unwrap_or(0) as u16)
    });
    pub static EVOKER: LazyLock<u16> =
        LazyLock::new(|| mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:evoker").unwrap_or(0) as u16);
    pub static VEX: LazyLock<u16> =
        LazyLock::new(|| mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:vex").unwrap_or(0) as u16);
}

/// True when `entity` can produce an [`AllyEntry`] even with no scoreboard teams
/// (tamed pet, owned vex, or liked-player allay).
#[inline]
pub fn entity_may_have_ally(entity: &NonPlayerEntity) -> bool {
    let EntData::Mob(mob) = &entity.data else {
        return false;
    };
    matches!(
        mob.variant,
        MobVariant::Wolf { tame: true, owner: Some(_), .. }
            | MobVariant::Cat { tame: true, owner: Some(_), .. }
            | MobVariant::Parrot { tame: true, owner: Some(_), .. }
            | MobVariant::Vex { owner: Some(_), .. }
            | MobVariant::Allay { liked_player: Some(_), .. }
    )
}

/// Sparse ally inputs collected with the AI snapshot.
#[derive(Default)]
pub struct AllyTable {
    entries: FxHashMap<i32, AllyEntry>,
    entity_teams: FxHashMap<Uuid, usize>,
}

impl AllyTable {
    pub fn begin(&mut self, server: &beichen_state::ServerState, level: LevelId) {
        self.entries.clear();
        self.entity_teams.clear();
        let names = server.players().scoreboard.member_names();
        if names.len() == 0 {
            return;
        }
        // `Entity.getScoreboardName()` uses the canonical lowercase hyphenated
        // UUID, not other spellings accepted by the command parser.
        for name in names.filter(|name| name.len() == 36) {
            if let Ok(uuid) = Uuid::parse_str(name)
                && uuid.hyphenated().encode_lower(&mut Uuid::encode_buffer()) == name
            {
                self.entity_teams.insert(uuid, team_key(&server.players().scoreboard, name));
            }
        }
        for player in server.players().players.values().filter(|p| p.level == level) {
            let team = team_key(&server.players().scoreboard, &player.identity.name);
            if team != 0 {
                self.entries.insert(player.eid, AllyEntry { team, ..AllyEntry::default() });
            }
        }
    }

    #[inline]
    pub fn has_entity_teams(&self) -> bool {
        !self.entity_teams.is_empty()
    }

    #[inline]
    pub fn record_entity(&mut self, server: &beichen_state::ServerState, entity: &NonPlayerEntity) {
        let has_teams = !self.entity_teams.is_empty();
        // Fast path: when no scoreboard teams exist on entities, only tamed pets,
        // owned vexes, and liked-player allays can ever produce an AllyEntry.
        if !has_teams {
            let EntData::Mob(mob) = &entity.data else {
                return;
            };
            if !matches!(
                mob.variant,
                MobVariant::Wolf { tame: true, owner: Some(_), .. }
                    | MobVariant::Cat { tame: true, owner: Some(_), .. }
                    | MobVariant::Parrot { tame: true, owner: Some(_), .. }
                    | MobVariant::Vex { owner: Some(_), .. }
                    | MobVariant::Allay { liked_player: Some(_), .. }
            ) {
                return;
            }
        }
        let mut entry = AllyEntry::default();
        if has_teams {
            entry.team = self.entity_teams.get(&entity.uuid).copied().unwrap_or_default();
        }
        if let EntData::Mob(mob) = &entity.data {
            match &mob.variant {
                MobVariant::Wolf { tame: true, owner: Some(owner), .. }
                | MobVariant::Cat { tame: true, owner: Some(owner), .. }
                | MobVariant::Parrot { tame: true, owner: Some(owner), .. } => {
                    if let Some(owner) = level_player(server, entity.level, owner) {
                        entry.root_owner = Some((owner, player_type_id()));
                        entry.tamed = true;
                        if entry.team == 0 {
                            entry.team = self.entry(owner).team;
                        }
                    }
                }
                MobVariant::Vex { owner: Some(owner), .. } => {
                    entry.root_owner = vex_root_owner(server, entity.level, *owner);
                }
                MobVariant::Allay { liked_player: Some(player), .. } => {
                    entry.liked_player = level_player(server, entity.level, player);
                }
                _ => {}
            }
        }
        if entry.team != 0 || entry.root_owner.is_some() || entry.liked_player.is_some() {
            self.entries.insert(entity.eid, entry);
        }
    }

    fn entry(&self, eid: i32) -> AllyEntry {
        self.entries.get(&eid).copied().unwrap_or_default()
    }

    /// `Entity.isAlliedTo` (`Entity`):
    /// `this == other || considersEntityAsAlly(other) || other.considersEntityAsAlly(this)`.
    pub fn allied(&self, a: i32, a_type: u16, b: i32, b_type: u16) -> bool {
        if a == b {
            return true;
        }
        let a_entry = self.entry(a);
        let b_entry = self.entry(b);
        self.considers((a, a_type, a_entry), (b, b_type, b_entry))
            || self.considers((b, b_type, b_entry), (a, a_type, a_entry))
    }

    /// `Entity.considersEntityAsAlly` (`Entity`) and the
    /// `TamableAnimal`, `AbstractIllager`, `Evoker` and `Allay` overrides.
    fn considers(
        &self,
        (this, this_type, t): (i32, u16, AllyEntry),
        (other, other_type, o): (i32, u16, AllyEntry),
    ) -> bool {
        // The tame animal delegates to its owner instead of using its own
        // team for this direction (`TamableAnimal`).
        if t.tamed && let Some((root, _)) = t.root_owner {
            return root == other || same_team(self.entry(root).team, o.team);
        }
        if is_illager_type_id(this_type) {
            if considers_illager(t.team, o.team, other_type) {
                return true;
            }
            // `Evoker`: a vex whose root owner is the evoker or
            // an illager ally of it.
            return this_type == *type_id_of::EVOKER
                && other_type == *type_id_of::VEX
                && o.root_owner.is_some_and(|(root, root_type)| {
                    root == this || considers_illager(t.team, self.entry(root).team, root_type)
                });
        }
        // `Allay`: the liked player, or the base team rule.
        t.liked_player == Some(other) || same_team(t.team, o.team)
    }
}

/// `Team.isAlliedTo` (`Team`) uses identity. Every key is collected
/// from the same immutable scoreboard before publishing the snapshot. These
/// addresses are only compared within that snapshot and never dereferenced.
fn team_key(scoreboard: &Scoreboard, name: &str) -> usize {
    scoreboard.team_of(name).map_or(0, |(_, team)| std::ptr::from_ref(team).addr())
}

fn same_team(a: usize, b: usize) -> bool {
    a != 0 && a == b
}

/// `AbstractIllager`: the base team rule or the illager tag if
/// neither side has a team.
fn considers_illager(team: usize, other_team: usize, other_type: u16) -> bool {
    same_team(team, other_team) || (team == 0 && other_team == 0 && is_illager_type_id(other_type))
}

fn level_player(server: &beichen_state::ServerState, level: LevelId, uuid: &Uuid) -> Option<i32> {
    let &eid = server.players().player_uuid_index.get(uuid)?;
    server.players().players.get(&eid).filter(|p| p.level == level).map(|_| eid)
}

/// `Vex.getOwnerReference` (`Vex`) stores the summoner's id.
/// Walk only for owned vexes; the bound also terminates any owner cycle.
fn vex_root_owner(server: &beichen_state::ServerState, level: LevelId, owner: i32) -> Option<(i32, u16)> {
    let entities = server.entities_of(level);
    let live = |id| entities.get(id).filter(|e| !e.removed);
    let mut current = live(owner)?;
    for depth in 1..=16 {
        let EntData::Mob(mob) = &current.data else {
            let ty = mc_data::registry::protocol_id("minecraft:entity_type", current.kind.type_name()).unwrap_or(0);
            return Some((current.eid, ty as u16));
        };
        match &mob.variant {
            MobVariant::Vex { owner: Some(next), .. } => {
                if let Some(next) = live(*next) {
                    current = next;
                    continue;
                }
            }
            MobVariant::Wolf { owner: Some(owner), .. }
            | MobVariant::Cat { owner: Some(owner), .. }
            | MobVariant::Parrot { owner: Some(owner), .. } => {
                if let Some(owner) = level_player(server, level, owner) {
                    return (depth < 16).then(|| (owner, player_type_id()));
                }
            }
            _ => {}
        }
        return Some((current.eid, mob.type_id()));
    }
    None
}

/// The team a scoreboard name is on, as an owned name (`Entity.getTeam`'s own half).
fn team_name_of(server: &beichen_state::ServerState, eid: i32) -> Option<String> {
    let name = scoreboard_name(server, eid)?;
    server.players().scoreboard.team_of(&name).map(|(team, _)| team.to_owned())
}

/// `Entity.isAlliedTo(other)` for one attacker and one victim, on demand (`Entity`). The sweep
/// (`Player.doSweepAttack`, `Player`) runs in packet handling, outside the per-tick table, so this
/// resolves the pair directly: the same team (`TamableAnimal.getTeam` falls back to the owner's team,
/// `TamableAnimal`), or the victim is a tamed animal whose owner is the attacker or shares its team
/// (`TamableAnimal.considersEntityAsAlly`, with the owner's base rule).
pub fn sweep_allied(server: &beichen_state::ServerState, attacker: i32, victim: i32) -> bool {
    if attacker == victim {
        return true;
    }
    let attacker_team = team_name_of(server, attacker);
    let owner = tame_owner_player(server, victim);
    // `this.getTeam()` of the victim: its own team, else the owner's (a tame animal only).
    let victim_team = team_name_of(server, victim).or_else(|| owner.and_then(|o| team_name_of(server, o)));
    if attacker_team.is_some() && attacker_team == victim_team {
        return true;
    }
    // `other.considersEntityAsAlly(attacker)`: the owner is the attacker, or the owner shares its team with it.
    if let Some(owner) = owner {
        if owner == attacker {
            return true;
        }
        let owner_team = team_name_of(server, owner);
        return owner_team.is_some() && owner_team == attacker_team;
    }
    false
}

/// The online player who owns the tamed wolf, cat or parrot `eid` (`TamableAnimal.getOwner`); `None` for an untamed or
/// ownerless animal, or an owner that is not online.
fn tame_owner_player(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let mob = mob_of(server, eid)?;
    match &mob.variant {
        MobVariant::Wolf { tame: true, owner: Some(uuid), .. }
        | MobVariant::Cat { tame: true, owner: Some(uuid), .. }
        | MobVariant::Parrot { tame: true, owner: Some(uuid), .. } => server
            .players().players
            .iter()
            .find(|(_, p)| p.identity.uuid == *uuid)
            .map(|(id, _)| *id),
        _ => None,
    }
}

fn mob_of(server: &beichen_state::ServerState, eid: i32) -> Option<&MobData> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}
