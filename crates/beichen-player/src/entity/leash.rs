//! `Leashable` data + spring model — `world/entity/Leashable`
//! (26.1.2).
//!
//! A leashed entity stores `LeashData` (`vanilla-reference
//! entity/Leashable`): either a live `leashHolder`, or a
//! `delayedLeashInfo` (`Either<UUID, BlockPos>`) resolved on the first tick
//! by `restoreLeashFromSave`. The save form is a `leash`
//! compound holding `UUID` (int array) or `X`/`Y`/`Z` (ints) (`LeashData.CODEC`,
//! ).
//!
//! The physical pull is the dampened spring: `computeElasticInteraction` /
//! `computeDampenedSpringInteraction` over the single attachment
//! points `ENTITY_ATTACHMENT_POINT` / `LEASHER_ATTACHMENT_POINT`,
//! applied in `checkElasticInteractions`.

use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use uuid::Uuid;

/// `Leashable.LEASH_TOO_FAR_DIST` — the lead snaps past this.
pub const LEASH_TOO_FAR_DIST: f64 = 12.0;
/// `Leashable.LEASH_ELASTIC_DIST` — the spring engages past this.
pub const LEASH_ELASTIC_DIST: f64 = 6.0;
/// `Leashable.MAXIMUM_ALLOWED_LEASHED_DIST`.
pub const MAXIMUM_ALLOWED_LEASHED_DIST: f64 = 16.0;
/// `Leashable.AXIS_SPECIFIC_ELASTICITY`.
pub const AXIS_SPECIFIC_ELASTICITY: Vec3 = Vec3 { x: 0.8, y: 0.2, z: 0.8 };
/// `Leashable.STIFFNESS` — the relative-velocity coupling.
pub const STIFFNESS: f64 = 0.11;
/// `Leashable.TORSIONAL_ELASTICITY`.
pub const TORSIONAL_ELASTICITY: f64 = 10.0;
/// `Leashable.ENTITY_ATTACHMENT_POINT` — one point.
pub const ENTITY_ATTACHMENT_POINT: [Vec3; 1] = [Vec3 { x: 0.0, y: 0.5, z: 0.5 }];
/// `Leashable.LEASHER_ATTACHMENT_POINT` — one point.
pub const LEASHER_ATTACHMENT_POINT: [Vec3; 1] = [Vec3 { x: 0.0, y: 0.5, z: 0.0 }];

/// `Leashable.LeashData`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LeashData {
    /// The live holder once resolved.
    pub holder: Option<LeashHolder>,
    /// `delayedLeashInfo` — a saved holder not yet resolved.
    pub deferred: Option<DeferredLeash>,
    /// `angularMomentum`, decayed by `angularFriction`.
    pub angular_momentum: f64,
    /// The live holder's uuid — `LeashData.CODEC` writes `leashHolder.getUUID()`
    /// on save, so the eid itself is never persisted; the uuid
    /// is cached at tie time.
    pub holder_uuid: Option<Uuid>,
}

/// A resolved leash holder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeashHolder {
    /// A live entity (player or mob) by store eid.
    Entity(i32),
    /// A fence knot at the block pos (`LeashFenceKnotEntity`).
    Knot(BlockPos),
}

/// `LeashData.delayedLeashInfo` — unresolved save/knot target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferredLeash {
    /// `Either.left(UUID)` — look the entity up by uuid on first tick.
    Uuid(Uuid),
    /// `Either.right(BlockPos)` — `getOrCreateKnot` on first tick.
    Knot(BlockPos),
}

impl LeashData {
    /// A leash tied to a live holder.
    pub fn to_entity(eid: i32) -> Self {
        LeashData {
            holder: Some(LeashHolder::Entity(eid)),
            deferred: None,
            angular_momentum: 0.0,
            holder_uuid: None,
        }
    }

    /// A leash tied to a fence knot.
    pub fn to_knot(pos: BlockPos) -> Self {
        LeashData {
            holder: Some(LeashHolder::Knot(pos)),
            deferred: None,
            angular_momentum: 0.0,
            holder_uuid: None,
        }
    }

