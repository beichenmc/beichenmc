//! OWNER: projectile item use — instant throws (`use`) + charged releases
//! (`releaseUsing`): snowball/egg/ender_pearl/splash_potion/lingering_potion/
//! experience_bottle/wind_charge/fire_charge, bow, trident, crossbow.
//!
//! Vanilla anchors (26.2 reference):
//! - `SnowballItem`/`EnderpearlItem`/`ThrowablePotionItem`/`WindChargeItem`/
//!   `ExperienceBottleItem.use` → `Projectile.spawnProjectileFromRotation`
//!   (`Projectile`) → `shootFromRotation` (eye -0.1 spawn,
//!   `-sin(yRot)*cos(xRot)` direction + `yOffset`, triangle spread, shooter
//!   momentum when airborne) → `itemStack.consume(1)` + `use_cooldown`.
//! - `BowItem.releaseUsing` (`BowItem`): `getPowerForTime` gate
//!   (pow < 0.1 → nothing), `pow*3` speed, crit when `pow == 1.0`, arrow
//!   stack consumed from the projectile slot (`getProjectile`).
//! - `TridentItem.releaseUsing` (`TridentItem`): `timeHeld < 10`
//!   gate, `spawnProjectileFromRotation` speed 2.5, durability 1.
//!
//! Contract with `items.rs` (the dispatcher):
//! - `instant_throw(server, eid, hand, stack)` — for instant-use
//!   projectiles; returns whether it consumed the use.
//! - `has_arrow(server, eid)` — `Player.getProjectile` for bows (inventory
//!   `minecraft:arrows` tag item or creative infinite).
//! - `release_use(server, eid)` — `releaseUsing` for `use_item_stack`.

use mc_data::math::Vec3;
use mc_physics::AabbExt as _;
use mc_protocol::item::ItemStack;

use beichen_player::entity::store::{EntData, ThrowableKind};
use crate::health;
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_state::misc_state::SoundSource;

/// `ThrowableItemProjectile` spawn Y offset (`owner.getEyeY() - 0.1`).
const THROW_EYE_OFFSET: f64 = 0.10000000149011612;

/// Item name → `ThrowableKind` + `spawnProjectileFromRotation` params
/// (`yOffset`, `pow`): potions/XP bottles arc (-20°), wind charge is flat.
fn throwable_for(name: &str) -> Option<(ThrowableKind, f32, f32)> {
    Some(match name {
        "minecraft:snowball" => (ThrowableKind::Snowball, 0.0, 1.5),
        // `IceBallItem.use` (`IceBallItem`, 26.4) — the same
        // `spawnProjectileFromRotation` shape as the snowball.
        "minecraft:ice_ball" => (ThrowableKind::IceBall, 0.0, 1.5),
        // `EggItem.use` (`EggItem`) — all three egg items are
        // `EggItem` (`Items`: egg / blue_egg / brown_egg) and
        // share `spawnProjectileFromRotation(ThrownEgg::new, …, 0.0F, 1.5F,
        // 1.0F)`.
        "minecraft:egg" | "minecraft:blue_egg" | "minecraft:brown_egg" => {
            (ThrowableKind::Egg, 0.0, 1.5)
        }
        "minecraft:ender_pearl" => (ThrowableKind::EnderPearl, 0.0, 1.5),
        // `ThrowablePotionItem.use` → `spawnProjectileFromRotation(this::createPotion, …)`;
        // `LingeringPotionItem.createPotion` builds `ThrownLingeringPotion`
        // (`LingeringPotionItem`), the splash item the splash throw.
        "minecraft:splash_potion" => (ThrowableKind::ThrownPotion, -20.0, 0.5),
        "minecraft:lingering_potion" => (ThrowableKind::LingeringPotion, -20.0, 0.5),
        "minecraft:experience_bottle" => (ThrowableKind::ThrownExpBottle, -20.0, 0.7),
        "minecraft:wind_charge" => (ThrowableKind::WindCharge, 0.0, 1.5),
        _ => return None,
    })
}

/// Paper `misc.disable-relative-projectile-velocity`
/// (`Projectile` #2, `WorldConfiguration`, default
/// `false`): with the knob on, `Projectile.shootFromRotation` does not inherit
/// the shooter's momentum. Vanilla knobs never disable it.
fn relative_velocity_disabled(server: &ServerState, eid: i32) -> bool {
    let knobs = server.entity_knobs(eid);
    knobs.base != beichen_paper::KnobBase::Vanilla
        && knobs.paper_world.disable_relative_projectile_velocity
}

/// `Projectile.shootFromRotation` (`Projectile`) — the shot
/// direction + spread + shooter momentum and the entity rotation vanilla
/// stores from it. Thin wrapper over `mc_rules::projectile::shoot_from_rotation`
/// (single source of truth) returning `(velocity, yaw_deg, pitch_deg)`.
pub fn shoot_from_rotation(
    y_rot_deg: f32,
    x_rot_deg: f32,
    y_offset: f32,
    pow: f32,
    uncertainty: f32,
    shooter_delta: Vec3,
    shooter_on_ground: bool,
    disable_relative_velocity: bool,
    rng: &mut impl rand::Rng,
) -> (Vec3, f32, f32) {
    mc_rules::projectile::shoot_from_rotation(
        x_rot_deg,
        y_rot_deg,
        y_offset,
        pow,
        uncertainty,
        shooter_delta,
        shooter_on_ground,
        disable_relative_velocity,
        rng,
    )
}

