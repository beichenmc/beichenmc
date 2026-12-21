//! `DispenserBlock.dispenseFrom` (26.3, `world/level/block/DispenserBlock:`) and
//! `DropperBlock.dispenseFrom` (`DropperBlock:`), run from the scheduled tick that
//! `DispenserBlock.neighborChanged` arms (4 ticks, `DispenserBlock`, ported in
//! `beichen-world/src/blocks/redstone.rs`). The tick is handed to the host by
//! `beichen-world/src/ticks.rs` because a drop spawns an item entity.
//!
//! Ported:
//! - `DispenserBlockEntity.getRandomSlot` (`DispenserBlockEntity`): a reservoir pick over the
//!   non-empty slots, one `nextInt` draw per non-empty slot.
//! - An empty pick: `levelEvent(1001)`, plus `gameEvent(BLOCK_ACTIVATE)` for the dispenser only
//!   (`DispenserBlock`, `DropperBlock`).
//! - `DefaultDispenseItemBehavior` (`core/dispenser/DefaultDispenseItemBehavior:` `execute`,
//!   `spawnItem`, `playDefaultSound`, `playDefaultAnimation`): one item drops from the front, with the
//!   accuracy-6 velocity and the 1000 click and 2000 smoke events.
//! - `DropperBlock.dispenseFrom`: the container in front takes one item (`HopperBlockEntity.addItem`);
//!   with no container the default drop runs, with its sound and smoke (`DropperBlock`).
//!
//! - The bone meal and TNT registry entries (`DispenseItemBehavior`), both
//!   `OptionalDispenseItemBehavior`: success plays 1000, failure 1001, then the 2000 smoke.
//!
//! Also ported (`core/dispenser/DispenseItemBehavior`): projectiles, boats, mob and fluid buckets, flint and
//! steel, shulker boxes, glowstone, shears, brush, honeycomb, minecarts, chests on horses, equipment (with the
//! per-type slot gates), spawn eggs, the armour stand and the carved pumpkin.
//!
//! NOT ported (open): the water bottle on a `CONVERTIBLE_TO_MUD` block (`DispenseItemBehavior`), the spawn egg's
//! `tryMoveDown` (`SpawnEggItemBehavior`), and the beehive honey release (see the honeycomb doc).

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use beichen_world::access::LevelAccess as _;
use beichen_world::blocks::dir;
use beichen_world::blocks::prop;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::items_nbt::{empty_stack, items_from_be};
use beichen_world::list_container::stack_max_stack_size;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_random::LegacyRandomSource;

use crate::bonemeal;
use crate::entities::spawn_entity_built;
use beichen_player::entity::living::MobData;
use beichen_player::entity::store::{EntData, PhysicsWorld, ThrowableKind};
use crate::buckets::{self, EmptySound};
use beichen_world::fluid::{self as fluid_world, FluidKind};
use crate::entities::{broadcast_level_event, spawn_item_entity_overwritten};
use crate::hopper;
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `DispenserBlockEntity` size (`DispenserBlockEntity`, 3x3 = 9 slots); the dropper shares it.
const SIZE: usize = 9;
/// `DefaultDispenseItemBehavior.DEFAULT_ACCURACY` (`DefaultDispenseItemBehavior`).
const DEFAULT_ACCURACY: f64 = 6.0;

/// `RandomSource.triangle(mean, spread)` = `mean + spread * (nextDouble() - nextDouble())`
/// (`RandomSource`).
fn triangle(rng: &mut LegacyRandomSource, mean: f64, spread: f64) -> f64 {
    let a = rng.next_double();
    let b = rng.next_double();
    mean + spread * (a - b)
}

/// `DispenserBlockEntity.getRandomSlot` (`DispenserBlockEntity`): every non-empty slot draws
/// `nextInt(odds++)` and the last success wins.
fn random_slot(items: &[ItemStack], rng: &mut LegacyRandomSource) -> Option<usize> {
    let mut pick = None;
    let mut odds = 1;
    for (i, stack) in items.iter().enumerate() {
        if !stack.is_empty() {
            if rng.next_int_bound(odds) == 0 {
                pick = Some(i);
            }
            odds += 1;
        }
    }
    pick
}

/// `DispenserBlock.getDispensePosition` with the default scale 0.7 and zero offset
/// (`DispenserBlock`): the block centre pushed 0.7 toward the facing.
fn dispense_position(pos: BlockPos, facing: u8) -> Vec3 {
    let (dx, dy, dz) = dir::step(facing);
    Vec3::new(
        pos.x as f64 + 0.5 + 0.7 * dx as f64,
        pos.y as f64 + 0.5 + 0.7 * dy as f64,
        pos.z as f64 + 0.5 + 0.7 * dz as f64,
    )
}

/// `DefaultDispenseItemBehavior.spawnItem` (`DefaultDispenseItemBehavior`): the item drops from
/// `position` (lowered by 0.125 on a vertical face, 0.15625 otherwise), with `pow` = `nextDouble * 0.1 +
/// 0.2` and a triangle spread per axis. Pickup delay 0, the `new ItemEntity` constructor value
/// (`ItemEntity`).
pub fn spawn_item(server: &mut beichen_state::ServerState, level: LevelId, one: ItemStack, facing: u8, position: Vec3) {
    let lower = if facing == dir::UP || facing == dir::DOWN { 0.125 } else { 0.15625 };
    let spawn = Vec3::new(position.x, position.y - lower, position.z);
    let (sx, _, sz) = dir::step(facing);
    let spread = 0.0172275 * DEFAULT_ACCURACY;
    let rng = &mut server.level_mut(level).world_ticks.random;
    let pow = rng.next_double() * 0.1 + 0.2;
    let vx = triangle(rng, sx as f64 * pow, spread);
    let vy = triangle(rng, 0.2, spread);
    let vz = triangle(rng, sz as f64 * pow, spread);
    spawn_item_entity_overwritten(server, level, spawn, Vec3::new(vx, vy, vz), one, 0);
}

/// `DefaultDispenseItemBehavior.dispense`: `execute` (split one off the front and drop it),
/// then `playDefaultSound` (`levelEvent 1000`) and `playDefaultAnimation` (`levelEvent 2000`, data = the
/// facing's 3D index). Returns the slot's remainder.
fn default_dispense(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    drop_with_sound(server, level, pos, facing, stack, 1000)
}

/// The default drop with an explicit sound event: an optional behaviour that failed plays 1001
/// (`OptionalDispenseItemBehavior.playSound`) and still drops (`super.execute`). The smoke is always 2000.
fn drop_with_sound(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack, event: i32) -> ItemStack {
    let mut remainder = stack.clone();
    let one = ItemStack { count: 1, ..stack.clone() };
    remainder.count -= 1;
    if remainder.count <= 0 {
        remainder = empty_stack();
    }
    spawn_item(server, level, one, facing, dispense_position(pos, facing));
    broadcast_level_event(server, level, event, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    remainder
}

/// `OptionalDispenseItemBehavior.playSound` (`OptionalDispenseItemBehavior`): 1000 on success,
/// 1001 on failure; the smoke (2000) comes from `DefaultDispenseItemBehavior.playAnimation`.
fn optional_sound(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, success: bool) {
    broadcast_level_event(server, level, if success { 1000 } else { 1001 }, pos, 0);
}

/// `BoneMealItem` registry entry (`DispenseItemBehavior`): `growCrop` or `growWaterPlant` at
/// the target. Both shrink the stack when they consume a meal (`BoneMealItem`); success fires
/// `levelEvent(1505, target, 15)` before the sound.
fn dispense_bone_meal(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let consumed = bonemeal::grow_crop(server, level, target) || bonemeal::grow_water_plant(server, level, target, None);
    let mut remainder = stack.clone();
    if consumed {
        remainder.count -= 1;
        if remainder.count <= 0 {
            remainder = empty_stack();
        }
        broadcast_level_event(server, level, 1505, target, 15);
    }
    optional_sound(server, level, pos, consumed);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    remainder
}

/// `DispenseItemBehavior`'s POTION entry (`DispenseItemBehavior`): a water potion in front of a
/// `CONVERTIBLE_TO_MUD` block sprays five splash particles above the dispenser, plays `BOTTLE_EMPTY` at the dispenser,
/// fires `FLUID_PLACE` there, sets mud at the target (`setBlockAndUpdate`), and leaves a glass bottle. Any other potion,
/// or a target that does not convert, takes the default drop.
fn dispense_water_potion(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack) -> ItemStack {
    use mc_protocol::item::DataComponent;
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let water = mc_data::registry::protocol_id("minecraft:potion", "minecraft:water");
    let is_water = matches!(stack.patch.get(mc_data::components::POTION_CONTENTS), Some(DataComponent::PotionContents(pc)) if pc.potion == water);
    if !is_water || !server.level(level).world.block_state(target).is_in_tag("minecraft:convertible_to_mud") {
        return default_dispense(server, level, pos, facing, stack);
    }
    for _ in 0..5 {
        let mut rng = server.game_rng();
        let at = Vec3::new(pos.x as f64 + rng.next_f64(), pos.y as f64 + 1.0, pos.z as f64 + rng.next_f64());
        beichen_combat::fishing::send_particles(server, level, "minecraft:splash", at, 1, Vec3::new(0.0, 0.0, 0.0), 1.0);
    }
    crate::entities::broadcast_sound(server, level, "minecraft:item.bottle.empty", Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5), SoundSource::Blocks, 1.0, 1.0);
    server.level_ctx(level).game_event_at(GameEvent::FLUID_PLACE, pos, GameEventCtx::of_source(None));
    let mud = mc_data::block::Block::from_name("minecraft:mud").expect("mud").default_state();
    server.set_block(level, target, mud, beichen_world::update::flags::UPDATE_ALL);
    let bottle = ItemStack { item: mc_data::item::Item::from_name("minecraft:glass_bottle").expect("glass_bottle"), count: 1, patch: Default::default() };
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, bottle);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// `TNT` registry entry (`DispenseItemBehavior`): with `tnt_explodes` off the dispense fails
/// (`setSuccess(false)`); otherwise a `PrimedTnt` with no igniter appears at the target's bottom centre,
/// the `TNT_PRIMED` sound and `ENTITY_PLACE` game event fire, and one TNT is consumed. The sulfur-cube
/// swallow (`SulfurCubeBlockDispenseItemBehavior.dispenseBlock`) runs first when a sulfur cube is in front.
fn dispense_tnt(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let mut remainder = stack.clone();
    let success = beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::TNT_EXPLODES);
    // `DispenseItemBehavior`: a sulfur cube in front swallows the TNT before it primes.
    if success && sulfur_cube_takes(server, level, target, stack) {
        optional_sound(server, level, pos, true);
        broadcast_level_event(server, level, 2000, pos, facing as i32);
        return consumed_one(stack);
    }
    if success {
        beichen_world::spawn::request_primed_tnt(&mut server.level_ctx(level), target, 80, None);
        // `level.playSound(null, tnt.getX(), tnt.getY(), tnt.getZ(), TNT_PRIMED, …)` (`DispenseItemBehavior`):
        // the `PrimedTnt` sits at the bottom centre of the target cell.
        server.level_ctx(level).broadcast_sound_vec(
            Vec3::new(target.x as f64 + 0.5, target.y as f64, target.z as f64 + 0.5),
            "minecraft:entity.tnt.primed",
            1.0,
            1.0,
        );
        server.level_ctx(level).game_event_at(GameEvent::ENTITY_PLACE, target, GameEventCtx::of_source(None));
        remainder.count -= 1;
        if remainder.count <= 0 {
            remainder = empty_stack();
        }
    }
    optional_sound(server, level, pos, success);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    remainder
}

