//! The server-side API implementation: every generated `Host` trait for
//! [`ServerCtx`], split per WIT interface, with immediate effect on
//! `Server` (Bukkit semantics: a read after a write sees the write).
//!
//! The bodies live on [`Api`] (`impl Api` blocks in the per-interface
//! modules), the old compiled-mode host port kept as the single
//! implementation of the host API. The legacy compiled-mode adapters
//! that used to sit in `modes/meetups/` moved into the `plugins/meetups`
//! guest at the A6 cutover (2026-10-20); [`plain`] and [`stack_to_nbt`]
//! stayed here because the UHC mode and the bridge still serialize text
//! and item stacks host-side.

pub mod arena;
pub mod bedrock;
pub mod bot;
pub mod bundle;
pub mod commands;
pub mod clock;
pub mod dialogs;
pub mod db;
pub mod egress;
pub mod entity;
pub mod extras;
pub mod fast_batch;
pub mod fluid_regions;
pub mod gui;
pub mod inventory;
pub mod log;
pub mod meetups;
pub mod player;
pub mod perms;
pub mod recipes;
pub mod region_jobs;
pub mod runtime_tuning;
pub mod scoreboard;
pub mod server;
pub mod spectator;
pub mod storage;
pub mod world;
pub mod world_nbt;

use bytes::Bytes;
use mc_protocol::Encode;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;
use uuid::Uuid;

use beichen_player::Player;
use beichen_player::conn::ConnExt;
use beichen_state::hooks::HostOps;

use super::ctx::PluginState;

/// The API view over one `Server` + one [`PluginState`] pair — every host
/// function body runs as a method on this (`self.server` / `self.shared`
/// naming kept from `modes/meetups/host.rs` so the moved bodies stay
/// recognizable).
pub struct Api<'a> {
    pub server: &'a mut dyn HostOps,
    pub shared: &'a mut PluginState,
    pub plugin: &'a str,
}

impl<'a> Api<'a> {
    pub fn new(server: &'a mut dyn HostOps, shared: &'a mut PluginState, plugin: &'a str) -> Self {
        Self { server, shared, plugin }
    }

    /// Game-UUID → server eid (mode index fast path, then roster scan).
    fn eid(&self, uuid: Uuid) -> Option<i32> {
        super::ctx::eid_of(self.server, self.shared, uuid)
    }

    /// Send a packet to one player by uuid.
    fn send_to(&self, uuid: Uuid, id: i32, pkt: &impl Encode) {
        if let Some(eid) = self.eid(uuid) {
            if let Some(p) = self.server.players().players.get(&eid) {
                p.conn.send(id, pkt);
            }
        }
    }

    /// Broadcast an encoded-once packet to every player.
    fn broadcast(&mut self, id: i32, pkt: &impl Encode) {
        let mut body = Vec::with_capacity(64);
        pkt.encode(&mut body);
        self.server.broadcast_raw(id, Bytes::from(body));
    }

    /// Broadcast an encoded-once packet to the players in one level (the
    /// world-border listeners, `Server::broadcast_to_level`).
    fn broadcast_level(&mut self, level: beichen_state::level::LevelId, id: i32, pkt: &impl Encode) {
        let mut body = Vec::with_capacity(64);
        pkt.encode(&mut body);
        self.server.broadcast_to_level(level, id, Bytes::from(body));
    }

    /// `playSound` at a player's own position (one packet).
    fn sound_packet_to(&self, p: &Player, sound: &str, volume: f32, pitch: f32) {
        p.conn.send(
            wp::Sound::ID,
            &wp::Sound {
                sound: sound_event(sound),
                // `SoundSource.MASTER` — `player.playSound(name, …)`.
                source: 0,
                x: (p.pos.x * 8.0) as i32,
                y: (p.pos.y * 8.0) as i32,
                z: (p.pos.z * 8.0) as i32,
                volume,
                pitch,
                seed: self.server.rand_u64() as i64,
            },
        );
    }

    /// `logger.info` — `[<Plugin>] …` through tracing.
    pub fn log(&mut self, message: &str) {
        tracing::info!("[{}] {message}", self.plugin);
    }
}

/// Level index for a plugin world string ("minecraft:overworld"; a bare
/// "overworld" gets the `minecraft` namespace — `Identifier.parse`).
pub fn level_id_for(server: &dyn HostOps, world: &str) -> Option<beichen_state::level::LevelId> {
    let (ns, path) = match world.split_once(':') {
        Some((ns, path)) => (ns, path),
        None => ("minecraft", world),
    };
    server
        .worlds().levels
        .iter()
        .find(|l| l.dimension.namespace == ns && l.dimension.path == path)
        .map(|l| l.id)
}