/// `Item.use` for instant-throw projectiles: spawn the projectile entity at
/// eye height, `consume(1)` in survival, `use_cooldown` applies (ender pearl
/// 1s, wind charge 0.5s — via `items::after_use` helpers).
/// Returns true when the item was a throwable (consumed or not).
pub fn instant_throw(server: &mut ServerState, eid: i32, hand: u8, stack: &ItemStack) -> bool {
    let Some((kind, y_off, pow)) = throwable_for(stack.item.name()) else {
        return false;
    };
    let (pos, y_rot, x_rot, delta, on_ground, creative, eye_h) = {
        let Some(p) = server.players().players.get(&eid) else { return false };
        (
            p.pos,
            p.y_rot,
            p.x_rot,
            p.delta,
            p.on_ground,
            p.gamemode == beichen_player::GAMEMODE_CREATIVE,
            // `owner.getEyeY()` — pose-aware eye height.
            beichen_player::pose_eye_height(p.pose),
        )
    };
    // `EggItem.use` (`EggItem`) — `SoundEvents.EGG_THROW` at the
    // player, `SoundSource.PLAYERS` (7), volume 0.5, pitch
    // `0.4F / (random.nextFloat() * 0.4F + 0.8F)`. Played before the spawn
    // and for all three egg items (the class behind egg/blue_egg/brown_egg,
    // `Items`).
    // `EggItem.use` (`EggItem`) — `SoundEvents.EGG_THROW` at the
    // player, `SoundSource.PLAYERS` (7), volume 0.5, pitch
    // `0.4F / (random.nextFloat() * 0.4F + 0.8F)` from the LEVEL's random.
    // `EnderpearlItem.use` (`EnderpearlItem`) is the same shape with
    // its own constants: `SoundEvents.ENDER_PEARL_THROW`
    // ("entity.ender_pearl.throw", SoundEvents), `SoundSource.NEUTRAL`
    // (6), volume 0.5. Both were missing: neither egg nor pearl played a throw
    // sound, which is the enderpearl DIFF's `sound_effect` finding (vanilla
    // sends sound 604 = ender_pearl.throw, neutral, 0.5).
    let throw_sound = match stack.item.name() {
        "minecraft:egg" | "minecraft:blue_egg" | "minecraft:brown_egg" => {
            Some(("minecraft:entity.egg.throw", SoundSource::Players))
        }
        "minecraft:ender_pearl" => Some(("minecraft:entity.ender_pearl.throw", SoundSource::Neutral)),
        // `SnowballItem.use` (`SnowballItem`), `WindChargeItem.use` (`WindChargeItem`,
        // NEUTRAL), `ExperienceBottleItem.use`, `SplashPotionItem.use` (PLAYERS) and
        // `LingeringPotionItem.use` (NEUTRAL): all `level.playSound(null, player.getX()…)`, the
        // positional overload, volume 0.5, pitch `0.4F / (random.nextFloat() * 0.4F + 0.8F)`.
        "minecraft:snowball" => Some(("minecraft:entity.snowball.throw", SoundSource::Neutral)),
        "minecraft:ice_ball" => Some(("minecraft:entity.ice_ball.throw", SoundSource::Neutral)),
        "minecraft:wind_charge" => Some(("minecraft:entity.wind_charge.throw", SoundSource::Neutral)),
        "minecraft:experience_bottle" => Some(("minecraft:entity.experience_bottle.throw", SoundSource::Neutral)),
        "minecraft:splash_potion" => Some(("minecraft:entity.splash_potion.throw", SoundSource::Players)),
        "minecraft:lingering_potion" => Some(("minecraft:entity.lingering_potion.throw", SoundSource::Neutral)),
        _ => None,
    };
    if let Some((sound, source)) = throw_sound {
        // `level.getRandom()` in both `use` methods — the shared game stream is
        // the level stand-in.
        let pitch = 0.4 / (server.game_rng().next_f32() * 0.4 + 0.8);
        server.broadcast_sound(server.player_level(eid), sound, pos, source, 0.5, pitch);
    }
    let rel_disabled = relative_velocity_disabled(server, eid);
    // `ThrowableItemProjectile(type, owner.getX(), owner.getEyeY()-0.1,
    // owner.getZ(), …)` — `pos` here is the entity CENTER (+half height).
    let spawn = Vec3::new(pos.x, pos.y + eye_h - THROW_EYE_OFFSET + 0.125, pos.z);
    let level = server.player_level(eid);
    // The projectile's own `Entity.random` stream carries
    // `shootFromRotation`'s spread (`Projectile.getMovementToShoot`,
    // `Projectile`); the spawned throw continues the stream.
    crate::host::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let (vel, shot_yaw, shot_pitch) =
            shoot_from_rotation(y_rot, x_rot, y_off, pow, 1.0, delta, on_ground, rel_disabled, rng);
        (
            EntData::Throwable { kind, owner: Some(eid), life: 0, stack: stack.clone(), accel: 0.0 },
            vel,
            shot_yaw,
            shot_pitch,
        )
    });
    if !creative {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            let flat = if hand == 1 { 45 } else { 36 + p.inventory.selected as usize };
            if let Some(s) = &mut p.inventory.slots[flat].0 {
                s.count -= 1;
                if s.count <= 0 {
                    p.inventory.slots[flat] = mc_protocol::item::Slot(None);
                }
                p.inventory.dirty.insert(flat);
            }
        }
    }
    // `applyAfterUseComponentSideEffects` — use_cooldown (ender pearl 1s,
    // wind charge 0.5s) + use_remainder (none on throwables). For an ender
    // pearl this already armed the item's own `minecraft:use_cooldown`
    // component (`ender_pearl.json` — 1.0 s = 20 ticks,
    // `mc_rules::projectile::ENDER_PEARL_COOLDOWN_TICKS`).
    finish_use_side_effects(server, eid, hand, stack);
    // Purpur `EnderpearlItem` adds a SECOND
    // `player.getCooldowns().addCooldown(itemStack, creative ?
    // enderPearlCooldownCreative : enderPearlCooldown)` (`PurpurWorldConfig
    //  Java`) after the component's, and the later insert wins. So
    // the knob *overrides* the component value; at the Purpur default
    // (`20`/`20` == the component) the observable result is identical to
    // vanilla, and a profile can now widen or shorten it. `0` = keep vanilla.
    if stack.item.name() == "minecraft:ender_pearl" {
        let ticks = if creative {
            server.entity_knobs(eid).purpur.ender_pearl_creative_cooldown
        } else {
            server.entity_knobs(eid).purpur.ender_pearl_cooldown
        };
        if ticks > 0 {
            server.add_item_cooldown(
                eid,
                stack.item.name().to_string(),
                ticks as i32,
            );
        }
    }
    true
}

/// Re-export of `items::after_use_side_effects` for this module's use path
/// (instant-use items run the same post-use pipeline).
fn finish_use_side_effects(server: &mut ServerState, eid: i32, hand: u8, before: &ItemStack) {
    let slot = {
        let Some(p) = server.players().players.get(&eid) else { return };
        if hand == 1 { 45 } else { 36 + p.inventory.selected as usize }
    };
    server.after_use_side_effects(eid, slot, before);
}

/// `Player.getProjectile(bow)` — first `minecraft:arrows` tag item in the
/// inventory (vanilla scans the inventory, offhand first? vanilla order:
/// `getProjectile` picks `pickProjectile` — offhand quiver slot first, then
/// inventory scan). Bots carry plain `minecraft:arrow`.
pub fn has_arrow(server: &ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    if p.gamemode == beichen_player::GAMEMODE_CREATIVE {
        return true;
    }
    p.inventory
        .slots
        .iter()
        .any(|s| {
            s.0.as_ref()
                .map(|st| mc_data::tags::item_contains("minecraft:arrows", st.item.0))
                .unwrap_or(false)
        })
}

/// `Player.getProjectile` first arrows-tag stack is a spectral arrow
/// (`SpectralArrowItem.createArrow`).
fn first_arrow_is_spectral(server: &ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    let mut idxs: Vec<usize> = Vec::with_capacity(p.inventory.slots.len());
    if p.inventory.slots.len() > 45 {
        idxs.push(45);
    }
    idxs.extend((0..p.inventory.slots.len()).filter(|&i| i != 45));
    for flat in idxs {
        let Some(stack) = &p.inventory.slots[flat].0 else { continue };
        if !mc_data::tags::item_contains("minecraft:arrows", stack.item.0) {
            continue;
        }
        return stack.item.name() == "minecraft:spectral_arrow";
    }
    false
}

/// `Item.releaseUsing` for the using stack — bow fires an arrow, trident
/// throws itself, crossbow loads/fires. Default: nothing (the caller's
/// `stopUsingItem` runs).
pub fn release_use(server: &mut ServerState, eid: i32) {
    // One `Arc` clone: the registry borrow must outlive the `&mut server`
    // argument below (the definitions are shared, not copied).
    let reg_arc = server.core().enchantments.clone();
    let (stack, remaining, hand, y_rot, x_rot, pos, delta, on_ground, eye_h) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let Some(s) = p.use_item_stack.clone() else { return };
        (
            s,
            p.use_item_remaining,
            p.use_item_hand,
            p.y_rot,
            p.x_rot,
            p.pos,
            p.delta,
            p.on_ground,
            // `owner.getEyeY()` — pose-aware eye height.
            beichen_player::pose_eye_height(p.pose),
        )
    };
    let name = stack.item.name().to_string();
    health::stop_using_item(server, eid);
    match name.as_str() {
        "minecraft:bow" => {
            release_bow(server, eid, stack, remaining, hand, pos, y_rot, x_rot, delta, on_ground, eye_h)
        }
        "minecraft:trident" => release_trident(
            &reg_arc,
            server,
            eid,
            stack,
            remaining,
            pos,
            y_rot,
            x_rot,
            delta,
            on_ground,
            eye_h,
        ),
        _ => {}
    }
}

