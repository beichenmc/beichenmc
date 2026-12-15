//! Parity-probe entry points for the player move validation (`parity-probe move`, driver
//! `tools/parity/test_move_parity.py`, oracle `VanillaMoveOracle.java`).
//!
//! These drive exactly the code the wire drives: [`crate::play::handle`] for each serverbound move packet, and
//! [`Server::player_tick`] for the connection tick of the player (`ServerGamePacketListenerImpl.tickPlayer`). What they
//! do not do is the rest of the world tick, so the oracle's headless level and the probe's empty world see the same
//! state. Nothing here is called on a live server.

use mc_protocol::packets::play_serverbound as sb;
use mc_protocol::packets::play_serverbound::ServerboundPlay;
use mc_data::math::Vec3;

use crate::server::Server;

impl Server {
    /// Put the player `eid` in the state a fresh `VanillaMoveOracle` case starts from: standing at `pos` with the
    /// given rotation and ground flag, no movement counted yet, no pending teleport, and the server tick counter at
    /// its base (the oracle's `tickCount` is 0 for every case).
    pub fn probe_move_reset(
        &mut self,
        eid: i32,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        on_ground: bool,
        gamemode: i32,
        gliding: bool,
    ) {
        // Match the headless level clock on every independent case, before
        // initializing packet counters and computing any mount pose.
        self.core.tick_count = 1_000_000;
        let base = self.core.tick_count;
        let Some(p) = self.players.players.get_mut(&eid) else { return };
        p.pos = pos;
        p.y_rot = y_rot;
        p.x_rot = x_rot;
        p.on_ground = on_ground;
        p.horizontal_collision = false;
        p.gamemode = gamemode;
        p.pose = if gliding { crate::player::pose::FALL_FLYING } else { crate::player::pose::STANDING };
        // `Entity.getSharedFlag(FLAG_GLIDING)`: the synced flag `player_is_fall_flying` reads, as the oracle's `getSharedFlag`.
        if gliding {
            p.shared_flag_bits |= beichen_player::shared_flags::FALL_FLYING;
        } else {
            p.shared_flag_bits &= !beichen_player::shared_flags::FALL_FLYING;
        }
        p.first_good = pos;
        p.last_good = pos;
        p.delta = Vec3::default();
        p.expected_dist = Vec3::default();
        p.stuck_speed_multiplier = Vec3::default();
        p.fall_distance = 0.0;
        p.last_fall_distance = 0.0;
        p.awaiting_pos = None;
        p.awaiting_teleport = 0;
        p.awaiting_teleport_time = base;
        p.last_sent_tick = base;
        p.received_move_packet_count = 0;
        p.known_move_packet_count = 0;
        p.client_is_floating = false;
        p.above_ground_tick_count = 0;
        p.hurt_marked = false;
        p.received_position_this_tick = false;
        p.sleeping_pos = None;
        p.vehicle = None;
        p.dead = false;
        p.auto_spin_attack_ticks = 0;
        p.effects.clear();
        self.0.invalidate_waypoint_transmitters();
    }

    /// Feed one serverbound packet to the server, as the wire does.
    pub fn probe_move_packet(&mut self, eid: i32, pkt: ServerboundPlay) {
        crate::play::handle(self, eid, pkt);
    }

    /// One server tick of the player's connection: `tickPlayer` (`ServerGamePacketListenerImpl`).
    pub fn probe_move_tick(&mut self, eid: i32) {
        self.core.tick_count += 1;
        self.player_tick_with(eid, false);
    }

    /// The move-relevant state of player `eid`: position, on-ground, fall distance and the teleport id the next
    /// position packet would carry, plus the pending teleport position when one is outstanding.
    pub fn probe_move_state(&self, eid: i32) -> Option<(Vec3, bool, f64, i32, Option<Vec3>, f32, f32)> {
        let p = self.players.players.get(&eid)?;
        Some((p.pos, p.on_ground, p.fall_distance, p.awaiting_teleport, p.awaiting_pos, p.y_rot, p.x_rot))
    }
}

