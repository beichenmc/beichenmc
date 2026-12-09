//! OWNER: the fishing rod — cast (`FishingRodItem.use`), the `FishingHook`
//! bobber tick, and the retrieve/loot path.
//!
//! Vanilla anchors (26.1.2 reference):
//! - `FishingRodItem.use` (`FishingRodItem`): retrieve when
//!   `player.fishing != null`, else spawn a `FishingHook` with the rod's
//!   lure/luck-of-the-sea enchantment levels; both branches play a sound and
//!   the retrieve branch runs `ItemStack.hurtAndBreak(dmg, player, hand)`.
//! - `FishingHook` (`FishingHook`): the constructor's cast vector
//!   `tick`, `shouldStopFishing`,
//!   `checkCollision`/`onHitEntity`/`onHitBlock`,
//!   `catchingFish`, `calculateOpenWater`,
//!   `retrieve`, `pullEntity` and the
//!   `Player.fishing` bookkeeping.
//! - `ProjectileUtil.getHitResultOnMoveVector`/`getEntityHitResult`
//!   (`ProjectileUtil`) + `computeMargin`.
//! - `EnchantmentHelper.getFishingLuckBonus`/`getFishingTimeReduction`
//!   (`EnchantmentHelper`) → `mc_rules::enchant`.
//!
//! Omissions (documented): `Stats.FISH_CAUGHT` and the
//! `FISHING_ROD_HOOKED` advancement trigger are not modelled (no stats /
//! advancement port yet); `yRotO`/`xRotO` are not stored per entity, so
//! `Projectile.updateRotation`'s 20 % lerp uses the current rotation as the
//! "previous" anchor; `isRainingAt` is approximated by
//! `weather_rain && canSeeSky` (no per-biome precipitation).

use uuid::Uuid;

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::Encode;
use mc_physics::AabbExt;

use beichen_player::entity::store::{EntData, FishHookState, NonPlayerEntity, PhysicsWorld, ProjectileWorld};
use beichen_state::entity_util::EYE_HEIGHT;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;
use crate::host::CombatOps as _;
use beichen_world::LevelId;
use beichen_state::misc_state::SoundSource;

/// `FishingHook.MAX_OUT_OF_WATER_TIME` (`FishingHook`).
const MAX_OUT_OF_WATER_TIME: i32 = 10;
/// `FishingHook.life` cap — 60 s resting on the ground.
const MAX_LIFE: i32 = 1200;
/// `FishingHook` per-tick drag.
const INERTIA: f64 = 0.92;
/// `FishingHook.pullEntity` scale.
const PULL_SCALE: f64 = 0.1;
/// `ProjectileUtil.DEFAULT_ENTITY_HIT_RESULT_MARGIN`.
const HIT_MARGIN: f64 = 0.3;
/// `EntityType.FISHING_BOBBER.sized(0.25F, 0.25F)` half height.
const FISHING_BOBBER_HALF: f64 = 0.125;
/// `EntityType.PLAYER.sized(0.6F, 1.8F)`.
const PLAYER_HEIGHT: f64 = 1.8;
const PLAYER_HALF_W: f64 = 0.3;
/// `FishingHook.OpenWaterType` (`FishingHook`).
const ABOVE_WATER: u8 = 0;
const INSIDE_WATER: u8 = 1;
const INVALID: u8 = 2;

/// `FishingHook`'s tick state, copied in/out of the store once per tick.
#[derive(Clone, Copy, Debug)]
struct Hook {
    luck: i32,
    lure_speed: i32,
    life: i32,
    nibble: i32,
    time_until_lured: i32,
    time_until_hooked: i32,
    fish_angle: f32,
    open_water: bool,
    out_of_water_time: i32,
    biting: bool,
    state: FishHookState,
    hooked_in: Option<i32>,
}

impl Hook {
    fn read(e: &NonPlayerEntity) -> Option<Hook> {
        match &e.data {
            EntData::FishingBobber {
                luck,
                lure_speed,
                life,
                nibble,
                time_until_lured,
                time_until_hooked,
                fish_angle,
                open_water,
                out_of_water_time,
                biting,
                state,
                hooked_in,
            } => Some(Hook {
                luck: *luck,
                lure_speed: *lure_speed,
                life: *life,
                nibble: *nibble,
                time_until_lured: *time_until_lured,
                time_until_hooked: *time_until_hooked,
                fish_angle: *fish_angle,
                open_water: *open_water,
                out_of_water_time: *out_of_water_time,
                biting: *biting,
                state: *state,
                hooked_in: *hooked_in,
            }),
            _ => None,
        }
    }

    /// Store the tick's results back; queue the metadata diffs for the two
    /// synched fields (`FishingHook.onSyncedDataUpdated`).
    fn write(self, server: &mut ServerState, eid: i32) {
        let Some(e) = server.entity_of_mut(eid) else { return };
        // `DATA_HOOKED_ENTITY`(8) = eid + 1, `DATA_BITING`(9)
        // (`FishingHook`).
        let (prev_biting, prev_hooked) = match &e.data {
            EntData::FishingBobber { biting, hooked_in, .. } => (*biting, *hooked_in),
            _ => return,
        };
        if let EntData::FishingBobber {
            life,
            nibble,
            time_until_lured,
            time_until_hooked,
            fish_angle,
            open_water,
            out_of_water_time,
            biting,
            state,
            hooked_in,
            ..
        } = &mut e.data
        {
            *life = self.life;
            *nibble = self.nibble;
            *time_until_lured = self.time_until_lured;
            *time_until_hooked = self.time_until_hooked;
            *fish_angle = self.fish_angle;
            *open_water = self.open_water;
            *out_of_water_time = self.out_of_water_time;
            *biting = self.biting;
            *state = self.state;
            *hooked_in = self.hooked_in;
        }
        if prev_hooked != self.hooked_in {
            e.push_meta(EntityDataItem::new(
                8,
                EntityDataValue::Int(self.hooked_in.map(|t| t + 1).unwrap_or(0)),
            ));
        }
        if prev_biting != self.biting {
            e.push_meta(EntityDataItem::new(9, EntityDataValue::Boolean(self.biting)));
        }
    }
}