/// `Projectile.applyOnProjectileSpawned` (`Projectile`) →
/// `EnchantmentHelper.onProjectileSpawned` (`EnchantmentHelper`):
/// after the projectile is in the level, the weapon's
/// `minecraft:projectile_spawned` effects run with the PROJECTILE as the
/// effect entity. Flame is the vanilla entry — an `ignite` of 100 ticks —
/// and its whole observable effect is the arrow leaving the bow on fire,
/// which is what makes an arrow ignite its victim for 5 s
/// (`AbstractArrow`).
///
/// `pickup_stack` is the drawn ammo (`spawnProjectile`'s `itemStack`
/// parameter); vanilla runs the pickup item's own effects first and then the
/// weapon's unless the two are the same item.
pub fn apply_projectile_spawned(
    server: &mut ServerState,
    projectile_eid: i32,
    pickup_stack: &ItemStack,
    weapon: Option<&ItemStack>,
) {
    let reg_arc = server.core().enchantments.clone();
    let projectile_query = mc_rules::enchant::EntityQuery {
        entity_type_name: Some("minecraft:arrow"),
        ..Default::default()
    };
    let mut effects: Vec<mc_rules::enchant::AppliedEffect> = Vec::new();
    {
        let comps = health::stack_components(&reg_arc, pickup_stack);
        let mut rand = health::McRand(server.game_rng());
        effects.extend(mc_rules::enchant::projectile_spawned_effects(
            &reg_arc,
            &comps,
            projectile_query,
            &mut rand,
        ));
    }
    if let Some(weapon) = weapon {
        if weapon.item != pickup_stack.item {
            let comps = enchant_components(weapon);
            let mut rand = health::McRand(server.game_rng());
            effects.extend(mc_rules::enchant::projectile_spawned_effects(
                &reg_arc,
                &comps,
                projectile_query,
                &mut rand,
            ));
        }
    }
    if effects.is_empty() {
        return;
    }
    let pos = server
        .entity_of(projectile_eid)
        .map(|e| e.pos)
        .unwrap_or_default();
    for effect in &effects {
        crate::enchant_effects::apply(server, projectile_eid, None, effect, pos);
    }
}

/// `BowItem.releaseUsing`: power gate <0.1, arrow spawn, consume projectile
/// + 1 durability, `ARROW_SHOOT` sound. `ProjectileWeaponItem.shoot` pays the
/// weapon's durability through the used `InteractionHand`
/// (`BowItem`,
/// `ProjectileWeaponItem`, 26.3).
#[allow(clippy::too_many_arguments)]
fn release_bow(
    server: &mut ServerState,
    eid: i32,
    bow: ItemStack,
    remaining: i32,
    hand: u8,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    delta: Vec3,
    on_ground: bool,
    eye_h: f64,
) {
    let held = crate::health::use_duration_ticks(&bow) - remaining;
    let pow = mc_rules::projectile::bow_power_for_time(held);
    if pow < 0.1 {
        return;
    }
    if !has_arrow(server, eid) {
        return;
    }
    let rel_disabled = relative_velocity_disabled(server, eid);
    // `AbstractArrow` base damage = 2.0 (`AbstractArrow.setBaseDamage`
    // default in `AbstractArrow`; `BowItem.shoot` leaves it at 2).
    let crit = pow == 1.0;
    // `ProjectileWeaponItem.createProjectile` → `ArrowItem.createArrow`
    // vs `SpectralArrowItem.createArrow` (`ProjectileWeaponItem`,
    // `SpectralArrowItem`).
    let spectral = first_arrow_is_spectral(server, eid);
    // Vanilla spawn is the shooter's eye height minus 0.1; the store keeps
    // the physics CENTER, so add the arrow half-height (0.25) to convert
    // the vanilla feet-position into the `Kinematics` convention.
    let spawn = Vec3::new(pos.x, pos.y + eye_h - 0.1 + 0.25, pos.z);
    let level = server.player_level(eid);
    // The draw's ammo use (`ProjectileWeaponItem.useAmmo`, `ProjectileWeaponItem`, `EnchantmentHelper
    // .processAmmoUse`) decides the pickup before the spawn: a draw that spends nothing (creative, or Infinity's `set 0`)
    // fires an intangible copy, which is CREATIVE_ONLY (`AbstractArrow`); a spent arrow stays ALLOWED for its
    // player owner (`ArrowItem`, `AbstractArrow.setOwner`, `AbstractArrow`).
    let ammo_to_use = if is_creative(server, eid) {
        0
    } else {
        let ammo_query = first_arrow_stack(server, eid).map(|s| mc_rules::enchant::ToolQuery {
            item_id: Some(s.item.0 as u32),
            item_name: Some(s.item.name()),
        });
        let comps = enchant_components(&bow);
        let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
        let mut rand = health::McRand(server.game_rng());
        mc_rules::enchant::process_ammo_use(reg, &comps, ammo_query, 1, &mut rand)
    };
    let pickup = if ammo_to_use == 0 { 2 } else { 1 };
    let potion = arrow_potion_contents(server, eid);
    // `getPotionDurationScale` off the fired stack (`Arrow`); the
    // bow path draws `Player.getProjectile`, whose stack carries it.
    let potion_scale = first_arrow_stack(server, eid)
        .map(|s| match s.patch.get(mc_data::components::POTION_DURATION_SCALE) {
            Some(mc_protocol::item::DataComponent::Float(v)) => *v,
            _ => match beichen_menu::defaults::for_item(s.item)
                .patch
                .get("minecraft:potion_duration_scale")
                .and_then(|t| t.as_f64())
            {
                Some(v) => v as f32,
                None => 1.0,
            },
        })
        .unwrap_or(1.0);
    let drawn = first_arrow_stack(server, eid);
    let pickup_item = drawn
        .as_ref()
        .map(|s| Box::new(ItemStack { count: 1, ..s.clone() }));
    // The arrow's own `Entity.random` stream carries
    // `shootFromRotation`'s spread (`Projectile.getMovementToShoot`,
    // `Projectile`); the spawned arrow continues the stream.
    let fired_eid = crate::host::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let (vel, shot_yaw, shot_pitch) = shoot_from_rotation(
            y_rot,
            x_rot,
            0.0,
            pow * 3.0,
            1.0,
            delta,
            on_ground,
            rel_disabled,
            rng,
        );
        (
            EntData::Arrow {
                base_damage: 2.0,
                crit,
                pickup,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner: Some(eid),
                spectral,
                // Tipped arrows keep their potion contents on the entity
                // (`Arrow` reads `getPickupItemStackOrigin().potionContents`);
                // plain arrows carry None → COLOR -1.
                potion: potion.map(Box::new),
                // `Arrow.getPotionDurationScale` (`Arrow`) —
                // `minecraft:tipped_arrow`'s 0.125, so a 3600-tick effect
                // lands as 450. Plain arrows have no component → 1.0.
                potion_scale,
                fired_from_weapon: Some(Box::new(bow.clone())),
                pierced_killed: Vec::new(),
                pickup_item,
            },
            vel,
            shot_yaw,
            shot_pitch,
        )
    });
    // `Projectile.spawnProjectile` → `applyOnProjectileSpawned`
    // (`Projectile`): flame's `projectile_spawned` ignite runs
    // once the arrow is in the level.
    if let Some(drawn) = drawn {
        apply_projectile_spawned(server, fired_eid, &drawn, Some(&bow));
    }
    let creative = is_creative(server, eid);
    if !creative {
        if ammo_to_use > 0 {
            // `projectile.split(ammoToUse)`: one arrow per shot, plus the bow's own durability use
            // (`ProjectileWeaponItem`).
            consume_one_arrow(server, eid);
        }
        server.hurt_hand(eid, hand, 1);
    }
    server.broadcast_sound(
        level,
        "minecraft:entity.arrow.shoot",
        pos,
        SoundSource::Players,
        1.0,
        1.0 / (splitmix_f32(server.core().tick_count) * 0.4 + 1.2) + pow * 0.5,
    );
}

