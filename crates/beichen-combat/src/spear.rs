//! Spear combat — `PiercingWeapon.attack`, the STAB packet path.
//!
//! Vanilla anchors (26.2 reference):
//! - `ServerGamePacketListenerImpl.handlePlayerAction`'s `STAB` arm
//!   (`ServerGamePacketListenerImpl`): spectate gate,
//!   `cannotAttackWithItem(stack, 5)`, then `PiercingWeapon.attack`.
//! - `PiercingWeapon.attack` (`PiercingWeapon`): ONE ray over
//!   `ProjectileUtil.getHitEntitiesAlong` (`ProjectileUtil`,
//!   ) that stabs EVERY entity along it, then `onAttack`,
//!   `postPiercingAttack`, the hit sound, the use sound and `swing`.
//! - `ProjectileUtil.getHitEntitiesAlong` (`ProjectileUtil`): the
//!   ray starts `effectiveMinRange` out from the eye and ends at
//!   `effectiveMaxRange + max(0, movement·look)`; a block clip nearer than
//!   the start cancels every entity hit.
//! - `Player.stabAttack` (`Player`) and
//!   `LivingEntity.stabAttack` (`LivingEntity`).
//!
//! Cost: one STAB packet runs one box query (reach ≤ 6.5 blocks, so at most
//! four 64-block activation cells — usually one) over the per-tick cell
//! index, never a level scan. It allocates one `Vec` for the hit list and
//! sends two sound packets plus one `Animate`.

use mc_data::math::{Aabb, Vec3};
use mc_physics::AabbExt as _;
use mc_rules::damage::{self, DamageSource};
use mc_rules::spear as spear_rules;

use beichen_player::entity::store::EntData;
use crate::health;
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_state::misc_state::SoundSource;

fn dot(a: Vec3, b: Vec3) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

fn scale(v: Vec3, s: f64) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}

fn distance_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// Clamp spear durability wear per landed living-entity hit so custom or malformed
/// `weapon.item_damage_per_attack` values never underflow or heal durability (`>= 1`).
#[inline]
pub fn clamp_spear_wear(item_damage_per_attack: i32) -> i32 {
    item_damage_per_attack.max(1)
}

/// `Entity.calculateViewVector(xRot, yRot)` (`Entity`).
pub fn view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    mc_rules::projectile::calculate_view_vector(x_rot, y_rot)
}

/// The attacker view the STAB path reads, snapshotted once.
pub struct SpearAttacker {
    pub id: i32,
    pub level: beichen_world::LevelId,
    pub pos: Vec3,
    pub eye: Vec3,
    pub look: Vec3,
    pub y_rot: f32,
    pub delta: Vec3,
    /// `Entity.lastKnownSpeed` (`Entity`).
    pub known_speed: Vec3,
    pub is_player: bool,
    pub creative: bool,
    pub attack_damage: f32,
    pub interaction_range: f32,
    pub attack_knockback: f32,
    pub stack: mc_protocol::item::ItemStack,
    pub comps: spear_rules::SpearComponents,
    /// `isUsingItem() && getUsedItemHand() == hand` (`Player`).
    pub using_this_hand: bool,
    /// `getAttackStrengthScale(0.5)` (`Player`).
    pub strength_scale: f32,
    /// Effective stack components (`enchantments` + `weapon`) for the enchant pass and wear.
    pub stack_components: mc_nbt::Compound,
    /// `getBaseValue(ATTACK_DAMAGE)` — `KineticWeapon` reads the base, not the value.
    pub base_attack_damage: f32,
}

impl SpearAttacker {
    /// `LivingEntity.getAttackRangeWith(stack)` (`LivingEntity`).
    pub fn attack_range(&self) -> spear_rules::AttackRange {
        self.comps.range_with(self.interaction_range)
    }

    /// `KineticWeapon.getMotion`-style look angle for damage sources.
    fn damage_type(&self) -> &str {
        match self
            .stack_components
            .get("minecraft:damage_type")
            .and_then(|t| t.as_str())
        {
            Some(s) => s,
            None => "minecraft:spear",
        }
    }
}