/// `FishingRodItem.use` (`FishingRodItem`). Returns `false` when
/// the stack is not a fishing rod (the caller keeps dispatching).
pub fn rod_use(server: &mut ServerState, player_id: i32, hand: u8, stack: &ItemStack) -> bool {
    if stack.item.name() != "minecraft:fishing_rod" {
        return false;
    }
    // `player.fishing` — only a live bobber counts (vanilla nulls the field
    // when the hook is removed; a stale id would otherwise swallow the cast).
    let live_hook = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.fishing)
        .filter(|eid| {
            matches!(
                server.entity_of(*eid).map(|e| &e.data),
                Some(EntData::FishingBobber { .. })
            )
        });
    // Vanilla `level.playSound(null, x, y, z, …, NEUTRAL, volume,
    // 0.4 / (random.nextFloat() * 0.4 + 0.8))` on both branches.
    let Some(pos) = server.players().players.get(&player_id).map(|p| p.pos) else {
        return true;
    };
    let pitch = 0.4 / (server.game_rng().next_f32() * 0.4 + 0.8);
    if let Some(hook_eid) = live_hook {
        server.broadcast_sound(
            server.player_level(player_id),
            "minecraft:entity.fishing_bobber.retrieve",
            pos,
            SoundSource::Neutral,
            1.0,
            pitch,
        );
        let dmg = retrieve(server, player_id, hook_eid, stack);
        if dmg > 0 {
            server.hurt_hand(player_id, hand, dmg);
        }
    } else {
        // `PlayerFishEvent(State.FISHING)` (CraftBukkit `FishingRodItem.use`
        // patch): fired before the hook entity exists, so a cancel leaves
        // nothing in the water (`RodLessScen`).
        if server.listens(beichen_state::hooks::EventKind::Fish) {
            let mut g = server.take_game_slot();
            let allow = g
                .as_mut()
                .map(|g| g.on_fish(server.as_host_ops_mut(), player_id, "fishing", &mut None))
                .unwrap_or(true);
            let _ = server.swap_game_slot(g);
            if !allow {
                return true;
            }
        }
        server.broadcast_sound(
            server.player_level(player_id),
            "minecraft:entity.fishing_bobber.throw",
            pos,
            SoundSource::Neutral,
            0.5,
            pitch,
        );
        cast(server, player_id, stack);
    }
    true
}

/// `new FishingHook(player, level, luck, lureSpeed)` (`FishingHook`)
/// through `Projectile.spawnProjectile` (`FishingRodItem`).
fn cast(server: &mut ServerState, player_id: i32, stack: &ItemStack) {
    let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
    let Some(p) = server.players().players.get(&player_id) else { return };
    let (pos, y_rot, x_rot, level) = (p.pos, p.y_rot, p.x_rot, p.level);
    // `EnchantmentHelper.getFishingTimeReduction(level, rod, player) * 20.0F`
    // / `getFishingLuckBonus(level, rod, player)` (`FishingRodItem`).
    let comps = crate::health::stack_components(&server.core().enchantments, stack);
    let fisher = mc_rules::enchant::EntityQuery {
        entity_type_name: Some("minecraft:player"),
        is_player: true,
        ..Default::default()
    };
    let mut rand = EnchRand(server.game_rng());
    let lure_speed =
        (mc_rules::enchant::get_fishing_time_reduction(reg, &comps, fisher, &mut rand) * 20.0) as i32;
    let luck = mc_rules::enchant::get_fishing_luck_bonus(reg, &comps, fisher, &mut rand);

    // `Mth.cos(-yRot * 0.017453292F - 3.1415927F)` and friends (`FishingHook`): float products through the table.
    let y_rot_rad = -y_rot * 0.017_453_292_f32 - std::f32::consts::PI;
    let y_cos = f64::from(mc_rules::mth::cos(f64::from(y_rot_rad)));
    let y_sin = f64::from(mc_rules::mth::sin(f64::from(y_rot_rad)));
    let x_rot_rad = -x_rot * 0.017_453_292_f32;
    let x_cos = -f64::from(mc_rules::mth::cos(f64::from(x_rot_rad)));
    let x_sin = f64::from(mc_rules::mth::sin(f64::from(x_rot_rad)));
    // `player.getX() - ySin * 0.3`, `player.getEyeY()`,
    // `player.getZ() - yCos * 0.3`.
    let x1 = pos.x - y_sin * 0.3;
    let y1 = pos.y + EYE_HEIGHT;
    let z1 = pos.z - y_cos * 0.3;
    let dir = Vec3::new(
        -y_sin,
        // `Mth.clamp(-(xSin / xCos), -5.0F, 5.0F)`.
        (-(x_sin / x_cos)).clamp(-5.0, 5.0),
        -y_cos,
    );
    let dist = vec_len(dir);
    // `newMovement.multiply(0.6 / dist + triangle(0.5, 0.0103365))` per axis
    // .
    let mut rng = server.game_rng();
    let k = 0.6 / dist;
    let (tx, ty, tz) = (
        mc_rules::projectile::triangle(&mut rng, 0.5, 0.0103365),
        mc_rules::projectile::triangle(&mut rng, 0.5, 0.0103365),
        mc_rules::projectile::triangle(&mut rng, 0.5, 0.0103365),
    );
    let movement = Vec3::new(
        dir.x * (k + tx),
        dir.y * (k + ty),
        dir.z * (k + tz),
    );
    let yaw = (mc_rules::mth::atan2(movement.x, movement.z) * 57.2957763671875) as f32;
    let pitch = (mc_rules::mth::atan2(movement.y, vec_horizontal(movement)) * 57.2957763671875) as f32;
    // `snapTo(x1, y1, z1, yRot1, xRot1)` places the *feet* at the eye; the
    // store keeps the physics center (`pos + half.y`).
    let eid = server.spawn_entity(
        level,
        EntData::FishingBobber {
            luck,
            lure_speed,
            life: 0,
            nibble: 0,
            time_until_lured: 0,
            time_until_hooked: 0,
            fish_angle: 0.0,
            open_water: true,
            out_of_water_time: 0,
            biting: false,
            state: FishHookState::Flying,
            hooked_in: None,
        },
        Vec3::new(x1, y1 + FISHING_BOBBER_HALF, z1),
        movement,
        yaw,
        pitch,
        Some(player_id),
    );
    // `FishingHook.updateOwnerInfo(this)` → `Player.fishing = hook`
    // (`FishingHook`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.fishing = Some(eid);
    }
}

/// `/summon minecraft:fishing_bobber` (debug): spawn a bobber owned by the
/// command source player, if any. `luck`/`lureSpeed` are 0 exactly like a
/// plain `new FishingHook(type, level)` (`FishingHook`). `pos` is
/// the command's FEET position.
pub fn debug_spawn(server: &mut ServerState, level: LevelId, pos: Vec3, owner: Option<i32>) -> i32 {
    let eid = server.spawn_entity(
        level,
        EntData::FishingBobber {
            luck: 0,
            lure_speed: 0,
            life: 0,
            nibble: 0,
            time_until_lured: 0,
            time_until_hooked: 0,
            fish_angle: 0.0,
            open_water: true,
            out_of_water_time: 0,
            biting: false,
            state: FishHookState::Flying,
            hooked_in: None,
        },
        Vec3::new(pos.x, pos.y + FISHING_BOBBER_HALF, pos.z),
        Vec3::default(),
        0.0,
        0.0,
        owner,
    );
    if let Some(o) = owner {
        if let Some(p) = server.players_mut().players.get_mut(&o) {
            p.fishing = Some(eid);
        }
    }
    eid
}

/// `FishingHook.remove`/`onClientRemoval` → `updateOwnerInfo(null)`
/// (`FishingHook`): clear the owner's `fishing` slot
/// when this bobber goes away.
pub fn on_removed(server: &mut ServerState, eid: i32, owner: Option<i32>) {
    let Some(owner) = owner else { return };
    if let Some(p) = server.players_mut().players.get_mut(&owner) {
        if p.fishing == Some(eid) {
            p.fishing = None;
        }
    }
}

