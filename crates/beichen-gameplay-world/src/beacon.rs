//! Beacon host — `BeaconBlock` + `BeaconBlockEntity`.
//!
//! The stored state (powers, beam walk, pyramid scan, validation, NBT) lives
//! in `beichen_world::beacon`. This module owns the parts that need players
//! and sounds, which the world crate cannot reach:
//!
//! - `tick` — `BeaconBlockEntity.tick`: the 80-tick level scan +
//!   effect application + the activate/deactivate/ambient sounds.
//! - `apply_effects` — `applyEffects`.
//! - `open_menu` — `BeaconBlock.useWithoutItem`.
//! - `handle_set_beacon` — `ServerGamePacketListenerImpl
//!   .handleSetBeaconPacket`.

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_rules::effects::{MobEffect, MobEffectInstance};

use beichen_state::level::LevelId;
use beichen_menu::{Menu, MenuKind};
use beichen_player::conn::ConnExt;
use beichen_world::access::LevelAccess;
use beichen_world::beacon::{self, Beacon};
use beichen_state::misc_state::SoundSource;

/// `SoundEvents.BEACON_*` (`SoundEvents`).
const SOUND_ACTIVATE: &str = "minecraft:block.beacon.activate";
const SOUND_AMBIENT: &str = "minecraft:block.beacon.ambient";
const SOUND_DEACTIVATE: &str = "minecraft:block.beacon.deactivate";
const SOUND_POWER_SELECT: &str = "minecraft:block.beacon.power_select";

/// `Level.playSound(null, pos, event, SoundSource.BLOCKS, 1, 1)`
/// (`BeaconBlockEntity`, `Level`): block-source
/// sound at the block centre.
fn play_sound(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, name: &str) {
    crate::entities::broadcast_sound(
        server,
        level,
        name,
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks, // `SoundSource.BLOCKS`
        1.0,
        1.0,
    );
}

/// `Level.getHeight(Heightmap.Types.WORLD_SURFACE, x, z)` (`Level`):
/// `ChunkAccess.getHeight` is `getFirstAvailable - 1` and `Level.getHeight`
/// adds the 1 back, so the beam-walk top is exactly the column's
/// `WORLD_SURFACE` first-available Y (26.4 bytecode), or `getMinY()` when
/// the chunk is not resident. The former `+ 1` here made the walk check one
/// cell above the surface and delay the beam commit by a tick whenever the
/// column height hit the 10-cells-per-tick boundary, flipping whether the
/// `gameTime % 80` level scan saw an open beam at exact assertions
/// (`Levels` 0→1→0→1 across roundtrips).
fn beam_top(server: &impl LevelAccess, pos: BlockPos) -> i32 {
    server
        .world()
        .chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))
        .map(|c| c.chunk.surface_first_available((pos.x & 15) as usize, (pos.z & 15) as usize))
        .unwrap_or(server.min_y())
}

/// Per-tick side effects queued while the beacon list is borrowed, applied
/// after it is restored (effects need `&mut Server`).
enum Action {
    Sound { pos: BlockPos, name: &'static str },
    Effects {
        pos: BlockPos,
        levels: i32,
        primary: Option<&'static str>,
        secondary: Option<&'static str>,
    },
    /// Inactive → active transition: `CONSTRUCT_BEACON` for nearby players
    /// (`BeaconBlockEntity`).
    ConstructBeacon { pos: BlockPos, levels: i32 },
}

/// `Level.tickBlockEntities` for beacons (`BeaconBlockEntity.tick`).
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `ServerLevel.tick`'s `emptyTime < 300` gate, as the other BE hosts.
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let game_time = server.worlds().levels[i].world_ticks.game_time();
        // `setRemoved` (`BeaconBlockEntity`) sounds queued by
        // the block-change hook (`World::remove_beacon`).
        for pos in server.worlds_mut().levels[i].world.take_removed_beacons() {
            play_sound(server, id, pos, SOUND_DEACTIVATE);
        }
        let mut beacons = std::mem::take(&mut server.worlds_mut().levels[i].world.beacons);
        let mut dead = Vec::new();
        let mut actions: Vec<Action> = Vec::new();
        for (j, (pos, b)) in beacons.iter_mut().enumerate() {
            if !server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                continue;
            }
            let state = server.worlds().levels[i].world.block_state(*pos);
            if state.block().name() != "minecraft:beacon" {
                dead.push(j);
                continue;
            }
            // The beam walk (`tick`), then the 80-tick block
            // then the commit + activate/deactivate
            //  — the order vanilla runs them in, so the scan
            // sees the beam state committed BEFORE this tick.
            let prev_beam = b.beam_open;
            let prev_levels = b.levels;
            let committed = {
                let ctx = server.level_ctx(id);
                beacon::tick_beam(&ctx, b, *pos, beam_top(&ctx, *pos))
            };
            if game_time % 80 == 0 {
                if prev_beam {
                    let ctx = server.level_ctx(id);
                    b.levels = beacon::update_base(&ctx, pos.x, pos.y, pos.z);
                }
                if b.levels > 0 && prev_beam {
                    actions.push(Action::Effects {
                        pos: *pos,
                        levels: b.levels,
                        primary: b.primary,
                        secondary: b.secondary,
                    });
                    actions.push(Action::Sound { pos: *pos, name: SOUND_AMBIENT });
                }
            }
            if committed {
                let was_active = prev_levels > 0;
                let is_active = b.levels > 0;
                if !was_active && is_active {
                    actions.push(Action::Sound { pos: *pos, name: SOUND_ACTIVATE });
                    actions.push(Action::ConstructBeacon { pos: *pos, levels: b.levels });
                } else if was_active && !is_active {
                    actions.push(Action::Sound { pos: *pos, name: SOUND_DEACTIVATE });
                }
            }
        }
        for j in dead.into_iter().rev() {
            beacons.swap_remove(j);
        }
        server.worlds_mut().levels[i].world.beacons = beacons;
        for action in actions {
            match action {
                Action::Sound { pos, name } => play_sound(server, id, pos, name),
                Action::Effects { pos, levels, primary, secondary } => {
                    apply_effects(server, id, pos, levels, primary, secondary)
                }
                Action::ConstructBeacon { pos, levels } => construct_beacon(server, id, pos, levels),
            }
        }
    }
    sync_open_menus(server);
}