/// `TridentItem.releaseUsing` (`TridentItem`): the `timeHeld < 10`
/// gate, then the branch on `getTridentSpinAttackStrength`:
/// a riptide trident only fires `isInWaterOrRain() && !isPassenger()` (
/// else), both branches pay `hurtWithoutBreaking(1)` and
/// the sound is `pickHighestLevel(TRIDENT_SOUND)` else `TRIDENT_THROW`
/// the throw runs `consumeAndReturn(1)` ( → `ThrownTrident`
/// speed 2.5 / inaccuracy 1.0, creative keeps the stack and the
/// trident becomes CREATIVE_ONLY), while the riptide branch pushes
/// the player along the look vector, arms `startAutoSpinAttack(20, 8.0F, …)`
/// and hops when on ground — no throw, no consume.
fn release_trident(
    reg: &mc_rules::enchant::Enchantments,
    server: &mut ServerState,
    eid: i32,
    trident: ItemStack,
    remaining: i32,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    delta: Vec3,
    on_ground: bool,
    eye_h: f64,
) {
    let held = crate::health::use_duration_ticks(&trident) - remaining;
    if !mc_rules::projectile::trident_can_throw(held) {
        return;
    }
    let Some(used) = server.players().players.get(&eid).map(crate::health::used_flat_slot) else {
        return;
    };
    let Some(using) = server.players().players.get(&eid).and_then(|p| p.inventory.slots[used].0.clone()) else {
        return;
    };
    // `float riptideStrength = EnchantmentHelper.getTridentSpinAttackStrength(itemStack, player)`
    // (`TridentItem`, `EnchantmentHelper`) over the
    // held stack; the draw runs on the player's own random stream
    // (`holder.getRandom()` → `Player.random`, `beichen-player/lib.rs`).
    let riptide = {
        let comps = crate::health::stack_components(&server.core().enchantments, &using);
        let mut rng = match server.players().players.get(&eid) {
            Some(p) => crate::health::McRand(p.random.clone()),
            None => return,
        };
        let s = mc_rules::enchant::get_trident_spin_attack_strength(reg, &comps, &mut rng);
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.random = rng.0;
        }
        s
    };
    // `if (!(riptideStrength > 0.0F) || player.isInWaterOrRain() && !player.isPassenger())`
    // else `return false` (`TridentItem`): a riptide
    // release outside water/rain (or as a passenger) does nothing at all —
    // no durability, no sound, no throw.
    if riptide > 0.0 {
        let wet = server.player_in_water_or_rain(eid);
        let passenger = server.players().players.get(&eid).is_some_and(|p| p.vehicle.is_some());
        if !(wet && !passenger) {
            return;
        }
    }
    if next_damage_will_break(&using) {
        return;
    }
    // `Holder<SoundEvent> sound = pickHighestLevel(TRIDENT_SOUND).orElse(TRIDENT_THROW)`
    // (`TridentItem`) — `riptide_N` by level for a riptide stack.
    let sound = {
        let comps = crate::health::stack_components(&server.core().enchantments, &using);
        let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
        mc_rules::enchant::pick_trident_sound(reg, &comps)
            .unwrap_or_else(|| "minecraft:item.trident.throw".to_owned())
    };
    // `awardStat(Stats.ITEM_USED.get(this))` (`TridentItem`): the
    // `used` counter for the trident.
    server.award_item_used(
        eid,
        &using.item.name().to_string(),
    );
    // `itemStack.hurtWithoutBreaking(1, player)` — BOTH branches.
    crate::health::hurt_used_without_breaking(server, eid, 1);
    let Some(damaged) = server.players().players.get(&eid).and_then(|p| p.inventory.slots[used].0.clone()) else {
        return;
    };
    if riptide > 0.0 {
        // Riptide (`TridentItem`).
        riptide_spin(server, eid, riptide, &sound, damaged, y_rot, x_rot, on_ground);
        return;
    }
    let creative = is_creative(server, eid);
    // `consumeAndReturn(1, player)` (`ItemStack`): the copy has count 1.
    let thrown = ItemStack { count: 1, ..damaged };
    // `if (player.hasInfiniteMaterials()) trident.pickup = CREATIVE_ONLY` (`TridentItem`).
    let pickup = if creative { 2 } else { 1 };
    let rel_disabled = relative_velocity_disabled(server, eid);
    let spawn = Vec3::new(pos.x, pos.y + eye_h - 0.1 + 0.25, pos.z);
    let level = server.player_level(eid);
    // The trident's own `Entity.random` stream carries
    // `shootFromRotation`'s spread (`Projectile.getMovementToShoot`,
    // `Projectile`); the spawned trident continues the stream.
    let trident = crate::host::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let (vel, shot_yaw, shot_pitch) = shoot_from_rotation(
            y_rot,
            x_rot,
            0.0,
            2.5,
            1.0,
            delta,
            on_ground,
            rel_disabled,
            rng,
        );
        (EntData::new_trident(thrown, Some(eid), pickup), vel, shot_yaw, shot_pitch)
    });
    if !creative {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            if let Some(s) = &mut p.inventory.slots[used].0 {
                s.count -= 1;
                if s.count <= 0 {
                    p.inventory.slots[used] = mc_protocol::item::Slot(None);
                }
                p.inventory.dirty.insert(used);
            }
        }
    }
    // `level.playSound(null, trident, sound.value(), SoundSource.PLAYERS, 1.0F, 1.0F)` (`TridentItem`): the
    // source is the spawned ThrownTrident, so the client gets `entity_sound_effect` keyed by the trident's id.
    server.broadcast_entity_sound(trident, &sound, SoundSource::Players, 1.0, 1.0);
}

/// The riptide branch of `TridentItem.releaseUsing`: the look
/// vector scaled by `riptideStrength / dist`, `player.push`, `startAutoSpinAttack(20, 8.0F, itemStack)`,
/// the on-ground `move(SELF, (0, 1.2, 0))` hop and the riptide
/// sound. The stack is not consumed.
#[allow(clippy::too_many_arguments)]
fn riptide_spin(
    server: &mut ServerState,
    eid: i32,
    riptide: f32,
    sound: &str,
    stack: ItemStack,
    y_rot: f32,
    x_rot: f32,
    on_ground: bool,
) {
    // `TridentItem.releaseUsing`'s riptide velocity (`TridentItem`), computed through `Mth` as vanilla does.
    let launch = mc_rules::projectile::riptide_push(x_rot, y_rot, riptide);
    // `player.push(xd, yd, zd)` (`Entity`): the delta grows
    // in place; `needsSync` sends the motion to the TRACKING players only —
    // the releasing client already predicted the same push locally
    // (`ServerEntity`, unlike `hurtMarked`'s …AndSelf).
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.delta.x += launch.x;
        p.delta.y += launch.y;
        p.delta.z += launch.z;
    }
    health::send_push_motion(server, eid);
    // Notify anticheat of the authoritative Riptide launch so Bedrock players receive
    // the 20-tick spin-attack movement grace window without false rollbacks.
    server.ac_on_riptide_launch(eid);
    // `player.startAutoSpinAttack(20, 8.0F, itemStack)` (
    // `Player`): 20 ticks, 8.0F, the held stack as the spin
    // weapon; living-flag bit 4 goes out with it.
    crate::combat::start_auto_spin_attack(server, eid, 20, 8.0, stack);
    // `if (player.onGround()) player.move(MoverType.SELF, new Vec3(0.0, 1.1999999284744263, 0.0))`
    // .
    if on_ground {
        hop_up(server, eid, 1.1999999284744263);
    }
    // `level.playSound(null, player, sound.value(), SoundSource.PLAYERS, 1.0F, 1.0F)`: the source is
    // the PLAYER entity, so the client gets `entity_sound_effect`, not a positional sound.
    server.broadcast_entity_sound(eid, sound, SoundSource::Players, 1.0, 1.0);
}