/// One `FishingHook.tick` (`FishingHook`).
pub fn tick_bobber(server: &mut ServerState, eid: i32) {
    let (owner, uuid, level, pos, feet, mut vel, on_ground, mut h) = {
        let Some(e) = server.entity_of(eid) else { return };
        let Some(h) = Hook::read(e) else { return };
        (e.owner, e.uuid, e.level, e.pos, e.feet_pos(), e.vel, e.on_ground, h)
    };

    // `getPlayerOwner() == null → discard()`.
    let Some(owner_eid) = owner else {
        mark_removed(server, eid);
        return;
    };
    // `shouldStopFishing(owner)`: the owner must be
    // interactable, hold a rod in either hand and be within 32 blocks.
    let keep = {
        let Some(p) = server.players().players.get(&owner_eid) else {
            mark_removed(server, eid);
            return;
        };
        // `owner.canInteractWithLevel()` (`Entity`).
        let interactable = !p.dead && p.gamemode != beichen_player::GAMEMODE_SPECTATOR;
        let holds_rod = [0u8, 1u8].iter().any(|&hand| {
            let slot = beichen_state::entity_util::hand_slot(p, hand);
            p.inventory
                .slots
                .get(slot)
                .and_then(|s| s.0.as_ref())
                .is_some_and(|s| s.item.name() == "minecraft:fishing_rod")
        });
        // `distanceToSqr(owner) <= 1024.0`.
        let (dx, dy, dz) = (p.pos.x - feet.x, p.pos.y - feet.y, p.pos.z - feet.z);
        interactable && holds_rod && dx * dx + dy * dy + dz * dz <= 1024.0
    };
    if !keep {
        mark_removed(server, eid);
        return;
    }

    // `life` — the on-ground despawn timer.
    if on_ground {
        h.life += 1;
        if h.life >= MAX_LIFE {
            h.write(server, eid);
            mark_removed(server, eid);
            return;
        }
    } else {
        h.life = 0;
    }

    let game_time = server.level(level).world_ticks.game_time();
    // `syncronizedRandom.setSeed(uuid.getLeastSignificantBits() ^
    // level.getGameTime())`. Vanilla's `RandomSource.create()`
    // streams are entropy-seeded, so the port derives deterministic
    // per-(hook, tick) streams from the server base seed instead.
    let mut sync_rand = stream_rng(server, uuid, game_time, 0x516B);
    let mut rng = stream_rng(server, uuid, game_time, 0xF15);

    let block_pos = beichen_state::entity_util::block_pos_of(feet);
    let (is_water, liquid_height) = {
        let world = &server.level(level).world;
        water_cell(world, block_pos)
    };

    // `Projectile.checkLeftOwner` runs in `super.tick()`, before the hook's own body (`FishingHook`),
    // on the tick-start box and velocity.
    server.check_left_owner(eid, pos, vel);
    if h.state == FishHookState::Flying {
        if h.hooked_in.is_some() {
            // `setDeltaMovement(Vec3.ZERO)` then HOOKED_IN_ENTITY.
            vel = Vec3::default();
            h.state = FishHookState::HookedInEntity;
            h.write(server, eid);
            write_motion(server, eid, pos, vel, on_ground, None);
            return;
        }
        if is_water {
            // `multiply(0.3, 0.2, 0.3)` then BOBBING.
            vel = Vec3::new(vel.x * 0.3, vel.y * 0.2, vel.z * 0.3);
            h.state = FishHookState::Bobbing;
            h.write(server, eid);
            write_motion(server, eid, pos, vel, on_ground, None);
            return;
        }
        match check_collision(server, eid) {
            HitOutcome::Entity(target) => h.hooked_in = Some(target),
            HitOutcome::Block(new_vel) | HitOutcome::BorderBounce(new_vel) => vel = new_vel,
            HitOutcome::None => {}
        }
    } else if h.state == FishHookState::HookedInEntity {
        if let Some(target) = h.hooked_in {
            if hooked_target_ok(server, target, level) {
                // `setPos(hookedIn.getX(), hookedIn.getY(0.8),
                // hookedIn.getZ())`.
                if let Some(anchor) = hooked_anchor(server, target) {
                    vel = Vec3::default();
                    h.write(server, eid);
                    write_motion(server, eid, anchor, vel, on_ground, None);
                }
            } else {
                h.hooked_in = None;
                h.state = FishHookState::Flying;
            }
        }
        h.write(server, eid);
        return;
    } else if h.state == FishHookState::Bobbing {
        // `double force = getY() + movement.y - blockPos.getY() -
        // liquidHeight`.
        let force = feet.y + vel.y - block_pos.y as f64 - liquid_height as f64;
        let force = if force.abs() < 0.01 { force + force.signum() * 0.1 } else { force };
        vel = Vec3::new(
            vel.x * 0.9,
            vel.y - force * rng.next_f32() as f64 * 0.2,
            vel.z * 0.9,
        );
        if h.nibble <= 0 && h.time_until_hooked <= 0 {
            h.open_water = true;
        } else {
            h.open_water = h.open_water
                && h.out_of_water_time < MAX_OUT_OF_WATER_TIME
                && calculate_open_water(server, level, block_pos);
        }
        if is_water {
            h.out_of_water_time = (h.out_of_water_time - 1).max(0);
            if h.biting {
                let r = sync_rand.next_f32() as f64 * sync_rand.next_f32() as f64;
                vel.y -= 0.1 * r;
            }
            catching_fish(server, eid, &mut h, &mut rng);
        } else {
            h.out_of_water_time = (h.out_of_water_time + 1).min(MAX_OUT_OF_WATER_TIME);
        }
    }

    // `if (!fluidState.is(WATER) && !this.onGround() && hookedIn == null)
    // setDeltaMovement(add(0, -getDefaultGravity(), 0))`.
    // `getDefaultGravity()` is `0.029999999329447746` (`(double) 0.03F`,
    // `FishingHook`), not the 26.2 double literal `0.03`.
    if !is_water && !on_ground && h.hooked_in.is_none() {
        vel.y -= 0.029999999329447746;
    }
    // `this.move(MoverType.SELF, this.getDeltaMovement())`.
    let (movement, flags, landed) = step_move(server, eid, vel);
    if flags.horizontal {
        vel = Vec3::new(
            if flags.x_blocked { 0.0 } else { vel.x },
            vel.y,
            if flags.z_blocked { 0.0 } else { vel.z },
        );
    }
    // `applyEffectsFromBlocks` + `checkBelowWorld` (`Entity.baseTick`).
    let result = mc_physics::StepResult {
        rest_skip: false,
        applied: movement,
        flags,
        on_ground: landed,
        block_hit: None,
        stuck_in_ground: false,
    };
    server.entity_base_tick(eid, &result);
    if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
        return;
    }

    // `updateRotation` (`Projectile`): the 20 % lerp toward
    // `atan2(movement.y, horizontal)` / `atan2(x, z)`.
    let (mut y_rot, mut x_rot) = server
        .entity_of(eid)
        .map(|e| (e.y_rot, e.x_rot))
        .unwrap_or((0.0, 0.0));
    x_rot = lerp_rotation(
        x_rot,
        (mc_rules::mth::atan2(vel.y, vec_horizontal(vel)) * 57.2957763671875) as f32,
    );
    y_rot = lerp_rotation(y_rot, (mc_rules::mth::atan2(vel.x, vel.z) * 57.2957763671875) as f32);

    if h.state == FishHookState::Flying && (landed || flags.horizontal) {
        vel = Vec3::default();
    }
    vel = Vec3::new(vel.x * INERTIA, vel.y * INERTIA, vel.z * INERTIA);
    let new_pos = server
        .entity_of(eid)
        .map(|e| e.pos)
        .unwrap_or(pos);
    h.write(server, eid);
    write_motion(server, eid, new_pos, vel, landed, Some((y_rot, x_rot)));
}