/// `true` when every component is finite. Vanilla's `Entity.setDeltaMovement` ignores a non-finite `Vec3`
/// (`Entity`) and Paper's `Location.checkFinite` / `Vector.checkFinite` throw on one, so a plugin value
/// that fails this never reaches entity state.
pub(crate) fn finite3(v: mc_data::math::Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// A plugin teleport target as the engine stores it (Paper `CraftEntity.teleport` → `Location.checkFinite`): `None` when
/// the position or either angle is NaN or infinite, so the call is refused and nothing is stored, sent or saved. A finite
/// position is clamped to the world bounds ([`beichen_state::hooks::clamp_teleport_pos`]) and the pitch to ±90
/// (`Entity.setXRot`, `Entity`). Cost: five `is_finite` tests per call.
pub(crate) fn plugin_location(
    pos: mc_data::math::Vec3,
    yaw: f32,
    pitch: f32,
) -> Option<(mc_data::math::Vec3, f32, f32)> {
    if !finite3(pos) || !yaw.is_finite() || !pitch.is_finite() {
        return None;
    }
    Some((beichen_state::hooks::clamp_teleport_pos(pos)?, yaw, pitch.clamp(-90.0, 90.0)))
}

/// Volume and pitch of a plugin sound with NaN and infinity removed (`mth::clamp_finite`, NaN to the lower bound). The
/// client clamps pitch to `[0.5, 2.0]` (`SoundEngine.calculatePitch`) and the volume to `[0, 1]` after using it as the
/// attenuation distance factor, so the pitch clamp changes nothing audible; the volume keeps its full finite range.
pub(crate) fn plugin_sound_floats(volume: f32, pitch: f32) -> (f32, f32) {
    (mc_rules::mth::clamp_finite(volume, 0.0, f32::MAX), mc_rules::mth::clamp_finite(pitch, 0.5, 2.0))
}

/// `SoundEvent` for a lang-supplied name — namespace-normalize, then fall
/// back to `Direct` when the registry misses (`Reference(0)` would decode
/// as a direct entry client-side and desync the packet).
pub fn sound_event(name: &str) -> SoundEvent {
    use std::str::FromStr;
    let mut stack_buf = [0u8; 96];
    let owned;
    let full: &str = if name.contains(':') {
        name
    } else if name.len() <= 86 {
        stack_buf[..10].copy_from_slice(b"minecraft:");
        stack_buf[10..10 + name.len()].copy_from_slice(name.as_bytes());
        std::str::from_utf8(&stack_buf[..10 + name.len()]).unwrap_or(name)
    } else {
        owned = format!("minecraft:{name}");
        &owned
    };
    match mc_data::registry::protocol_id("minecraft:sound_event", full) {
        Some(id) => SoundEvent::Reference(id + 1),
        None => SoundEvent::Direct {
            name: mc_protocol::Identifier::from_str(full)
                .unwrap_or_else(|_| mc_protocol::Identifier::new("minecraft", "ui.button.click")),
            fixed_range: None,
        },
    }
}

/// `mob_effect` registry id by name (`p.effects` is keyed by entry id,
/// matching `MobEffect` holder ids).
pub fn effect_id(name: &str) -> u16 {
    // `protocol_id` looks up *namespaced* entry names ("minecraft:resistance").
    // Normalize bare names without heap allocation on the common path.
    let mut stack_buf = [0u8; 64];
    let owned;
    let full: &str = if name.starts_with("minecraft:") {
        name
    } else if name.len() <= 54 {
        stack_buf[..10].copy_from_slice(b"minecraft:");
        stack_buf[10..10 + name.len()].copy_from_slice(name.as_bytes());
        std::str::from_utf8(&stack_buf[..10 + name.len()]).unwrap_or(name)
    } else {
        owned = format!("minecraft:{name}");
        &owned
    };
    mc_data::registry::protocol_id("minecraft:mob_effect", full)
        .map(|i| i as u16)
        .unwrap_or(0)
}

/// Sidebar request, borrowed — the `GameHost` `SidebarSpec` shape keeps
/// `objective: &'static str`, so both callers pass a view.
pub struct SidebarSpecRef<'a> {
    pub objective: &'a str,
    pub title: &'a mc_protocol::text::Text,
    pub lines: &'a [mc_protocol::text::Text],
}

