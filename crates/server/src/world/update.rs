//! The block-mutation pipeline — vanilla `Level.setBlock` /
//! `Level.destroyBlock` (Level) plus `ServerLevel` extras
//! (`updateNeighboursOnBlockSet`, ServerLevel). The pipeline itself
//! lives on `crate::level::LevelCtx` (the `LevelAccess` impl over one
//! `Level`); what's left here are thin `Server` wrappers that build a ctx
//! for the requested level, plus the BE-stack decoder.
//!
//! Ordering inside `LevelCtx::set_block` (`LevelChunk`, `Level`):
//!   1. Write the section and update heightmaps and lighting queues.
//!   2. Run the old block entity's removal hook against the new section, then remove the entity.
//!   3. Notify removal neighbours, recheck the block kind, run placement, then create the new block entity.
//!   4. If the requested state still matches, queue client updates, notify neighbours and update shapes as
//!      allowed by the flags, then update POI.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::level::LevelId;
use crate::server::Server;
use beichen_world::access::LevelAccess;

pub use beichen_world::update::{drop_block_resources, flags, legacy_block_for, EntityId};

impl Server {
    /// `Level.getBlockState` on `level` — AIR outside loaded chunks /
    /// build height.
    pub fn get_block(&self, level: LevelId, pos: BlockPos) -> BlockState {
        self.level(level).world.block_state(pos)
    }

    /// `Level.setBlock(pos, state, updateFlags)` on `level` (Level:
    /// 217-263) with the vanilla default `updateLimit = 512`. Returns the
    /// replaced state, or `None` when the write failed/was a no-op.
    pub fn set_block(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        state: BlockState,
        flags: u32,
    ) -> Option<BlockState> {
        let previous = LevelAccess::set_block(&mut self.level_ctx(level), pos, state, flags);
        // `LevelChunk.setBlockState` (`LevelChunk`) removes the old block entity on a
        // block-type change unless `BlockState.shouldChangedStateKeepBlockEntity(oldState)` keeps it
        // (`CopperChestBlock` keeps a copper chest across waxing/oxidation). The opener
        // counter lives on that block entity (`ContainerOpenersCounter`), and `LevelCtx::set_block`
        // forgets it there — the same funnel every fluid, piston and falling-block write uses.
        previous
    }

    /// `ServerLevel.updateNeighboursOnBlockSet` (ServerLevel) on
    /// `level` — the trailing neighbor pulse after a non-`strict` write.
    pub fn update_neighbours_on_block_set(&mut self, level: LevelId, pos: BlockPos, old: BlockState) {
        self.level_ctx(level).update_neighbours_on_block_set(pos, old);
        let new = self.get_block(level, pos);
        if matches!(
            new.block().name(),
            "minecraft:carved_pumpkin" | "minecraft:jack_o_lantern"
        ) && old.block() != new.block()
        {
            crate::gameplay::carved_pumpkin::try_spawn_golem(self, level, pos);
        }
    }

    /// `Level.destroyBlock(pos, dropResources, breaker, updateLimit=512)`
    /// on `level` (Level).
    pub fn destroy_block(&mut self, level: LevelId, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool {
        // The removed chest's block entity goes through `LevelCtx::set_block`, which forgets its
        // opener counter with it.
        LevelAccess::destroy_block(&mut self.level_ctx(level), pos, drop, breaker)
    }

    /// The block removal of `BlockBehaviour.onExplosionHit` (`setBlockAndUpdate(pos, AIR)`, `BlockBehaviour`) on
    /// `level`: no break event, no `BLOCK_DESTROY` game event (`LevelCtx::explosion_remove_block`).
    pub fn explosion_remove_block(&mut self, level: LevelId, pos: BlockPos) -> bool {
        // Same funnel: the block entity's opener counter dies with `LevelCtx::set_block`.
        self.level_ctx(level).explosion_remove_block(pos)
    }

    /// `levelEvent(null, type, pos, data)` — `LEVEL_EVENT_FLUSH` sends the `ClientboundLevelEventPacket`s at the end of
    /// the tick. A player who caused the event (`Level::acting`) still receives it, as in
    /// `PlayerList.broadcast(null, …)`. A vanilla `levelEvent(player, …)` uses `broadcast_player_level_event_at`.
    pub fn broadcast_level_event_at(&mut self, level: LevelId, event: i32, pos: BlockPos, data: i32) {
        let actor = self.level(level).acting;
        self.effects.push_level_event(level, event, pos, data, actor);
    }

    /// `levelEvent(player, type, pos, data)` with a player source: the player's own client is left out of the
    /// broadcast (`EffectQueue::push_player_level_event`).
    pub fn broadcast_player_level_event_at(&mut self, level: LevelId, player: i32, event: i32, pos: BlockPos, data: i32) {
        self.effects.push_player_level_event(level, player, event, pos, data);
    }

    /// `ServerLevel.globalLevelEvent` (`ServerLevel`)
    /// uses the regular level-local event instead when `global_sound_events` is off.
    pub fn broadcast_global_level_event_at(
        &mut self,
        level: LevelId,
        event: i32,
        pos: BlockPos,
        data: i32,
    ) {
        if beichen_world::gamerules::get_bool(&self.core.gamerules, "global_sound_events") {
            self.effects.push_global_level_event(level, event, pos, data);
        } else {
            self.broadcast_level_event_at(level, event, pos, data);
        }
    }

    /// `Block.popResource` — spawn a dropped stack at the block center on
    /// `level` with small scatter (±0.25 h, ±0.125 v) and throw velocity
    /// (±0.03, +0.2).
    pub fn spawn_item_entity_at(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        stack: mc_protocol::item::ItemStack,
    ) {
        let block_drops = beichen_world::gamerules::get_bool(
            &self.0.core.gamerules,
            beichen_world::gamerules::rules::BLOCK_DROPS,
        );
        if block_drops {
            let center = mc_data::math::Vec3::new(
                pos.x as f64 + 0.5,
                pos.y as f64 + 0.5,
                pos.z as f64 + 0.5,
            );
            crate::gameplay::entities::spawn_item_entity(self, level, center, stack);
        } else {
            let _ = crate::gameplay::entities::pop_resource_scatter(
                &mut self.level_mut(level).world_ticks.random,
            );
        }
    }
}