/// `ItemStack.hurtAndBreak(1, …)` for a dispenser (`ItemStack`): the unbreaking roll
/// (`processDurabilityChange`, `EnchantmentHelper`), then the damage write; a stack whose damage
/// reaches its max breaks and is removed.
fn hurt_and_break(server: &mut beichen_state::ServerState, stack: &ItemStack) -> ItemStack {
    hurt_and_break_by(server, stack, 1)
}

/// `ItemStack.hurtAndBreak(amount, …)` for a dispenser (see [`hurt_and_break`]).
fn hurt_and_break_by(server: &mut beichen_state::ServerState, stack: &ItemStack, amount: i32) -> ItemStack {
    let max = beichen_menu::max_damage(stack);
    if !beichen_menu::is_damageable(stack) {
        return stack.clone();
    }
    let comps = beichen_combat::health::stack_components(&server.core().enchantments, stack);
    let name = stack.item.name().to_string();
    let n = {
        let mut rng = beichen_combat::health::McRand(server.game_rng());
        mc_rules::enchant::process_durability_change(&server.core().enchantments, &comps, amount, Some(stack.item.0 as u32), Some(&name), &mut rng)
    };
    if n <= 0 {
        return stack.clone();
    }
    let d = beichen_menu::damage(stack) + n;
    if d >= max {
        return empty_stack();
    }
    let mut out = stack.clone();
    out.patch.set(mc_data::components::DAMAGE, mc_protocol::item::DataComponent::Int(d));
    out
}

/// `FlintAndSteelDispenseItemBehavior.execute` (`FlintAndSteelDispenseItemBehavior`), an
/// `OptionalDispenseItemBehavior` that starts as success: a sulfur cube at the target would be primed
/// (not ported). Then a cell that can hold fire gets `BaseFireBlock.getState` with `BLOCK_PLACE`; a lightable
/// campfire, candle or candle cake lights (`BLOCK_CHANGE`); TNT is primed and removed, or the dispense fails
/// when `tnt_explodes` is off. A success hurts the flint and steel.
fn dispense_flint_and_steel(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let flags = beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE;
    let mut success = true;
    let target_state = server.level(level).world.block_state(target);
    let fire = beichen_world::fire::state_for_position(&mut server.level_ctx(level), target);
    let fire_fits = target_state.is_air()
        && !fire.is_air()
        && (beichen_world::blocks::can_survive_state(&mut server.level_ctx(level), fire, target)
            || beichen_world::portal::can_light_portal(&server.level_ctx(level), target));
    let name = target_state.block().name();
    let lightable = (name.contains("campfire") || name.contains("candle"))
        && target_state.property("lit") == Some("false")
        && target_state.property("waterlogged") != Some("true");
    if ignite_explosive_cube(server, level, target) {
        // A lit explosive cube skips the fire and block branches (`FlintAndSteelDispenseItemBehavior`).
    } else if fire_fits {
        server.set_block(level, target, fire, flags);
        server.level_ctx(level).game_event_at(GameEvent::BLOCK_PLACE, target, GameEventCtx::of_source(None));
    } else if lightable {
        server.set_block(level, target, beichen_world::blocks::set(target_state, "lit", "true"), flags);
        server.level_ctx(level).game_event_at(GameEvent::BLOCK_CHANGE, target, GameEventCtx::of_source(None));
    } else if name == "minecraft:tnt" {
        if beichen_world::blocks::misc::prime_tnt(&mut server.level_ctx(level), target, None) {
            server.set_block(level, target, mc_data::block::BlockState::AIR, 3);
        } else {
            success = false;
        }
    }
    optional_sound(server, level, pos, success);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    if success {
        hurt_and_break(server, stack)
    } else {
        stack.clone()
    }
}

/// `Items.GLOWSTONE` (`DispenseItemBehavior`): a respawn anchor below its full charge (4) takes one
/// `RespawnAnchorBlock.charge(null, …)`, and a full one fails the dispense (1001). Any other target takes the
/// default drop.
fn dispense_glowstone(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let state = server.level(level).world.block_state(target);
    if state.block().name() != "minecraft:respawn_anchor" {
        return default_dispense(server, level, pos, facing, stack);
    }
    let charges = prop(state, "charges").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    let success = charges != 4;
    let mut remainder = stack.clone();
    if success {
        crate::blocks::charge_respawn_anchor(server, level, None, target, state, charges);
        remainder.count -= 1;
        if remainder.count <= 0 {
            remainder = empty_stack();
        }
    }
    optional_sound(server, level, pos, success);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    remainder
}

/// `ProjectileItem.DispenseConfig` (`ProjectileItem`) with the item overrides: the position function
/// (`scale`, `offset`), `uncertainty`, `power` and the dispense event (`overrideDispenseEvent`, default 1002 from
/// `ProjectileDispenseBehavior.playSound`). `charge` marks the fire and wind charges, whose `asProjectile` draws
/// three triangles from the level random before the shot (`FireChargeItem`, `WindChargeItem`).
struct ProjectileConfig {
    scale: f64,
    offset: Vec3,
    uncertainty: f32,
    power: f32,
    event: i32,
    charge: bool,
}

fn projectile_config(name: &str) -> Option<ProjectileConfig> {
    let default = ProjectileConfig { scale: 0.7, offset: Vec3::new(0.0, 0.1, 0.0), uncertainty: 6.0, power: 1.1, event: 1002, charge: false };
    Some(match name {
        "minecraft:arrow" | "minecraft:tipped_arrow" | "minecraft:spectral_arrow" | "minecraft:snowball" | "minecraft:ice_ball" | "minecraft:egg" | "minecraft:blue_egg" | "minecraft:brown_egg" => default,
        // `ThrowablePotionItem`, `ExperienceBottleItem`: half the uncertainty, 1.25x the power.
        "minecraft:splash_potion" | "minecraft:lingering_potion" | "minecraft:experience_bottle" => {
            ProjectileConfig { uncertainty: 3.0, power: 1.375, ..default }
        }
        // `WindChargeItem` (event 1051), `FireChargeItem` (event 1018).
        "minecraft:wind_charge" => ProjectileConfig {
            scale: 1.0,
            offset: Vec3::new(0.0, 0.0, 0.0),
            uncertainty: 6.6666665,
            power: 1.0,
            event: 1051,
            charge: true,
        },
        "minecraft:fire_charge" => ProjectileConfig {
            scale: 1.0,
            offset: Vec3::new(0.0, 0.0, 0.0),
            uncertainty: 6.6666665,
            power: 1.0,
            event: 1018,
            charge: true,
        },
        _ => return None,
    })
}