/// Resolve `minecraft:minimum_attack_charge` for a stack, honoring stack-level
/// component overrides and removals (`!minimum_attack_charge`) before falling back
/// to item defaults.
pub fn minimum_attack_charge(stack: &mc_protocol::item::ItemStack) -> f32 {
    if let Some(mc_protocol::item::DataComponent::Float(v)) =
        stack.patch.get(mc_data::components::MINIMUM_ATTACK_CHARGE)
    {
        return if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    }
    if stack
        .patch
        .removed()
        .contains(&mc_data::components::MINIMUM_ATTACK_CHARGE)
    {
        return 0.0;
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:minimum_attack_charge")
        .and_then(|t| t.as_f64())
        .unwrap_or(0.0) as f32
}

/// `stack.has(DataComponents.PIERCING_WEAPON)` for one stack — the attack
/// packet's gate (`ServerGamePacketListenerImpl`).
pub fn is_piercing_weapon(stack: &mc_protocol::item::ItemStack) -> bool {
    if stack.patch.get(mc_data::components::PIERCING_WEAPON).is_some() {
        return true;
    }
    if stack.patch.removed().contains(&mc_data::components::PIERCING_WEAPON) {
        return false;
    }
    let defaults = beichen_menu::defaults::for_item(stack.item);
    defaults.patch.get("minecraft:piercing_weapon").is_some()
}

/// `stack.has(DataComponents.KINETIC_WEAPON)` — the held-charge gate
/// (`Item`).
pub fn is_kinetic_weapon(stack: &mc_protocol::item::ItemStack) -> bool {
    if stack.patch.get(mc_data::components::KINETIC_WEAPON).is_some() {
        return true;
    }
    if stack.patch.removed().contains(&mc_data::components::KINETIC_WEAPON) {
        return false;
    }
    let defaults = beichen_menu::defaults::for_item(stack.item);
    defaults.patch.get("minecraft:kinetic_weapon").is_some()
}

/// `ItemStack.getAttackAnimation()` (`ItemStack`) for one stack:
/// the item's `minecraft:attack_animation` merged with the stack's patch, else
/// `SwingAnimation.DEFAULT`. The punch and the STAB swing both read it
/// (`ServerGamePacketListenerImpl`, `PiercingWeapon`).
pub fn stack_attack_animation(
    server: &ServerState,
    stack: &mc_protocol::item::ItemStack,
) -> spear_rules::AttackAnimation {
    let reg = server.core().enchantments.clone();
    let defaults = beichen_menu::defaults::for_item(stack.item);
    let patch = health::stack_components(&reg, stack);
    spear_rules::SpearComponents::resolve(Some(&defaults.patch), Some(&patch)).attack_animation()
}

/// `Entity.calculateViewVector` for a player's head: `Player` keeps
/// `yHeadRot` on the body yaw, so `y_rot` stands in for it.
pub fn player_attacker(server: &mut ServerState, player_id: i32, hand: u8) -> Option<SpearAttacker> {
    let reg = server.core().enchantments.clone();
    health::refresh_attributes(server, player_id);
    let p = server.players_mut().players.get_mut(&player_id)?;
    let flat = if hand == 1 { 45 } else { 36 + p.inventory.selected as usize };
    let stack = p.inventory.slots.get(flat).and_then(|s| s.0.clone())?;
    let defaults = beichen_menu::defaults::for_item(stack.item);
    let patch = crate::combat::weapon_components(&reg, &stack);
    let comps = spear_rules::SpearComponents::resolve(Some(&defaults.patch), Some(&patch));
    let eye_h = beichen_player::pose_eye_height(p.pose);
    let attack_speed = p.attributes.value("attack_speed");
    let strength_scale = mc_rules::attack::attack_strength_scale(p.attack_strength_ticks, attack_speed);
    let using_this_hand = p.use_item_stack.is_some() && p.use_item_hand == hand;
    Some(SpearAttacker {
        id: player_id,
        level: p.level,
        pos: p.pos,
        eye: Vec3::new(p.pos.x, p.pos.y + eye_h, p.pos.z),
        look: view_vector(p.x_rot, p.y_rot),
        y_rot: p.y_rot,
        delta: p.delta,
        known_speed: p.last_known_speed,
        is_player: true,
        creative: p.gamemode == beichen_player::GAMEMODE_CREATIVE,
        attack_damage: p.attributes.value("attack_damage") as f32,
        interaction_range: p.attributes.value("entity_interaction_range") as f32,
        attack_knockback: p.attributes.value("attack_knockback") as f32,
        stack,
        comps,
        using_this_hand,
        strength_scale,
        stack_components: patch,
        base_attack_damage: p.attributes.base_value("attack_damage") as f32,
    })
}

/// `ServerGamePacketListenerImpl.handlePlayerAction` `STAB`
/// (`ServerGamePacketListenerImpl`).
pub fn handle_stab(server: &mut ServerState, player_id: i32) {
    let reg_arc = server.core().enchantments.clone();
    let ok = server.players().players.get(&player_id).is_some_and(|p| {
        p.has_client_loaded() && p.gamemode != beichen_player::GAMEMODE_SPECTATOR && !p.dead
    });
    if !ok {
        return;
    }
    let Some(att) = player_attacker(server, player_id, 0) else { return };
    // `cannotAttackWithItem(mainHandItem, 5)` (`Player`):
    // every spear declares `minimum_attack_charge 1.0`, overridable per stack.
    let min_charge = minimum_attack_charge(&att.stack);
    let attack_speed = server
        .players_mut().players
        .get_mut(&player_id)
        .map(|p| p.attributes.value("attack_speed"))
        .unwrap_or(4.0);
    let ticks = server.players().players.get(&player_id).map(|p| p.attack_strength_ticks).unwrap_or(0);
    if spear_rules::cannot_attack_with_item(
        min_charge,
        ticks,
        5,
        spear_rules::attack_strength_delay(attack_speed),
    ) {
        return;
    }
    // `itemInHand.get(DataComponents.PIERCING_WEAPON)` — a non-spear does
    // nothing on STAB.
    let Some(piercing) = att.comps.piercing.clone() else { return };

    let reach = att.attack_range();
    let hits = ray_hits(server, &att, reach);
    let mut hit_something = false;
    for h in hits {
        hit_something |= stab_attack(
            &reg_arc,
            server,
            &att,
            h.eid,
            att.attack_damage,
            true,
            piercing.deals_knockback,
            piercing.dismounts,
            0,
        );
    }
    // `attacker.onAttack()` (`Player`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    crate::combat::post_piercing_attack(server, player_id);
    if hit_something {
        if let Some(name) = &piercing.hit_sound {
            server.broadcast_sound(att.level, name, att.pos, SoundSource::Players, 1.0, 1.0);
        }
    }
    if let Some(name) = &piercing.sound {
        server.broadcast_sound(att.level, name, att.pos, SoundSource::Players, 1.0, 1.0);
    }
    // `attacker.swingAndResetAttackStrength(MAIN_HAND, swingAnimation, false)`
    // (`PiercingWeapon`) with the weapon's own `attack_animation`. The
    // attack-strength reset already ran in `onAttack` above.
    crate::combat::swing_animate(
        server,
        player_id,
        crate::combat::MAIN_HAND,
        att.comps.attack_animation(),
        false,
    );
}

/// One entity along the spear ray — vanilla's `EntityHitResult`.
pub struct RayHit {
    pub eid: i32,
    #[allow(dead_code)]
    pub loc: Vec3,
}

/// `ProjectileUtil.getHitEntitiesAlong` (`ProjectileUtil` and the
/// private), then `getManyEntityHitResult`
/// (`ProjectileUtil`).
pub fn ray_hits(server: &mut ServerState, att: &SpearAttacker, reach: spear_rules::AttackRange) -> Vec<RayHit> {
    let look = att.look;
    let min = f64::from(reach.effective_min_range(att.is_player, att.creative));
    let max = f64::from(reach.effective_max_range(att.is_player, att.creative));
    let from = add(att.eye, scale(look, min));
    let movement_component = dot(att.delta, look);
    let to = add(att.eye, scale(look, max + movement_component.max(0.0)));
    let margin = f64::from(reach.hitbox_margin);

    // The box index is built and walked first: its `&mut` borrow must end
    // before the block getter borrows the level.
    let candidate_box = (
        Vec3 { x: from.x.min(to.x) - margin - 1.0, y: from.y.min(to.y) - margin - 1.0, z: from.z.min(to.z) - margin - 1.0 },
        Vec3 { x: from.x.max(to.x) + margin + 1.0, y: from.y.max(to.y) + margin + 1.0, z: from.z.max(to.z) + margin + 1.0 },
    );
    let mut candidates: Vec<i32> = Vec::new();
    server.visit_store_mobs_in_box(att.level, candidate_box.0, candidate_box.1, &mut |eid| {
        if eid != att.id {
            candidates.push(eid);
        }
    });
    // Non-mob store entities a spear can stab: end crystals, armour stands,
    // interactions (`PiercingWeapon.canHitEntity`, `PiercingWeapon`).
    server.visit_store_hit_entities_in_box(att.level, candidate_box.0, candidate_box.1, &mut |eid| {
        if eid != att.id {
            candidates.push(eid);
        }
    });
    // Pickable shulker bullets along the spear ray (spatial grid lookup).
    let bullet_query = Aabb::new(
        candidate_box.0.x,
        candidate_box.0.y,
        candidate_box.0.z,
        candidate_box.1.x,
        candidate_box.1.y,
        candidate_box.1.z,
    );
    let nearby_eids = server.level_mut(att.level).entities.nearby_entity_eids_in_order(bullet_query);
    for eid in nearby_eids {
        if eid != att.id
            && server
                .entity_of(eid)
                .is_some_and(|e| !e.removed && matches!(e.data, EntData::ShulkerBullet { .. }))
        {
            candidates.push(eid);
        }
    }
    let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(att.level).world };
    let block_clip = |a: Vec3, b: Vec3| {
        mc_physics::clip_blocks(a, b, &getter, mc_physics::ShapeMode::Collider, mc_physics::FluidMode::None)
            .map(|h| h.location)
    };
    let mut to = to;
    if let Some(loc) = block_clip(att.eye, to) {
        to = loc;
        //  — a block before the ray's start means no entity hit.
        if distance_sqr(att.eye, loc) < distance_sqr(att.eye, from) {
            return Vec::new();
        }
    }

    // `AABB.ofSize(from, margin, margin, margin).expandTowards(to - from).inflate(1.0)`
    // .
    let candidate = Aabb::new(
        from.x.min(to.x) - margin - 1.0,
        from.y.min(to.y) - margin - 1.0,
        from.z.min(to.z) - margin - 1.0,
        from.x.max(to.x) + margin + 1.0,
        from.y.max(to.y) + margin + 1.0,
        from.z.max(to.z) + margin + 1.0,
    );

    let mut out: Vec<RayHit> = Vec::new();
    for (pid, p) in server.players().players.iter() {
        if *pid == att.id || p.level != att.level {
            continue;
        }
        if !can_hit_entity(server, att, *pid, true) {
            continue;
        }
        let bb = beichen_player::movement::player_box(p.pose, p.pos);
        if !candidate.intersects(&bb) {
            continue;
        }
        if let Some(loc) = hit_point(bb, margin, from, to, &block_clip) {
            out.push(RayHit { eid: *pid, loc });
        }
    }
    // `level.getEntities(source, box, matching)` (`ProjectileUtil`)
    // over the per-tick activation cell index (collected above) — never a
    // level scan.
    for eid in candidates {
        if !can_hit_entity(server, att, eid, false) {
            continue;
        }
        let Some(e) = server.entity_of(eid) else { continue };
        // `Interaction` takes its box from WIDTH/HEIGHT (`Interaction`),
        // not from the kind's zero size.
        let (w, h) = match &e.data {
            EntData::Interaction { width, height, .. } => (*width as f64, *height as f64),
            _ => {
                let (w, h) = e.kind.dims();
                (w as f64, h as f64)
            }
        };
        let (hw, hh) = (w / 2.0, h / 2.0);
        // The store position is the physics CENTRE; the box is centred.
        let bb = Aabb::new(
            e.pos.x - hw,
            e.pos.y - hh,
            e.pos.z - hw,
            e.pos.x + hw,
            e.pos.y + hh,
            e.pos.z + hw,
        );
        if !candidate.intersects(&bb) {
            continue;
        }
        if let Some(loc) = hit_point(bb, margin, from, to, &block_clip) {
            out.push(RayHit { eid, loc });
        }
    }
    out
}