/// `FishingHook.retrieve(rod)` (`FishingHook`). Returns the rod
/// damage vanilla applies via `ItemStack.hurtAndBreak(dmg, …)`.
pub fn retrieve(server: &mut ServerState, player_id: i32, hook_eid: i32, rod: &ItemStack) -> i32 {
    let (owner, level, feet, on_ground, mut h) = {
        let Some(e) = server.entity_of(hook_eid) else { return 0 };
        let Some(h) = Hook::read(e) else { return 0 };
        (e.owner, e.level, e.feet_pos(), e.on_ground, h)
    };
    // `!isClientSide && owner != null && !shouldStopFishing(owner)`.
    if owner != Some(player_id) {
        return 0;
    }
    let mut dmg = 0;
    if let Some(target) = h.hooked_in {
        // `pullEntity(this.hookedIn)` + `FISHING_ROD_HOOKED` + the (byte) 31
        // entity event.
        pull_entity(server, hook_eid, target);
        server.adv_fishing_rod_hooked(
            player_id,
            rod,
            hook_eid,
            Some(target),
            &[],
        );
        server.broadcast_entity_event(hook_eid, mc_data::entity_event::FISHING_ROD_REEL_IN);
        dmg = if matches!(
            server.entity_of(target).map(|e| &e.data),
            Some(EntData::Item { .. })
        ) {
            3
        } else {
            5
        };
    } else if h.nibble > 0 {
        // `LootParams` FISHING set: ORIGIN, TOOL = rod,
        // THIS_ENTITY = the hook, luck = hook luck + owner.getLuck().
        let owner_luck = server
            .players_mut().players
            .get_mut(&player_id)
            .map(|p| p.attributes.value("luck"))
            .unwrap_or(0.0) as f32;
        let tables = server.core().loot_tables.clone();
        let enchantments = server.core().enchantments.clone();
        let modifiers = server.core().item_modifiers.clone();
        let predicates = server.core().predicates.clone();
        let raining = server.core().weather_rain;
        let thundering = server.core().weather_thunder;
        let day_time = server.level(level).world.level_dat.time_of_day;
        let sequence = tables.named_random_sequence("minecraft:gameplay/fishing");
        let mut stream = server.take_loot_stream(level, sequence.as_deref());
        let drops = roll_fishing_loot(
            &h,
            feet,
            rod,
            owner_luck,
            &tables,
            &enchantments,
            &modifiers,
            &predicates,
            raining,
            thundering,
            day_time,
            &mut stream.rng(),
        );
        server.put_loot_stream(level, stream);
        // `CriteriaTriggers.FISHING_ROD_HOOKED.trigger(owner, rod, this, items)`
        // (`FishingHook`), before the items are spawned.
        server.adv_fishing_rod_hooked(
            player_id,
            rod,
            hook_eid,
            None,
            &drops,
        );
        for stack in drops {
            // `PlayerFishEvent(State.CAUGHT_FISH)` (CraftBukkit patch on
            // `FishingHook.retrieve`'s item spawn, `FishingHook`):
            // fires per caught item with the entity's stack, so a listener can
            // rewrite it (`event.getCaught().setItemStack`) or cancel the
            // catch.
            let mut caught = Some(stack);
            if server.listens(beichen_state::hooks::EventKind::Fish) {
                let mut g = server.take_game_slot();
                let allow = g
                    .as_mut()
                    .map(|g| g.on_fish(server.as_host_ops_mut(), player_id, "caught_fish", &mut caught))
                    .unwrap_or(true);
                let _ = server.swap_game_slot(g);
                if !allow {
                    continue;
                }
            }
            let Some(stack) = caught else { continue };
            let Some(p) = server.players().players.get(&player_id) else { break };
            let (ox, oy, oz) = (p.pos.x, p.pos.y, p.pos.z);
            let (xa, ya, za) = (ox - feet.x, oy - feet.y, oz - feet.z);
            let vel = Vec3::new(
                xa * 0.1,
                ya * 0.1 + (xa * xa + ya * ya + za * za).sqrt().sqrt() * 0.08,
                za * 0.1,
            );
            // `new ItemEntity(level, this.getX(), this.getY(), this.getZ(),
            // itemStack)` + `level.addFreshEntity`.
            server.spawn_item_entity_overwritten(level, feet, vel, stack, 0);
            // `new ExperienceOrb(owner.level(), owner.getX(), owner.getY() + 0.5, owner.getZ() + 0.5,
            // this.random.nextInt(6) + 1)` (`FishingHook`): the hook's own `Entity.random` stream. The hook is
            // alive while it retrieves; the game rng covers only a hook that is already gone.
            let value = server
                .entity_random(hook_eid)
                .map(|rng| rng.next_int(6) + 1)
                .unwrap_or_else(|| server.game_rng().next_int(6) + 1);
            server.spawn_experience_orb_raw(
                server.player_level(player_id),
                Vec3::new(ox, oy + 0.5, oz + 0.5),
                value,
            );
            // `owner.awardStat(Stats.FISH_CAUGHT, 1)` is not modelled (no
            // stats port).
        }
        dmg = 1;
    }
    if on_ground {
        dmg = 2;
    }
    h.nibble = 0;
    h.biting = false;
    h.write(server, hook_eid);
    mark_removed(server, hook_eid);
    dmg
}

/// `FishingHook.pullEntity` (`FishingHook`): add
/// `(owner - hook) * 0.1` to the hooked entity's velocity, only when the owner
/// exists and `entity.canSimulateMovement()`.
pub fn pull_entity(server: &mut ServerState, hook_eid: i32, target: i32) {
    if !server.can_simulate_movement(target) {
        return;
    }
    let Some(hook) = server.entity_of(hook_eid) else { return };
    let hook_feet = hook.feet_pos();
    let owner = hook.owner;
    let owner_pos = match owner {
        Some(o) if server.players().players.contains_key(&o) => server.players().players.get(&o).map(|p| p.pos),
        Some(o) => server.entity_of(o).map(|e| e.feet_pos()),
        None => None,
    };
    let Some(owner_pos) = owner_pos else { return };
    let delta = Vec3::new(
        (owner_pos.x - hook_feet.x) * PULL_SCALE,
        (owner_pos.y - hook_feet.y) * PULL_SCALE,
        (owner_pos.z - hook_feet.z) * PULL_SCALE,
    );
    if let Some(p) = server.players_mut().players.get_mut(&target) {
        p.delta = Vec3::new(p.delta.x + delta.x, p.delta.y + delta.y, p.delta.z + delta.z);
        p.expected_dist = Vec3::new(
            p.expected_dist.x + delta.x,
            p.expected_dist.y + delta.y,
            p.expected_dist.z + delta.z,
        );
        p.hurt_marked = true;
        p.velocity_sync = true;
        return;
    }
    if let Some(e) = server.entity_of_mut(target) {
        e.vel = Vec3::new(e.vel.x + delta.x, e.vel.y + delta.y, e.vel.z + delta.z);
    }
}