/// The entity an item becomes (`ProjectileItem.asProjectile`): arrows with pickup `ALLOWED`
/// (`ArrowItem`), a tipped arrow carrying its potion contents, the throwables, a `SmallFireball`, a
/// `WindCharge`.
fn projectile_entity(name: &str, stack: &ItemStack) -> EntData {
    use mc_protocol::item::DataComponent;
    let one = ItemStack { count: 1, ..stack.clone() };
    let throwable = |kind: ThrowableKind| EntData::Throwable { kind, owner: None, life: 0, stack: one.clone(), accel: 0.0 };
    match name {
        "minecraft:arrow" | "minecraft:tipped_arrow" | "minecraft:spectral_arrow" => {
            let potion = match stack.patch.get(mc_data::components::POTION_CONTENTS) {
                Some(DataComponent::PotionContents(pc)) if name == "minecraft:tipped_arrow" => Some(pc.clone()),
                _ => None,
            };
            EntData::Arrow {
                base_damage: 2.0,
                crit: false,
                pickup: 1,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner: None,
                spectral: name == "minecraft:spectral_arrow",
                potion: potion.map(Box::new),
                potion_scale: 1.0,
                fired_from_weapon: None,
                pierced_killed: Vec::new(),
                pickup_item: Some(Box::new(ItemStack { count: 1, ..stack.clone() })),
            }
        }
        "minecraft:snowball" => throwable(ThrowableKind::Snowball),
        "minecraft:ice_ball" => throwable(ThrowableKind::IceBall),
        "minecraft:egg" | "minecraft:blue_egg" | "minecraft:brown_egg" => throwable(ThrowableKind::Egg),
        "minecraft:experience_bottle" => throwable(ThrowableKind::ThrownExpBottle),
        // `ThrowablePotionItem.asProjectile` → each subclass's `createPotion`
        // (`LingeringPotionItem` builds `ThrownLingeringPotion`,
        // `SplashPotionItem` the splash throw).
        "minecraft:splash_potion" => throwable(ThrowableKind::ThrownPotion),
        "minecraft:lingering_potion" => throwable(ThrowableKind::LingeringPotion),
        "minecraft:wind_charge" => throwable(ThrowableKind::WindCharge),
        "minecraft:fire_charge" => EntData::SmallFireball { owner: None, life: 0 },
        _ => unreachable!("projectile_config and projectile_entity list the same items"),
    }
}

/// `Projectile.shoot`'s rotation (`Projectile`): yaw `atan2(x, z)`, pitch `atan2(y, horizontal)`,
/// in degrees with vanilla's `57.2957763671875`.
fn shot_rotation(v: Vec3) -> (f32, f32) {
    let horizontal = (v.x * v.x + v.z * v.z).sqrt();
    (
        (mc_rules::mth::atan2(v.x, v.z) * 57.2957763671875) as f32,
        (mc_rules::mth::atan2(v.y, horizontal) * 57.2957763671875) as f32,
    )
}

