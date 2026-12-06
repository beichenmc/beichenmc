//! Copper golem statues: the click interactions and the golem they turn back
//! into.
//! - `CopperGolemStatueBlock.useItemOn` (`CopperGolemStatueBlock`): any
//!   item other than an axe, and the empty hand, cycles the pose
//!   (`updatePose`, sound `entity.copper_golem_become_statue`, game event
//!   `BLOCK_CHANGE`). An axe passes on to the item's own `useOn`.
//! - `WeatheringCopperGolemStatueBlock.useItemOn`
//!   (`WeatheringCopperGolemStatueBlock`): the unwaxed statues also pass a
//!   honeycomb (so the wax item path runs) and need their block entity; an axe on
//!   an unaffected statue removes it (`removeStatue`) and gives back the golem.
//! - `CopperGolemStatueBlockEntity.removeStatue` / `initCopperGolem`
//!   (`CopperGolemStatueBlockEntity`): the golem keeps the statue's custom
//!   name and faces the statue's direction; the spawn sound is the golem's.
//! - `CopperGolem.turnToStatue` (`CopperGolem`): a fully oxidized
//!   golem standing on air may turn into a statue (`canTurnToStatue`, chance
//!   0.0058 per tick), which keeps its name in the block entity.
//!
//! Documented omissions: the statue's `getCloneItemStack` and its loot table
//! (the item form), the analog output signal (comparators), and
//! `dropPreservedEquipment` (the golem carries no equipment in this port).

use crate::host::WorldOps as _;
use beichen_world::access::LevelAccess;
use beichen_world::blocks::copper_golem_statue as statue;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::Text;

use beichen_state::level::LevelId;

/// `WeatheringCopperGolemStatueBlock.useItemOn` / `CopperGolemStatueBlock.useItemOn`
/// for a click on the statue at `pos` with `stack` in `hand` (`None` = empty hand).
/// Returns `true` when the interaction consumed the click, `false` for PASS.
pub fn use_item_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: Option<&ItemStack>) -> bool {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    let name = state.block().name();
    let axe = stack.is_some_and(|s| mc_data::tags::item_contains("minecraft:axes", s.item.0));
    let honeycomb = stack.is_some_and(|s| s.item.name() == "minecraft:honeycomb");
    if statue::is_weathering(name) {
        // `level.getBlockEntity(pos) instanceof CopperGolemStatueBlockEntity`: without the
        // entity the whole interaction passes.
        if server.level(level).world.block_entity(pos).is_none() {
            return false;
        }
        if axe {
            // `getAge().equals(UNAFFECTED)`: only the unwaxed, unaffected statue comes back.
            return name == "minecraft:copper_golem_statue" && remove_statue(server, eid, hand, pos, state);
        }
        if honeycomb {
            return false;
        }
    } else if axe {
        return false;
    }
    update_pose(server, level, pos, state);
    true
}

/// `CopperGolemStatueBlock.updatePose`: play the become-statue sound, step the
/// pose (`Pose.getNextPose`) at flag 3, and emit `BLOCK_CHANGE`.
fn update_pose(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, state: BlockState) {
    let next = statue::with_pose(state, statue::next_pose(statue::pose_of(state)));
    let mut ctx = server.level_ctx(level);
    ctx.broadcast_sound_at(pos, "minecraft:entity.copper_golem_become_statue", 1.0, 1.0);
    ctx.set_block(pos, next, beichen_world::update::flags::UPDATE_ALL);
    ctx.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::default());
}