/// `getManyEntityHitResult`'s per-target clip (`ProjectileUtil`):
/// the exact box first; else the margin-inflated box clipped to an outside
/// point, snapped onto the true box along `outside → centre`, cut short by
/// any block in between.
fn hit_point(
    bb: Aabb,
    entity_margin: f64,
    from: Vec3,
    to: Vec3,
    block_clip: &dyn Fn(Vec3, Vec3) -> Option<Vec3>,
) -> Option<Vec3> {
    // `includeFromEntity && entityBB.contains(from)` (`ProjectileUtil`):
    // the ray starts inside the box, so the hit point is the start itself.
    // `AABB.contains` is half-open (`x >= minX && x < maxX`).
    if from.x >= bb.min_x && from.x < bb.max_x && from.y >= bb.min_y && from.y < bb.max_y && from.z >= bb.min_z && from.z < bb.max_z {
        return Some(from);
    }
    if let Some((p, _)) = bb.clip(from, to) {
        return Some(p);
    }
    if entity_margin <= 0.0 {
        return None;
    }
    let (outside, _) = bb.inflated_uniform(entity_margin).clip(from, to)?;
    let centre = bb.center();
    let towards = block_clip(outside, centre).unwrap_or(centre);
    bb.clip(outside, towards).map(|(p, _)| p)
}