/// `FishingHook.catchingFish` (`FishingHook`).
fn catching_fish(server: &mut ServerState, eid: i32, h: &mut Hook, rng: &mut mc_random::GameRng) {
    // `int fishingSpeed = 1;` + the rain/sky modifiers.
    // `isRainingAt` is approximated as `weather_rain && canSeeSky(above)` —
    // the per-biome precipitation half is not modelled.
    let level = server.entity_level(eid);
    let (fx, fy, fz) = match server.entity_of(eid) {
        Some(e) => {
            let f = e.feet_pos();
            (f.x, f.y, f.z)
        }
        None => return,
    };
    let above = BlockPos::new(fx.floor() as i32, fy.floor() as i32 + 1, fz.floor() as i32);
    let mut fishing_speed = 1;
    if rng.next_f32() < 0.25
        && server.core().weather_rain
        && beichen_state::entity_util::can_see_sky_of(&server.level(level).world, above)
    {
        fishing_speed += 1;
    }
    if rng.next_f32() < 0.5
        && !beichen_state::entity_util::can_see_sky_of(&server.level(level).world, above)
    {
        fishing_speed -= 1;
    }

    if h.nibble > 0 {
        h.nibble -= 1;
        if h.nibble <= 0 {
            h.time_until_lured = 0;
            h.time_until_hooked = 0;
            h.biting = false;
        }
    } else if h.time_until_hooked > 0 {
        h.time_until_hooked -= fishing_speed;
        if h.time_until_hooked > 0 {
            h.fish_angle += mc_rules::projectile::triangle(rng, 0.0, 9.188) as f32;
            let angle = h.fish_angle * 0.017_453_292_f32;
            let (angle_sin, angle_cos) = (mc_rules::mth::sin(f64::from(angle)), mc_rules::mth::cos(f64::from(angle)));
            let fish_x = fx + angle_sin as f64 * h.time_until_hooked as f64 * 0.1;
            let fish_y = fy.floor() + 1.0;
            let fish_z = fz + angle_cos as f64 * h.time_until_hooked as f64 * 0.1;
            let splash = BlockPos::new(
                fish_x.floor() as i32,
                (fish_y - 1.0).floor() as i32,
                fish_z.floor() as i32,
            );
            if is_water_block(server, level, splash) {
                if rng.next_f32() < 0.15 {
                    send_particles(
                        server,
                        level,
                        "minecraft:bubble",
                        Vec3::new(fish_x, fish_y - 0.1, fish_z),
                        1,
                        Vec3::new(angle_sin as f64, 0.1, angle_cos as f64),
                        0.0,
                    );
                }
                let px = angle_sin as f64 * 0.04;
                let pz = angle_cos as f64 * 0.04;
                send_particles(
                    server,
                    level,
                    "minecraft:fishing",
                    Vec3::new(fish_x, fish_y, fish_z),
                    0,
                    Vec3::new(pz, 0.01, -px),
                    1.0,
                );
                send_particles(
                    server,
                    level,
                    "minecraft:fishing",
                    Vec3::new(fish_x, fish_y, fish_z),
                    0,
                    Vec3::new(-pz, 0.01, px),
                    1.0,
                );
            }
        } else {
            server.broadcast_sound(
                level,
                "minecraft:entity.fishing_bobber.splash",
                Vec3::new(fx, fy, fz),
                SoundSource::Neutral,
                0.25,
                1.0 + (rng.next_f32() - rng.next_f32()) * 0.4,
            );
            let y = fy + 0.5;
            // `(int)(1.0F + this.getBbWidth() * 20.0F)` particles with
            // `getBbWidth()` spread.
            let count = (1.0 + 0.25 * 20.0) as i32;
            send_particles(
                server,
                level,
                "minecraft:bubble",
                Vec3::new(fx, y, fz),
                count,
                Vec3::new(0.25, 0.0, 0.25),
                0.2,
            );
            send_particles(
                server,
                level,
                "minecraft:fishing",
                Vec3::new(fx, y, fz),
                count,
                Vec3::new(0.25, 0.0, 0.25),
                0.2,
            );
            // `Mth.nextInt(random, 20, 40)` (inclusive).
            h.nibble = rng.next_int(40 - 20 + 1) + 20;
            h.biting = true;
        }
    } else if h.time_until_lured > 0 {
        h.time_until_lured -= fishing_speed;
        let mut tease_chance = 0.15f32;
        if h.time_until_lured < 20 {
            tease_chance += (20 - h.time_until_lured) as f32 * 0.05;
        } else if h.time_until_lured < 40 {
            tease_chance += (40 - h.time_until_lured) as f32 * 0.02;
        } else if h.time_until_lured < 60 {
            tease_chance += (60 - h.time_until_lured) as f32 * 0.01;
        }
        if rng.next_f32() < tease_chance {
            // `Mth.nextFloat(random, 0.0F, 360.0F)`,
            // `Mth.nextFloat(random, 25.0F, 60.0F)`.
            let angle = rng.next_f32() * 360.0 * 0.017453292;
            let dist = 25.0 + rng.next_f32() * 35.0;
            let fish_x = fx + f64::from(mc_rules::mth::sin(f64::from(angle)) * dist) * 0.1;
            let fish_y = fy.floor() + 1.0;
            let fish_z = fz + f64::from(mc_rules::mth::cos(f64::from(angle)) * dist) * 0.1;
            let splash = BlockPos::new(
                fish_x.floor() as i32,
                (fish_y - 1.0).floor() as i32,
                fish_z.floor() as i32,
            );
            if is_water_block(server, level, splash) {
                send_particles(
                    server,
                    level,
                    "minecraft:splash",
                    Vec3::new(fish_x, fish_y, fish_z),
                    2 + rng.next_int(2),
                    Vec3::new(0.1, 0.0, 0.1),
                    0.0,
                );
            }
        }
        if h.time_until_lured <= 0 {
            h.fish_angle = rng.next_f32() * 360.0;
            h.time_until_hooked = rng.next_int(80 - 20 + 1) + 20;
        }
    } else {
        h.time_until_lured = rng.next_int(600 - 100 + 1) + 100;
        h.time_until_lured -= h.lure_speed;
    }
}