/// The statue's custom name as the block entity holds it (`CUSTOM_NAME`).
fn block_entity_name(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<Text> {
    let be = server.level(level).world.block_entity(pos)?;
    Text::from_nbt(be.get("CustomName")?).ok()
}

/// `CopperGolemStatueBlockEntity.removeStatue` (the golem, with the statue's name,
/// `initCopperGolem` facing and spawn sound), then `hurtAndBreak(1)` on the axe,
/// `addFreshEntity`, and `removeBlock(pos, false)`. A failed creation passes.
fn remove_statue(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, state: BlockState) -> bool {
    let level = server.player_level(eid);
    let custom_name = block_entity_name(server, level, pos);
    let feet = Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
    let yaw = statue::facing_yaw(state);
    let Some(golem) = server.create_mob_for_spawn(level, "minecraft:copper_golem", feet, "triggered") else {
        return false;
    };
    // `CopperGolem.playSpawnSound` (`CopperGolem`): `this.playSound`
    // at the golem's own feet, `getSoundSource()` = NEUTRAL (an `AbstractGolem`).
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.copper_golem.spawn",
        feet,
        beichen_state::misc_state::SoundSource::Neutral,
        1.0,
        1.0,
    );
    crate::items::hurt_hand(server, eid, hand, 1);
    let golem_eid = server.add_mob_at(level, golem, feet, yaw, 0.0);
    if let Some(e) = server.entity_of_mut(golem_eid) {
        e.custom_name = custom_name.map(Box::new);
    }
    // `removeBlock(pos, false)`: the cell reverts to its fluid, as for the dried ghast.
    let kept = if state.property("waterlogged") == Some("true") {
        Block::from_name("minecraft:water").expect("minecraft:water").default_state()
    } else {
        BlockState::AIR
    };
    server.level_ctx(level).set_block(pos, kept, beichen_world::update::flags::UPDATE_ALL);
    true
}

/// `CopperGolem.canTurnToStatue` + `turnToStatue` (`CopperGolem`),
/// called from `updateWeathering` once the golem is fully oxidized. Returns `true`
/// when the golem became a statue and was removed.
pub fn try_turn_to_statue(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let level = server.entity_level(eid);
    let Some(e) = server.entity_of(eid) else { return false };
    // `blockPosition()` is the feet cell; `feet_pos` reads the mob's real box.
    let feet = e.feet_pos();
    let pos = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    // `level.getBlockState(blockPosition()).isAir() && level.getRandom().nextFloat() <= 0.0058F`.
    if !server.level(level).world.block_state(pos).is_air() {
        return false;
    }
    if server.game_rng().next_f32() > 0.0058 {
        return false;
    }
    // `this.random.nextInt(0, POSES.length)` — the golem's own random stream.
    let (pose_index, yaw, custom_name) = {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        (e.random.next_int(statue::POSES.len() as i32) as usize, e.y_rot, e.custom_name.clone())
    };
    let facing = beichen_world::blocks::dir::name(beichen_world::blocks::dir::from_yaw(f64::from(yaw)));
    let Some(block) = Block::from_name("minecraft:oxidized_copper_golem_statue") else { return false };
    let state = statue::with_pose(block.default_state(), statue::POSES[pose_index])
        .with_property("facing", facing)
        .unwrap_or_else(|| block.default_state());
    server.level_ctx(level).set_block(pos, state, beichen_world::update::flags::UPDATE_ALL);
    // `CopperGolemStatueBlockEntity.createStatue`: the block entity carries the golem's name.
    if let Some(mut be) = server.level(level).world.block_entity(pos).cloned() {
        if let Some(name) = custom_name {
            be.insert("CustomName", name.to_nbt());
        }
        server.level_mut(level).world.set_block_entity(pos, be);
    }
    // `CopperGolem.turnToStatue`: drop carried equipment and break any leash before removal.
    crate::leash::drop_leash(server, eid, true);
    let carried: Vec<mc_protocol::item::ItemStack> = server
        .entity_of_mut(eid)
        .and_then(|e| match &mut e.data {
            beichen_player::entity::store::EntData::Mob(mob) => {
                let mut out = Vec::new();
                for slot in 0..8 {
                    let stack = std::mem::replace(
                        &mut mob.living.equipment[slot],
                        beichen_player::entity::living::empty_stack(),
                    );
                    if !stack.is_empty() {
                        out.push(stack);
                    }
                }
                Some(out)
            }
            _ => None,
        })
        .unwrap_or_default();
    for stack in carried {
        crate::entities::spawn_at_location(server, eid, stack);
    }
    crate::entities::remove_entity(server, eid);
    // `CopperGolem.turnToStatue` (`CopperGolem`): `this.playSound`
    // (NEUTRAL at the golem), not the block's `SoundSource.BLOCKS` pose sound
    // (`CopperGolemStatueBlock`).
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.copper_golem_become_statue",
        feet,
        beichen_state::misc_state::SoundSource::Neutral,
        1.0,
        1.0,
    );
    true
}