    /// `isLeashed`.
    pub fn is_leashed(&self) -> bool {
        self.holder.is_some()
    }
}

// ---------------------------------------------------------------------------
// NBT (`LeashData.CODEC`, Leashable)
// ---------------------------------------------------------------------------

/// UUID int-array tag (`UUIDUtil.CODEC`: four big-endian ints).
fn uuid_tag(uuid: Uuid) -> Tag {
    let w = uuid.as_u128();
    Tag::IntArray(vec![
        (w >> 96) as u32 as i32,
        (w >> 64) as u32 as i32,
        (w >> 32) as u32 as i32,
        w as u32 as i32,
    ])
}

fn uuid_from_tag(tag: Option<&Tag>) -> Option<Uuid> {
    match tag {
        Some(Tag::IntArray(v)) if v.len() == 4 => Some(Uuid::from_u128(
            ((v[0] as u32 as u128) << 96)
                | ((v[1] as u32 as u128) << 64)
                | ((v[2] as u32 as u128) << 32)
                | (v[3] as u32 as u128),
        )),
        _ => None,
    }
}

/// `EntityReference.store(owner, output, key)` for a leash holder uuid — the
/// `UUID` arm of the xor codec. The cached `holder_uuid` wins; the explicit
/// argument covers callers that resolve it late.
pub fn leash_to_nbt(data: &LeashData, holder_uuid: Option<Uuid>) -> Option<Tag> {
    let holder_uuid = data.holder_uuid.or(holder_uuid);
    match data.holder {
        Some(LeashHolder::Knot(pos)) => Some(knot_nbt(pos)),
        Some(LeashHolder::Entity(_)) => holder_uuid.map(|u| {
            let mut c = Compound::new();
            c.insert("UUID", uuid_tag(u));
            Tag::Compound(c)
        }),
        None => match data.deferred {
            // A deferred knot keeps the `X`/`Y`/`Z` arm (`LeashData.CODEC`
            // writes `leashKnot.getPos()` for a knot holder, and the
            // unresolved save target for a pending uuid).
            Some(DeferredLeash::Knot(pos)) => Some(knot_nbt(pos)),
            Some(DeferredLeash::Uuid(u)) => {
                let mut c = Compound::new();
                c.insert("UUID", uuid_tag(u));
                Some(Tag::Compound(c))
            }
            None => None,
        },
    }
}

fn knot_nbt(pos: BlockPos) -> Tag {
    let mut c = Compound::new();
    c.put_int("X", pos.x);
    c.put_int("Y", pos.y);
    c.put_int("Z", pos.z);
    Tag::Compound(c)
}

/// Parse a `leash` compound back into [`LeashData`] (`restoreLeashFromSave`,
/// `Leashable`). The holder resolves on the first tick, so the
/// result always carries `deferred`.
pub fn leash_from_nbt(tag: &Compound) -> LeashData {
    let mut data = LeashData::default();
    if let Some(u) = uuid_from_tag(tag.get("UUID")) {
        data.deferred = Some(DeferredLeash::Uuid(u));
        return data;
    }
    let (Some(x), Some(y), Some(z)) = (tag.get_int("X"), tag.get_int("Y"), tag.get_int("Z")) else {
        return data;
    };
    let pos = BlockPos::new(x, y, z);
    data.deferred = Some(DeferredLeash::Knot(pos));
    data
}

// ---------------------------------------------------------------------------
// Spring model (`Leashable`)
// ---------------------------------------------------------------------------

/// `Leashable.Wrench` — a force + its torque.
#[derive(Clone, Copy, Debug)]
pub struct Wrench {
    pub force: Vec3,
    pub torque: f64,
}

/// `Wrench.torqueFromForce`: `leverArm.z * force.x -
/// leverArm.x * force.z`.
pub fn torque_from_force(lever_arm: Vec3, force: Vec3) -> f64 {
    lever_arm.z * force.x - lever_arm.x * force.z
}