/// `PiercingWeapon.canHitEntity` (`PiercingWeapon`).
fn can_hit_entity(server: &ServerState, att: &SpearAttacker, target: i32, is_player: bool) -> bool {
    if target == att.id {
        return false;
    }
    if is_player {
        let Some(p) = server.players().players.get(&target) else { return false };
        if p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            return false;
        }
        if let Some(a) = server.players().players.get(&att.id) {
            // `Player.canHarmPlayer` — the scoreboard friendly-fire gate.
            if !server.players().scoreboard.can_harm(&a.identity.name, &p.identity.name) {
                return false;
            }
        }
        return !same_vehicle(server, att.id, target);
    }
    let Some(e) = server.entity_of(target) else { return false };
    if e.removed {
        return false;
    }
    // `PiercingWeapon.canHitEntity` (`PiercingWeapon`) refuses
    // `isInvulnerableToPiercingWeapon()`, which is `isInvulnerable()`
    // (`Entity`). `SulfurCube` narrows it to `super && !isPrimed()`
    // (`SulfurCube`); `sulfur_cube::is_primed` is false for every other
    // variant, so `primed_sulfur` only exempts a primed cube.
    let primed_sulfur = matches!(
        &e.data,
        EntData::Mob(m) if beichen_state::entity_util::is_primed_sulfur_cube(m)
    );
    if e.is_invulnerable() && !primed_sulfur {
        return false;
    }
    match &e.data {
        // `target instanceof Interaction` → true.
        EntData::Interaction { .. } => true,
        // `canBeHitByProjectile` for a living body.
        EntData::Mob(mob) => !mob.living.dead && !same_vehicle(server, att.id, target),
        // `ArmorStand.isPickable` = `super && !isMarker` (`ArmorStand`).
        EntData::ArmorStand { marker, .. } => !*marker && !same_vehicle(server, att.id, target),
        EntData::Crystal(_) => true,
        EntData::ShulkerBullet { .. } => true,
        _ => false,
    }
}

/// `Entity.isPassengerOfSameVehicle` (`Entity`).
fn same_vehicle(server: &ServerState, a: i32, b: i32) -> bool {
    root_vehicle(server, a) == root_vehicle(server, b)
}

fn root_vehicle(server: &ServerState, eid: i32) -> i32 {
    let mut cur = eid;
    for _ in 0..32 {
        match server.vehicle_of(cur) {
            Some(v) => cur = v,
            None => break,
        }
    }
    cur
}