/// `BeaconBlockEntity.tick`: on the inactive→active transition
/// every player intersecting `AABB(x, y, z, x, y-4, z).inflate(10, 5, 10)`
/// fires `CONSTRUCT_BEACON` with the pyramid level.
fn construct_beacon(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, levels: i32) {
    let (x, y, z) = (pos.x as f64, pos.y as f64, pos.z as f64);
    let bb = Aabb::new(x - 10.0, y - 9.0, z - 10.0, x + 10.0, y + 5.0, z + 10.0);
    let players: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(_, p)| p.level == level)
        .map(|(eid, p)| (*eid, beichen_combat::health::player_hitbox(p.pos)))
        .filter(|(_, hitbox)| bb.intersects(hitbox))
        .map(|(eid, _)| eid)
        .collect();
    for eid in players {
        crate::advancements::construct_beacon(server, eid, levels);
    }
}

/// `BeaconBlockEntity.applyEffects`: players whose hitbox
/// intersects `AABB(pos).inflate(levels*10+10).expandTowards(0, height, 0)`
/// (`getEntitiesOfClass(Player.class, bb)` = no spectators) get the primary
/// power for `(9 + levels*2) * 20` ticks; a full pyramid with a distinct
/// secondary also gets that one at amplifier 0. With `levels == 4` and
/// primary == secondary the primary lands at amplifier 1 instead.
fn apply_effects(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    levels: i32,
    primary: Option<&'static str>,
    secondary: Option<&'static str>,
) {
    // `if (!level.isClientSide() && primaryPower != null)`.
    let Some(primary) = primary else { return };
    let range = (levels * 10 + 10) as f64;
    let base_amp = if levels >= 4 && Some(primary) == secondary { 1 } else { 0 };
    let duration = (9 + levels * 2) * 20;
    // `new AABB(worldPosition).inflate(range).expandTowards(0, level.getHeight(), 0)`.
    let height = {
        let ctx = server.level_ctx(level);
        // `LevelHeightAccessor.getHeight()` is the dimension height
        // (`LevelHeightAccessor`: `getMaxY = getMinY + getHeight - 1`).
        (ctx.max_y() - ctx.min_y()) as f64
    };
    let (x, y, z) = (pos.x as f64, pos.y as f64, pos.z as f64);
    let bb = Aabb::new(
        x - range,
        y - range,
        z - range,
        x + 1.0 + range,
        y + 1.0 + range + height,
        z + 1.0 + range,
    );
    let victims: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(_, p)| p.level == level && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
        .map(|(eid, p)| (*eid, beichen_combat::health::player_hitbox(p.pos)))
        .filter(|(_, vbox)| bb.intersects(vbox))
        .map(|(eid, _)| eid)
        .collect();
    for eid in &victims {
        // `new MobEffectInstance(primaryPower, durationTicks, baseAmp, true, true)`
        // — ambient + visible, `showIcon` follows `visible`.
        if let Some(effect) = MobEffect::from_name(primary) {
            let inst = MobEffectInstance::with_details(effect, duration, base_amp, true, true, true);
            beichen_combat::health::apply_effect(server, *eid, inst);
        }
    }
    if levels >= 4 && secondary.is_some() && Some(primary) != secondary {
        let secondary = secondary.unwrap();
        if let Some(effect) = MobEffect::from_name(secondary) {
            let inst = MobEffectInstance::with_details(effect, duration, 0, true, true, true);
            for eid in &victims {
                beichen_combat::health::apply_effect(server, *eid, inst.clone());
            }
        }
    }
}