/// `FishingHook.calculateOpenWater` (`FishingHook`).
fn calculate_open_water(server: &ServerState, level: LevelId, block_pos: BlockPos) -> bool {
    let mut previous = INVALID;
    for y in -1..=2 {
        let layer = open_water_plane(server, level, block_pos, y);
        match layer {
            ABOVE_WATER => {
                if previous == INVALID {
                    return false;
                }
            }
            INSIDE_WATER => {
                if previous == ABOVE_WATER {
                    return false;
                }
            }
            _ => return false,
        }
        previous = layer;
    }
    true
}

/// `FishingHook.getOpenWaterTypeForArea` over one X/Z plane:
/// `BlockPos.betweenClosedStream(...).map(this::getOpenWaterTypeForBlock)
/// .reduce((a, b) -> a == b ? a : INVALID)` — any disagreement is INVALID.
fn open_water_plane(server: &ServerState, level: LevelId, block_pos: BlockPos, y: i32) -> u8 {
    let mut value: Option<u8> = None;
    for x in (block_pos.x - 2)..=(block_pos.x + 2) {
        for z in (block_pos.z - 2)..=(block_pos.z + 2) {
            let this = open_water_type(server, level, BlockPos::new(x, block_pos.y + y, z));
            value = Some(match value {
                None => this,
                Some(prev) if prev == this => prev,
                Some(_) => INVALID,
            });
        }
    }
    value.unwrap_or(INVALID)
}

/// `FishingHook.getOpenWaterTypeForBlock`.
fn open_water_type(server: &ServerState, level: LevelId, pos: BlockPos) -> u8 {
    let state = server.level(level).world.block_state(pos);
    let phys = state.physics();
    if !phys.is_air && state.block().name() != "minecraft:lily_pad" {
        // `fluidState.is(WATER) && fluidState.isSource() &&
        // state.getCollisionShape(...).isEmpty()`.
        if phys.waterlogged && phys.fluid_source && state.collision_shape().is_empty() {
            INSIDE_WATER
        } else {
            INVALID
        }
    } else {
        ABOVE_WATER
    }
}

/// The `FishingHook.checkCollision` outcome (`FishingHook`).
enum HitOutcome {
    None,
    /// `onHitEntity` → `setHookedEntity(entity)`.
    Entity(i32),
    /// `onHitBlock` → `setDeltaMovement(direction.scale(distance))`
    /// .
    Block(Vec3),
    /// `hitTargetOrDeflectSelf`'s world-border arm → `deflect(REVERSE, null,
    /// owner, false, 0.2)` (`Projectile`, `ProjectileDeflection
    ///  Java`): `-power * 0.5` = -0.1 per axis; `onHitBlock` does not run.
    BorderBounce(Vec3),
}

/// `ProjectileUtil.getHitResultOnMoveVector(this, this::canHitEntity)`
/// (`ProjectileUtil`) + `hitTargetOrDeflectSelf`.
fn check_collision(server: &mut ServerState, eid: i32) -> HitOutcome {
    let Some(e) = server.entity_of(eid) else { return HitOutcome::None };
    let level = e.level;
    let from = e.feet_pos();
    let delta = e.vel;
    let to_raw = Vec3::new(from.x + delta.x, from.y + delta.y, from.z + delta.z);
    // `source.getBoundingBox().expandTowards(delta).inflate(1.0)`.
    let search = beichen_state::entity_util::entity_aabb_of(e.kind, e.pos)
        .expanded_towards_vec(delta)
        .inflated_uniform(1.0);
    let tick_count = e.tick_count();
    let owner_block = crate::host::OwnerBlock::new(server, e.owner, e.left_owner);

    // `level.clipIncludingBorder(...)` (`FishingHook` → `ProjectileUtil`): the block hit shortens the ray.
    let block_hit = {
        let getter = ProjectileWorld {
            world: &server.level(level).world,
            border: server.level(level).border.bounds(),
        };
        mc_physics::clip_including_border(
            from,
            to_raw,
            &getter,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
    };
    let to = block_hit.as_ref().map(|h| h.location).unwrap_or(to_raw);
    // `computeMargin(source) = clamp((tickCount - 2) / 20, 0, 0.3)`.
    let margin = (((tick_count - 2) as f64) / 20.0).clamp(0.0, HIT_MARGIN);

    let mut nearest = f64::MAX;
    let mut hit: Option<i32> = None;
    let mut consider = |candidate: i32, aabb: mc_data::math::Aabb| {
        // `bb = entity.getBoundingBox().inflate(entityMargin)`; the
        // `AABB.clip` ray never hits a box it starts inside (`getDirection`
        // null) — which is why a freshly cast bobber never hooks its owner.
        let bb = aabb.inflated_uniform(margin);
        if let Some((loc, _face)) = bb.clip(from, to) {
            let dd = (loc.x - from.x).powi(2)
                + (loc.y - from.y).powi(2)
                + (loc.z - from.z).powi(2);
            if dd < nearest {
                nearest = dd;
                hit = Some(candidate);
            }
        }
    };
    // Candidates: this level's non-player store + the players in it
    // (`level.getEntities(source, box, matching)`).
    for other in server.level(level).entities.iter() {
        if other.eid == eid || other.removed || !can_hit_entity(server, owner_block, other) {
            continue;
        }
        let (w, h) = other.kind.dims();
        let aabb = mc_data::math::Aabb::new(
            other.pos.x - w as f64 / 2.0,
            other.pos.y - h as f64 / 2.0,
            other.pos.z - w as f64 / 2.0,
            other.pos.x + w as f64 / 2.0,
            other.pos.y + h as f64 / 2.0,
            other.pos.z + w as f64 / 2.0,
        );
        if !aabb.intersects(&search) {
            continue;
        }
        consider(other.eid, aabb);
    }
    let players: Vec<(i32, Vec3)> = server
        .players().players
        .values()
        .filter(|p| p.level == level && p.eid != eid && !owner_block.blocks(server, p.eid))
        .map(|p| (p.eid, p.pos))
        .collect();
    for (peid, ppos) in players {
        let aabb = mc_data::math::Aabb::new(
            ppos.x - PLAYER_HALF_W,
            ppos.y,
            ppos.z - PLAYER_HALF_W,
            ppos.x + PLAYER_HALF_W,
            ppos.y + PLAYER_HEIGHT,
            ppos.z + PLAYER_HALF_W,
        );
        if !aabb.intersects(&search) {
            continue;
        }
        consider(peid, aabb);
    }

    if let Some(target) = hit {
        server.notify_projectile_impact(eid, Some(target), None);
        return HitOutcome::Entity(target);
    }
    if let Some(h) = block_hit {
        if h.world_border {
            // `FishingHook.shouldBounceOnWorldBorder` (`FishingHook`) is true, so the
            // border hit deflects instead of running `onHitBlock`'s distance clamp: REVERSE ×0.2,
            // `170 + nextFloat() * 20` degrees on `Entity.random`, `needsSync`.
            let rotation = server
                .entity_random(eid)
                .map(|r| 170.0 + r.next_f32() * 20.0)
                .unwrap_or(170.0);
            if let Some(e) = server.entity_of_mut(eid) {
                e.y_rot += rotation;
            }
            if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
                tr.needs_sync = true;
            }
            return HitOutcome::BorderBounce(Vec3::new(
                delta.x * -0.1,
                delta.y * -0.1,
                delta.z * -0.1,
            ));
        }
        server.notify_projectile_impact(eid, None, Some(h.pos));
        // `getDeltaMovement().normalize().scale(hitResult.distanceTo(this))`
        // — `distanceTo` measures from the entity position (feet).
        let norm = vec_normalize(delta);
        let (dx, dy, dz) = (
            h.location.x - from.x,
            h.location.y - from.y,
            h.location.z - from.z,
        );
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        return HitOutcome::Block(Vec3::new(norm.x * dist, norm.y * dist, norm.z * dist));
    }
    HitOutcome::None
}