/// `LivingEntity.stabAttack` (`LivingEntity`) /
/// `Player.stabAttack` (`Player`), unified: the player path
/// scales an uncharged swing, the mob path does not.
fn stab_attack(
    reg: &mc_rules::enchant::Enchantments,
    server: &mut ServerState,
    att: &SpearAttacker,
    target: i32,
    base_damage: f32,
    deals_damage: bool,
    deals_knockback: bool,
    dismounts: bool,
    hand: u8,
) -> bool {
    let is_player_target = server.players().players.contains_key(&target);
    // Non-living store targets take their own paths (`PiercingWeapon` →
    // `stabAttack` → `hurtOrSimulate`, `Player`).
    // `Interaction.hurtServer` returns false (`Interaction`), so the
    // stab does not hurt an interaction. Knockback (living targets only,
    // `LivingEntity`) and the dismount still apply. The stab never
    // calls `skipAttackInteraction`, the melee gate (`Player.cannotAttack`, `Player`).
    let is_interaction = matches!(server.entity_of(target).map(|e| &e.data), Some(EntData::Interaction { .. }));
    // `ArmorStand extends LivingEntity` (`ArmorStand`): `itemAttackInteraction` runs `hurtEnemy` and
    // `postHurtEnemy` for it (`Player`), so the weapon wears. Its `hurtServer` and its knockback
    // go through the shared path below.
    let target_is_living = is_player_target
        || matches!(server.entity_of(target).map(|e| &e.data), Some(EntData::Mob(_) | EntData::ArmorStand { .. }));
    if matches!(server.entity_of(target).map(|e| &e.data), Some(EntData::ShulkerBullet { .. })) {
        let source = spear_damage_source(att, target, server);
        let hurt = deals_damage
            && crate::combat::hurt_shulker_bullet(server, target, &source, Some(att.id));
        if !hurt && !deals_knockback {
            return false;
        }
        if deals_knockback {
            apply_knockback(server, att, target, 0.4, false, Vec3::default(), 0.0);
            let attr = att.attack_knockback / 2.0;
            if attr > 0.0 {
                apply_knockback(server, att, target, attr, true, Vec3::default(), 0.0);
            }
        }
        if att.is_player {
            health::cause_exhaustion(server, att.id, 0.1);
        }
        return true;
    }
    if matches!(server.entity_of(target).map(|e| &e.data), Some(EntData::Crystal(_))) {
        // `EndCrystal.hurtServer` (`mobs/crystal.rs`), the same call the melee path makes. The crystal is not a
        // `LivingEntity`, so `itemAttackInteraction` skips `hurtEnemy`, but `Player.stabAttack` (`Player`)
        // still returns true and charges `causeFoodExhaustion(0.1)` once the stab hurt it or dealt knockback.
        let source = spear_damage_source(att, target, server);
        let scale = if att.is_player && !att.using_this_hand {
            0.2 + att.strength_scale * att.strength_scale * 0.8
        } else {
            1.0
        };
        let hurt = deals_damage
            && server.hurt_crystal(target, &source, base_damage * scale, Some(att.id));
        if !hurt && !deals_knockback {
            return false;
        }
        if deals_knockback {
            // `causeExtraKnockback` runs for the crystal too (`Player`): it is not living, so only the
            // attacker's damping and sprint reset apply.
            apply_knockback(server, att, target, 0.4, false, Vec3::default(), 0.0);
            let attr = att.attack_knockback / 2.0;
            if attr > 0.0 {
                apply_knockback(server, att, target, attr, true, Vec3::default(), 0.0);
            }
        }
        if att.is_player {
            health::cause_exhaustion(server, att.id, 0.1);
        }
        return true;
    }
    let source = spear_damage_source(att, target, server);
    let query = victim_query(server, target);
    let dmg_query = source.query();

    let mut rng = health::McRand(server.game_rng());
    let enchanted = mc_rules::enchant::modify_damage(reg, &att.stack_components, query, dmg_query, base_damage, &mut rng);
    let magic_boost = enchanted - base_damage;
    // `Player.stabAttack` (`Player`): outside the weapon's own
    // use both the sword-enchantment boost and the base damage scale by the
    // attack strength; a mob never scales (`LivingEntity`).
    let base = if att.is_player && !att.using_this_hand {
        base_damage * (0.2 + att.strength_scale * att.strength_scale * 0.8)
    } else {
        base_damage
    };
    let magic_boost = if att.is_player && !att.using_this_hand {
        magic_boost * att.strength_scale
    } else {
        magic_boost
    };
    let total = if deals_damage { base + magic_boost } else { 0.0 };

    let old_movement = victim_velocity(server, target);
    let mut affected = false;
    if deals_damage && total > 0.0 && !is_interaction {
        affected |= hurt_target(server, target, &source, total, att.id, is_player_target);
    }
    if deals_knockback {
        // `Player.stabAttack` (`Player`): `causeExtraKnockback(target,
        // 0.4, …, comesFromEffect=false)`, then the `getKnockback` pass (the
        // ATTACK_KNOCKBACK attribute halved, `LivingEntity`) with
        // `comesFromEffect=true`.
        apply_knockback(server, att, target, 0.4, false, old_movement, total);
        let attr = att.attack_knockback / 2.0;
        if attr > 0.0 {
            apply_knockback(server, att, target, attr, true, old_movement, total);
        }
        affected = true;
    }
    if dismounts
        && server.is_riding(target)
        && !cannot_be_dismounted_by_item_usage(server, target)
    {
        affected = true;
        server.passenger_op(beichen_state::hooks::PassengerOp::Dismount { entity: target });
    }
    if !affected {
        return false;
    }
    // `Player.stabAttack`'s tail (`Player`): a landed stab costs
    // `FoodConstants.EXHAUSTION_ATTACK`.
    if att.is_player {
        health::cause_exhaustion(server, att.id, 0.1);
    }
    // `weaponItem.hurtEnemy` + `postHurtEnemy` (`ItemStack`):
    // the `weapon` component's `item_damage_per_attack`, worn on the used slot
    // only for a LivingEntity and only from the player path
    // (`Player`; `LivingEntity.stabAttack` has no postHurtEnemy).
    if att.is_player && target_is_living {
        let wear = att
            .stack_components
            .get("minecraft:weapon")
            .and_then(mc_rules::damage::parse_weapon)
            .map(|w| clamp_spear_wear(w.item_damage_per_attack))
            .or_else(|| att.using_this_hand.then_some(1));
        if let Some(wear) = wear {
            server.hurt_hand(att.id, hand, wear);
        }
    }
    true
}

/// `target.is(EntityTypeTags.CANNOT_BE_DISMOUNTED_BY_ITEM_USAGE)`
/// (`Player`, `LivingEntity`). The tag holds only the
/// interaction (`EntityTypeTagsProvider`), and the `Interaction` arm
/// of `stab_attack` returns before this check, so it is dormant today.
fn cannot_be_dismounted_by_item_usage(server: &ServerState, target: i32) -> bool {
    let Some(e) = server.entity_of(target) else { return false };
    let Some(id) =
        mc_data::registry::protocol_id("minecraft:entity_type", e.kind.type_name())
    else {
        return false;
    };
    u16::try_from(id).is_ok_and(|id| {
        let tag = "minecraft:cannot_be_dismounted_by_item_usage";
        mc_data::tags::contains("minecraft:entity_type", tag, id)
    })
}

fn victim_velocity(server: &ServerState, eid: i32) -> Vec3 {
    if let Some(p) = server.players().players.get(&eid) {
        return p.delta;
    }
    server.entity_of(eid).map(|e| e.vel).unwrap_or_default()
}