/// `Leashable.computeDampenedSpringInteraction`: a spring that
/// engages once the attachment points are further apart than `spring_slack`,
/// dampened to 30% while the leashee moves toward the leasher.
pub fn dampened_spring(
    pivot: Vec3,
    object: Vec3,
    spring_slack: f64,
    object_motion: Vec3,
    lever_arm: Vec3,
) -> Option<Wrench> {
    let dx = pivot.x - object.x;
    let dy = pivot.y - object.y;
    let dz = pivot.z - object.z;
    let distance = (dx * dx + dy * dy + dz * dz).sqrt();
    if distance < spring_slack || distance <= 0.0 {
        return None;
    }
    let len = distance - spring_slack;
    let mut displacement = Vec3::new(dx / distance * len, dy / distance * len, dz / distance * len);
    let torque = torque_from_force(lever_arm, displacement);
    let same_direction_to_movement =
        object_motion.x * displacement.x + object_motion.y * displacement.y + object_motion.z * displacement.z >= 0.0;
    if same_direction_to_movement {
        displacement = Vec3::new(
            displacement.x * 0.30000001192092896,
            displacement.y * 0.30000001192092896,
            displacement.z * 0.30000001192092896,
        );
    }
    Some(Wrench { force: displacement, torque })
}

/// `Leashable.computeElasticInteraction` for the single
/// attachment-point pair: the per-point wrenches accumulated (`.scale(1.0)`,
/// 's `quadConnection ? 0.25 : 1.0`).
///
/// Returns the `(delta movement to add, angular momentum to add)` pair
/// (`checkElasticInteractions`).
#[allow(clippy::too_many_arguments)]
pub fn elastic_interaction(
    entity_pos: Vec3,
    entity_dims: Vec3,
    entity_y_rot_deg: f32,
    entity_movement: Vec3,
    holder_pos: Vec3,
    holder_dims: Vec3,
    holder_y_rot_deg: f32,
    holder_movement: Vec3,
) -> Option<(Vec3, f64)> {
    let slack = LEASH_ELASTIC_DIST;
    // `yRot(-entityYRot)` with `entityYRot = getYRot() * 0.017453292F` (`Leashable`).
    let entity_y_rot = -(entity_y_rot_deg * 0.017_453_292_f32);
    let holder_y_rot = -(holder_y_rot_deg * 0.017_453_292_f32);
    let mut force = Vec3::ZERO;
    let mut torque = 0.0;
    let mut any = false;
    for i in 0..ENTITY_ATTACHMENT_POINT.len() {
        let ea = ENTITY_ATTACHMENT_POINT[i];
        let entity_attach_vector = Vec3::new(
            ea.x * entity_dims.x,
            ea.y * entity_dims.y,
            ea.z * entity_dims.z,
        )
        .y_rot(entity_y_rot);
        let entity_attach_pos = Vec3::new(
            entity_pos.x + entity_attach_vector.x,
            entity_pos.y + entity_attach_vector.y,
            entity_pos.z + entity_attach_vector.z,
        );
        let la = LEASHER_ATTACHMENT_POINT[i.min(LEASHER_ATTACHMENT_POINT.len() - 1)];
        let leasher_attach_vector = Vec3::new(
            la.x * holder_dims.x,
            la.y * holder_dims.y,
            la.z * holder_dims.z,
        )
        .y_rot(holder_y_rot);
        let leasher_attach_pos = Vec3::new(
            holder_pos.x + leasher_attach_vector.x,
            holder_pos.y + leasher_attach_vector.y,
            holder_pos.z + leasher_attach_vector.z,
        );
        if let Some(w) = dampened_spring(
            leasher_attach_pos,
            entity_attach_pos,
            slack,
            // `getHolderMovement(entity)` — despite the name the leashee's
            // own `getKnownMovement()`.
            entity_movement,
            entity_attach_vector,
        ) {
            force = Vec3::new(force.x + w.force.x, force.y + w.force.y, force.z + w.force.z);
            torque += w.torque;
            any = true;
        }
    }
    if !any {
        return None;
    }
    let relative_velocity = Vec3::new(
        holder_movement.x - entity_movement.x,
        holder_movement.y - entity_movement.y,
        holder_movement.z - entity_movement.z,
    );
    let delta = Vec3::new(
        force.x * AXIS_SPECIFIC_ELASTICITY.x + relative_velocity.x * STIFFNESS,
        force.y * AXIS_SPECIFIC_ELASTICITY.y + relative_velocity.y * STIFFNESS,
        force.z * AXIS_SPECIFIC_ELASTICITY.z + relative_velocity.z * STIFFNESS,
    );
    Some((delta, torque * TORSIONAL_ELASTICITY))
}

