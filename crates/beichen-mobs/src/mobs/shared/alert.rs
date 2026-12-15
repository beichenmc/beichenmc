//! `HurtByTargetGoal.alertOthers` (`HurtByTargetGoal`) and
//! `ZombifiedPiglin.alertOthers` (`ZombifiedPiglin`): when a mob is
//! hurt, mobs of its class nearby take the attacker as their target, unless they
//! already have a target or are allied with the attacker.

use mc_ai::AlertRecipients;
use mc_data::math::{Aabb, Vec3};
use uuid::Uuid;

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::entities::scoreboard_name;

use crate::mobs::set_mob_target;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `getEntitiesOfClass(this.mob.getClass(), …)`: a `Zombie` alerter reaches every
/// `Zombie` subclass; every other alerter reaches its own class only.
fn in_alert_class(alerter: &str, other: &str) -> bool {
    if alerter == "minecraft:zombie" {
        matches!(
            other,
            "minecraft:zombie"
                | "minecraft:husk"
                | "minecraft:drowned"
                | "minecraft:frostbite"
                | "minecraft:zombie_villager"
                | "minecraft:zombified_piglin"
        )
    } else {
        alerter == other
    }
}

/// `#minecraft:illager`, the tag `AbstractIllager.considersEntityAsAlly` checks.
fn is_illager_type(name: &str) -> bool {
    matches!(
        name,
        "minecraft:evoker" | "minecraft:illusioner" | "minecraft:pillager" | "minecraft:vindicator"
    )
}

/// `AABB.unitCubeFromLowerCorner(origin).inflate(h, v, h)`, the search box.
fn search_box(origin: Vec3, (h, v): (f64, f64)) -> Aabb {
    Aabb {
        min_x: origin.x - h,
        min_y: origin.y - v,
        min_z: origin.z - h,
        max_x: origin.x + 1.0 + h,
        max_y: origin.y + 1.0 + v,
        max_z: origin.z + 1.0 + h,
    }
}

/// Bounding box of a body standing with its feet at `feet`.
fn body_box(feet: Vec3, width: f64, height: f64) -> Aabb {
    let half = width / 2.0;
    Aabb {
        min_x: feet.x - half,
        min_y: feet.y,
        min_z: feet.z - half,
        max_x: feet.x + half,
        max_y: feet.y + height,
        max_z: feet.z + half,
    }
}

/// `TamableAnimal` view of a wolf, cat, or parrot: `(tame, owner uuid)`.
fn tamable(mob: &MobData) -> Option<(bool, Option<Uuid>)> {
    match &mob.variant {
        MobVariant::Wolf { tame, owner, .. }
        | MobVariant::Cat { tame, owner, .. }
        | MobVariant::Parrot { tame, owner, .. } => Some((*tame, *owner)),
        _ => None,
    }
}

fn mob_of(server: &beichen_state::ServerState, eid: i32) -> Option<&MobData> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}

/// The online player with `uuid`, the way `TamableAnimal.getOwner` resolves it.
fn player_eid(server: &beichen_state::ServerState, uuid: Uuid) -> Option<i32> {
    server
        .players().players
        .iter()
        .find(|(_, p)| p.identity.uuid == uuid)
        .map(|(eid, _)| *eid)
}

/// `OwnableEntity.getOwner()` as an entity id. A tamed animal resolves its owner
/// uuid to an online player; a vex stores its owner's eid. Everything else owns nothing.
fn owner_eid(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let mob = mob_of(server, eid)?;
    if let Some((_, owner)) = tamable(mob) {
        return owner.and_then(|uuid| player_eid(server, uuid));
    }
    match &mob.variant {
        MobVariant::Vex { owner: Some(owner), .. } if mob_of(server, *owner).is_some() => {
            Some(*owner)
        }
        _ => None,
    }
}

/// `OwnableEntity.getRootOwner` (`OwnableEntity`): the end of the owner
/// chain. `None` when there is no owner or the chain loops back on itself.
fn root_owner(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let mut seen = vec![eid];
    let mut root = owner_eid(server, eid)?;
    loop {
        if seen.contains(&root) {
            return None;
        }
        seen.push(root);
        match owner_eid(server, root) {
            Some(next) => root = next,
            None => return Some(root),
        }
    }
}

/// `Entity.getTeam()`: the entity's own scoreboard team. A tamed animal without one
/// uses its root owner's team (`TamableAnimal`).
fn team_of(server: &beichen_state::ServerState, eid: i32) -> Option<String> {
    if let Some(name) = scoreboard_name(server, eid) {
        if let Some((team, _)) = server.players().scoreboard.team_of(&name) {
            return Some(team.to_owned());
        }
    }
    match tamable(mob_of(server, eid)?) {
        Some((true, _)) => team_of(server, root_owner(server, eid)?),
        _ => None,
    }
}