fn victim_query(server: &ServerState, eid: i32) -> mc_rules::enchant::EntityQuery<'static> {
    if server.players().players.contains_key(&eid) {
        return mc_rules::enchant::EntityQuery {
            entity_type_name: Some("minecraft:player"),
            is_player: true,
            ..Default::default()
        };
    }
    match server.entity_of(eid) {
        Some(e) => match &e.data {
            EntData::Mob(mob) => mc_rules::enchant::EntityQuery {
                entity_type_name: Some(mob.type_name()),
                fall_distance: mob.living.fall_distance,
                on_ground: e.on_ground,
                ..Default::default()
            },
            _ => mc_rules::enchant::EntityQuery::default(),
        },
        None => mc_rules::enchant::EntityQuery::default(),
    }
}

/// `ItemStack.getDamageSource(attacker)` (`ItemStack`): the
/// stack's `damage_type` (`minecraft:spear` on every spear), else the
/// attacker default.
fn spear_damage_source(att: &SpearAttacker, victim: i32, server: &ServerState) -> DamageSource<'static> {
    let mut src = health::mk_simple_source(att.damage_type());
    // `new DamageSource(type, attacker)` (`ItemStack`) sets no raw position; the
    // attacker is the direct entity and supplies `getSourcePosition()` (`DamageSource`).
    src.direct_position = Some((att.pos.x, att.pos.y, att.pos.z));
    src.is_direct = Some(true);
    src.causing_is_player = att.is_player;
    src.causing_is_living_non_player = !att.is_player;
    src.direct_eid = Some(att.id);
    let attacker = mc_rules::enchant::EntityQuery {
        entity_type_name: att.is_player.then_some("minecraft:player"),
        is_player: att.is_player,
        ..Default::default()
    };
    src.causing = Some(attacker);
    src.direct = Some(attacker);
    src.location = crate::combat::victim_location(server, victim);
    src
}

fn hurt_target(
    server: &mut ServerState,
    target: i32,
    source: &DamageSource<'_>,
    amount: f32,
    attacker: i32,
    is_player_target: bool,
) -> bool {
    if is_player_target {
        // `hurt_player_full` applies `Player.hurtServer`'s difficulty scaling.
        health::hurt_player_full(server, target, source.clone(), amount, None, Some(attacker))
            .map(|r| r.success)
            .unwrap_or(false)
    } else if matches!(server.entity_of(target).map(|e| &e.data), Some(EntData::ArmorStand { .. })) {
        // `ArmorStand.hurtServer` (`ArmorStand`) through `hurtOrSimulate`.
        server.hurt_armor_stand(target, source, Some(attacker))
    } else {
        server.hurt_mob(target, source, amount, Some(attacker))
    }
}

/// `causeExtraKnockback` (`Player`) for one stab pass: the victim's
/// `knockback` (`LivingEntity`), through `knockback_mob` for a mob so
/// a sulfur cube's override runs first (`SulfurCube`), then the
/// attacker's `×0.6` horizontal damping and sprint drop (`Player`).
fn apply_knockback(
    server: &mut ServerState,
    att: &SpearAttacker,
    target: i32,
    amount: f32,
    comes_from_effect: bool,
    _old_movement: Vec3,
    damage: f32,
) {
    let radians = att.y_rot * 0.017_453_292_f32;
    let (xd, zd) = (f64::from(mc_rules::mth::sin(f64::from(radians))), -f64::from(mc_rules::mth::cos(f64::from(radians))));
    // An `ArmorStand` is a `LivingEntity` with no knockback resistance (`ArmorStand`), so it takes
    // `LivingEntity.knockback` like a mob. A crystal or interaction is not living: `Entity.push` (`Player`)
    // moves nothing the port ticks, so only the attacker's tail below applies to them.
    let victim_kb_res = match server.entity_of(target).map(|e| &e.data) {
        Some(EntData::Mob(mob)) if !server.players().players.contains_key(&target) => {
            Some(mob.living.attributes.value_now("knockback_resistance") as f64)
        }
        Some(EntData::ArmorStand { .. }) => Some(0.0),
        _ => None,
    };
    if let Some(kb_res) = victim_kb_res {
        let hit = beichen_state::entity_util::KnockbackHit {
            power: amount as f64,
            dir: Some((xd, zd)),
            attacker: Some(att.id),
            damage,
            comes_from_effect,
        };
        let mut kb_rng = server.game_rng();
        server.knockback_mob(target, &hit, kb_res, &mut kb_rng);
    } else if let Some((kb_res, on_ground, vel)) =
        server.players().players.get(&target).map(|p| (p.attributes.value_now("knockback_resistance") as f32, p.on_ground, p.delta))
    {
        let mut rng = health::McRand(server.game_rng());
        let (vx, vy, vz) = damage::knockback_velocity(
            amount,
            xd,
            zd,
            kb_res as f64,
            on_ground,
            (vel.x, vel.y, vel.z),
            &mut rng,
        );
        if let Some(p) = server.players_mut().players.get_mut(&target) {
            p.delta = Vec3::new(vx, vy, vz);
            p.hurt_marked = true;
            p.velocity_sync = true;
        }
    }
    if att.is_player {
        if let Some(p) = server.players_mut().players.get_mut(&att.id) {
            p.delta = Vec3::new(p.delta.x * 0.6, p.delta.y, p.delta.z * 0.6);
        }
        // `LivingEntity.knockback` ends with the attacker's `setSprinting(false)`
        // (`Player`), so the modifier goes too.
        crate::health::set_sprinting(server, att.id, false);
    }
}

// ---------------------------------------------------------------------------
// Kinetic charge (`ItemStack.onUseTick` → `KineticWeapon.damageEntities`)
// ---------------------------------------------------------------------------