/// `FishingHook.canHitEntity` (`FishingHook`) +
/// `Projectile.canHitEntity` (`Projectile`): living or item entities that the owner clause
/// refuses only while the owner has not left (`owner_block`).
fn can_hit_entity(server: &ServerState, owner_block: crate::host::OwnerBlock, other: &NonPlayerEntity) -> bool {
    let hittable = matches!(
        other.data,
        EntData::Mob(_) | EntData::Item { .. } | EntData::ArmorStand { .. }
    );
    if !hittable {
        return false;
    }
    // `entity.canBeHitByProjectile()` — alive (`removed` holds the dead
    // flag for these kinds) and pickable.
    if other.removed {
        return false;
    }
    !owner_block.blocks(server, other.eid)
}

/// Whether a hooked entity is still valid: alive, interactable, same
/// dimension (`FishingHook`).
fn hooked_target_ok(server: &ServerState, target: i32, level: LevelId) -> bool {
    if let Some(p) = server.players().players.get(&target) {
        return p.level == level
            && !p.dead
            && p.gamemode != beichen_player::GAMEMODE_SPECTATOR;
    }
    match server.entity_of(target) {
        Some(e) => !e.removed && e.level == level,
        None => false,
    }
}

/// `setPos(hookedIn.getX(), hookedIn.getY(0.8), hookedIn.getZ())`
/// (`FishingHook`) — `getY(scale)` is `feet + height * scale`. The
/// returned vector is the store's physics CENTER (vanilla feet + half height).
fn hooked_anchor(server: &ServerState, target: i32) -> Option<Vec3> {
    let bobber_half = beichen_player::entity::store::EntityKind::FishingBobber.dims().1 as f64 / 2.0;
    if let Some(p) = server.players().players.get(&target) {
        return Some(Vec3::new(
            p.pos.x,
            p.pos.y + PLAYER_HEIGHT * 0.8 + bobber_half,
            p.pos.z,
        ));
    }
    let e = server.entity_of(target)?;
    let (_, h) = e.kind.dims();
    let feet = e.feet_pos();
    Some(Vec3::new(feet.x, feet.y + h as f64 * 0.8 + bobber_half, feet.z))
}

/// The `LootContextParamSets.FISHING` roll (`FishingHook`).
#[allow(clippy::too_many_arguments)]
fn roll_fishing_loot(
    hook: &Hook,
    feet: Vec3,
    rod: &ItemStack,
    owner_luck: f32,
    tables: &mc_loot::LootTables,
    enchantments: &mc_rules::enchant::Enchantments,
    modifiers: &beichen_state::item_modifier_library::ItemModifierLibrary,
    predicates: &beichen_state::predicate_library::PredicateLibrary,
    raining: bool,
    thundering: bool,
    day_time: i64,
    rng: &mut impl mc_loot::LootRng,
) -> Vec<ItemStack> {
    let info = mc_loot::EntityInfo {
        type_name: Some("minecraft:fishing_bobber"),
        fishing_open_water: Some(hook.open_water),
        pos: Some([feet.x, feet.y, feet.z]),
        ..Default::default()
    };
    let ctx = mc_loot::LootContext {
        tool: Some(rod),
        this_entity: Some(&info),
        origin: Some([feet.x, feet.y, feet.z]),
        // `.withLuck(this.luck + owner.getLuck())`.
        luck: hook.luck as f32 + owner_luck,
        item_modifiers: Some(modifiers),
        predicates: Some(predicates),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let Some(table) = tables.get("minecraft:gameplay/fishing") else {
        return Vec::new();
    };
    mc_loot::eval_table_with_tables_and_enchantments(table, &ctx, Some(tables), enchantments, rng)
}

// ---------------------------------------------------------------------------
// Physics / particle / store helpers
// ---------------------------------------------------------------------------

/// `Entity.move(MoverType.SELF, vel)` core (`Entity`): the block
/// collide + position advance + the post-move per-axis velocity zeroing is
/// the caller's half.
fn step_move(
    server: &mut ServerState,
    eid: i32,
    vel: Vec3,
) -> (Vec3, mc_physics::CollisionFlags, bool) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else {
        return (Vec3::default(), mc_physics::CollisionFlags::default(), false);
    };
    let aabb = beichen_state::entity_util::entity_aabb_of(e.kind, e.pos);
    let on_ground = e.on_ground;
    let getter = PhysicsWorld { world };
    // `FishingHook` has `maxUpStep` 0 — only `LivingEntity` overrides it.
    let (movement, flags) = mc_physics::collide(aabb, vel, 0.0, on_ground, &getter, &[], None);
    e.pos = Vec3::new(
        e.pos.x + movement.x,
        e.pos.y + movement.y,
        e.pos.z + movement.z,
    );
    e.on_ground = flags.on_ground;
    e.bump_tick();
    (movement, flags, flags.on_ground)
}

/// Write the hook's position/velocity/rotation back into the store.
fn write_motion(
    server: &mut ServerState,
    eid: i32,
    pos: Vec3,
    vel: Vec3,
    on_ground: bool,
    rot: Option<(f32, f32)>,
) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    e.pos = pos;
    e.vel = vel;
    e.on_ground = on_ground;
    if let Some((y_rot, x_rot)) = rot {
        e.y_rot = y_rot;
        e.x_rot = x_rot;
    }
}

/// `Entity.discard()` — the `removed` flag; `gameplay::entities::tick` reaps
/// it at the end of the pass. The owner's `Player.fishing` is cleared here
/// (vanilla `remove()` → `updateOwnerInfo(null)`, `FishingHook`)
/// so the slot is free the moment the bobber is discarded — not one tick
/// later, when the reaper runs.
fn mark_removed(server: &mut ServerState, eid: i32) {
    let owner = server.entity_of(eid).and_then(|e| e.owner);
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    if let Some(owner) = owner {
        if let Some(p) = server.players_mut().players.get_mut(&owner) {
            if p.fishing == Some(eid) {
                p.fishing = None;
            }
        }
    }
}