/// Spawn request for [`Api::spawn`] — the `GameHost::SpawnKind` arms with
/// owned names (WIT strings cannot be `&'static str`).
#[derive(Debug, Clone)]
pub enum SpawnReq {
    TntMinecart {
        pos: mc_data::math::Vec3,
    },
    Hologram {
        pos: mc_data::math::Vec3,
        name: mc_protocol::text::Text,
    },
    SplashPotion {
        pos: mc_data::math::Vec3,
        potion: String,
    },
    FallingBlock {
        pos: mc_data::math::Vec3,
        block: String,
        /// `FallingBlock.setCancelDrop` (R69): the block breaks on landing with
        /// no placement and no item.
        cancel_drop: bool,
    },
    Projectile {
        kind: String,
        pos: mc_data::math::Vec3,
        velocity: mc_data::math::Vec3,
    },
    Explosion {
        pos: mc_data::math::Vec3,
        power: f32,
        set_fire: bool,
        break_blocks: bool,
    },
    DroppedItem {
        pos: mc_data::math::Vec3,
        stack: mc_protocol::item::ItemStack,
    },
    Structure {
        id: String,
        pos: mc_data::math::BlockPos,
    },
    Mob {
        name: String,
        pos: mc_data::math::Vec3,
        world: Option<String>,
    },
    XpOrb {
        pos: mc_data::math::Vec3,
        xp: i32,
    },
}

impl From<beichen_plugin_types::host::SpawnKind> for SpawnReq {
    fn from(kind: beichen_plugin_types::host::SpawnKind) -> Self {
        use beichen_plugin_types::host::SpawnKind as K;
        match kind {
            K::TntMinecart { pos } => SpawnReq::TntMinecart { pos },
            K::Hologram { pos, name } => SpawnReq::Hologram { pos, name },
            K::SplashPotion { pos, potion } => SpawnReq::SplashPotion { pos, potion },
            K::FallingBlock {
                pos,
                block,
                cancel_drop,
                ..
            } => SpawnReq::FallingBlock {
                pos,
                block,
                cancel_drop,
            },
            K::Projectile {
                kind,
                pos,
                velocity,
            } => SpawnReq::Projectile {
                kind: kind.to_string(),
                pos,
                velocity,
            },
            K::Explosion {
                pos,
                power,
                set_fire,
                break_blocks,
            } => SpawnReq::Explosion {
                pos,
                power,
                set_fire,
                break_blocks,
            },
            K::DroppedItem { pos, stack } => SpawnReq::DroppedItem { pos, stack },
            K::Structure { id, pos } => SpawnReq::Structure { id, pos },
            K::Mob { name, pos, world } => SpawnReq::Mob {
                name: name.to_string(),
                pos,
                world,
            },
            K::XpOrb { pos, xp } => SpawnReq::XpOrb { pos, xp },
            // `OminousItemSpawner` has no guest-facing variant (the WASM
            // plugin API exposes no item-shower spawn), so a guest never
            // produces one; the host's own `InvokerItem` path goes straight
            // through `entity::spawn_tracked`.
            K::OminousItemSpawner { pos, .. } => SpawnReq::DroppedItem {
                pos,
                stack: mc_protocol::item::ItemStack {
                    item: mc_data::item::Item::AIR,
                    count: 0,
                    patch: Default::default(),
                },
            },
        }
    }
}

/// The read-only API view (`GameHost`'s `&self` methods cannot build an
/// [`Api`] — it owns `&mut dyn HostOps`). Same field names, so the moved bodies
/// read the same.
pub struct ApiR<'a> {
    pub server: &'a dyn HostOps,
    pub shared: &'a PluginState,
    pub plugin: &'a str,
}

impl<'a> Api<'a> {
    /// The read-only view of this API pair.
    pub fn r(&self) -> ApiR<'_> {
        ApiR {
            server: self.server,
            shared: self.shared,
            plugin: self.plugin,
        }
    }
}

impl<'a> ApiR<'a> {
    /// Game-UUID → server eid (mode index fast path, then roster scan).
    fn eid(&self, uuid: Uuid) -> Option<i32> {
        super::ctx::eid_of(self.server, self.shared, uuid)
    }

    /// Resolve a player's current team name (`Entity.getTeam`).
    fn team_of(&self, p: &Player) -> Option<String> {
        self.server
            .players().scoreboard
            .team_of(&p.identity.name)
            .map(|(name, _)| name.to_string())
    }