/// `KineticWeapon.makeSound` (`KineticWeapon`): the charge-start
/// sound at the attacker.
pub fn play_charge_sound(server: &mut ServerState, player_id: i32, stack: &mc_protocol::item::ItemStack) {
    let defaults = beichen_menu::defaults::for_item(stack.item);
    let comps = spear_rules::SpearComponents::resolve(
        Some(&defaults.patch),
        Some(&health::stack_components(&server.core().enchantments, stack)),
    );
    let Some(k) = comps.kinetic else { return };
    let Some(name) = k.sound else { return };
    let Some(p) = server.players().players.get(&player_id) else { return };
    server.broadcast_sound(p.level, &name, p.pos, SoundSource::Players, 1.0, 1.0);
}

/// `ItemStack.onUseTick`'s kinetic arm for a player (`ItemStack`),
/// run before the countdown decrement (`LivingEntity.updateUsingItem`). Vanilla
/// passes `livingEntity.getUsedItemHand().asEquipmentSlot()`
/// (`ItemStack`, 26.3), so the attacker
/// snapshot must read the active hand rather than hardcode main hand.
pub fn charge_tick(server: &mut ServerState, player_id: i32, ticks_remaining: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let hand = p.use_item_hand;
    let Some(att) = player_attacker(server, player_id, hand) else { return };
    if !att.using_this_hand {
        return;
    }
    charge(server, att, hand, ticks_remaining);
}

/// The mob use-item tick for a spear charge (`LivingEntity.updateUsingItem`,
/// `LivingEntity`). The AI step has just armed or advanced
/// `use_item_ticks`; this tick's `ticksUsed` is the count before it.
pub fn mob_charge_tick(server: &mut ServerState, eid: i32) {
    let (using, ticks) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (mob.ai.state.is_using_item, mob.ai.state.use_item_ticks)
    };
    if !using {
        return;
    }
    let Some(att) = mob_attacker(server, eid) else { return };
    let ticks_used = (ticks - 1).max(0);
    let duration = use_duration(&att);
    charge(server, att, 0, duration - ticks_used);
}

/// `Item.getUseDuration` for the attacker's weapon (`Item`): the
/// stack's `use_duration` override, else the kinetic 72000.
fn use_duration(att: &SpearAttacker) -> i32 {
    spear_rules::kinetic_use_duration(
        beichen_menu::defaults::for_item(att.stack.item)
            .patch
            .get("minecraft:use_duration")
            .and_then(|t| t.as_f64())
            .map(|v| v as i32),
    )
}

/// `KineticWeapon.damageEntities` (`KineticWeapon`) for any attacker.
fn charge(server: &mut ServerState, att: SpearAttacker, hand: u8, ticks_remaining: i32) {
    let reg_arc = server.core().enchantments.clone();
    let Some(kinetic) = att.comps.kinetic.clone() else { return };
    // `int ticksUsed = stack.getUseDuration(user) - ticksRemaining`.
    let mut ticks_used = use_duration(&att) - ticks_remaining;
    if ticks_used < kinetic.delay_ticks {
        return;
    }
    ticks_used -= kinetic.delay_ticks;

    // `attackerSpeedProjection = look · getMotion(attacker)`.
    let motion = spear_rules::KineticWeapon::motion([att.known_speed.x, att.known_speed.y, att.known_speed.z]);
    let attacker_speed = dot(Vec3::new(motion[0], motion[1], motion[2]), att.look);
    // `actionFactor`.
    let factor = spear_rules::KineticWeapon::action_factor(att.is_player);

    let hits = ray_hits(server, &att, att.attack_range());
    let mut affected = false;
    for h in hits {
        // `wasRecentlyStabbed(other, contactCooldownTicks)`.
        if recently_stabbed(server, att.id, h.eid, kinetic.contact_cooldown_ticks) {
            continue;
        }
        remember_stabbed(server, att.id, h.eid);
        let target_motion = target_known_speed(server, h.eid);
        let target_speed = dot(Vec3::new(target_motion[0], target_motion[1], target_motion[2]), att.look);
        let relative_speed = (attacker_speed - target_speed).max(0.0);
        let dismount = kinetic
            .dismount_conditions
            .is_some_and(|c| c.test(ticks_used, attacker_speed, relative_speed, factor));
        let knockback = kinetic
            .knockback_conditions
            .is_some_and(|c| c.test(ticks_used, attacker_speed, relative_speed, factor));
        let damage = kinetic
            .damage_conditions
            .is_some_and(|c| c.test(ticks_used, attacker_speed, relative_speed, factor));
        if !(dismount || knockback || damage) {
            continue;
        }
        // `damageDealt = (float)baseMobDamage + Mth.floor(relativeSpeed * damageMultiplier)`.
        let dmg = att.base_attack_damage + (relative_speed * f64::from(kinetic.damage_multiplier)).floor() as f32;
        affected |= stab_attack(&reg_arc, server, &att, h.eid, dmg, damage, knockback, dismount, hand);
    }
    if affected {
        // `level().broadcastEntityEvent(livingEntity, (byte)2)`.
        server.broadcast_entity_event(att.id, 2);
        if let Some(name) = &kinetic.hit_sound {
            server.broadcast_sound(att.level, name, att.pos, SoundSource::Players, 1.0, 1.0);
        }
        // `CriteriaTriggers.SPEAR_MOBS_TRIGGER` for a player.
        if att.is_player {
            let stabbed = living_stabbed_count(server, att.id);
            server.adv_spear_mobs(att.id, stabbed);
        }
    }
}