/// `Entity.getEyePosition()` (`Entity.getEyeY` is `position().y + getEyeHeight()`): the feet
/// position raised by the entity's eye height. A mob uses its own eye height, everything
/// else `height * 0.85` (`EntityDimensions.defaultEyeHeight`).
fn eye_pos(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        // `Entity.getEyeHeight()` follows the current pose (sneak 1.27, swim 0.4, sleep 0.2).
        return Some(Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z));
    }
    let e = server.entity_of(eid)?;
    let feet = e.feet_pos();
    let eye = match &e.data {
        EntData::Mob(m) => f64::from(m.eye_height()),
        _ => f64::from(e.kind.dims().1) * 0.85,
    };
    Some(Vec3::new(feet.x, feet.y + eye, feet.z))
}

/// `LivingEntity.hasLineOfSight(target)` (`LivingEntity`): the same level,
/// the eye-to-eye segment within 128 blocks, and no collider block in the way.
pub fn has_line_of_sight(server: &beichen_state::ServerState, from_eid: i32, to_eid: i32) -> bool {
    let level_of = |eid: i32| {
        if server.players().players.contains_key(&eid) {
            server.player_level(eid)
        } else {
            server.entity_level(eid)
        }
    };
    let level = level_of(from_eid);
    if level != level_of(to_eid) {
        return false;
    }
    let (Some(from), Some(to)) = (eye_pos(server, from_eid), eye_pos(server, to_eid)) else {
        return false;
    };
    let dist_sq = (to.x - from.x).powi(2) + (to.y - from.y).powi(2) + (to.z - from.z).powi(2);
    if dist_sq > 128.0 * 128.0 {
        return false;
    }
    let world = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
    mc_physics::clip_blocks(from, to, &world, mc_physics::ShapeMode::Collider, mc_physics::FluidMode::None)
        .is_none()
}

/// `Entity.considersEntityAsAlly` base rule (`Entity`): both entities
/// are on the same team.
fn shares_team(server: &beichen_state::ServerState, a: i32, b: i32) -> bool {
    let Some(team) = team_of(server, a) else {
        return false;
    };
    team_of(server, b).as_deref() == Some(team.as_str())
}

/// `AbstractIllager.considersEntityAsAlly` (`AbstractIllager`): the base
/// rule, or any illager when neither side is on a team.
fn illager_ally(server: &beichen_state::ServerState, this: i32, other: i32) -> bool {
    shares_team(server, this, other)
        || (mob_of(server, other).is_some_and(|m| is_illager_type(m.type_name()))
            && team_of(server, this).is_none()
            && team_of(server, other).is_none())
}

/// `Evoker.considersEntityAsAlly`: itself, the illager rule, and a vex whose root
/// owner is this evoker or an illager ally of it.
fn evoker_ally(server: &beichen_state::ServerState, this: i32, other: i32) -> bool {
    if other == this || illager_ally(server, this, other) {
        return true;
    }
    let is_vex = matches!(
        mob_of(server, other).map(|m| &m.variant),
        Some(MobVariant::Vex { .. })
    );
    is_vex
        && root_owner(server, other)
            .is_some_and(|root| root == this || illager_ally(server, this, root))
}

/// `Entity.considersEntityAsAlly(other)`, for the kinds that override it. Players and
/// every other kind use the base team rule.
fn considers(server: &beichen_state::ServerState, this: i32, other: i32) -> bool {
    let Some(mob) = mob_of(server, this) else {
        return shares_team(server, this, other);
    };
    if let Some((true, _)) = tamable(mob) {
        // TamableAnimal.considersEntityAsAlly (TamableAnimal).
        return match root_owner(server, this) {
            Some(root) => root == other || considers(server, root, other),
            None => shares_team(server, this, other),
        };
    }
    match mob.type_name() {
        "minecraft:evoker" => evoker_ally(server, this, other),
        "minecraft:illusioner" | "minecraft:pillager" | "minecraft:vindicator" => {
            illager_ally(server, this, other)
        }
        _ => shares_team(server, this, other),
    }
}

/// `Entity.isAlliedTo` (`Entity`).
pub fn is_allied_to(server: &beichen_state::ServerState, a: i32, b: i32) -> bool {
    a == b || considers(server, a, b) || considers(server, b, a)
}

/// The subclass `alertOther` override (`HurtByTargetGoal`): `PolarBear`'s
/// adult-only filter (`PolarBear`) and `Panda`'s aggressive-only filter
/// (`Panda`). Plain alerters take every candidate.
fn recipient_accepts(recipients: AlertRecipients, other: &MobData) -> bool {
    match recipients {
        AlertRecipients::Any => true,
        AlertRecipients::Adults => !crate::mobs::mob_is_baby(other),
        AlertRecipients::Aggressive => other.ai.state.aggressive,
        // The bee's line-of-sight gate is per alerter, checked in `alert_targets`.
        AlertRecipients::AlerterSeesAttacker => true,
    }
}