/// The on-ground riptide hop (`TridentItem`): lift the player
/// up to `max` blocks, clipped by block collision exactly as vanilla's
/// `Entity.move` clips the move against the block shapes. A straight-up
/// move is monotone (a face that blocks the box keeps blocking it as the
/// box rises), so the probe bisects the clip face — the same collision
/// check the boat/dismount paths use (`vehicle/boat.rs:212`), with the
/// same 1e-5 deflate so a resting box on the floor is free
/// (`vehicle/mod.rs:268`). The server position is the authority; the
/// vanilla client runs the same hop locally inside its own
/// `releaseUsing`, so no position packet follows.
fn hop_up(server: &mut ServerState, eid: i32, max: f64) {
    let Some((level, feet)) = server.players().players.get(&eid).map(|p| (p.level, p.pos)) else {
        return;
    };
    let lift = {
        let free = |lift: f64| {
            let probe = health::player_hitbox(Vec3::new(feet.x, feet.y + lift, feet.z))
                .deflated(1.0e-5, 1.0e-5, 1.0e-5);
            let getter = beichen_player::entity::store::PhysicsWorld {
                world: &server.level(level).world,
            };
            !mc_physics::box_collides(probe, &getter, &[], None)
        };
        if free(max) {
            max
        } else {
            let (mut lo, mut hi) = (0.0, max);
            for _ in 0..10 {
                let mid = (lo + hi) * 0.5;
                if free(mid) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lo
        }
    };
    if lift > 0.0
        && let Some(p) = server.players_mut().players.get_mut(&eid)
    {
        p.pos.y += lift;
    }
}

/// `TridentItem.use` (`TridentItem`): the use FAILs when the
/// trident would break on the next damage and when a riptide
/// trident (`getTridentSpinAttackStrength > 0`) is used outside water/rain
/// ( — unlike the release gate there is no passenger clause).
pub fn trident_can_start_using(server: &mut ServerState, eid: i32, stack: &ItemStack) -> bool {
    if next_damage_will_break(stack) {
        return false;
    }
    let comps = crate::health::stack_components(&server.core().enchantments, stack);
    let mut rng = match server.players().players.get(&eid) {
        Some(p) => crate::health::McRand(p.random.clone()),
        None => return false,
    };
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    let riptide = mc_rules::enchant::get_trident_spin_attack_strength(reg, &comps, &mut rng);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.random = rng.0;
    }
    riptide <= 0.0 || server.player_in_water_or_rain(eid)
}

/// `ItemStack.nextDamageWillBreak`: the stack is damageable and one point of damage from breaking.
pub fn next_damage_will_break(stack: &ItemStack) -> bool {
    let max = beichen_menu::max_damage(stack);
    beichen_menu::is_damageable(stack) && beichen_menu::damage(stack) >= max - 1
}


fn is_creative(server: &ServerState, eid: i32) -> bool {
    server
        .players().players
        .get(&eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false)
}
/// `Player.getProjectile` arrow stack's `potion_contents`: tipped arrows keep
/// their contents on the entity (color + `doPostHurtEffects`); plain/spectral
/// carry None. Offhand first, then inventory scan — same order as
/// `has_arrow`/`consume_one_arrow`.
fn arrow_potion_contents(server: &ServerState, eid: i32) -> Option<mc_protocol::item::PotionContents> {
    let p = server.players().players.get(&eid)?;
    let mut slots: Vec<usize> = Vec::with_capacity(p.inventory.slots.len());
    if p.inventory.slots.len() > 45 {
        slots.push(45);
    }
    slots.extend((0..p.inventory.slots.len()).filter(|&i| i != 45));
    for flat in slots {
        let Some(stack) = &p.inventory.slots[flat].0 else { continue };
        if !mc_data::tags::item_contains("minecraft:arrows", stack.item.0) {
            continue;
        }
        if stack.item.name() == "minecraft:spectral_arrow" {
            return None;
        }
        return match stack.patch.get(mc_data::components::POTION_CONTENTS) {
            Some(mc_protocol::item::DataComponent::PotionContents(pc)) => Some(pc.clone()),
            _ => None,
        };
    }
    None
}

/// Remove one `minecraft:arrows`-tag stack item (inventory scan order:
/// vanilla `getProjectile` checks offhand first then the hotbar/inventory;
/// we scan all slots and take the first match).
/// The stack `Player.getProjectile(bow)` would draw (`Player`):
/// the offhand projectile first, then an inventory scan for the
/// `minecraft:arrows` tag. Used to build the spawned arrow's pickup stack
/// (`AbstractArrow.pickupItemStack`, which carries `potion_contents`,
/// `potion_duration_scale` and `intangible_projectile`).
fn first_arrow_stack(server: &ServerState, eid: i32) -> Option<ItemStack> {
    let p = server.players().players.get(&eid)?;
    let mut idxs: Vec<usize> = Vec::with_capacity(p.inventory.slots.len());
    if p.inventory.slots.len() > 45 {
        idxs.push(45);
    }
    idxs.extend((0..p.inventory.slots.len()).filter(|&i| i != 45));
    idxs.into_iter().find_map(|flat| {
        p.inventory.slots[flat]
            .0
            .clone()
            .filter(|s| mc_data::tags::item_contains("minecraft:arrows", s.item.0))
    })
}

fn consume_one_arrow(server: &mut ServerState, eid: i32) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    // Offhand first (`Player.getProjectile` prefers the offhand projectile
    // slot), then the rest.
    let order = (0..p.inventory.slots.len())
        .map(|i| if i == 45 { usize::MAX } else { i })
        .collect::<Vec<_>>();
    let mut idxs: Vec<usize> = Vec::with_capacity(p.inventory.slots.len());
    if p.inventory.slots.len() > 45 {
        idxs.push(45);
    }
    idxs.extend((0..p.inventory.slots.len()).filter(|&i| i != 45));
    let _ = order;
    for flat in idxs {
        let is_arrow = p.inventory.slots[flat]
            .0
            .as_ref()
            .map(|s| mc_data::tags::item_contains("minecraft:arrows", s.item.0))
            .unwrap_or(false);
        if is_arrow {
            if let Some(s) = &mut p.inventory.slots[flat].0 {
                s.count -= 1;
                if s.count <= 0 {
                    p.inventory.slots[flat] = mc_protocol::item::Slot(None);
                }
            }
            p.inventory.dirty.insert(flat);
            return;
        }
    }
}

/// Cheap deterministic f32 in [0,1) from a seed — `random.nextFloat()` for
/// pitch variance (visual only; determinism not needed).
fn splitmix_f32(seed: u64) -> f32 {
    let mut z = seed.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^= z >> 31;
    (z >> 40) as f32 / (1u64 << 24) as f32
}

// ---------------------------------------------------------------------------
// `CrossbowItem` (`CrossbowItem`, 26.2) —
// hold to charge (the load completes in `onUseTick`), then the NEXT `use`
// fires the stored `CHARGED_PROJECTILES` (`use`); `releaseUsing`
//  only gates the after-use side effects (26.2 does not shoot on
// release).
// ---------------------------------------------------------------------------

/// `mc_rules::enchant::Rand` adapter over the server game rng.
struct GameRand<'a>(&'a mut mc_random::GameRng);
impl mc_rules::enchant::Rand for GameRand<'_> {
    fn next_float(&mut self) -> f32 {
        self.0.next_f32()
    }
}