impl Server {
    /// Replace player `eid`'s connection with a capture handle: its queued messages (the disconnects the move path
    /// sends) come back on the returned receiver instead of a socket.
    pub fn probe_capture_conn(&mut self, eid: i32) -> Option<tokio::sync::mpsc::UnboundedReceiver<crate::net::OutMsg>> {
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};
        use std::sync::Arc;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let p = self.players.players.get_mut(&eid)?;
        let handle = crate::net::ConnHandle {
            id: p.conn.id,
            tx: tx.clone(),
            addr: p.conn.addr,
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Default::default(),
            name: Default::default(),
            out: crate::net::OutBatch::new(tx),
            protocol: p.conn.protocol.clone(),
            sink: false,
        };
        p.conn = Arc::new(handle);
        Some(rx)
    }

    /// The client's `ClientTickEnd` for player `eid`: the per-tick movement flags reset before the tick.
    pub fn probe_move_client_tick_end(&mut self, eid: i32) {
        self.probe_move_packet(eid, ServerboundPlay::ClientTickEnd(sb::ClientTickEnd));
    }
}

impl Server {
    /// Set the level of player `eid` to a static world border of the given centre and diameter, and sync its collision
    /// shape (`WorldBorder.getCollisionShape`, the move path's `PhysicsWorld::collision_border`), as `/worldborder` does.
    pub fn probe_move_border(&mut self, eid: i32, cx: f64, cz: f64, size: f64) {
        let Some(level) = self.players.players.get(&eid).map(|p| p.level) else { return };
        let border = &mut self.level_mut(level).border;
        border.set_center(cx, cz);
        border.set_size(size);
        crate::world::border::sync_collision(self, level);
    }
}

impl Server {
    /// Put vehicle `vehicle` and its rider `eid` in the state a fresh `VanillaMoveOracle` vehicle case starts from: the
    /// vehicle at `feet` with the case's deltaMovement, rotation and ground flag, and the rider seated in it (forced, as
    /// the oracle's `startRiding(vehicle, true, false)`). The rider's boarding cooldown is cleared: a fresh oracle player
    /// has none.
    pub fn probe_vehicle_mount(
        &mut self,
        eid: i32,
        vehicle: i32,
        feet: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        on_ground: bool,
    ) -> bool {
        if let Some(p) = self.players.players.get_mut(&eid) {
            p.boarding_cooldown = 0;
        }
        self.probe_vehicle_place(vehicle, feet, vel, y_rot, x_rot, on_ground);
        crate::gameplay::passengers::remount_forced(self, eid, vehicle)
    }

    /// The vehicle state the move probe prints: feet position, onGround, fall distance and deltaMovement.
    pub fn probe_vehicle_state(&self, vehicle: i32) -> Option<(Vec3, bool, f64, Vec3)> {
        let e = self.entity_of(vehicle)?;
        Some((e.feet_pos(), e.on_ground, e.fall_distance, e.vel))
    }

    /// Put vehicle `vehicle` at `feet` with the case's deltaMovement, rotation and ground flag, and no rider: the oracle's
    /// vehicle set-up (`VanillaMoveOracle.run`) without the mount.
    pub fn probe_vehicle_place(&mut self, vehicle: i32, feet: Vec3, vel: Vec3, y_rot: f32, x_rot: f32, on_ground: bool) {
        if let Some(e) = self.entity_of_mut(vehicle) {
            e.pos = e.feet_to_center(feet);
            // Placement sets the feet position itself (`Entity.setPos` in
            // the oracle); a minecart keeps that Y authoritative beside the
            // center so its first move does not re-derive it across a binade.
            if let Some(cart) = e.data.minecart_mut() {
                cart.feet_y = Some(feet.y);
            }
            e.vel = vel;
            e.y_rot = y_rot;
            e.x_rot = x_rot;
            e.on_ground = on_ground;
            e.fall_distance = 0.0;
        }
    }

    /// `ServerLevel.tickNonPassenger` for a riderless vehicle (`ServerLevel`: `commonTick`, then `tick`): the
    /// server's own per-entity tick, so boat and minecart physics run exactly as the world runs them.
    pub fn probe_vehicle_tick(&mut self, vehicle: i32) {
        let Some(level) = self.entity_of(vehicle).map(|e| e.level) else { return };
        crate::gameplay::entities::tick_entity(self, vehicle, level);
    }
}

impl Server {
    /// The rider's `stopRiding` (`LivingEntity.stopRiding` → `dismountVehicle`) for the vehicle probe.
    pub fn probe_vehicle_dismount(&mut self, eid: i32) {
        crate::gameplay::passengers::dismount(self, eid);
    }

    /// The rider's forced `startRiding(vehicle, true, false)` for the vehicle probe.
    pub fn probe_vehicle_remount(&mut self, eid: i32, vehicle: i32) -> bool {
        crate::gameplay::passengers::remount_forced(self, eid, vehicle)
    }
}