/// `BeaconBlock.useWithoutItem` (`BeaconBlock`) → `player.openMenu`
/// (`ServerPlayer.openMenu`, ServerPlayer). Title
/// `container.beacon` (`BeaconBlockEntity.DEFAULT_NAME`).
pub fn open_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let level = server.player_level(player_id);
    server.level_mut(level).world.ensure_beacon(pos);
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:beacon").unwrap_or(9);
    let mut menu = beichen_menu::beacon::beacon_menu(pos, id);
    fill_menu(&mut menu, &server.level(level).world, pos);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.beacon"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// Fill a freshly opened beacon menu's data slots from the block entity
/// (`ContainerData` levels / primary / secondary).
pub fn fill_menu(menu: &mut Menu, world: &beichen_world::World, pos: BlockPos) {
    if let Some(b) = world.beacon(pos) {
        apply_beacon(menu, b);
        return;
    }
    if let Some(tag) = world.block_entity(pos) {
        apply_beacon(menu, &Beacon::from_nbt(tag));
    }
}

fn apply_beacon(menu: &mut Menu, b: &Beacon) {
    if menu.data.len() >= 3 {
        menu.data[0] = b.levels;
        menu.data[1] = beichen_menu::beacon::encode_effect(b.primary);
        menu.data[2] = beichen_menu::beacon::encode_effect(b.secondary);
    }
}

/// Mirror the beacon's `ContainerData` into open `BeaconMenu`s (brewing's
/// `sync_open_menus` shape).
fn sync_open_menus(server: &mut beichen_state::ServerState) {
    let ids: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(_, p)| matches!(p.open_menu.as_ref().map(|m| &m.kind), Some(MenuKind::Beacon { .. })))
        .map(|(id, _)| *id)
        .collect();
    for pid in ids {
        let pos = match server.players().players.get(&pid).and_then(|p| p.open_menu.as_ref()) {
            Some(m) => match m.kind {
                MenuKind::Beacon { pos } => pos,
                _ => continue,
            },
            None => continue,
        };
        let Some(b) = server.level(server.player_level(pid)).world.beacon(pos).cloned() else {
            continue;
        };
        let mut dirty = false;
        if let Some(menu) = server.players_mut().players.get_mut(&pid).and_then(|p| p.open_menu.as_mut()) {
            let before = menu.data.clone();
            apply_beacon(menu, &b);
            dirty = menu.data != before;
        }
        if dirty {
            crate::inventory::broadcast_open_menu(server, pid);
        }
    }
}

/// `ServerGamePacketListenerImpl.handleSetBeaconPacket`: pay
/// and validate through `BeaconMenu.updateEffects`; on refusal the sender is
/// disconnected (`multiplayer.disconnect.generic`) — this is the vanilla
/// anti-exploit kick for a client that names non-beacon effects or sends the
/// packet without a payment item.
pub fn handle_set_beacon(server: &mut beichen_state::ServerState, player_id: i32, primary: Option<i32>, secondary: Option<i32>) {
    let primary_name = beichen_menu::beacon::packet_effect(primary);
    let secondary_name = beichen_menu::beacon::packet_effect(secondary);
    let level = crate::containers::open_menu_level(server, player_id);
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, MenuKind::Beacon { .. }) {
        return;
    }
    let pos = match menu.kind {
        MenuKind::Beacon { pos } => pos,
        _ => unreachable!(),
    };
    // `if (!this.player.containerMenu.stillValid(this.player))` — log and
    // drop the packet.
    if !crate::containers::menu_still_valid(server, player_id, menu) {
        tracing::debug!("Player interacted with invalid beacon menu at {pos:?}");
        return;
    }
    let accepted = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        let Some(menu) = p.open_menu.as_mut() else { return };
        beichen_menu::beacon::update_effects(menu, primary_name, secondary_name)
    };
    if !accepted {
        server.disconnect_player(player_id, mc_protocol::text::Text::translatable("multiplayer.disconnect.generic"));
        tracing::warn!("Player {} tried to set invalid beacon effects", player_id);
        return;
    }
    // `beaconData.set(1, ...)` (`BeaconBlockEntity`): the
    // power-select sound while the beam is open, then `filterEffect` into
    // the block entity. `updateEffects` validated the powers already, so the
    // filter is a no-op on this path (only tier effects validate).
    let beam_open = server.level(level).world.beacon(pos).map(|b| b.beam_open).unwrap_or(false);
    if let Some(b) = server.level_mut(level).world.beacon_mut(pos) {
        b.primary = beacon::filter_effect(primary_name);
        b.secondary = beacon::filter_effect(secondary_name);
    }
    if beam_open {
        play_sound(server, level, pos, SOUND_POWER_SELECT);
    }
    // `BeaconMenu.setData` → `broadcastChanges`.
    crate::inventory::broadcast_open_menu(server, player_id);
}
