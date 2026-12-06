//! Azalea clients driven scenario-style: await a condition, read the client's
//! own physics state, tap packets, and shut down cleanly.
//!
//! The shape is deliberately imperative (`join_many(..).await`,
//! `wait_until(..).await`) rather than the usual Azalea event-handler style,
//! because every scenario in `tools/bots` is a straight-line script and the
//! diffs are easier to read when the Rust mirrors them line for line.
//!
//! **All bots of one scenario must come from one `join_many` call.** Azalea's
//! `Swarm` shares one ECS world (and one chunk/entity store) between its
//! clients; two separate `ClientBuilder::start`s produce two worlds whose
//! `Entity` ids are unrelated, so `a.attack(v.bot.entity)` would target the
//! wrong entity. `join_many` returns sessions whose `Entity` values live in the
//! same world.

use std::sync::Arc;
use std::time::{Duration, Instant};

use azalea::WalkDirection;
use azalea::bot::DefaultBotPlugins;
use azalea::prelude::*;
use azalea::swarm::DefaultSwarmPlugins;
use azalea::swarm::prelude::*;
use azalea::DefaultPlugins;
use azalea_client::connection::read_packets;
use azalea_core::position::Vec3;
use azalea_entity::LocalEntity;
use azalea_protocol::packets::game::ClientboundGamePacket;
use bevy_app::PluginGroup;
use bevy_ecs::entity::Entity;
use bevy_ecs::prelude::{MessageReader, Query, Res, ResMut, Resource};
use bevy_ecs::schedule::IntoScheduleConfigs;
use bevy_log::LogPlugin;
use parking_lot::Mutex;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::decode_gate;

/// One bot in a scenario, plus the per-bot views of the shared tap.
pub struct Session {
    pub bot: Client,
    /// This bot's clientbound packets, in arrival order.
    packets: Receiver<Arc<ClientboundGamePacket>>,
    /// Account name — the stable key for the tap and the forced-move counter.
    name: String,
    forced: Arc<Mutex<std::collections::HashMap<String, usize>>>,
}

pub struct JoinOpts {
    pub username: String,
    pub host: String,
    pub port: u16,
}

/// Entity handles are **not stable**: the local client entity is replaced on
/// respawn and on a dimension change, and a handle captured at `Event::Spawn`
/// silently becomes someone else's id (observed 2026-10-18: `kb-diff` held
/// `98v0` while the live client was `108v0`, so `Client::attack` queued a hit
/// on a stale entity and the server never saw the packet). Both the packet tap
/// and the forced-move counter are therefore keyed by the **account name**,
/// which is stable for the life of the session.
///
/// Per-bot packet channels are **bounded**: a scenario that never drains its
/// tap (the 50-bot walk bench does not) must not retain every packet it was
/// ever sent. `try_send` with a full channel drops the newest packet, like
/// mineflayer's "no listener, no retention". Scenarios that read packets
/// (`kb-diff`) drain immediately before and after the action they measure, so
/// the buffer only has to hold one round trip.
const TAP_CAPACITY: usize = 512;

type TapMap = Arc<Mutex<std::collections::HashMap<String, Sender<Arc<ClientboundGamePacket>>>>>;

/// Live `entity -> account name`, refreshed every frame from the ECS so a
/// respawned client is picked up under the same key.
#[derive(Resource, Clone, Default)]
struct EntityNames(Arc<Mutex<std::collections::HashMap<Entity, String>>>);

fn track_entity_names(
    names: ResMut<EntityNames>,
    query: Query<(Entity, &LocalEntity, &azalea_client::account::Account)>,
) {
    let mut map = names.0.lock();
    map.clear();
    for (e, _, account) in &query {
        map.insert(e, account.username().to_owned());
    }
}

#[derive(Resource, Clone)]
struct PacketTap(TapMap);

fn tap_packets(
    mut msgs: MessageReader<azalea_client::packet::game::ReceiveGamePacketEvent>,
    tap: Res<PacketTap>,
    names: Res<EntityNames>,
) {
    for m in msgs.read() {
        let name = names.0.lock().get(&m.entity).cloned();
        if let Some(name) = name
            && let Some(tx) = tap.0.lock().get(&name)
        {
            let _ = tx.try_send(m.packet.clone());
        }
    }
}