/// `Leashable.angularFriction`: ground → block friction * 0.91,
/// liquid → 0.8, air → 0.91.
pub fn angular_friction(on_ground: bool, in_liquid: bool, block_friction: f32) -> f32 {
    if on_ground {
        block_friction * 0.91
    } else if in_liquid {
        0.8
    } else {
        0.91
    }
}

/// `Vec3.yRot` (`Vec3`): counter-clockwise yaw rotation.
trait Vec3Rot {
    fn y_rot(self, radians: f32) -> Vec3;
}

impl Vec3Rot for Vec3 {
    fn y_rot(self, radians: f32) -> Vec3 {
        // `Vec3.yRot(float)` (`Vec3`): `Mth.sin`/`Mth.cos` (the sine table) of the float angle.
        let sin = f64::from(mc_rules::mth::sin(f64::from(radians)));
        let cos = f64::from(mc_rules::mth::cos(f64::from(radians)));
        Vec3::new(self.x * cos + self.z * sin, self.y, self.z * cos - self.x * sin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_engages_past_slack_and_dampens_toward_motion() {
        let pivot = Vec3::new(0.0, 0.0, 0.0);
        // 10 apart, slack 6 → 4 of stretch toward the pivot.
        let object = Vec3::new(10.0, 0.0, 0.0);
        // Stationary: `objectMotion.dot(displacement) >= 0` (0 >= 0) → the
        // `scale(0.3)` damping arm (`Leashable`).
        let w = dampened_spring(pivot, object, 6.0, Vec3::ZERO, Vec3::ZERO).expect("spring");
        assert!((w.force.x - (-4.0 * 0.30000001192092896)).abs() < 1e-9);
        // Moving *toward* the pivot also dots >= 0 → damped.
        let moving = Vec3::new(-1.0, 0.0, 0.0);
        let w2 = dampened_spring(pivot, object, 6.0, moving, Vec3::ZERO).expect("spring");
        assert!((w2.force.x - (-4.0 * 0.30000001192092896)).abs() < 1e-9);
        // Moving *away* dots < 0 → the full 4.0 pull.
        let away = Vec3::new(1.0, 0.0, 0.0);
        let w3 = dampened_spring(pivot, object, 6.0, away, Vec3::ZERO).expect("spring");
        assert!((w3.force.x - (-4.0)).abs() < 1e-9);
        // Inside the slack: no force.
        assert!(dampened_spring(pivot, Vec3::new(3.0, 0.0, 0.0), 6.0, Vec3::ZERO, Vec3::ZERO).is_none());
    }

    #[test]
    fn leash_nbt_round_trips_uuid_and_knot() {
        let mut c = Compound::new();
        c.insert("UUID", uuid_tag(Uuid::from_u128(0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00)));
        let d = leash_from_nbt(&c);
        assert_eq!(
            d.deferred,
            Some(DeferredLeash::Uuid(Uuid::from_u128(0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00)))
        );

        let knot = LeashData::to_knot(BlockPos::new(3, 64, -7));
        let Some(Tag::Compound(t)) = leash_to_nbt(&knot, None) else { panic!("knot tag") };
        let back = leash_from_nbt(&t);
        assert_eq!(back.deferred, Some(DeferredLeash::Knot(BlockPos::new(3, 64, -7))));

        let live = LeashData::to_entity(7);
        let Some(Tag::Compound(t)) = leash_to_nbt(&live, Some(Uuid::from_u128(9))) else {
            panic!("uuid tag")
        };
        assert_eq!(leash_from_nbt(&t).deferred, Some(DeferredLeash::Uuid(Uuid::from_u128(9))));
    }
}