/// `{minecraft:enchantments: {id: level}}` view of a stack for
/// `mc_rules::enchant` (`for_each`, `enchant.rs:941-954`). The wire
/// `enchantments` ids are `holderRegistry` indexes into the
/// `minecraft:enchantment` synced registry (`DataComponents.ENCHANTMENTS`),
/// so the id→name goes through `mc_data::synced`.
fn enchant_components(stack: &ItemStack) -> mc_nbt::Compound {
    let mut root = mc_nbt::Compound::new();
    if let Some(mc_protocol::item::DataComponent::Enchantments(list)) =
        stack.patch.get(mc_data::components::ENCHANTMENTS)
    {
        let mut map = mc_nbt::Compound::new();
        for (id, lvl) in list {
            let all: &[mc_data::synced::SyncedRegistry] = &mc_data::synced::ALL;
            let name = all
                .iter()
                .find(|r| r.name == "minecraft:enchantment")
                .and_then(|r| r.entries.get(*id as usize).copied());
            if let Some(name) = name {
                map.insert(name.to_string(), mc_nbt::Tag::Int(*lvl));
            }
        }
        root.insert("minecraft:enchantments", mc_nbt::Tag::Compound(map));
    }
    root
}

/// `THIS_ENTITY` query for the shooter (`entityContext`,
/// `Enchantment`).
fn shooter_query(is_player: bool) -> mc_rules::enchant::EntityQuery<'static> {
    mc_rules::enchant::EntityQuery {
        entity_type_id: None,
        entity_type_name: None,
        is_fall_flying: false,
        fall_distance: 0.0,
        is_player,
        ..Default::default()
    }
}

/// `CrossbowItem.getChargeDuration` (`CrossbowItem`):
/// `floor(EnchantmentHelper.modifyCrossbowChargingTime(…, 1.25F) * 20)` —
/// 25 ticks without Quick Charge. The value effect never samples
/// (`NoRand`).
fn crossbow_charge_ticks(reg: &mc_rules::enchant::Enchantments, stack: &ItemStack) -> i32 {
    let comps = enchant_components(stack);
    let secs = mc_rules::enchant::modify_crossbow_charge_time(reg, &comps, 1.25, &mut mc_rules::enchant::NoRand);
    (secs * 20.0).floor() as i32
}

/// `CrossbowItem.getPowerForTime` (`CrossbowItem`):
/// `min(1, timeHeld / chargeDuration)`.
fn crossbow_power_for_time(time_held: i32, charge_ticks: i32) -> f32 {
    if charge_ticks <= 0 {
        return 1.0;
    }
    ((time_held as f32) / (charge_ticks as f32)).min(1.0)
}

/// `CrossbowItem.isCharged` (`CrossbowItem`).
fn is_crossbow_charged(stack: &ItemStack) -> bool {
    matches!(
        stack.patch.get(mc_data::components::CHARGED_PROJECTILES),
        Some(mc_protocol::item::DataComponent::ItemStackTemplates(t)) if !t.is_empty()
    )
}

/// `DataComponents.CHARGED_PROJECTILES` → stacks (and clear the component,
/// `CrossbowItem.performShooting`).
fn take_charged(stack: &mut ItemStack) -> Vec<ItemStack> {
    let Some(mc_protocol::item::DataComponent::ItemStackTemplates(t)) =
        stack.patch.get(mc_data::components::CHARGED_PROJECTILES)
    else {
        return Vec::new();
    };
    if t.is_empty() {
        return Vec::new();
    }
    let out: Vec<ItemStack> = t
        .iter()
        .map(|tpl| ItemStack {
            item: mc_data::item::Item(tpl.item as u16),
            count: tpl.count,
            patch: tpl.patch.clone(),
        })
        .collect();
    stack.patch.set(mc_data::components::CHARGED_PROJECTILES,
        mc_protocol::item::DataComponent::ItemStackTemplates(Vec::new()),
    );
    out
}

/// `ProjectileWeaponItem.ARROW_OR_FIREWORK` / `ARROW_ONLY`
/// (`CrossbowItem`).
fn is_crossbow_ammo(s: &ItemStack, allow_firework: bool) -> bool {
    mc_data::tags::item_contains("minecraft:arrows", s.item.0)
        || (allow_firework && s.item.name() == "minecraft:firework_rocket")
}

/// `Player.getProjectile(heldWeapon)` (`Player`) for the
/// crossbow: `getHeldProjectile(ARROW_OR_FIREWORK)`
/// (`ProjectileWeaponItem` — offhand then main hand), else the
/// inventory scan with `ARROW_ONLY`, else the creative virtual arrow.
/// Returns the flat slot (`None` = the virtual arrow).
fn crossbow_ammo(server: &ServerState, eid: i32) -> Option<(Option<usize>, ItemStack)> {
    let p = server.players().players.get(&eid)?;
    let main_flat = 36 + p.inventory.selected as usize;
    for &flat in &[45usize, main_flat] {
        if let Some(s) = p.inventory.slots.get(flat).and_then(|s| s.0.clone()) {
                if is_crossbow_ammo(&s, true) {
                return Some((Some(flat), s));
            }
        }
    }
    for flat in 0..p.inventory.slots.len() {
        if flat == 45 || flat == main_flat {
            continue;
        }
        if let Some(s) = p.inventory.slots.get(flat).and_then(|s| s.0.clone()) {
            if is_crossbow_ammo(&s, false) {
                return Some((Some(flat), s));
            }
        }
    }
    if p.gamemode == beichen_player::GAMEMODE_CREATIVE {
        let arrow = mc_data::item::Item::from_name("minecraft:arrow")?;
        return Some((
            None,
            ItemStack { item: arrow, count: 1, patch: Default::default() },
        ));
    }
    None
}

/// `CrossbowItem.use` (`CrossbowItem`): a charged crossbow fires
/// (`performShooting`), otherwise the charge starts when ammo is present
/// (FAIL else). Returns whether the click was consumed (CONSUME/FAIL).
pub fn crossbow_use(server: &mut ServerState, eid: i32, hand: u8, stack: &ItemStack) -> bool {
    if is_crossbow_charged(stack) {
        crossbow_shoot(server, eid, hand);
        // `ItemStack.use` applies `applyAfterUseComponentSideEffects` after
        // the result (`ItemStack`).
        let slot = {
            let Some(p) = server.players().players.get(&eid) else { return true };
            if hand == 1 { 45 } else { 36 + p.inventory.selected as usize }
        };
        server.after_use_side_effects(eid, slot, stack);
        return true;
    }
    if crossbow_ammo(server, eid).is_some() {
        // `player.startUsingItem(hand)` + the `startSoundPlayed` /
        // `midLoadSoundPlayed` reset — modelled as tick
        // thresholds in [`crossbow_use_tick`].
        health::start_using_item(server, eid, hand);
        return true;
    }
    false // `InteractionResult.FAIL`
}

/// `CrossbowItem.onUseTick` (`CrossbowItem`): loading sounds at
/// 20% and 50% of `getChargeDuration`, and the automatic
/// `tryLoadProjectiles` at 100% (with the end sound). `ticks_remaining` is the
/// use count the tick starts with, before `updateUsingItem`'s decrement
/// (`LivingEntity`).
pub fn crossbow_use_tick(server: &mut ServerState, eid: i32, ticks_remaining: i32) {
    let (stack, duration) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let Some(s) = p.use_item_stack.clone() else { return };
        (s, p.use_item_duration)
    };
    let used = (duration - ticks_remaining).max(0);
    if stack.item.name() != "minecraft:crossbow" {
        return;
    }
    let dur = crossbow_charge_ticks(&server.core().enchantments, &stack).max(1);
    // `tickPercent >= 0.2` / `>= 0.5` once per threshold
    // (`startSoundPlayed`/`midLoadSoundPlayed` gates).
    if used * 5 >= dur && (used - 1) * 5 < dur {
        server.broadcast_sound(server.player_level(eid), "minecraft:item.crossbow.loading_start", server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default(), SoundSource::Players, 0.5, 1.0);
    }
    if used * 2 >= dur && (used - 1) * 2 < dur {
        server.broadcast_sound(server.player_level(eid), "minecraft:item.crossbow.loading_middle", server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default(), SoundSource::Players, 0.5, 1.0);
    }
    // `tickPercent >= 1.0 && !isCharged && tryLoadProjectiles`.
    if used >= dur && !is_crossbow_charged(&stack) {
        if try_load_projectiles(server, eid) {
            // `CrossbowItem`'s load-end pitch is `level.getRandom()`
            // (`CrossbowItem`) — the shared game stream is the
            // level stand-in.
            let pitch = 1.0 / (server.game_rng().next_f32() * 0.5 + 1.0) + 0.2;
            server.broadcast_sound(
                server.player_level(eid),
                "minecraft:item.crossbow.loading_end",
                server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default(),
                SoundSource::Players,
                1.0,
                pitch,
            );
        }
    }
}