/// Count server-forced teleports per bot (mineflayer's `forcedMove`).
#[derive(Resource, Clone, Default)]
struct ForcedMoveCounter(Arc<Mutex<std::collections::HashMap<String, usize>>>);

fn count_forced_moves(
    mut msgs: MessageReader<azalea_client::packet::game::ReceiveGamePacketEvent>,
    c: Res<ForcedMoveCounter>,
    names: Res<EntityNames>,
) {
    for m in msgs.read() {
        if matches!(&*m.packet, ClientboundGamePacket::PlayerPosition(_))
            && let Some(name) = names.0.lock().get(&m.entity).cloned()
        {
            *c.0.lock().entry(name).or_insert(0) += 1;
        }
    }
}

impl Session {
    /// Join `names.len()` bots into one shared world and wait for `Event::Spawn`
    /// on each. Returns in the same order as `names`.
    pub async fn join_many(names: &[String], host: &str, port: u16) -> eyre::Result<Vec<Self>> {
        Self::join_many_opts(names, host, port, true).await
    }

    /// `tap_packets = false` skips registering packet channels entirely.
    ///
    /// The bench joins 50 bots and never reads a packet; any buffer, even a
    /// bounded one, fills with chunk frames and costs hundreds of MB. Only the
    /// scenarios that actually inspect packets should pay for it.
    pub async fn join_many_opts(
        names: &[String],
        host: &str,
        port: u16,
        tap_packets_enabled: bool,
    ) -> eyre::Result<Vec<Self>> {
        let taps = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let forced = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let (spawn_tx, mut spawn_rx) = tokio::sync::mpsc::unbounded_channel::<(String, Client)>();

        let mut builder = SwarmBuilder::new_without_plugins()
            // Azalea's default plugins, with the log plugin rebuilt so its
            // tracing layer also feeds the decode gate (see `decode_gate`).
            .add_plugins((
                DefaultPlugins.build().disable::<LogPlugin>(),
                DefaultBotPlugins,
                DefaultSwarmPlugins,
                LogPlugin {
                    custom_layer: decode_gate::layer,
                    ..LogPlugin::default()
                },
            ))
            .set_handler(handle)
            .add_plugins(TapPlugin {
                tap: PacketTap(taps.clone()),
                counter: ForcedMoveCounter(forced.clone()),
            });
        for n in names {
            builder = builder.add_account_with_state(
                Account::offline(n),
                HandlerState {
                    name: n.clone(),
                    spawn_tx: Some(spawn_tx.clone()),
                },
            );
        }

        let address = format!("{host}:{port}");
        let want = names.len();
        // `SwarmBuilder::start` is `!Send` (it drives a LocalSet of bevy
        // systems), so it runs as a local task on the scenario's runtime.
        tokio::task::spawn_local(async move {
            builder
                .join_delay(Duration::from_millis(120))
                .start(address)
                .await;
        });

        let deadline = Instant::now() + Duration::from_secs(45);
        let mut joined: Vec<(String, Client)> = Vec::with_capacity(want);
        while joined.len() < want {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                eyre::bail!(
                    "timeout waiting for Event::Spawn: {}/{} joined ({:?})",
                    joined.len(),
                    want,
                    names
                );
            }
            match tokio::time::timeout(left, spawn_rx.recv()).await {
                Ok(Some(pair)) => joined.push(pair),
                Ok(None) => eyre::bail!("spawn channel closed after {} joins", joined.len()),
                Err(_) => continue,
            }
        }