/// Entity ids that `alertOthers` retargets, in entity-store order.
fn alert_targets(
    server: &beichen_state::ServerState,
    eid: i32,
    target: i32,
    radius: (f64, f64),
    ignore: Option<u16>,
    recipients: AlertRecipients,
) -> Vec<i32> {
    let level = server.entity_level(eid);
    let Some(alerter) = server.entity_of(eid) else {
        return Vec::new();
    };
    let EntData::Mob(mob) = &alerter.data else {
        return Vec::new();
    };
    // `BeeHurtByOtherGoal.alertOther` (`Bee`): nobody is told unless the alerter
    // sees the attacker.
    if recipients == AlertRecipients::AlerterSeesAttacker && !has_line_of_sight(server, eid, target) {
        return Vec::new();
    }
    let class = mob.type_name();
    let search = search_box(alerter.feet_pos(), radius);
    // A tamed-animal alerter only wakes mobs with the same owner
    // (`HurtByTargetGoal`).
    let alerter_owner = tamable(mob).is_some().then(|| owner_eid(server, eid));

    let mut out = Vec::new();
    for other in server.level(level).entities.iter() {
        if other.eid == eid || other.removed {
            continue;
        }
        let EntData::Mob(other_mob) = &other.data else {
            continue;
        };
        let name = other_mob.type_name();
        if !in_alert_class(class, name) || other_mob.ai.state.target.is_some() {
            continue;
        }
        if ignore.is_some_and(|ignored| type_id(name) == ignored) {
            continue;
        }
        if !recipient_accepts(recipients, other_mob) {
            continue;
        }
        if alerter_owner.is_some_and(|owner| owner != owner_eid(server, other.eid)) {
            continue;
        }
        let body = body_box(
            other.feet_pos(),
            f64::from(other_mob.dims().0),
            f64::from(other_mob.dims().1),
        );
        if !search.intersects(&body) {
            continue;
        }
        if is_allied_to(server, other.eid, target) {
            continue;
        }
        out.push(other.eid);
    }
    out
}

/// `HurtByTargetGoal.alertOthers` and `ZombifiedPiglin.alertOthers`: every mob of the
/// alerter's class inside `radius` with no target and not allied to `target` takes
/// `target` (`setTarget`). `ignore` is one exact entity-type id that is skipped
/// (`toIgnoreAlert`); `recipients` is the subclass `alertOther` filter.
pub fn alert_others(
    server: &mut beichen_state::ServerState,
    eid: i32,
    target: i32,
    radius: (f64, f64),
    ignore: Option<u16>,
    recipients: AlertRecipients,
) {
    for id in alert_targets(server, eid, target, radius, ignore, recipients) {
        set_mob_target(server, id, Some(target));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zombie_alerter_reaches_the_zombie_family_only() {
        for name in [
            "minecraft:zombie",
            "minecraft:husk",
            "minecraft:drowned",
            "minecraft:zombie_villager",
            "minecraft:zombified_piglin",
        ] {
            assert!(in_alert_class("minecraft:zombie", name), "{name}");
        }
        assert!(!in_alert_class("minecraft:zombie", "minecraft:skeleton"));
    }

    #[test]
    fn other_alerters_reach_their_own_class_only() {
        assert!(in_alert_class(
            "minecraft:zombified_piglin",
            "minecraft:zombified_piglin"
        ));
        assert!(!in_alert_class("minecraft:zombified_piglin", "minecraft:zombie"));
        assert!(!in_alert_class("minecraft:drowned", "minecraft:zombie"));
    }

    #[test]
    fn search_box_inflates_horizontally_and_vertically() {
        let b = search_box(Vec3 { x: 1.0, y: 2.0, z: 3.0 }, (4.0, 10.0));
        assert_eq!((b.min_x, b.min_y, b.min_z), (-3.0, -8.0, -1.0));
        assert_eq!((b.max_x, b.max_y, b.max_z), (6.0, 13.0, 8.0));
    }

    #[test]
    fn body_touching_the_search_face_is_outside() {
        let search = search_box(Vec3 { x: 0.0, y: 0.0, z: 0.0 }, (4.0, 10.0));
        // Body x in [5.0, 6.0] touches the x = 5.0 face only: not inside.
        assert!(!search.intersects(&body_box(Vec3 { x: 5.5, y: 0.0, z: 0.0 }, 1.0, 1.0)));
        // Body x in [4.5, 5.5] overlaps the box.
        assert!(search.intersects(&body_box(Vec3 { x: 5.0, y: 0.0, z: 0.0 }, 1.0, 1.0)));
        // Feet exactly on the y = 11.0 top face: not inside.
        assert!(!search.intersects(&body_box(Vec3 { x: 0.0, y: 11.0, z: 0.0 }, 1.0, 1.0)));
    }
}