/// `CrossbowItem.releaseUsing` (`CrossbowItem`) — returns the
/// `applyAfterUseComponentSideEffects` gate: fully charged (and loaded) at
/// release. 26.2 does NOT shoot here — `use` fires the charged bolts.
pub fn crossbow_release(server: &mut ServerState, eid: i32) {
    let (stack, remaining) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let Some(s) = p.use_item_stack.clone() else { return };
        (s, p.use_item_remaining)
    };
    let held = health::use_duration_ticks(&stack) - remaining;
    if crossbow_power_for_time(held, crossbow_charge_ticks(&server.core().enchantments, &stack)) >= 1.0 && is_crossbow_charged(&stack)
    {
        let slot = {
            let Some(p) = server.players().players.get(&eid) else { return };
            if p.use_item_hand == 1 { 45 } else { 36 + p.inventory.selected as usize }
        };
        server.after_use_side_effects(eid, slot, &stack);
    }
    health::stop_using_item(server, eid);
}

/// `CrossbowItem.tryLoadProjectiles` (`CrossbowItem`,
/// 26.3) receives the live used-hand stack from `onUseTick`, so the
/// component belongs on `getUsedItemHand`, not always on the selected mainhand.
/// → `ProjectileWeaponItem.draw`/`useAmmo` (`ProjectileWeaponItem`):
/// `processProjectileCount` copies (Multishot 3); the first consumes one
/// ammo (Infinity draws an intangible copy), the rest are forced-infinite
/// `INTANGIBLE_PROJECTILE` copies.
fn try_load_projectiles(server: &mut ServerState, eid: i32) -> bool {
    let Some((flat, ammo)) = crossbow_ammo(server, eid) else { return false };
    let Some(p) = server.players().players.get(&eid) else { return false };
    let weapon_flat = beichen_state::entity_util::hand_slot(p, p.use_item_hand);
    let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let weapon = p.inventory.slots.get(weapon_flat).and_then(|s| s.0.clone());
    let Some(weapon) = weapon else { return false };
    // Idempotent: vanilla's `isCharged(itemStack)` sees the loaded component
    // because `updatingUsingItem` aliases `useItem` to the hand stack
    // (`LivingEntity`); our use snapshot does not refresh.
    if is_crossbow_charged(&weapon) {
        return true;
    }
    let comps = enchant_components(&weapon);
    let is_player = true;
    let mut drawn: Vec<ItemStack> = Vec::new();
    // `EnchantmentHelper`'s projectile-count/ammo effects draw from
    // `holder.getRandom()` (`EnchantmentHelper`) — the
    // shooter's own `Entity.random` stream.
    // `Arc` clone (one refcount bump) so the borrow survives the `&mut server`
    // call below; the definitions themselves are not copied.
    let reg_arc = server.core().enchantments.clone();
    let n = server
        .entity_random(eid)
        .map(|rng| {
            let mut rand = GameRand(rng);
            mc_rules::enchant::process_projectile_count(&reg_arc, &comps, shooter_query(is_player), 1, &mut rand)
        })
        .unwrap_or(1);
    for i in 0..n {
        let force_infinite = i > 0;
        let ammo_to_use = if !force_infinite && !creative {
            server
                .entity_random(eid)
                .map(|rng| {
                    let mut rand = GameRand(rng);
                    let ammo_query = mc_rules::enchant::ToolQuery {
                        item_id: Some(ammo.item.0 as u32),
                        item_name: Some(ammo.item.name()),
                    };
                    mc_rules::enchant::process_ammo_use(
                        &reg_arc,
                        &comps,
                        Some(ammo_query),
                        1,
                        &mut rand,
                    )
                })
                .unwrap_or(0)
        } else {
            0
        };
        if ammo_to_use == 0 {
            // `copyWithCount(1)` + `INTANGIBLE_PROJECTILE`.
            let mut copy = ItemStack { item: ammo.item, count: 1, patch: ammo.patch.clone() };
            copy.patch.set(mc_data::components::INTANGIBLE_PROJECTILE, mc_protocol::item::DataComponent::Unit);
            drawn.push(copy);
            continue;
        }
        // `projectile.split(ammoToUse)` from the source slot.
        let Some(src) = flat else { break };
        let Some(p) = server.players_mut().players.get_mut(&eid) else { break };
        let Some(slot) = p.inventory.slots.get_mut(src).and_then(|s| s.0.as_mut()) else { break };
        if ammo_to_use > slot.count {
            break;
        }
        let used = ItemStack { item: slot.item, count: ammo_to_use, patch: slot.patch.clone() };
        slot.count -= ammo_to_use;
        if slot.count <= 0 {
            p.inventory.slots[src] = mc_protocol::item::Slot(None);
        }
        p.inventory.dirty.insert(src);
        drawn.push(used);
    }
    if drawn.is_empty() {
        return false;
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        if let Some(slot) = p.inventory.slots.get_mut(weapon_flat) {
            let Some(s) = slot.0.as_mut() else { return true };
            s.patch.set(mc_data::components::CHARGED_PROJECTILES,
                mc_protocol::item::DataComponent::ItemStackTemplates(
                    drawn
                        .iter()
                        .map(|d| mc_protocol::item::ItemStackTemplate {
                            item: d.item.0 as i32,
                            count: d.count,
                            patch: d.patch.clone(),
                        })
                        .collect(),
                ),
            );
            p.inventory.dirty.insert(weapon_flat);
        }
    }
    true
}

/// `CrossbowItem.shootProjectile`'s shot (`CrossbowItem`) for an arrow or a firework: the view vector turned
/// by `angle` degrees about the up vector, then `Projectile.shoot`, which adds no shooter momentum. Returns the velocity
/// and the rotation `shoot` stores.
fn crossbow_shot(x_rot: f32, y_rot: f32, angle: f32, power: f32, rng: &mut impl rand::Rng) -> (Vec3, f32, f32) {
    let aim = mc_rules::projectile::crossbow_shot_vector(x_rot, y_rot, angle);
    let vel = mc_rules::projectile::shoot(aim, power, 1.0, rng);
    let (yaw, pitch) = mc_rules::projectile::shot_rotation(vel);
    (vel, yaw, pitch)
}