/// `ProjectileDispenseBehavior.execute` (`ProjectileDispenseBehavior:…`): the projectile is placed at the
/// item's dispense position and shot along the facing (`Projectile.spawnProjectileUsingShoot`, the `shoot` with
/// `power` and `uncertainty`), then one item is shrunk off. Returns the remainder.
fn dispense_projectile(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack, cfg: &ProjectileConfig) -> ItemStack {
    let (sx, sy, sz) = dir::step(facing);
    if cfg.charge {
        // `asProjectile`'s `random.triangle` draws on the level random (`FireChargeItem`).
        let r = &mut server.level_mut(level).world_ticks.random;
        triangle(r, sx as f64, 0.11485000000000001);
        triangle(r, sy as f64, 0.11485000000000001);
        triangle(r, sz as f64, 0.11485000000000001);
    }
    let spawn = Vec3::new(
        pos.x as f64 + 0.5 + cfg.scale * sx as f64 + cfg.offset.x,
        pos.y as f64 + 0.5 + cfg.scale * sy as f64 + cfg.offset.y,
        pos.z as f64 + 0.5 + cfg.scale * sz as f64 + cfg.offset.z,
    );
    let dir_vec = Vec3::new(sx as f64, sy as f64, sz as f64);
    let data = projectile_entity(stack.item.name(), stack);
    let (power, uncertainty) = (cfg.power, cfg.uncertainty);
    spawn_entity_built(server, level, None, spawn, move |rng| {
        let vel = mc_rules::projectile::movement_to_shoot(dir_vec, power, uncertainty, rng);
        let (yaw, pitch) = shot_rotation(vel);
        (data, vel, yaw, pitch)
    });
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `Direction.toYRot` (`Direction`): the facing's yaw, `(get2DDataValue() & 3) * 90`, so a vertical facing
/// gives 270.
fn to_yrot(facing: u8) -> f32 {
    match facing {
        dir::SOUTH => 0.0,
        dir::WEST => 90.0,
        dir::NORTH => 180.0,
        _ => 270.0,
    }
}

/// `FluidTags.WATER` at a cell: a water block or a waterlogged one.
fn is_water_cell(state: BlockState) -> bool {
    state.block().name() == "minecraft:water" || state.property("waterlogged") == Some("true")
}

/// `RailShape.isSlope()` over a rail state's `shape` (`RailShape`): the `ascending_*` shapes.
fn is_slope(state: BlockState) -> bool {
    state.property("shape").is_some_and(|s| s.starts_with("ascending"))
}

/// The cancellable creature-spawn seam for a dispensed TNT minecart: the
/// one vehicle this port lets game hooks veto before it exists. Fired
/// from the same `CreatureSpawn` hook as mob births, masked by
/// `EventKind::CreatureSpawn` so modes that never override it pay
/// nothing; every other dispensed vehicle (plain minecarts, boats)
/// spawns exactly as before and never reaches the seam. A vetoed
/// dispense leaves the stack untouched in its slot.
fn tnt_minecart_spawn_allowed(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    center: Vec3,
) -> bool {
    if !server.listens(beichen_state::hooks::EventKind::CreatureSpawn) {
        return true;
    }
    let mut g = server.take_game_slot();
    let allow = g
        .as_mut()
        .map(|g| {
            g.on_creature_spawn(
                server.as_host_ops_mut(),
                level,
                "minecraft:tnt_minecart",
                center,
                "dispenser",
            )
        })
        .unwrap_or(true);
    let _ = server.swap_game_slot(g);
    allow
}

/// `MinecartDispenseItemBehavior.execute` (`MinecartDispenseItemBehavior:…`): the cart is placed one and a
/// bit cells out, on the rail in front (or the rail below an empty front cell). Anything else takes the default
/// drop. `createMinecart` returns no cart for a non-minecart item, which leaves the stack alone.
fn dispense_minecart(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    facing: u8,
    stack: &ItemStack,
) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let spawn_x = pos.x as f64 + 0.5 + dx as f64 * 1.125;
    let spawn_y = pos.y as f64 + dy as f64; // `Math.floor(center.y()) + direction.getStepY()`
    let spawn_z = pos.z as f64 + 0.5 + dz as f64 * 1.125;
    let front = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let world = &server.level(level).world;
    let front_state = world.block_state(front);
    let y_offset = if front_state.is_in_tag("minecraft:rails") {
        if is_slope(front_state) { 0.6 } else { 0.1 }
    } else {
        if !front_state.is_air() {
            return default_dispense(server, level, pos, facing, stack);
        }
        let below = world.block_state(BlockPos::new(front.x, front.y - 1, front.z));
        if !below.is_in_tag("minecraft:rails") {
            return default_dispense(server, level, pos, facing, stack);
        }
        if facing != dir::DOWN && is_slope(below) { -0.4 } else { -0.9 }
    };
    let name = stack.item.name();
    let data = if name == "minecraft:tnt_minecart" {
        EntData::MinecartTnt {
            cart: Box::new(beichen_player::entity::vehicle::MinecartData::tnt()),
            fuse: -1,
            owner: None,
        }
    } else {
        let Some(cart) = beichen_player::entity::vehicle::MinecartData::new(name) else {
            return stack.clone();
        };
        EntData::Minecart(Box::new(cart))
    };
    // `createMinecart(level, spawnX, spawnY + yOffset, spawnZ, …)` takes the feet; the port spawns at the centre.
    let half_y = mc_physics::Kinematics::default_half_extents(name).y;
    let center = Vec3::new(spawn_x, spawn_y + y_offset + half_y, spawn_z);
    // A vetoed TNT-cart spawn dispenses nothing: the cart stays in its
    // slot (the caller writes the returned stack back unchanged).
    if name == "minecraft:tnt_minecart" && !tnt_minecart_spawn_allowed(server, level, center) {
        return stack.clone();
    }
    crate::entities::spawn_entity(server, level, data, center, Vec3::new(0.0, 0.0, 0.0), 0.0, 0.0, None);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `BoatDispenseItemBehavior.execute` (`BoatDispenseItemBehavior:…`): the boat sits just outside the dispenser
/// (`0.5625 + width / 2` along the facing), lifted onto the water in front, or set onto water one cell down.
/// Anything else takes the default drop.
fn dispense_boat(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let name = stack.item.name();
    let Some(boat) = beichen_player::entity::vehicle::BoatData::new(name) else {
        return default_dispense(server, level, pos, facing, stack);
    };
    let (dx, dy, dz) = dir::step(facing);
    let half = mc_physics::Kinematics::default_half_extents(name);
    let just_outside = 0.5625 + half.x;
    let spawn_x = pos.x as f64 + 0.5 + dx as f64 * just_outside;
    let spawn_y = pos.y as f64 + 0.5 + dy as f64 * 1.125;
    let spawn_z = pos.z as f64 + 0.5 + dz as f64 * just_outside;
    let front = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let world = &server.level(level).world;
    let front_state = world.block_state(front);
    let y_offset = if is_water_cell(front_state) {
        1.0
    } else {
        let below = world.block_state(BlockPos::new(front.x, front.y - 1, front.z));
        if !front_state.is_air() || !is_water_cell(below) {
            return default_dispense(server, level, pos, facing, stack);
        }
        0.0
    };
    let center = Vec3::new(spawn_x, spawn_y + y_offset + half.y, spawn_z);
    crate::entities::spawn_entity(
        server,
        level,
        EntData::Boat(Box::new(boat)),
        center,
        Vec3::new(0.0, 0.0, 0.0),
        to_yrot(facing),
        0.0,
        None,
    );
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `Items.HONEYCOMB` (`DispenseItemBehavior`): the target block waxes (`HoneycombItem.getWaxed`,
/// `withPropertiesOf`), with `setBlockAndUpdate` (flags 3), the wax-on particles (3003) and `HONEYCOMB_WAX_ON`
/// at the target. A block with no waxed form falls back to the default drop (success stays true, sound 1000).
fn dispense_honeycomb(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let old = server.level(level).world.block_state(target);
    let waxed = crate::items::wax_on_name(old.block().name()).and_then(mc_data::block::Block::from_name);
    let Some(waxed) = waxed else {
        return default_dispense(server, level, pos, facing, stack);
    };
    let placed = beichen_world::blocks::place::with_properties_of(old, waxed);
    server.set_block(level, target, placed, beichen_world::update::flags::UPDATE_ALL);
    broadcast_level_event(server, level, 3003, target, 0);
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:item.honeycomb.wax_on",
        Vec3::new(target.x as f64 + 0.5, target.y as f64 + 0.5, target.z as f64 + 0.5),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `Items.GLASS_BOTTLE` (`DispenseItemBehavior:…`, `OptionalDispenseItemBehavior`): a water source in front
/// (`FluidTags.WATER`) gives a water potion through `takeLiquid` (`FLUID_PICKUP` at the dispenser, then
/// `consumeWithRemainder`; the water stays). Anything else sets success false and takes the default drop (sound
/// 1001). The beehive honey release (`releaseBeesAndResetHoneyLevel`) is not ported: a full hive takes the drop.
fn dispense_glass_bottle(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let state = server.level(level).world.block_state(target);
    // A full hive gives honey instead: `releaseBeesAndResetHoneyLevel(…, BEE_RELEASED)` then `takeLiquid(honey)`
    // (`DispenseItemBehavior`, the glass bottle's `BlockTags.BEEHIVES` branch).
    if server.mob_dispenser_op(crate::host::MobDispenserOp::BeehiveReleaseForBottle {
        level,
        pos: target,
    }) {
        let honey = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:honey_bottle").expect("honey bottle"),
            count: 1,
            patch: Default::default(),
        };
        server.level_ctx(level).game_event_at(GameEvent::FLUID_PICKUP, pos, GameEventCtx::of_source(None));
        let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, honey);
        broadcast_level_event(server, level, 1000, pos, 0);
        broadcast_level_event(server, level, 2000, pos, facing as i32);
        return result;
    }
    if !is_water_cell(state) {
        return drop_with_sound(server, level, pos, facing, stack, 1001);
    }
    let Some(potion) = crate::cauldron::water_potion() else {
        return drop_with_sound(server, level, pos, facing, stack, 1001);
    };
    server.level_ctx(level).game_event_at(GameEvent::FLUID_PICKUP, pos, GameEventCtx::of_source(None));
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, potion);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// `ShulkerBoxDispenseBehavior.execute` (`ShulkerBoxDispenseBehavior:…`): `BlockItem.place` with a
/// `DirectionalPlaceContext` on the cell in front. The clicked face is the facing when the cell below the target
/// is air, else UP. A placed box loses one (`BlockItem.place` consumes 1, `BlockItem`). A refused
/// placement keeps the stack and plays 1001; nothing is dropped (the behaviour never calls `super`).
fn dispense_shulker_box(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let below_empty = server.level(level).world.block_state(BlockPos::new(target.x, target.y - 1, target.z)).is_air();
    let clicked_face = if below_empty { facing } else { dir::UP };
    let placed = place_shulker_at(server, level, target, clicked_face, stack);
    optional_sound(server, level, pos, placed);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    if placed {
        let mut rest = stack.clone();
        rest.count -= 1;
        if rest.count <= 0 { empty_stack() } else { rest }
    } else {
        stack.clone()
    }
}

/// The `BlockItem.place` body for a shulker box at `target` (`BlockItem`) with no player.
fn place_shulker_at(server: &mut beichen_state::ServerState, level: LevelId, target: BlockPos, clicked_face: u8, stack: &ItemStack) -> bool {
    use beichen_world::blocks::{place, PlaceContext};
    let Some(standing) = place::block_for_item(stack.item) else { return false };
    let old = server.level(level).world.block_state(target);
    if !place::can_be_replaced(old, stack.item, true, clicked_face, 0.5, false) {
        return false; // `DirectionalPlaceContext.canPlace`: the cell must accept the block.
    }
    let ctx = PlaceContext {
        pos: target,
        clicked_pos: target,
        replacing_clicked: true,
        clicked_face,
        cursor: (0.5, 0.0, 0.5),
        yaw: 0.0,
        x_rot: 0.0,
        item: stack.item,
        block: standing,
        secondary_use: false,
    };
    let Some(state) = place::get_placement_state(&mut server.level_ctx(level), &ctx) else { return false };
    if !crate::blocks::is_unobstructed(server, level, state, target) {
        return false;
    }
    crate::blocks::place_block_tail(server, None, level, target, state, standing, stack);
    crate::blocks::play_place_sound(server, level, -1, target, state);
    true
}

/// The mob bucket's entity for a fish, tadpole or axolotl bucket (`MobBucketItem`, `Items`), `None` for the other
/// buckets. The sulfur cube bucket has no fluid and its own branch (`dispense_sulfur_cube_bucket`).
fn mob_bucket_mob(name: &str) -> Option<&'static str> {
    Some(match name {
        "minecraft:cod_bucket" => "minecraft:cod",
        "minecraft:salmon_bucket" => "minecraft:salmon",
        "minecraft:pufferfish_bucket" => "minecraft:pufferfish",
        "minecraft:tropical_fish_bucket" => "minecraft:tropical_fish",
        "minecraft:axolotl_bucket" => "minecraft:axolotl",
        "minecraft:tadpole_bucket" => "minecraft:tadpole",
        _ => return None,
    })
}

/// `MobBucketItem` as a filled bucket: `emptyContents` places the water (`BucketItem.emptyContents`, with the
/// mob bucket's `NEUTRAL` empty sound, `MobBucketItem.playEmptySound`), then `checkExtraContent` spawns the mob at
/// the target and fires `ENTITY_PLACE` there (`MobBucketItem`). The bucket becomes an empty one. A
/// refused fill takes the default drop.
fn dispense_mob_bucket(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack, mob: &'static str) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let accepts = buckets::fill_target(server, level, FluidKind::WATER, target, None, false).is_some();
    let sound = EmptySound { key: beichen_state::entity_util::water_bucket_empty_sound(stack.item.name()), source: SoundSource::Neutral, user: None, level };
    if !accepts || !buckets::empty_fluid_world(server, level, None, FluidKind::WATER, target, sound) {
        return default_dispense(server, level, pos, facing, stack);
    }
    buckets::spawn_from_bucket(server, level, mob, target, stack);
    server.level_ctx(level).game_event_at(GameEvent::ENTITY_PLACE, target, GameEventCtx::of_source(None));
    let empty = ItemStack { item: mc_data::item::Item::from_name("minecraft:bucket").expect("bucket"), count: 1, patch: Default::default() };
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, empty);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// `MobBucketItem` for the sulfur cube bucket (`Items`, `Fluids.EMPTY`) as a filled bucket. Its
/// `emptyContents` with no fluid only plays `BUCKET_EMPTY_SULFUR_CUBE` at the target (`MobBucketItem`,
/// `playEmptySound` on NEUTRAL, no `FLUID_PLACE`) and returns true, so there is no refused path. `checkExtraContent`
/// spawns the cube there (`MobBucketItem`, `BUCKET` spawn with `tryMoveDown`) and fires `ENTITY_PLACE`. The
/// bucket becomes an empty one, and `DefaultDispenseItemBehavior.dispense` plays the default sound and smoke.
fn dispense_sulfur_cube_bucket(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let key = beichen_state::entity_util::water_bucket_empty_sound(stack.item.name());
    let center = Vec3::new(target.x as f64 + 0.5, target.y as f64 + 0.5, target.z as f64 + 0.5);
    crate::entities::broadcast_sound(server, level, key, center, SoundSource::Neutral, 1.0, 1.0);
    buckets::spawn_from_bucket(server, level, "minecraft:sulfur_cube", target, stack);
    server.level_ctx(level).game_event_at(GameEvent::ENTITY_PLACE, target, GameEventCtx::of_source(None));
    let empty = ItemStack { item: mc_data::item::Item::from_name("minecraft:bucket").expect("bucket"), count: 1, patch: Default::default() };
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, empty);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// `SolidBucketItem.emptyContents` for the powder snow bucket (`SolidBucketItem`): an empty target cell
/// takes the powder snow block (`setBlockAndUpdate`), `FLUID_PLACE`, and the `BUCKET_EMPTY_POWDER_SNOW` sound at the
/// target. The bucket becomes an empty one; a non-empty target takes the default drop.
fn dispense_powder_snow_bucket(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    if !server.level(level).world.block_state(target).is_air() {
        return default_dispense(server, level, pos, facing, stack);
    }
    let snow = mc_data::block::Block::from_name("minecraft:powder_snow").expect("powder snow").default_state();
    server.set_block(level, target, snow, beichen_world::update::flags::UPDATE_ALL);
    server.level_ctx(level).game_event_at(GameEvent::FLUID_PLACE, target, GameEventCtx::of_source(None));
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:item.bucket.empty_powder_snow",
        Vec3::new(target.x as f64 + 0.5, target.y as f64 + 0.5, target.z as f64 + 0.5),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
    let empty = ItemStack { item: mc_data::item::Item::from_name("minecraft:bucket").expect("bucket"), count: 1, patch: Default::default() };
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, empty);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// `SpawnEggItemBehavior.execute` (`SpawnEggItemBehavior:…`): `EntityType.spawn(level, stack, null, target,
/// DISPENSER, moveDown, false)` with the stack's `entity_data`. A refused spawn keeps the egg (no shrink, no event).
/// A spawn shrinks one egg and fires `ENTITY_PLACE` at the dispenser (`source.pos()`). The default sounds play
/// either way (`DefaultDispenseItemBehavior.dispense`). The `finalizeSpawn` runs with the DISPENSER reason.
fn dispense_spawn_egg(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    use mc_protocol::item::DataComponent;
    let Some(entity) = crate::items::spawn_egg_entity_type(stack.item.name()) else {
        return stack.clone();
    };
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let tag = match stack.patch.get(mc_data::components::ENTITY_DATA) {
        Some(DataComponent::EntityData { tag, .. }) => tag.clone(),
        _ => mc_nbt::Compound::new(),
    };
    // `SpawnEggItemBehavior`: `tryMoveDown` is `direction != UP`. Then `EntityType.create` puts the box one
    // block up and `getYOffset` (`EntityType`) sinks it onto the target cell's floor, or stands it on
    // a solid cell's top. An upward egg spawns at the cell's floor.
    let (cx, cz) = (target.x as f64 + 0.5, target.z as f64 + 0.5);
    let feet = if facing == dir::UP {
        Vec3::new(cx, target.y as f64, cz)
    } else {
        let half = mc_physics::Kinematics::default_half_extents(&entity);
        let start = target.y as f64 + 1.0;
        let entity_box = mc_data::math::Aabb::new(cx - half.x, start, cz - half.z, cx + half.x, start + 2.0 * half.y, cz + half.z);
        let cell = mc_data::math::Aabb::new(target.x as f64, target.y as f64, target.z as f64, target.x as f64 + 1.0, target.y as f64 + 1.0, target.z as f64 + 1.0);
        let getter = PhysicsWorld { world: &server.level(level).world };
        let travel = mc_physics::collide::collide_down_onto_cell(entity_box, cell, &getter, -1.0);
        Vec3::new(cx, target.y as f64 + 1.0 + travel, cz)
    };
    // `EntityType.spawn` runs `finalizeSpawn` and then `postSpawnConfig` (`EntityType`), which loads the
    // egg's `entity_data` (`TypedEntityData.loadInto`, `TypedEntityData`). The tag therefore lands after the
    // rolls, so its `IsBaby`/`Size` win over the finalize draws.
    let spawned = server.spawn_mob_inner(
        level,
        &mc_nbt::Compound::new(),
        &entity,
        feet,
        0.0,
        true,
        "dispenser",
        false,
    );
    if let Some(eid) = spawned.filter(|_| !tag.is_empty()) {
        let _ = server.load_nbt_into_entity( eid, &tag);
    }
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    if spawned.is_none() {
        return stack.clone();
    }
    server.level_ctx(level).game_event_at(GameEvent::ENTITY_PLACE, pos, GameEventCtx::of_source(None));
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `Items.ARMOR_STAND` (`DispenseItemBehavior`): `EntityType.spawn(…, target, DISPENSER, false, false)` with
/// the facing as the yaw, then the stack's components (`createDefaultStackConfig`). The stand starts at the
/// target's bottom centre (no settling sweep, `alignPosition` false). A spawned stand shrinks one stack. A
/// refused spawn keeps the stack. The default sounds play either way.
fn dispense_armor_stand(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:armor_stand").y;
    let center = Vec3::new(target.x as f64 + 0.5, target.y as f64 + half_y, target.z as f64 + 0.5);
    let stand = crate::entities::spawn_entity(
        server,
        level,
        crate::items::fresh_armor_stand(),
        center,
        Vec3::new(0.0, 0.0, 0.0),
        to_yrot(facing),
        0.0,
        None,
    );
    crate::items::apply_armor_stand_components(server, stand, stack);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `EquipmentDispenseItemBehavior.dispenseEquipment` (`EquipmentDispenseItemBehavior:…`): the first living entity
/// in the cell that can take the stack equips it. A candidate needs an empty slot for the stack's equippable slot,
/// `dispensable` (default true), and to be on `allowed_entities`. A mob keeps the piece with a guaranteed drop
/// (`setGuaranteedDrop`, drop chance 2.0) and becomes persistent. A player gets it in the armour or offhand slot.
/// Returns the remainder when something equipped; `None` lets the caller fall back to the default drop.
/// `LivingEntity.canEquipWithDispenser` (`LivingEntity`) for a mob: the type's `canUseSlot` and
/// `canDispenserEquipIntoSlot` overrides (`LivingEntity`). A type without an override takes
/// `Mob`'s `canDispenserEquipIntoSlot`, which is `canPickUpLoot` (`Mob`).
fn mob_dispense_slot_allowed(m: &MobData, idx: usize) -> bool {
    use beichen_player::entity::living::{MobVariant, SLOT_BODY, SLOT_MAINHAND, SLOT_SADDLE};
    let alive_adult = m.living.health > 0.0 && !m.variant.is_baby();
    let loot = m.can_pick_up_loot;
    let body = idx == SLOT_BODY;
    let saddle = idx == SLOT_SADDLE;
    let mainhand = idx == SLOT_MAINHAND;
    // `AbstractHorse.canDispenserEquipIntoSlot` (`AbstractHorse`): body or saddle once tamed, else `Mob`'s.
    let horse_into = ((body || saddle) && beichen_state::entity_util::horse_variant_is_tamed(m)) || loot;
    match &m.variant {
        // `Pig`, `Strider`: the saddle needs an adult; the saddle, or `Mob`'s default.
        MobVariant::Pig { .. } | MobVariant::Strider { .. } => (!saddle || alive_adult) && (saddle || loot),
        // `HappyGhast`, `SulfurCube`: the body only, and not as a baby.
        MobVariant::HappyGhast { .. } | MobVariant::SulfurCube { .. } => body && alive_adult,
        // `Allay`: never.
        MobVariant::Allay { .. } => false,
        // `Fox`, `Dolphin`, `Panda`: the main hand, with loot pickup.
        MobVariant::Fox { .. } | MobVariant::Dolphin { .. } | MobVariant::Panda { .. } => mainhand && loot,
        // `AbstractNautilus`: the saddle and body need an adult tame; the saddle, body or `Mob`'s default.
        // `ZombieNautilus` has no tame flag in the port, so it counts as untamed.
        MobVariant::Nautilus { tame, .. } => {
            ((!body && !saddle) || (alive_adult && *tame)) && (body || saddle || loot)
        }
        MobVariant::ZombieNautilus { .. } => !body && !saddle && (body || saddle || loot),
        // `AbstractHorse.canUseSlot` (`AbstractHorse`): the saddle needs an adult tamed mount. Donkey and mule
        // do not override it; horse, skeleton and zombie horse, and the llamas, return `true` (`Horse`, etc.).
        MobVariant::Donkey { .. } | MobVariant::Mule { .. } => {
            (!saddle || (alive_adult && beichen_state::entity_util::horse_variant_is_tamed(m))) && horse_into
        }
        MobVariant::Horse { .. } | MobVariant::SkeletonHorse { .. } | MobVariant::ZombieHorse { .. } | MobVariant::Llama { .. } | MobVariant::TraderLlama { .. } => horse_into,
        // `Mob.canDispenserEquipIntoSlot` (`Mob`).
        _ => loot,
    }
}

fn dispense_equipment(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> Option<ItemStack> {
    use beichen_menu::{defaults, equipment_slot_for, EquipTarget};
    use beichen_player::entity::living::{SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE};
    use beichen_player::entity::store::EntData;
    use mc_protocol::item::{EquipmentSlot, Slot};
    let item = stack.item;
    let slot = beichen_menu::equippable_slot_of(stack)?;
    let dispensable = match defaults::equippable(item).and_then(|c| c.get("dispensable")) {
        Some(mc_nbt::Tag::Byte(v)) => *v != 0,
        _ => true,
    };
    if !dispensable {
        return None;
    }
    let idx = match slot {
        EquipmentSlot::MainHand => SLOT_MAINHAND,
        EquipmentSlot::OffHand => SLOT_OFFHAND,
        EquipmentSlot::Feet => SLOT_FEET,
        EquipmentSlot::Legs => SLOT_LEGS,
        EquipmentSlot::Chest => SLOT_CHEST,
        EquipmentSlot::Head => SLOT_HEAD,
        EquipmentSlot::Body => SLOT_BODY,
        EquipmentSlot::Saddle => SLOT_SADDLE,
    };
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let cell = mc_data::math::Aabb::new(target.x as f64, target.y as f64, target.z as f64, target.x as f64 + 1.0, target.y as f64 + 1.0, target.z as f64 + 1.0);
    let mut one = stack.clone();
    one.count = 1;
    // `level.getEntitiesOfClass(LivingEntity.class, …, canEquipWithDispenser)` (`EquipmentDispenseItemBehavior`),
    // in entity order: mobs (`LivingEntity.canEquipWithDispenser`, `LivingEntity`) and armour stands
    // (`ArmorStand` is a `LivingEntity`: alive, `canUseSlot` = not BODY/SADDLE and not in `disabledSlots`, a hand
    // slot only with `showArms` (`ArmorStand`), `canBeEquippedBy`, and the slot empty).
    let living = server.level(level).entities.iter().find_map(|e| {
        if e.removed || !crate::piston_entities::store_box(e).intersects(&cell) {
            return None;
        }
        match &e.data {
            EntData::Mob(m) => {
                // `isAlive()` (the `removed` test above, and health) and `canEquipWithDispenser` (`LivingEntity`).
                if m.living.health <= 0.0 || !defaults::equippable_allows_entity(item, m.type_name()) || !m.living.equipment[idx].is_empty() {
                    return None;
                }
                if !mob_dispense_slot_allowed(m, idx) {
                    return None;
                }
                Some((e.eid, true))
            }
            EntData::ArmorStand { equipment, disabled_slots, show_arms, health, .. } => {
                let disabled = (disabled_slots >> crate::armor_stand::filter_id(idx)) & 1 != 0
                    || (idx <= SLOT_OFFHAND && !show_arms);
                if *health <= 0.0 || idx == SLOT_BODY || idx == SLOT_SADDLE || disabled {
                    return None;
                }
                if !defaults::equippable_allows_entity(item, "minecraft:armor_stand") || !equipment[idx].is_empty() {
                    return None;
                }
                Some((e.eid, false))
            }
            _ => None,
        }
    });
    if let Some((eid, is_mob)) = living {
        if let Some(e) = server.entity_of_mut(eid) {
            match &mut e.data {
                EntData::Mob(m) if is_mob => {
                    m.living.equipment[idx] = one.clone();
                    m.living.drop_chances[idx] = 2.0;
                    m.persistence_required = true;
                }
                EntData::ArmorStand { equipment, .. } => equipment[idx] = one.clone(),
                _ => {}
            }
        }
        if !is_mob {
            server.broadcast_stand_equipment( eid);
        }
        return Some(consumed_one(stack));
    }
    // A player (a `LivingEntity` too) takes an armour or offhand piece into its inventory slot.
    let player = server.players().players.iter().find_map(|(&pid, p)| {
        if p.level != level || !defaults::equippable_allows_entity(item, "minecraft:player") {
            return None;
        }
        if !crate::piston_entities::player_box(p.pos).intersects(&cell) {
            return None;
        }
        // `LivingEntity.canEquipWithDispenser` (`LivingEntity`): `isAlive() && !isSpectator()`. Gamemode 3 is spectator.
        if p.health <= 0.0 || p.gamemode == 3 {
            return None;
        }
        let flat = match equipment_slot_for(stack)? {
            EquipTarget::Armor(i) => 5 + i,
            EquipTarget::Offhand => 45,
        };
        let empty = p.inventory.slots.get(flat).map_or(false, |s| s.0.is_none());
        empty.then_some((pid, flat))
    });
    let (pid, flat) = player?;
    if let Some(p) = server.players_mut().players.get_mut(&pid) {
        p.inventory.slots[flat] = Slot(Some(one));
        p.inventory.dirty.insert(flat);
        p.equipment_dirty = true;
    }
    Some(consumed_one(stack))
}

/// One item shrunk off a stack (`dispensed.split(1)`), empty when it was the last.
fn consumed_one(stack: &ItemStack) -> ItemStack {
    let mut rest = stack.clone();
    rest.count -= 1;
    if rest.count <= 0 { empty_stack() } else { rest }
}

/// `Blocks.CARVED_PUMPKIN` (`DispenseItemBehavior-…`, `OptionalDispenseItemBehavior`): an empty front cell that
/// completes a golem base takes the pumpkin, `setBlockAndUpdate` (its `onPlace` spawns the golem), and `BLOCK_PLACE`.
/// Otherwise `dispenseEquipment` (a pumpkin is a helmet). A refused equip plays 1001 and drops nothing.
fn dispense_carved_pumpkin(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let pumpkin = mc_data::block::Block::from_name("minecraft:carved_pumpkin").expect("pumpkin").default_state();
    let placeable = server.level(level).world.block_state(target).is_air()
        && crate::carved_pumpkin::can_spawn_golem(server, level, target);
    if placeable {
        place_block_tail_for_dispenser(server, level, target, pumpkin, stack);
        broadcast_level_event(server, level, 1000, pos, 0);
        broadcast_level_event(server, level, 2000, pos, facing as i32);
        return consumed_one(stack);
    }
    equip_or_refuse(server, level, pos, facing, stack)
}

/// `Blocks.WITHER_SKELETON_SKULL` (`DispenseItemBehavior`): an empty front cell under the wither base
/// (`WitherSkullBlock.canSpawnMob`) takes the skull with its rotation to the facing (`convertToSegment`), then
/// `BLOCK_PLACE` and `checkSpawn`. Otherwise `dispenseEquipment`, with the same failure rule as the pumpkin.
fn dispense_wither_skull(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let placeable = server.level(level).world.block_state(target).is_air()
        && server.mob_block_event(crate::host::MobBlockEvent::WitherCanSpawn {
            level,
            pos: target,
        });
    if placeable {
        let skull = mc_data::block::Block::from_name("minecraft:wither_skeleton_skull").expect("skull").default_state();
        let segment = beichen_world::blocks::place::rotation_segment(to_yrot(facing));
        let state = beichen_world::blocks::set(skull, "rotation", segment);
        place_block_tail_for_dispenser(server, level, target, state, stack);
        broadcast_level_event(server, level, 1000, pos, 0);
        broadcast_level_event(server, level, 2000, pos, facing as i32);
        return consumed_one(stack);
    }
    equip_or_refuse(server, level, pos, facing, stack)
}

/// The `setBlockAndUpdate` + `BLOCK_PLACE` pair the pumpkin and skull entries share (`DispenseItemBehavior:
/// 226-235,259-263`): the placement tail with no placer runs `onPlace` (golem), `checkSpawn` (wither) and the event.
fn place_block_tail_for_dispenser(server: &mut beichen_state::ServerState, level: LevelId, target: BlockPos, state: mc_data::block::BlockState, stack: &ItemStack) {
    let standing = state.block();
    crate::blocks::place_block_tail(server, None, level, target, state, standing, stack);
}

/// The `dispenseEquipment` branch of the optional pumpkin and skull entries: an equipped stack shrinks one and plays
/// 1000, a refused one plays 1001 and stays in the slot (never a drop). The smoke plays either way.
fn equip_or_refuse(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let result = dispense_equipment(server, level, pos, facing, stack);
    let success = result.is_some();
    optional_sound(server, level, pos, success);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result.unwrap_or_else(|| stack.clone())
}

/// `ShearsDispenseItemBehavior.execute` (`ShearsDispenseItemBehavior:…`, `OptionalDispenseItemBehavior`): a full hive
/// in front is sheared for honeycomb (`tryShearBeehive`), else the first ready shearable mob in the cell
/// (`tryShearEntity`). A success hurts the shears once (`hurtAndBreak(1)`). A failure plays 1001 and keeps the stack.
fn dispense_shears(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let success = server.mob_dispenser_op(crate::host::MobDispenserOp::BeehiveShear {
        level,
        pos: target,
        tool: stack,
    }) || server.mob_dispenser_op(crate::host::MobDispenserOp::ShearMobInCell {
        level,
        cell: target,
        tool: stack,
    });
    optional_sound(server, level, pos, success);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    if success {
        hurt_and_break(server, stack)
    } else {
        stack.clone()
    }
}

/// `Items.BRUSH` (`DispenseItemBehavior`, `OptionalDispenseItemBehavior`): the first armadillo in the cell
/// that is not a baby (`brushOffScute` returns false for a baby) gives its scute. A success hurts the brush by 16 and
/// keeps the stack in the slot (`dispensed.hurtAndBreak(16, …)`, no shrink). No armadillo to brush plays 1001.
fn dispense_brush(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let area = mc_data::math::Aabb::new(target.x as f64, target.y as f64, target.z as f64, target.x as f64 + 1.0, target.y as f64 + 1.0, target.z as f64 + 1.0);
    let candidates: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.type_name() == "minecraft:armadillo"))
        .filter(|e| crate::piston_entities::store_box(e).intersects(&area))
        .map(|e| e.eid)
        .collect();
    let brushed = candidates
        .into_iter()
        .any(|eid| server.mob_dispenser_op(crate::host::MobDispenserOp::BrushArmadillo { eid }));
    optional_sound(server, level, pos, brushed);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    if brushed {
        hurt_and_break_by(server, stack, 16)
    } else {
        stack.clone()
    }
}

/// The entities of `type_name` whose box meets the block box of `pos` (`level.getEntitiesOfClass(…, new AABB(pos))`).
fn mobs_in_block(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, type_name: &str) -> Vec<i32> {
    let area = mc_data::math::Aabb::new(
        pos.x as f64,
        pos.y as f64,
        pos.z as f64,
        pos.x as f64 + 1.0,
        pos.y as f64 + 1.0,
        pos.z as f64 + 1.0,
    );
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == type_name)
        .filter(|e| crate::piston_entities::store_box(e).intersects(&area))
        .map(|e| e.eid)
        .collect()
}

/// `SulfurCubeBlockDispenseItemBehavior.dispenseBlock` (`SulfurCubeBlockDispenseItemBehavior`): the first
/// sulfur cube in the target's box that takes the item (`SulfurCube.equipItem`) gets one of it. True when one did.
fn sulfur_cube_takes(server: &mut beichen_state::ServerState, level: LevelId, target: BlockPos, stack: &ItemStack) -> bool {
    let one = ItemStack { count: 1, ..stack.clone() };
    mobs_in_block(server, level, target, "minecraft:sulfur_cube")
        .into_iter()
        .any(|eid| {
            server.mob_dispenser_op(crate::host::MobDispenserOp::SulfurCubeEquipItem {
                eid,
                stack: &one,
            })
        })
}

/// `FlintAndSteelDispenseItemBehavior.tryIgniteExplosiveEntities` (`FlintAndSteelDispenseItemBehavior`): the
/// first explosive sulfur cube in the target's box gets `primeTime(false)`. True when one was ignited.
fn ignite_explosive_cube(server: &mut beichen_state::ServerState, level: LevelId, target: BlockPos) -> bool {
    let cube = mobs_in_block(server, level, target, "minecraft:sulfur_cube")
        .into_iter()
        .find(|&eid| {
            server.mob_dispenser_op(crate::host::MobDispenserOp::SulfurCubeCanExplode { eid })
        });
    match cube {
        Some(eid) => {
            server.mob_dispenser_op(crate::host::MobDispenserOp::SulfurCubePrimeTime {
                eid,
                imminent: false,
            });
            true
        }
        None => false,
    }
}

/// `SulfurCubeBlockDispenseItemBehavior` as the default behaviour of a `#sulfur_cube_swallowable` item
/// (`DispenserBlock.getDefaultDispenseMethod`, `DispenserBlock`): a cube in front swallows it, otherwise
/// the default drop.
fn dispense_swallowable(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    if sulfur_cube_takes(server, level, target, stack) {
        broadcast_level_event(server, level, 1000, pos, 0);
        broadcast_level_event(server, level, 2000, pos, facing as i32);
        consumed_one(stack)
    } else {
        default_dispense(server, level, pos, facing, stack)
    }
}

/// Whether `#sulfur_cube_swallowable` routes the stack to the sulfur cube behaviour. Equippable items take the
/// equipment behaviour first (`DispenserBlock`).
fn is_sulfur_swallowable(stack: &ItemStack) -> bool {
    beichen_menu::equippable_slot_of(stack).is_none()
        && beichen_state::entity_util::sulfur_cube_is_swallowable(stack.item)
}

/// `Items.CHEST` (`DispenseItemBehavior:…`, the CHEST entry): a tamed donkey, mule or llama in the cell that has no
/// chest takes the chest (one spent, `setSuccess(true)`). Otherwise the default drop (sound 1000, the optional flag
/// stays true).
fn dispense_chest(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let area = mc_data::math::Aabb::new(target.x as f64, target.y as f64, target.z as f64, target.x as f64 + 1.0, target.y as f64 + 1.0, target.z as f64 + 1.0);
    let candidates: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, beichen_player::entity::store::EntData::Mob(_)))
        .filter(|e| crate::piston_entities::store_box(e).intersects(&area))
        .map(|e| e.eid)
        .collect();
    match candidates
        .into_iter()
        .find(|&eid| server.mob_dispenser_op(crate::host::MobDispenserOp::HorseEquipDispensedChest { eid }))
    {
        Some(_) => {
            broadcast_level_event(server, level, 1000, pos, 0);
            broadcast_level_event(server, level, 2000, pos, facing as i32);
            consumed_one(stack)
        }
        None => default_dispense(server, level, pos, facing, stack),
    }
}