    /// The scoreboard team `uuid` is on, with its name (`Entity.getTeam`); `None` when
    /// offline or on no team.
    pub fn player_team(&self, uuid: Uuid) -> Option<(&'a str, &'a beichen_state::scoreboard::ScoreTeam)> {
        let eid = self.eid(uuid)?;
        let p = self.server.players().players.get(&eid)?;
        self.server.players().scoreboard.team_of(&p.identity.name)
    }

    /// The online player `player` names (uuid text), read-only. `None` when offline.
    pub fn online_player(&self, player: &str) -> Option<&'a Player> {
        let eid = self.eid(super::ctx::uuid_by_any(self.server, player)?)?;
        self.server.players().players.get(&eid)
    }
}

/// Plain-string view of a `Text` (kick reasons, emptiness checks).
/// Walks `TextContent::Text` + `extra` recursively — formatting/styling
/// (colors, click events) is dropped like `Component.getString()`.
pub fn plain(t: &mc_protocol::text::Text) -> String {
    use mc_protocol::text::TextContent;
    let mut out = String::new();
    fn walk(t: &mc_protocol::text::Text, out: &mut String) {
        if let TextContent::Text(s) = &t.content {
            out.push_str(s);
        }
        for e in &t.extra {
            walk(e, out);
        }
    }
    walk(t, &mut out);
    out
}

/// `ItemStack` → `Compound` for block-entity `Items` lists
/// (`BlockEntity.saveAdditional` / `ItemStack.save` shape):
/// `{id, count, components:{...}}`. Only components with a stable
/// NBT form are emitted; patch-only wire kinds are skipped.
pub fn stack_to_nbt(stack: &mc_protocol::item::ItemStack) -> mc_nbt::Compound {
    let mut c = mc_nbt::Compound::new();
    c.insert(
        "id".to_string(),
        mc_nbt::Tag::String(stack.item.name().to_string()),
    );
    c.insert("count".to_string(), mc_nbt::Tag::Int(stack.count));
    if !stack.patch.added().is_empty() {
        let mut comps = mc_nbt::Compound::new();
        for (id, v) in stack.patch.added() {
            let Some(name) = mc_data::registry::entry_name("minecraft:data_component_type", *id)
            else {
                continue;
            };
            let name = name.strip_prefix("minecraft:").unwrap_or(name);
            if let Some(tag) = component_to_tag(name, v) {
                comps.insert(format!("minecraft:{name}"), tag);
            }
        }
        if !comps.is_empty() {
            c.insert("components".to_string(), mc_nbt::Tag::Compound(comps));
        }
    }
    c
}

/// `DataComponent` → NBT for the chest-serializable subset
/// (`custom_name`, `lore`, `enchantments`, `damage`, `profile`, `custom_data`).
fn component_to_tag(name: &str, v: &mc_protocol::item::DataComponent) -> Option<mc_nbt::Tag> {
    use mc_protocol::item::DataComponent as D;
    Some(match (name, v) {
        (_, D::Component(t)) => {
            // Component-valued components store the SNBT string form.
            mc_nbt::Tag::String(format!("{t:?}"))
        }
        (_, D::Int(i)) => mc_nbt::Tag::Int(*i),
        (_, D::Float(f)) => mc_nbt::Tag::Float(*f),
        (_, D::Bool(b)) => mc_nbt::Tag::Byte(*b as i8),
        (_, D::Identifier(id)) => mc_nbt::Tag::String(id.to_string()),
        ("profile", D::Profile(p)) => {
            // `minecraft:profile` → `{name:"<n>"}` (partial profile).
            let mut c = mc_nbt::Compound::new();
            if let mc_protocol::item::ProfileOrPartial::Partial(pp) = &p.profile {
                if let Some(n) = &pp.name {
                    c.insert("name".to_string(), mc_nbt::Tag::String(n.clone()));
                }
            }
            mc_nbt::Tag::Compound(c)
        }
        (_, D::Enchantments(list)) => {
            // Wire ids are plain `minecraft:enchantment` synced-registry
            // indices (`Enchantment.STREAM_CODEC` = `holderRegistry`).
            let mut m = mc_nbt::Compound::new();
            let reg = mc_data::synced::ALL
                .iter()
                .find(|r| r.name == "minecraft:enchantment");
            for (entry_id, lvl) in list {
                if *entry_id < 0 {
                    continue;
                }
                if let Some(n) = reg.and_then(|r| r.entries.get(*entry_id as usize)) {
                    m.insert(n.to_string(), mc_nbt::Tag::Int(*lvl));
                }
            }
            mc_nbt::Tag::Compound(m)
        }
        (_, D::Nbt(tag)) => tag.clone(),
        _ => return None,
    })
}