/// `CrossbowItem.performShooting` (`CrossbowItem`) →
/// `ProjectileWeaponItem.shoot` (`ProjectileWeaponItem`): each
/// stored projectile flies with its multishot `angle` offset (rotating the
/// view around the shooter's up axis — a yaw shift), fires the
/// `CROSSBOW_SHOOT` sound at `getShotPitch` (`CrossbowItem`)
/// and pays the weapon `getDurabilityUse` (3 for fireworks, 1
/// otherwise) through the used `InteractionHand`
/// (`ProjectileWeaponItem`, 26.3).
fn crossbow_shoot(server: &mut ServerState, eid: i32, hand: u8) {
    let reg_arc = server.core().enchantments.clone();
    let (mut weapon, y_rot, x_rot, pos, eye_h, is_player) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let Some(s) = p.inventory.slots.get(if hand == 1 { 45 } else { 36 + p.inventory.selected as usize }).and_then(|s| s.0.clone()) else {
            return;
        };
        (s, p.y_rot, p.x_rot, p.pos, beichen_player::pose_eye_height(p.pose), true)
    };
    let shots = take_charged(&mut weapon);
    if shots.is_empty() {
        return;
    }
    // `CrossbowItem.fireProjectiles` → `SHOT_CROSSBOW.trigger` (`CrossbowItem`).
    server.adv_shot_crossbow(eid, &weapon);
    // The emptied `CHARGED_PROJECTILES` goes back on the held stack.
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        let flat = if hand == 1 { 45 } else { 36 + p.inventory.selected as usize };
        if let Some(slot) = p.inventory.slots.get_mut(flat) {
            let Some(s) = slot.0.as_mut() else { return };
            s.patch.set(mc_data::components::CHARGED_PROJECTILES,
                mc_protocol::item::DataComponent::ItemStackTemplates(Vec::new()),
            );
            p.inventory.dirty.insert(flat);
        }
    }
    // `getShootingPower` (`CrossbowItem`): any firework in the
    // loaded set → 1.6, else 3.15.
    let power = if shots.iter().any(|s| s.item.name() == "minecraft:firework_rocket") {
        1.6
    } else {
        3.15
    };
    let comps = enchant_components(&weapon);
    // `EnchantmentHelper`'s crossbow spread effects draw from
    // `holder.getRandom()` (`EnchantmentHelper`) — the
    // shooter's own `Entity.random` stream.
    let max_angle = server
        .entity_random(eid)
        .map(|rng| {
            let mut rand = GameRand(rng);
            mc_rules::enchant::process_projectile_spread(&reg_arc, &comps, shooter_query(is_player), 0.0, &mut rand)
        })
        .unwrap_or(0.0);
    // `ProjectileWeaponItem.shoot`: the fan's angle of each projectile, in the order they are shot.
    let angles = mc_rules::projectile::multishot_angles(shots.len(), max_angle);
    for (i, shot) in shots.into_iter().enumerate() {
        if shot.is_empty() {
            continue;
        }
        let angle = angles[i];
        let intangible = shot.patch.get(mc_data::components::INTANGIBLE_PROJECTILE).is_some();
        let is_firework = shot.item.name() == "minecraft:firework_rocket";
        if is_firework {
            // `CrossbowItem.createProjectile` (`CrossbowItem`):
            // `new FireworkRocketEntity(level, stack, shooter, x, eyeY -
            // 0.15, z, true)` — lifetime `10 * (1 + flightDuration) +
            // nextInt(6) + nextInt(7)` (`FireworkRocketEntity`).
            // The ctor + `shoot` draws are the rocket's own
            // `Entity.random` stream (`spawn_entity_built`).
            let flight = match shot.patch.get(mc_data::components::FIREWORKS) {
                Some(mc_protocol::item::DataComponent::Fireworks(f)) => f.flight_duration,
                _ => 0,
            };
            let spawn = Vec3::new(pos.x, pos.y + eye_h - 0.15 + 0.125, pos.z);
            let level = server.player_level(eid);
            crate::host::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
                let lifetime = 10 * (1 + flight) + rng.next_int(6) + rng.next_int(7);
                // `CrossbowItem.shootProjectile` (`CrossbowItem`): the shot is `crossbow_shot`.
                let (vel, shot_yaw, shot_pitch) = crossbow_shot(x_rot, y_rot, angle, power, rng);
                (
                    // `CrossbowItem.getProjectile` (`CrossbowItem`): `shotAtAngle` is true.
                    EntData::Firework { life: 0, lifetime, owner: Some(eid), attached: None, stack: shot, shot_at_angle: true },
                    vel,
                    shot_yaw,
                    shot_pitch,
                )
            });
        } else {
            // `ProjectileWeaponItem.createProjectile` →
            // `ArrowItem.createArrow`; `isCrit` = `shooter instanceof
            // Player` (`CrossbowItem`) and the pierce level comes
            // from the weapon (`AbstractArrow`). The piercing
            // enchant draw is `holder.getRandom()`; the shot spread is the
            // arrow's own `Entity.random` (`Projectile`).
            let pierce = {
                server
                    .entity_random(eid)
                    .map(|rng| {
                        let mut rand = GameRand(rng);
                        let reg: &mc_rules::enchant::Enchantments = &reg_arc;
                        let tool = mc_rules::enchant::ToolQuery {
                            item_id: None,
                            item_name: Some("minecraft:arrow"),
                        };
                        mc_rules::enchant::get_piercing_count(reg, &comps, Some(tool), &mut rand)
                    })
                    .unwrap_or(0)
            };
            let spawn = Vec3::new(pos.x, pos.y + eye_h - 0.1 + 0.25, pos.z);
            let level = server.player_level(eid);
            let spectral = shot.item.name() == "minecraft:spectral_arrow";
            let potion = match shot.patch.get(mc_data::components::POTION_CONTENTS) {
                Some(mc_protocol::item::DataComponent::PotionContents(pc)) => Some(pc.clone()),
                _ => None,
            };
            // `Arrow.getPotionDurationScale` (`Arrow`) off the
            // loaded stack.
            let potion_scale = match shot.patch.get(mc_data::components::POTION_DURATION_SCALE) {
                Some(mc_protocol::item::DataComponent::Float(v)) => *v,
                _ => match beichen_menu::defaults::for_item(shot.item)
                    .patch
                    .get("minecraft:potion_duration_scale")
                    .and_then(|t| t.as_f64())
                {
                    Some(v) => v as f32,
                    None => 1.0,
                },
            };
            let pickup_item = Some(Box::new({
                let mut p = ItemStack { count: 1, ..shot.clone() };
                p.patch.clear(mc_data::components::INTANGIBLE_PROJECTILE);
                p
            }));
            let bolt_eid = crate::host::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
                let (vel, shot_yaw, shot_pitch) = crossbow_shot(x_rot, y_rot, angle, power, rng);
                (
                    EntData::Arrow {
                        base_damage: 2.0,
                        crit: is_player,
                        // `INTANGIBLE_PROJECTILE` copies (multishot extras,
                        // Infinity/creative draws) cannot be picked up.
                        pickup: if intangible { 2 } else { 1 },
                        life: 0,
                        in_ground: false,
                        in_ground_time: 0,
                        in_block_state: None,
                        pierce: pierce.max(0) as u8,
                        owner: Some(eid),
                        spectral,
                        potion: potion.map(Box::new),
                        potion_scale,
                        fired_from_weapon: Some(Box::new(weapon.clone())),
                        pierced_killed: Vec::new(),
                        pickup_item,
                    },
                    vel,
                    shot_yaw,
                    shot_pitch,
                )
            });
            // `Projectile.spawnProjectile` → `applyOnProjectileSpawned`
            // (`Projectile`) — flame on a crossbow too.
            apply_projectile_spawned(server, bolt_eid, &shot, Some(&weapon));
            // `arrow.setSoundEvent(CROSSBOW_HIT)` (`CrossbowItem`)
            // — the store's arrow carries no hit-sound override (noted).
        }
        // `weapon.hurtAndBreak(getDurabilityUse(projectile), shooter, hand)`
        // (`ProjectileWeaponItem`) — stops when the weapon breaks.
        let damage = if is_firework { 3 } else { 1 };
        server.hurt_hand(eid, hand, damage);
        if server.held_stack_is_empty(eid, hand) {
            break;
        }
        // `getShotPitch` (`CrossbowItem`) —
        // `getRandomShotPitch(..., livingEntity.getRandom())`, the shooter's
        // own `Entity.random` stream.
        let pitch = if i == 0 {
            1.0
        } else {
            let range = if (i & 1) == 1 { 0.63 } else { 0.43 };
            server
                .entity_random(eid)
                .map(|rng| 1.0 / (rng.next_f32() * 0.5 + 1.8) + range)
                .unwrap_or(1.0)
        };
        server.broadcast_sound(server.player_level(eid), "minecraft:item.crossbow.shoot", pos, SoundSource::Players, 1.0, pitch);
    }
}