/// `FireworkRocketItem.createDispenseConfig` (`FireworkRocketItem`): the rocket sits just outside the
/// cell (`center + step * 0.50001`), shot with power 0.5 and uncertainty 1.0, and the dispense event is 1004. One rocket
/// is shrunk off (`ProjectileDispenseBehavior`).
fn dispense_firework(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let spawn = Vec3::new(
        pos.x as f64 + 0.5 + 0.5000099999997474 * dx as f64,
        pos.y as f64 + 0.5 + 0.5000099999997474 * dy as f64,
        pos.z as f64 + 0.5 + 0.5000099999997474 * dz as f64,
    );
    let one = ItemStack { count: 1, ..stack.clone() };
    crate::entities::spawn_dispensed_firework(
        server,
        level,
        spawn,
        Vec3::new(dx as f64, dy as f64, dz as f64),
        0.5,
        1.0,
        &one,
    );
    broadcast_level_event(server, level, 1004, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    consumed_one(stack)
}

/// `DispenserBlockEntity.setItem` → `setChanged` (`BaseContainerBlockEntity`): write the slots back and
/// run the output-signal pulse (`behavior::block_entity_changed`).
fn write_back(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, items: &[ItemStack]) {
    hopper::write_plain(server, level, pos, items);
    beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
}

/// `DispenserBlockEntity.insertItem` (`DispenserBlockEntity`): merge into matching stacks, then
/// fill empty slots, up to the container's 99 or the item's own max, whichever is lower. Returns the rest.
fn insert_item(items: &mut [ItemStack], mut stack: ItemStack) -> ItemStack {
    let max = stack_max_stack_size(&stack).min(99);
    for i in 0..items.len() {
        if !(items[i].is_empty() || (items[i].item == stack.item && items[i].patch == stack.patch)) {
            continue;
        }
        let current = if items[i].is_empty() { 0 } else { items[i].count };
        let transfer = stack.count.min(max - current);
        if transfer > 0 {
            if items[i].is_empty() {
                items[i] = ItemStack { count: transfer, ..stack.clone() };
            } else {
                items[i].count += transfer;
            }
            stack.count -= transfer;
        }
        if stack.count <= 0 {
            break;
        }
    }
    if stack.count <= 0 {
        empty_stack()
    } else {
        stack
    }
}

/// `DispenseItemBehavior.consumeWithRemainder` (`DefaultDispenseItemBehavior:…`): shrink one off the
/// dispensed stack; an emptied stack becomes `remainder`; otherwise `remainder` goes into the inventory, and
/// whatever does not fit drops (`addToInventoryOrDispense`, which also plays the default sound and smoke).
fn consume_with_remainder(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    facing: u8,
    items: &mut [ItemStack],
    slot: usize,
    stack: &ItemStack,
    remainder: ItemStack,
) -> ItemStack {
    let mut dispensed = stack.clone();
    dispensed.count -= 1;
    if dispensed.count <= 0 {
        return remainder;
    }
    // The shrunk stack is in its slot while the remainder is inserted (vanilla shrinks it in place).
    items[slot] = dispensed.clone();
    let leftover = insert_item(items, remainder);
    if !leftover.is_empty() {
        spawn_item(server, level, leftover, facing, dispense_position(pos, facing));
        broadcast_level_event(server, level, 1000, pos, 0);
        broadcast_level_event(server, level, 2000, pos, facing as i32);
    }
    dispensed
}

/// `filledBucketBehavior` (`DispenseItemBehavior`): `emptyContents(null, level, target, null)`
/// places the fluid, and the bucket is swapped for an empty one. A target that refuses the fluid falls back to
/// the default drop. The mob buckets (`mob_bucket_mob`) and the powder snow bucket have their own branches; the
/// sulfur cube bucket has its own (`dispense_sulfur_cube_bucket`).
fn dispense_fluid_bucket(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let fluid = if stack.item.name() == "minecraft:lava_bucket" { FluidKind::LAVA } else { FluidKind::WATER };
    // `emptyContents` with `hitResult == null` (`BucketItem`): the cell must be air or
    // accept the fluid, which `fill_target` decides without a hit.
    let sound = EmptySound::fluid(fluid, None, level);
    let accepts = buckets::fill_target(server, level, fluid, target, None, false).is_some();
    if !accepts || !buckets::empty_fluid_world(server, level, None, fluid, target, sound) {
        return default_dispense(server, level, pos, facing, stack);
    }
    let empty = ItemStack { item: mc_data::item::Item::from_name("minecraft:bucket").expect("bucket"), count: 1, patch: Default::default() };
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, empty);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// `Items.BUCKET` (`DispenseItemBehavior`): `pickupBlock` at the target; the picked contents become
/// the filled bucket (`FLUID_PICKUP`, then `consumeWithRemainder`). Nothing to pick up falls back to the
/// default drop.
fn dispense_empty_bucket(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, facing: u8, items: &mut [ItemStack], slot: usize, stack: &ItemStack) -> ItemStack {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let name = if let Some(kind) = fluid_world::pickup_fluid(&mut server.level_ctx(level), target) {
        if kind.is_lava() { "minecraft:lava_bucket" } else { "minecraft:water_bucket" }
    } else if buckets::pickup_powder_snow(server, level, target).is_some() {
        "minecraft:powder_snow_bucket"
    } else {
        return default_dispense(server, level, pos, facing, stack);
    };
    server.level_ctx(level).game_event_at(GameEvent::FLUID_PICKUP, target, GameEventCtx::of_source(None));
    let filled = ItemStack { item: mc_data::item::Item::from_name(name).expect("filled bucket"), count: 1, patch: Default::default() };
    let result = consume_with_remainder(server, level, pos, facing, items, slot, stack, filled);
    broadcast_level_event(server, level, 1000, pos, 0);
    broadcast_level_event(server, level, 2000, pos, facing as i32);
    result
}

/// The scheduled `dispenseFrom` for the dispenser or the dropper at `pos`.
pub fn dispense_from(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    let dropper = state.block().name() == "minecraft:dropper";
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    // `DispenserBlockEntity.getRandomSlot` (`DispenserBlockEntity`) rolls a pending loot table first.
    crate::chest_loot::unpack_loot_table(server, level, pos, None);
    let be = server.level(level).world.block_entity(pos).cloned();
    let Some(be) = be else { return };
    let mut items = items_from_be(&be, SIZE);
    let Some(slot) = random_slot(&items, &mut server.level_mut(level).world_ticks.random) else {
        // `levelEvent(1001)` (`DispenserBlock`, `DropperBlock`), then
        // `gameEvent(BLOCK_ACTIVATE)` for both (26.4 oracle evidence: an
        // empty dropper posts it too).
        broadcast_level_event(server, level, 1001, pos, 0);
        server
            .level_ctx(level)
            .game_event_at(GameEvent::BLOCK_ACTIVATE, pos, GameEventCtx::of_state(Some(state)));
        return;
    };
    let stack = items[slot].clone();
    if dropper {
        // `DropperBlock.dispenseFrom`: the container the dropper faces takes one item, through the face
        // opposite the dropper's facing (`HopperBlockEntity.addItem(…, direction.getOpposite())`).
        let (dx, dy, dz) = dir::step(facing);
        let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let one = ItemStack { count: 1, ..stack.clone() };
        let remaining = match hopper::insert_into_container(server, level, target, dir::opposite(facing), &one) {
            // No container: the default behaviour drops the item (and plays its sound and smoke).
            None => default_dispense(server, level, pos, facing, &stack),
            // A container took the item: one less here. A full container keeps the stack.
            Some(true) => {
                let mut rest = stack.clone();
                rest.count -= 1;
                if rest.count <= 0 {
                    empty_stack()
                } else {
                    rest
                }
            }
            Some(false) => stack,
        };
        items[slot] = remaining;
    } else {
        // `DispenserBlock.DISPENSER_REGISTRY` (`DispenseItemBehavior`); the dropper uses only the default.
        let result = match stack.item.name() {
            "minecraft:bone_meal" => dispense_bone_meal(server, level, pos, facing, &stack),
            "minecraft:tnt" => dispense_tnt(server, level, pos, facing, &stack),
            "minecraft:water_bucket" | "minecraft:lava_bucket" => {
                dispense_fluid_bucket(server, level, pos, facing, &mut items, slot, &stack)
            }
            "minecraft:bucket" => dispense_empty_bucket(server, level, pos, facing, &mut items, slot, &stack),
            "minecraft:powder_snow_bucket" => dispense_powder_snow_bucket(server, level, pos, facing, &mut items, slot, &stack),
            "minecraft:armor_stand" => dispense_armor_stand(server, level, pos, facing, &stack),
            "minecraft:carved_pumpkin" => dispense_carved_pumpkin(server, level, pos, facing, &stack),
            "minecraft:shears" => dispense_shears(server, level, pos, facing, &stack),
            "minecraft:firework_rocket" => dispense_firework(server, level, pos, facing, &stack),
            "minecraft:brush" => dispense_brush(server, level, pos, facing, &stack),
            "minecraft:chest" => dispense_chest(server, level, pos, facing, &stack),
            "minecraft:wither_skeleton_skull" => dispense_wither_skull(server, level, pos, facing, &stack),
            // `getDefaultDispenseMethod` (`DispenseItemBehavior`): an equippable stack uses
            // `EquipmentDispenseItemBehavior`, which falls back to the default drop when nothing takes it.
            _ if beichen_menu::has_component_id(&stack, mc_data::components::EQUIPPABLE) => match dispense_equipment(server, level, pos, facing, &stack) {
                Some(rest) => {
                    broadcast_level_event(server, level, 1000, pos, 0);
                    broadcast_level_event(server, level, 2000, pos, facing as i32);
                    rest
                }
                None => default_dispense(server, level, pos, facing, &stack),
            },
            // `getDefaultDispenseMethod` (`DispenseItemBehavior`): a spawn egg with `entity_data` uses the egg
            // behaviour, otherwise the default drop.
            name if crate::items::is_spawn_egg(name) && beichen_menu::has_component_id(&stack, mc_data::components::ENTITY_DATA) => {
                dispense_spawn_egg(server, level, pos, facing, &stack)
            }
            "minecraft:sulfur_cube_bucket" => dispense_sulfur_cube_bucket(server, level, pos, facing, &mut items, slot, &stack),
            "minecraft:potion" => dispense_water_potion(server, level, pos, facing, &mut items, slot, &stack),
            name if mob_bucket_mob(name).is_some() => {
                let mob = mob_bucket_mob(name).expect("checked above");
                dispense_mob_bucket(server, level, pos, facing, &mut items, slot, &stack, mob)
            }
            "minecraft:flint_and_steel" => dispense_flint_and_steel(server, level, pos, facing, &stack),
            "minecraft:glowstone" => dispense_glowstone(server, level, pos, facing, &stack),
            "minecraft:honeycomb" => dispense_honeycomb(server, level, pos, facing, &stack),
            name if name == "minecraft:shulker_box" || name.ends_with("_shulker_box") => {
                dispense_shulker_box(server, level, pos, facing, &stack)
            }
            "minecraft:glass_bottle" => dispense_glass_bottle(server, level, pos, facing, &mut items, slot, &stack),
            "minecraft:minecart" | "minecraft:chest_minecart" | "minecraft:furnace_minecart" | "minecraft:tnt_minecart" | "minecraft:hopper_minecart" | "minecraft:command_block_minecart" => {
                dispense_minecart(server, level, pos, facing, &stack)
            }
            name if crate::items::is_boat_item(name) => {
                dispense_boat(server, level, pos, facing, &stack)
            }
            name if projectile_config(name).is_some() => {
                // `ProjectileDispenseBehavior` (`playSound` override, then the default smoke).
                let cfg = projectile_config(name).expect("checked above");
                let rest = dispense_projectile(server, level, pos, facing, &stack, &cfg);
                broadcast_level_event(server, level, cfg.event, pos, 0);
                broadcast_level_event(server, level, 2000, pos, facing as i32);
                rest
            }
            _ if is_sulfur_swallowable(&stack) => dispense_swallowable(server, level, pos, facing, &stack),
            _ => default_dispense(server, level, pos, facing, &stack),
        };
        items[slot] = result;
    }
    write_back(server, level, pos, &items);
}