/// The attacker snapshot for a mob that holds a spear (`LivingEntity` side of
/// `KineticWeapon.damageEntities`): feet and eye from the store centre, the
/// store's `yRot` as the head look, the mob's attribute values.
fn mob_attacker(server: &ServerState, eid: i32) -> Option<SpearAttacker> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let stack = mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone();
    let (_, h) = mob.dims();
    let h = f64::from(h);
    let feet_y = e.pos.y - h / 2.0;
    let defaults = beichen_menu::defaults::for_item(stack.item);
    let patch = health::stack_components(&server.core().enchantments, &stack);
    let comps = spear_rules::SpearComponents::resolve(Some(&defaults.patch), Some(&patch));
    let living = &mob.living;
    Some(SpearAttacker {
        id: eid,
        level: e.level,
        pos: Vec3::new(e.pos.x, feet_y, e.pos.z),
        eye: Vec3::new(e.pos.x, feet_y + h * 0.85, e.pos.z),
        look: view_vector(e.x_rot, e.y_rot),
        y_rot: e.y_rot,
        delta: e.vel,
        known_speed: e.last_known_speed,
        is_player: false,
        creative: false,
        attack_damage: living.attributes.value_now("attack_damage") as f32,
        interaction_range: living.attributes.value_now("entity_interaction_range") as f32,
        attack_knockback: living.attributes.value_now("attack_knockback") as f32,
        stack,
        comps,
        using_this_hand: true,
        strength_scale: 1.0,
        stack_components: patch,
        base_attack_damage: living.attributes.base_value("attack_damage") as f32,
    })
}

/// The attacker's contact-cooldown map: a player's, else a mob's.
fn enemy_memory(server: &ServerState, attacker: i32) -> Option<&std::collections::HashMap<i32, i64>> {
    match server.players().players.get(&attacker) {
        Some(p) => Some(&p.recent_kinetic_enemies),
        None => server
            .entity_of(attacker)
            .and_then(|e| e.recent_kinetic_enemies.as_deref()),
    }
}

fn enemy_memory_mut(server: &mut ServerState, attacker: i32) -> Option<&mut std::collections::HashMap<i32, i64>> {
    if server.players().players.contains_key(&attacker) {
        return server.players_mut().players.get_mut(&attacker).map(|p| &mut p.recent_kinetic_enemies);
    }
    server
        .entity_of_mut(attacker)
        .map(|e| e.recent_kinetic_enemies.get_or_insert_with(Default::default).as_mut())
}

/// `LivingEntity.wasRecentlyStabbed` (`LivingEntity`).
fn recently_stabbed(server: &ServerState, attacker: i32, target: i32, allowed: i32) -> bool {
    let now = server.core().tick_count as i64;
    enemy_memory(server, attacker)
        .and_then(|m| m.get(&target))
        .is_some_and(|&t| now - t < i64::from(allowed))
}

/// `LivingEntity.rememberStabbedEntity` (`LivingEntity`).
fn remember_stabbed(server: &mut ServerState, attacker: i32, target: i32) {
    let now = server.core().tick_count as i64;
    if let Some(m) = enemy_memory_mut(server, attacker) {
        m.insert(target, now);
    }
}

/// `LivingEntity.stabbedEntities(e -> e instanceof LivingEntity)`
/// (`LivingEntity`): the remembered enemies that are living.
fn living_stabbed_count(server: &ServerState, attacker: i32) -> i32 {
    let Some(m) = enemy_memory(server, attacker) else { return 0 };
    m.keys()
        .filter(|&&eid| {
            server.players().players.contains_key(&eid)
                || matches!(server.entity_of(eid).map(|e| &e.data), Some(EntData::Mob(_)))
        })
        .count() as i32
}

/// `KineticWeapon.getMotion(target)` (`KineticWeapon`).
fn target_known_speed(server: &ServerState, eid: i32) -> [f64; 3] {
    if let Some(p) = server.players().players.get(&eid) {
        return [p.last_known_speed.x, p.last_known_speed.y, p.last_known_speed.z];
    }
    match server.entity_of(eid) {
        Some(e) => [e.last_known_speed.x, e.last_known_speed.y, e.last_known_speed.z],
        None => [0.0; 3],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spear_wear_clamps_to_at_least_one_and_never_underflows() {
        assert_eq!(clamp_spear_wear(i32::MIN), 1);
        assert_eq!(clamp_spear_wear(-5), 1);
        assert_eq!(clamp_spear_wear(0), 1);
        assert_eq!(clamp_spear_wear(1), 1);
        assert_eq!(clamp_spear_wear(4), 4);
    }

    #[test]
    fn minimum_attack_charge_honors_patch_override_and_removal() {
        let mut stack = mc_protocol::item::ItemStack {
            item: mc_data::item::Item(1),
            count: 1,
            patch: mc_protocol::item::DataComponentPatch::EMPTY,
        };
        assert_eq!(minimum_attack_charge(&stack), 0.0);

        // Patched float override is honored and clamped to [0.0, 1.0].
        stack.patch.set(
            mc_data::components::MINIMUM_ATTACK_CHARGE,
            mc_protocol::item::DataComponent::Float(0.75),
        );
        assert_eq!(minimum_attack_charge(&stack), 0.75);

        stack.patch.set(
            mc_data::components::MINIMUM_ATTACK_CHARGE,
            mc_protocol::item::DataComponent::Float(f32::NAN),
        );
        assert_eq!(minimum_attack_charge(&stack), 0.0);

        // Explicit removal overrides any item default.
        let mut removed_patch = mc_protocol::item::DataComponentPatch::EMPTY;
        removed_patch
            .removed_mut()
            .push(mc_data::components::MINIMUM_ATTACK_CHARGE);
        let removed = mc_protocol::item::ItemStack {
            item: mc_data::item::Item(1),
            count: 1,
            patch: removed_patch,
        };
        assert_eq!(minimum_attack_charge(&removed), 0.0);
    }
}