/// `FluidState.getHeight(level, pos)` (`FlowingFluid`) for the
/// cell at `pos`: `(is_water, height)`; height 0 for a non-water cell.
fn water_cell(world: &beichen_world::World, pos: BlockPos) -> (bool, f32) {
    let phys = world.block_state(pos).physics();
    if !phys.has_fluid || !phys.waterlogged {
        return (false, 0.0);
    }
    // `hasSameAbove` — the same fluid family one block up reads as a full
    // block (`1.0`), else `amount / 9`.
    let above = world.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z)).physics();
    let same_above =
        above.has_fluid && mc_physics::same_fluid_family(above.fluid_type, phys.fluid_type);
    let height = if same_above { 1.0 } else { phys.fluid_amount as f32 / 9.0 };
    (true, height)
}

/// `BlockState.is(Blocks.WATER)` — the splash-particle gate.
fn is_water_block(server: &ServerState, level: LevelId, pos: BlockPos) -> bool {
    server.level(level).world.block_state(pos).block().name() == "minecraft:water"
}

/// `Projectile.lerpRotation` (`Projectile`) — the 20 % step
/// toward the target along the shorter arc.
fn lerp_rotation(rot_o: f32, rot: f32) -> f32 {
    let mut rot_o = rot_o;
    while rot - rot_o < -180.0 {
        rot_o -= 360.0;
    }
    while rot - rot_o >= 180.0 {
        rot_o += 360.0;
    }
    rot_o + (rot - rot_o) * 0.2
}

/// `ServerLevel.sendParticles(...)` — one `LevelParticles` to every player in
/// the level within 32 blocks (`ServerLevel.particleRangeSquared`).
pub fn send_particles(
    server: &ServerState,
    level: LevelId,
    particle: &str,
    pos: Vec3,
    count: i32,
    dist: Vec3,
    speed: f32,
) {
    let options = mc_protocol::metadata::ParticleOptions::named(
        particle,
        mc_protocol::metadata::ParticleData::None,
    );
    send_particle_options(server, level, options, pos, count, dist, speed);
}

/// `ParticleBuilder.receivers(player).spawn()` — the 11-argument packet built
/// by `ServerLevel.sendParticles`, delivered to ONE player's connection
/// (`ParticleBuilder.spawn()` with an explicit receiver list sends only to
/// those players; `force(true)` becomes `alwaysShow=true`).
#[allow(clippy::too_many_arguments)]
pub fn send_particle_options_to(
    player: &beichen_player::Player,
    options: mc_protocol::metadata::ParticleOptions,
    pos: Vec3,
    count: i32,
    dist: Vec3,
    speed: f32,
    always_show: bool,
) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(64);
    let mut pkt = wp::LevelParticles::uniform(
        options,
        pos.x,
        pos.y,
        pos.z,
        (dist.x as f32, dist.y as f32, dist.z as f32),
        speed,
        count,
    );
    pkt.always_show = always_show;
    pkt.encode(&mut body);
    player
        .conn
        .send_shared(wp::LevelParticles::ID, bytes::Bytes::from(body));
}

/// `ServerLevel.sendParticles(ParticleOptions, …)` for a particle with a payload, such as
/// `ItemParticleOption` (`WolfArmor` crack particles, `Wolf`).
pub fn send_particle_options(
    server: &ServerState,
    level: LevelId,
    options: mc_protocol::metadata::ParticleOptions,
    pos: Vec3,
    count: i32,
    dist: Vec3,
    speed: f32,
) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(64);
    // `ServerLevel.sendParticles` builds the 11-argument packet, whose
    // single `maxSpeed` becomes all three per-axis speeds and which takes the
    // `DEFAULT` randomization type (`ClientboundLevelParticlesPacket`).
    wp::LevelParticles::uniform(
        options,
        pos.x,
        pos.y,
        pos.z,
        (dist.x as f32, dist.y as f32, dist.z as f32),
        speed,
        count,
    )
    .encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    for p in server.players().players.values() {
        if p.level != level {
            continue;
        }
        let (dx, dy, dz) = (p.pos.x - pos.x, p.pos.y - pos.y, p.pos.z - pos.z);
        if dx * dx + dy * dy + dz * dz <= 32.0 * 32.0 {
            p.conn.send_shared(wp::LevelParticles::ID, bytes.clone());
        }
    }
}

/// `ServerLevel.sendParticles(ParticleOptions, x, y, z, count, xd, yd, zd,
/// xSpeed, ySpeed, zSpeed, RandomizationType)` — the 26.3 overload that takes
/// per-axis speeds and a randomization type. `MushroomCow`'s feed particles
/// are the mob-layer user: `ALTERNATIVE_WITH_SPEED` with `count` copies at the
/// centre, `(0.5, 0, 0.5)` spread and `(0, 0.2, 0)` speed
/// (`MushroomCow`).
#[allow(clippy::too_many_arguments)]
pub fn send_particle_options_alternative_with_speed(
    server: &ServerState,
    level: LevelId,
    options: mc_protocol::metadata::ParticleOptions,
    pos: Vec3,
    count: i32,
    dist: Vec3,
    speed: Vec3,
) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(64);
    wp::LevelParticles {
        override_limiter: false,
        always_show: false,
        x: pos.x,
        y: pos.y,
        z: pos.z,
        x_dist: dist.x as f32,
        y_dist: dist.y as f32,
        z_dist: dist.z as f32,
        x_max_speed: speed.x as f32,
        y_max_speed: speed.y as f32,
        z_max_speed: speed.z as f32,
        count,
        randomization: wp::PARTICLE_RANDOMIZATION_ALTERNATIVE_WITH_SPEED,
        particle: options,
    }
    .encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    for p in server.players().players.values() {
        if p.level != level {
            continue;
        }
        let (dx, dy, dz) = (p.pos.x - pos.x, p.pos.y - pos.y, p.pos.z - pos.z);
        if dx * dx + dy * dy + dz * dz <= 32.0 * 32.0 {
            p.conn.send_shared(wp::LevelParticles::ID, bytes.clone());
        }
    }
}

/// `FishingHook.syncronizedRandom`/`this.random` stand-in: a deterministic
/// per-(hook, tick) `GameRng` stream (vanilla seeds both from entropy).
fn stream_rng(server: &ServerState, uuid: Uuid, game_time: i64, salt: u64) -> mc_random::GameRng {
    let lsb = uuid.as_u128() as u64;
    mc_random::GameRng::stream(server.rng_base(), lsb ^ (game_time as u64) ^ salt)
}

/// `mc_rules::enchant::Rand` over one `GameRng` draw stream
/// (`gameplay::health::McRand`'s twin — `getFishingTimeReduction` /
/// `getFishingLuckBonus` take the trait object).
struct EnchRand(mc_random::GameRng);

impl mc_rules::enchant::Rand for EnchRand {
    fn next_float(&mut self) -> f32 {
        self.0.next_f32()
    }
}

/// `Vec3.length()` (`mc-data`'s `Vec3` has no methods of its own).
fn vec_len(v: Vec3) -> f64 {
    (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()
}

/// `Vec3.horizontalDistance()`.
fn vec_horizontal(v: Vec3) -> f64 {
    (v.x * v.x + v.z * v.z).sqrt()
}

/// `Vec3.normalize()` (zero vector stays zero).
fn vec_normalize(v: Vec3) -> Vec3 {
    let len = vec_len(v);
    if len == 0.0 {
        Vec3::ZERO
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}