        // Rebuild the tap table now that every entity id is known: the map is
        // keyed by the client entity, so packets that arrived before a bot was
        // registered were dropped, which is fine (the scenarios stage their
        // fixtures afterwards).
        let mut out = Vec::with_capacity(want);
        for n in names {
            let Some((_, bot)) = joined.iter().find(|(name, _)| name == n) else {
                eyre::bail!("bot {n} did not spawn");
            };
            let (tx, rx) = channel(TAP_CAPACITY);
            if tap_packets_enabled {
                taps.lock().insert(n.clone(), tx);
            }
            out.push(Self {
                bot: bot.clone(),
                packets: rx,
                name: n.clone(),
                forced: forced.clone(),
            });
        }
        // Anything queued before registration is not part of the scenario.
        for s in &mut out {
            s.drain_packets();
        }
        Ok(out)
    }

    /// Single-bot convenience wrapper.
    pub async fn join(opts: JoinOpts) -> eyre::Result<Self> {
        let mut v = Self::join_many(&[opts.username], &opts.host, opts.port).await?;
        Ok(v.remove(0))
    }

    #[must_use]
    pub fn position(&self) -> [f64; 3] {
        match self.bot.position() {
            Ok(p) => [p.x, p.y, p.z],
            Err(_) => [f64::NAN; 3],
        }
    }

    /// The **live** local client entity.
    ///
    /// Never cache this: Azalea replaces the client entity on respawn and on a
    /// dimension change, and a stale `Entity` makes `Client::attack` address
    /// an entity that no longer exists (the server then never sees the hit).
    #[must_use]
    pub fn entity(&self) -> Entity {
        self.bot.entity
    }

    /// Stop integrating physics for this bot (`bot.physicsEnabled = false`).
    ///
    /// Implemented by taking the `Physics` component off the local entity:
    /// every physics system queries `&mut Physics`, so the body stops moving
    /// and stops sending `move_player_*`, while the rest of the client (chunk
    /// storage, packets, raycasts) keeps working. Raw `raw_pos` writes are the
    /// only thing that should move the bot while frozen.
    pub fn freeze_physics(&self) {
        let mut ecs = self.bot.ecs.write();
        if let Ok(mut e) = ecs.get_entity_mut(self.entity()) {
            e.remove::<azalea_entity::Physics>();
        }
    }

    /// Re-attach physics. `Physics::default()` is correct here: vanilla resets
    /// fall distance and velocity on the teleport that precedes an unfreeze.
    pub fn unfreeze_physics(&self) {
        let mut ecs = self.bot.ecs.write();
        if let Ok(mut e) = ecs.get_entity_mut(self.entity()) {
            e.insert(azalea_entity::Physics::default());
        }
    }

    pub fn set_walk(&self, forward: bool) {
        self.bot.walk(if forward {
            WalkDirection::Forward
        } else {
            WalkDirection::None
        });
    }

    pub fn set_jumping(&self, on: bool) {
        let _ = self.bot.set_jumping(on);
    }

    /// Full right-click: `use_item_on` then the `use_item` follow-up.
    ///
    /// Azalea's `Client::start_use_item` emits only `ServerboundUseItemOn`
    /// when the crosshair is on a block (its `interact` plugin has a TODO for
    /// the second packet). The vanilla client sends `use_item_on` and then
    /// `use_item` unconditionally, which is what makes buckets work: both
    /// servers' `handleUseItemOn` return PASS for a bucket and expect the
    /// second packet. Verified: without it a water bucket never empties on
    /// EITHER server, so this is a client gap, not a server divergence.
    pub fn right_click(&self) {
        self.bot.start_use_item();
        self.bot.write_packet(
            azalea_protocol::packets::game::s_use_item::ServerboundUseItem {
                hand: azalea_protocol::packets::game::s_interact::InteractionHand::MainHand,
                seq: 0,
                x_rot: self.bot.direction().map(|d| d.x_rot()).unwrap_or(0.0),
                y_rot: self.bot.direction().map(|d| d.y_rot()).unwrap_or(0.0),
            },
        );
    }

    /// Point the body along a world-space direction.
    ///
    /// Azalea's `view_vector` is `x = sin(-yaw)·cos(pitch)`,
    /// `z = cos(-yaw)·cos(pitch)` (`azalea-entity/src/lib.rs:73`), so looking
    /// along `(dx, dz)` means `yaw = -atan2(dx, dz)`. (mineflayer's
    /// `bot.look` takes a different convention and converts internally; the
    /// two agree on the x axis and differ by a sign on z, which is why the
    /// first arrow leg flew to -z.)
    pub fn face_dir(&self, dx: f64, dz: f64) {
        let yaw = (-dx.atan2(dz)).to_degrees() as f32;
        let _ = self.bot.set_direction(yaw, 0.0);
    }

    /// `bot.lookAt(vec)`: yaw plus the pitch that centres a point.
    pub fn look_at(&self, target: [f64; 3]) {
        let p = self.bot.eye_position().unwrap_or(Vec3::ZERO);
        let dx = target[0] - p.x;
        let dy = target[1] - p.y;
        let dz = target[2] - p.z;
        let yaw = (-dx.atan2(dz)).to_degrees() as f32;
        let pitch = (-dy).atan2((dx * dx + dz * dz).sqrt()).to_degrees() as f32;
        let _ = self.bot.set_direction(yaw, pitch);
    }

    /// Write a raw `move_player_pos` frame, bypassing client prediction — the
    /// `rawPos()` twin in movement.js.
    pub fn raw_pos(&self, x: f64, y: f64, z: f64, on_ground: bool) {
        use azalea_protocol::packets::game::s_move_player_pos::ServerboundMovePlayerPos;
        self.bot.write_packet(ServerboundMovePlayerPos {
            pos: Vec3 { x, y, z },
            flags: azalea_protocol::common::movements::MoveFlags {
                on_ground,
                horizontal_collision: false,
            },
        });
    }

    #[must_use]
    pub fn forced_move_count(&self) -> usize {
        *self.forced.lock().get(&self.name).unwrap_or(&0)
    }

    pub fn reset_forced_moves(&self) {
        self.forced.lock().insert(self.name.clone(), 0);
    }

    /// Issue `/tp`, then settle; retries the teleport if the client ignored it.
    ///
    /// A teleport can be silently dropped when it races a move packet the
    /// client is sending (vanilla's `should_apply_entity_update` keeps the
    /// newer client position), which showed up as roughly one flaky run in five
    /// (2026-10-18). Re-issuing is what an operator would do, and the assertion
    /// downstream still has to hold.
    pub async fn tp_and_settle(
        &mut self,
        rcon: &mut crate::rcon::Rcon,
        name: &str,
        target: [f64; 3],
        timeout: Duration,
    ) -> eyre::Result<()> {
        let mut last = None;
        for _ in 0..3 {
            let _ = rcon.cmd(&format!(
                "tp {} {} {} {}",
                name, target[0], target[1], target[2]
            ));
            match self.settle_tp(target, timeout).await {
                Ok(()) => return Ok(()),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| eyre::eyre!("teleport failed")))
    }

    /// Settle after an RCON `/tp`, then zero the forced-move counter.
    ///
    /// A vanilla teleport is *itself* a `ClientboundPlayerPosition`, so a
    /// fixed sleep can leave the tp's own packet on the wire and make the next
    /// phase look like a spurious set-back (observed 2026-10-18: one
    /// `fall_no_setback` failure in three runs). Wait for the client to
    /// actually be at the target and for its packet queue to run dry instead.
    pub async fn settle_tp(&mut self, target: [f64; 3], timeout: Duration) -> eyre::Result<()> {
        // `/tp x y z` centres the body in the block: a tp to (-8,201,0) puts the
        // feet at (-7.5, 201, 0.5), i.e. +0.5 on each axis. Accept that
        // half-block offset plus a little slack for an uneven landing.
        let t0 = std::time::Instant::now();
        loop {
            let p = self.position();
            let ok = (p[0] - target[0] - 0.5).abs() < 1.2
                && (p[1] - target[1]).abs() < 1.5
                && (p[2] - target[2] - 0.5).abs() < 1.2;
            if ok {
                break;
            }
            if t0.elapsed() > timeout {
                eyre::bail!(
                    "teleport settle: want ~({}, {}, {}), client at ({:.2}, {:.2}, {:.2}), has_physics={}",
                    target[0] + 0.5,
                    target[1],
                    target[2] + 0.5,
                    p[0],
                    p[1],
                    p[2],
                    self.bot.component::<azalea_entity::Physics>().is_ok()
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // one more tick so the trailing `position` packet is on the queue
        self.sleep(150).await;
        self.drain_packets();
        self.reset_forced_moves();
        Ok(())
    }

    /// Drain this bot's queued clientbound packets without waiting.
    pub fn drain_packets(&mut self) -> Vec<Arc<ClientboundGamePacket>> {
        let mut out = Vec::new();
        while let Ok(p) = self.packets.try_recv() {
            out.push(p);
        }
        out
    }

    /// Poll `cond` until it returns true (mineflayer's `H.waitFor`).
    pub async fn wait_until(
        &self,
        label: &str,
        timeout: Duration,
        mut cond: impl FnMut(&Self) -> bool,
    ) -> eyre::Result<()> {
        let t0 = Instant::now();
        while !cond(self) {
            if t0.elapsed() > timeout {
                eyre::bail!("timeout waiting for {label} after {:?}", t0.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok(())
    }

    pub async fn sleep(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    /// Equip a hotbar item by selecting its slot (`set_carried_item`).
    pub fn equip_hotbar_kind(&self, kind: azalea_registry::builtin::ItemKind) {
        let Ok(menu) = self.bot.menu() else { return };
        let slots = menu.slots();
        if let Some(idx) = slots
            .iter()
            .position(|s| matches!(s, azalea_inventory::ItemStack::Present(i) if i.kind == kind))
            && (36..=44).contains(&idx)
        {
            self.bot.set_selected_hotbar_slot((idx as u8) - 36);
        }
    }

    /// Does the player menu hold `kind` anywhere?
    #[must_use]
    pub fn has_item(&self, kind: azalea_registry::builtin::ItemKind) -> bool {
        self.bot.menu().is_ok_and(|m| {
            m.slots()
                .iter()
                .any(|s| matches!(s, azalea_inventory::ItemStack::Present(i) if i.kind == kind))
        })
    }

    /// Disconnect and let the ECS observe it before the process exits.
    ///
    /// `Client::exit` alone panics on drop ("clients cannot exist without an
    /// Account", `azalea/src/client_impl/mod.rs:449`); disconnecting and then
    /// leaking the handle keeps Azalea's teardown in its own order.
    ///
    /// The wait matters: `Client::disconnect` only *sends* a
    /// `DisconnectEvent`, and the session must live until the connection task
    /// closes the socket. Returning immediately left the previous run's bot
    /// standing on the oracle (observed 2026-10-18: a ghost `BotMoveA` at
    /// x=-10.38 broke the next run's `ledge` phase, because a body at the
    /// teleport target pushes the new bot).
    pub async fn shutdown(self) {
        self.bot.disconnect();
        tokio::time::sleep(Duration::from_millis(600)).await;
        std::mem::forget(self.bot);
    }
}

#[derive(Clone, Component, Default)]
pub struct HandlerState {
    name: String,
    spawn_tx: Option<tokio::sync::mpsc::UnboundedSender<(String, Client)>>,
}

async fn handle(bot: Client, event: Event, mut state: HandlerState) -> eyre::Result<()> {
    if matches!(event, Event::Spawn)
        && let Some(tx) = state.spawn_tx.take()
    {
        let _ = tx.send((state.name.clone(), bot.clone()));
    }
    Ok(())
}

struct TapPlugin {
    tap: PacketTap,
    counter: ForcedMoveCounter,
}

impl bevy_app::Plugin for TapPlugin {
    fn build(&self, app: &mut bevy_app::App) {
        app.insert_resource(self.tap.clone())
            .insert_resource(self.counter.clone())
            .init_resource::<EntityNames>()
            .add_systems(
                bevy_app::Update,
                (track_entity_names, tap_packets, count_forced_moves).chain(),
            );
        app.add_systems(bevy_app::PreUpdate, decode_gate::attribute.after(read_packets));
    }
}
