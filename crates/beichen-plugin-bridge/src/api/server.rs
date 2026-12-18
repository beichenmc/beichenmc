//! `server` interface — the messaging/firework bodies moved from
//! `modes/meetups/host.rs`, plus the 0.2 server lookups and
//! `run-command-as-console` (immediate: the line runs through
//! `Server::run_command` inside the call, under its own console-capture
//! frame).

use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;
use mc_protocol::item::Slot;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use uuid::Uuid;

use beichen_plugin_types::host::{ChatScope, FireworkSpec};
use beichen_plugin_types::host::FireworkShape;

use beichen_player::entity::store::EntData;
use beichen_state::hooks::ParticleReq;

use super::super::ctx::PluginState;
use super::super::ctx::{
    ServerCtx, json_text, parse_block_state_str, stack_from_bytes, uuid_by_any,
};
use super::level_id_for;
use super::sound_event;
use super::{Api, ApiR};
use beichen_player::conn::ConnExt;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Registry names of the particles whose `ParticleData` carries a payload
/// (`ParticleOptions::decode`'s dispatch). Any other particle has none.
const PAYLOAD_PARTICLES: &[&str] = &[
    "block",
    "block_marker",
    "falling_dust",
    "dust_pillar",
    "block_crumble",
    "dust",
    "dust_color_transition",
    "entity_effect",
    "tinted_leaves",
    "flash",
    "effect",
    "instant_effect",
    "dragon_breath",
    "item",
    "sculk_charge",
    "shriek",
    "trail",
    "vibration",
    "geyser",
    "geyser_plume",
    "geyser_base",
    "geyser_poof",
];

/// `true` when a `spawn-particle*` call's position, spread and speed are all finite.
fn particle_args_finite(pos: &wt::Vec3, offset: &wt::Vec3, speed: f32) -> bool {
    [pos.x, pos.y, pos.z, offset.x, offset.y, offset.z].iter().all(|v| v.is_finite()) && speed.is_finite()
}

/// The `ParticleOptions` a guest names: the `minecraft:particle_type` registry
/// entry plus the payload its codec reads. `None` for an unknown particle, a
/// payload kind that is not that particle's codec, or a payload-carrying
/// particle this API does not model (`sculk_charge`, `trail`, `geyser`, …).
fn typed_particle(
    particle: &str,
    data: wt::ParticleData,
) -> Option<mc_protocol::metadata::ParticleOptions> {
    use mc_protocol::metadata::ParticleData as P;
    let mut stack_buf = [0u8; 96];
    let owned;
    let full: &str = if particle.contains(':') {
        particle
    } else if particle.len() <= 86 {
        stack_buf[..10].copy_from_slice(b"minecraft:");
        stack_buf[10..10 + particle.len()].copy_from_slice(particle.as_bytes());
        std::str::from_utf8(&stack_buf[..10 + particle.len()]).ok()?
    } else {
        owned = format!("minecraft:{particle}");
        &owned
    };
    let short = full.strip_prefix("minecraft:").unwrap_or(full);
    // A NaN or infinite payload float (dust scale, spell or dragon-breath power) is refused like a payload of the wrong kind.
    let payload_finite = match &data {
        wt::ParticleData::Dust((_, v))
        | wt::ParticleData::DustTransition((_, _, v))
        | wt::ParticleData::Spell((_, v))
        | wt::ParticleData::Power(v) => v.is_finite(),
        _ => true,
    };
    if !payload_finite {
        return None;
    }
    let data = match (short, data) {
        (
            "block" | "block_marker" | "falling_dust" | "dust_pillar" | "block_crumble",
            wt::ParticleData::BlockState(state),
        ) => P::BlockState(i32::from(parse_block_state_str(&state)?.0)),
        ("dust", wt::ParticleData::Dust((color, scale))) => P::Dust {
            color: color as i32,
            scale,
        },
        ("dust_color_transition", wt::ParticleData::DustTransition((from, to, scale))) => {
            P::DustTransition {
                from_color: from as i32,
                to_color: to as i32,
                scale,
            }
        }
        ("entity_effect" | "tinted_leaves" | "flash", wt::ParticleData::Color(color)) => {
            P::Color(color as i32)
        }
        ("effect" | "instant_effect", wt::ParticleData::Spell((color, power))) => P::Spell {
            color: color as i32,
            power,
        },
        ("dragon_breath", wt::ParticleData::Power(power)) => P::Power(power),
        ("item", wt::ParticleData::Item(bytes)) => {
            let stack = stack_from_bytes(&bytes)?;
            P::Item(Box::new(mc_protocol::item::ItemStackTemplate {
                item: i32::from(stack.item.0),
                count: stack.count,
                patch: stack.patch,
            }))
        }
        (_, wt::ParticleData::None) if !PAYLOAD_PARTICLES.contains(&short) => P::None,
        _ => return None,
    };
    Some(mc_protocol::metadata::ParticleOptions {
        particle_type: mc_data::registry::protocol_id("minecraft:particle_type", full)?,
        data,
    })
}

impl ApiR<'_> {
    /// `Bukkit.getMaxPlayers()`.
    pub fn max_players(&self) -> i32 {
        self.server.core().config.max_players
    }

    /// `Bukkit.getTPS()[0]`.
    pub fn tps(&self) -> f64 {
        self.server.core().stats.tps
    }
}

impl ApiR<'_> {
    // ------------------------------------------------------------ 0.2 lookups

    /// 0.2 `server.online-players` — `PlayerInfo` rows in join order (real players only;
    /// server-side virtual bots are excluded).
    pub fn player_infos(&self) -> Vec<wt::PlayerInfo> {
        let mut rows: Vec<(i32, wt::PlayerInfo)> = self
            .server
            .players().players
            .iter()
            .filter(|(_, p)| !p.is_bot)
            .map(|(eid, p)| (*eid, self.player_info_of(*eid, p)))
            .collect();
        rows.sort_by_key(|(eid, _)| *eid);
        rows.into_iter().map(|(_, i)| i).collect()
    }

    /// 0.2 `server.get-player-info` — name-or-uuid lookup.
    pub fn player_info_by_any(&self, id: &str) -> Option<wt::PlayerInfo> {
        let (eid, p) = super::super::ctx::player_by_any(self.server, id)?;
        Some(self.player_info_of(eid, p))
    }

    fn player_info_of(&self, eid: i32, p: &beichen_player::Player) -> wt::PlayerInfo {
        let mut uuid_buf = [0u8; 36];
        wt::PlayerInfo {
            uuid: p.identity.uuid.hyphenated().encode_lower(&mut uuid_buf).to_owned(),
            name: p.identity.name.clone(),
            eid,
            ping_ms: p.keepalive.latency.max(0) as u32,
            game_mode: match p.gamemode {
                1 => "creative",
                2 => "adventure",
                3 => "spectator",
                _ => "survival",
            }
            .to_string(),
            world: self.server.level(p.level).dimension_name.clone(),
            x: p.pos.x,
            y: p.pos.y,
            z: p.pos.z,
            op: p.op_level > 0,
        }
    }
}

impl Api<'_> {
    // ------------------------------------------------------------ messaging

    /// `ServerMessage.sendInfo`/`broadcast` — `system_chat` (not overlay).
    pub fn send_chat(&mut self, scope: ChatScope, message: &Text) {
        match scope {
            // Console sender (RCON / `Uuid::nil()`): no player connection to
            // send to. Java `reply(sender, …)` prints `Component.getString()`
            // to the console, so the line becomes the command's reply
            // (`on_command` returns it). Rendered like every console reply
            // (`Text::to_plain`, en_us), so translatable parts read as
            // English.
            ChatScope::Player(u) if u.is_nil() => {
                if let Some(frame) = self.shared.console_stack.last_mut() {
                    frame.push(message.to_plain());
                }
            }
            ChatScope::All => self.server.broadcast_system_chat(message.clone()),
            ChatScope::Player(u) => self.send_to(
                u,
                cbui::SystemChat::ID,
                &cbui::SystemChat {
                    content: message.clone(),
                    overlay: false,
                },
            ),
        }
    }

    /// `playSound` — registry-named sound at each target's position.
    pub fn play_sound(&mut self, scope: ChatScope, sound: &str, volume: f32, pitch: f32) {
        let (volume, pitch) = super::plugin_sound_floats(volume, pitch);
        match scope {
            ChatScope::Player(u) => {
                if let Some(eid) = self.eid(u) {
                    if let Some(p) = self.server.players().players.get(&eid) {
                        self.sound_packet_to(p, sound, volume, pitch);
                    }
                }
            }
            ChatScope::All => {
                // FT2: resolve `SoundEvent` once outside the loop and encode directly
                // via `frame_fill`/`send_frame` with zero `eids: Vec` allocation.
                let ev = sound_event(sound);
                let threshold = self.server.play_threshold();
                for p in self.server.players().players.values() {
                    let pkt = wp::Sound {
                        sound: ev.clone(),
                        source: 0,
                        x: (p.pos.x * 8.0) as i32,
                        y: (p.pos.y * 8.0) as i32,
                        z: (p.pos.z * 8.0) as i32,
                        volume,
                        pitch,
                        seed: self.server.rand_u64() as i64,
                    };
                    let frame = beichen_net::frame_fill(
                        wp::Sound::ID,
                        |b| mc_protocol::Encode::encode(&pkt, b),
                        threshold,
                    );
                    p.conn.send_frame(&frame);
                }
            }
        }
    }

    /// `world.playSound(x,y,z,…)` — one broadcast packet at the position
    /// (client attenuates; vanilla broadcasts the same way).
    pub fn play_sound_at(&mut self, pos: Vec3, sound: &str, volume: f32, pitch: f32) {
        let (volume, pitch) = super::plugin_sound_floats(volume, pitch);
        if !super::finite3(pos) {
            return;
        }
        let seed = self.server.rand_u64() as i64;
        self.broadcast(
            wp::Sound::ID,
            &wp::Sound {
                sound: sound_event(sound),
                source: 0,
                x: (pos.x * 8.0) as i32,
                y: (pos.y * 8.0) as i32,
                z: (pos.z * 8.0) as i32,
                volume,
                pitch,
                seed,
            },
        );
    }

    /// `ParticleBuilder.receivers(player).spawn()` — the `particles_to` the
    /// UHC host runs (`WalkTrailTask`): one
    /// `ClientboundLevelParticlesPacket` to the player's own connection, with
    /// no distance check. `world` must be a loaded level.
    pub fn particles_to(
        &mut self,
        player: uuid::Uuid,
        world: &str,
        pos: Vec3,
        particle: mc_protocol::metadata::ParticleOptions,
        count: i32,
        offset: Vec3,
        speed: f32,
        override_limiter: bool,
    ) {
        if level_id_for(self.server, world).is_none() {
            return;
        }
        let Some(eid) = self.eid(player) else { return };
        self.server.send_particles(ParticleReq::OptionsTo {
            viewer: eid,
            particle,
            pos,
            count,
            offset,
            speed,
            force: override_limiter,
        });
    }

    /// `World.playSound(location, …)` — `ServerLevel.playSound` →
    /// `PlayerList.broadcast`: one packet to each player in `world` within the
    /// sound's range of `pos` (`SoundEvent.getRange`). An unloaded world
    /// reaches nobody, as in vanilla.
    pub fn play_sound_in(&mut self, world: &str, source: i32, pos: Vec3, sound: &str, volume: f32, pitch: f32) {
        let (volume, pitch) = super::plugin_sound_floats(volume, pitch);
        if !super::finite3(pos) {
            return;
        }
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        let range = if volume > 1.0 {
            16.0 * f64::from(volume)
        } else {
            16.0
        };
        let packet = wp::Sound {
            sound: sound_event(sound),
            source,
            x: (pos.x * 8.0) as i32,
            y: (pos.y * 8.0) as i32,
            z: (pos.z * 8.0) as i32,
            volume,
            pitch,
            seed: self.server.rand_u64() as i64,
        };
        // FT2: encode and frame the broadcast sound packet at most once across all in-range viewers.
        let threshold = self.server.play_threshold();
        let range_sq = range * range;
        let mut shared_frame: Option<bytes::Bytes> = None;
        for p in self.server.players().players.values() {
            let (dx, dy, dz) = (p.pos.x - pos.x, p.pos.y - pos.y, p.pos.z - pos.z);
            if p.level == level && dx * dx + dy * dy + dz * dz < range_sq {
                let frame = shared_frame.get_or_insert_with(|| {
                    beichen_net::frame_fill(
                        wp::Sound::ID,
                        |b| mc_protocol::Encode::encode(&packet, b),
                        threshold,
                    )
                });
                p.conn.send_frame(frame);
            }
        }
    }

    /// `Fireworks.STREAM_CODEC` and `FireworkExplosion.STREAM_CODEC`
    /// (`FireworkExplosion`):
    /// the rocket stack carries the real client-side burst, not an NBT patch.
    pub fn spawn_firework(&mut self, world: &str, pos: Vec3, spec: FireworkSpec) {
        let Some(level) = level_id_for(self.server, world) else {
            return;
        };
        let Some(item) = mc_data::item::Item::from_name("minecraft:firework_rocket") else {
            return;
        };
        let fw = mc_protocol::item::Fireworks {
            flight_duration: i32::from(spec.flight_duration),
            explosions: vec![mc_protocol::item::FireworkExplosion {
                shape: spec.shape as i32,
                colors: spec.colors,
                fade_colors: spec.fade_colors,
                has_trail: spec.trail,
                has_twinkle: spec.flicker,
            }],
        };
        let mut stack = ItemStack {
            item,
            count: 1,
            patch: Default::default(),
        };
        stack
            .patch
            .set(mc_data::components::FIREWORKS, mc_protocol::item::DataComponent::Fireworks(fw));
        // The guest supplies Entity.position() (feet), not the store centre.
        let half_y = mc_physics::Kinematics::default_half_extents("minecraft:firework_rocket").y;
        let eid = self.server.spawn_entity(
            level,
            EntData::Firework {
                life: 0,
                // The tick increments `life` before testing `life > lifetime`
                // (`FireworkRocketEntity`).
                lifetime: i32::from(spec.lifetime_ticks.saturating_sub(1)),
                owner: None,
                attached: None,
                stack: stack.clone(),
                shot_at_angle: false,
            },
            Vec3::new(pos.x, pos.y + half_y, pos.z),
            Vec3::new(0.0, 0.6, 0.0),
            0.0,
            0.0,
            None,
        );
        // `FireworkRocketEntity.DATA_ID_FIREWORK_ITEM`(8) = the rocket stack
        // (drives the client-side burst visuals).
        if let Some(e) = self.server.entity_of_mut(eid) {
            e.push_meta(EntityDataItem::new(
                8,
                EntityDataValue::ItemStack(Slot(Some(stack))),
            ));
        }
    }

    /// `server.run-command-as-console` — immediate effect: the line runs
    /// now, at op level 4, under its own console-capture frame (the nested
    /// command's output follows its own dispatch rules and is never folded
    /// into an outer capture).
    pub fn run_command_as_console(&mut self, command: &str) {
        // A guest's `format!("… {tail}")` with an empty tail leaves a trailing space: the plugin surface
        // trims it so the deployed command strings keep working. The vanilla entry points (chat packet,
        // RCON, console, command blocks, signs) stay strict (`Commands.getParseException`).
        let command = command.trim_end();
        self.shared.console_stack.push(Vec::new());
        let _out = self.server.run_command_as(None, "CONSOLE", command, 4);
        self.shared.console_stack.pop();
    }

    /// The `chat` guest's team prefix (`server.set-chat-team-prefix`): the `@` route the
    /// UHC guest's `faq_global_chat` reads. `None` while that plugin is off.
    pub fn chat_team_prefix(&self) -> Option<String> {
        self.server.players().chat_team_prefix.clone()
    }

    /// AutoTeamChat's `/chat team` membership, mirrored from the `chat` guest
    /// (`player.set-chat-team-channel`). `mode_impl.rs:3778` asks for it alongside "the
    /// sender is on a scoreboard team", which keeps its own meaning guest-side. False for
    /// an unknown player.
    pub fn chat_auto_team_chat(&self, player: uuid::Uuid) -> bool {
        self.server.players().team_chat.contains(&player)
    }

    /// `server.set-chat-team-prefix`: the `chat` guest publishes its `@` prefix (`None` = off).
    pub fn set_chat_team_prefix(&mut self, prefix: Option<String>) {
        self.server.players_mut().chat_team_prefix = prefix;
    }
}

/// `player-id` → `ChatScope` (the console case maps to `Uuid::nil()`).
fn wit_chat_scope(server: &dyn beichen_state::hooks::HostOps, target: &wt::ChatTarget) -> Option<ChatScope> {
    match target {
        wt::ChatTarget::All => Some(ChatScope::All),
        wt::ChatTarget::Console => Some(ChatScope::Player(Uuid::nil())),
        wt::ChatTarget::Player(id) => uuid_by_any(server, id).map(ChatScope::Player),
    }
}

impl wit::server::Host for ServerCtx {
    fn send_chat(&mut self, target: wt::ChatTarget, message: wt::Text) -> R<()> {
        let mut api = self.api()?;
        let Some(scope) = wit_chat_scope(api.server, &target) else {
            return Ok(());
        };
        let text = json_text(&message);
        api.send_chat(scope, &text);
        Ok(())
    }

    fn play_sound(
        &mut self,
        target: wt::ChatTarget,
        sound: String,
        volume: f32,
        pitch: f32,
    ) -> R<()> {
        let mut api = self.api()?;
        let Some(scope) = wit_chat_scope(api.server, &target) else {
            return Ok(());
        };
        api.play_sound(scope, &sound, volume, pitch);
        Ok(())
    }

    fn play_sound_at(&mut self, pos: wt::Vec3, sound: String, volume: f32, pitch: f32) -> R<()> {
        let mut api = self.api()?;
        api.play_sound_at(Vec3::new(pos.x, pos.y, pos.z), &sound, volume, pitch);
        Ok(())
    }

    fn play_sound_in(
        &mut self,
        world: wt::WorldId,
        sound: String,
        pos: wt::Vec3,
        volume: f32,
        pitch: f32,
    ) -> R<()> {
        let mut api = self.api()?;
        // `SoundSource.MASTER`: the uncategorized call keeps the master mixer.
        api.play_sound_in(&world, 0, Vec3::new(pos.x, pos.y, pos.z), &sound, volume, pitch);
        Ok(())
    }

    /// `World.playSound(location, sound, SoundCategory, …)`: `play-sound-in` under the mixer
    /// category the caller names (`SoundSource` declaration order is the wire ordinal).
    fn play_sound_in_categorized(
        &mut self,
        world: wt::WorldId,
        sound: String,
        category: wt::SoundSource,
        pos: wt::Vec3,
        volume: f32,
        pitch: f32,
    ) -> R<()> {
        let source = match category {
            wt::SoundSource::Master => 0,
            wt::SoundSource::Music => 1,
            wt::SoundSource::Records => 2,
            wt::SoundSource::Weather => 3,
            wt::SoundSource::Blocks => 4,
            wt::SoundSource::Hostile => 5,
            wt::SoundSource::Neutral => 6,
            wt::SoundSource::Players => 7,
            wt::SoundSource::Ambient => 8,
            wt::SoundSource::Voice => 9,
            wt::SoundSource::Ui => 10,
        };
        let mut api = self.api()?;
        api.play_sound_in(&world, source, Vec3::new(pos.x, pos.y, pos.z), &sound, volume, pitch);
        Ok(())
    }

    /// `ServerLevel.sendParticles` — the same loop `/particle` runs
    /// (32-block recipient radius, 512 when `overrideLimiter`), one
    /// encode shared by every viewer.
    fn spawn_particle(
        &mut self,
        world: wt::WorldId,
        pos: wt::Vec3,
        particle: String,
        count: i32,
        offset: wt::Vec3,
        speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        // A non-finite position, spread or speed goes into the particle packet and the client's particle engine; like an
        // unknown id it is a guest bug, so nothing is sent (`/particle` cannot produce one: its arguments reject them).
        if !particle_args_finite(&pos, &offset, speed) {
            return Ok(());
        }
        let api = self.api()?;
        let level = api
            .r()
            .server
            .level_by_dimension(&world)
            .unwrap_or(beichen_state::level::LevelId::OVERWORLD);
        api.r().server.send_particles(ParticleReq::At {
            level,
            pos: Vec3::new(pos.x, pos.y, pos.z),
            particle: &particle,
            count,
            offset: Vec3::new(offset.x, offset.y, offset.z),
            speed,
            force: override_limiter,
            viewer: None,
        });
        Ok(())
    }

    /// `ParticleBuilder.receivers(player).spawn()` — `spawn-particle` for one
    /// player's connection only. An unknown particle id is a guest bug and
    /// sends nothing, as in `spawn_particle`.
    fn spawn_particle_to(
        &mut self,
        player: wt::PlayerId,
        world: wt::WorldId,
        pos: wt::Vec3,
        particle: String,
        count: i32,
        offset: wt::Vec3,
        speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        if !particle_args_finite(&pos, &offset, speed) {
            return Ok(());
        }
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(());
        };
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let Some(eid) = api.eid(uuid) else {
            return Ok(());
        };
        api.server.send_particles(ParticleReq::At {
            level,
            pos: Vec3::new(pos.x, pos.y, pos.z),
            particle: &particle,
            count,
            offset: Vec3::new(offset.x, offset.y, offset.z),
            speed,
            force: override_limiter,
            viewer: Some(eid),
        });
        Ok(())
    }

    /// `spawn-particle` with a typed payload: the same burst as `spawn_particle`
    /// (`ServerLevel.sendParticles`), refused without a send when the particle
    /// or its payload does not parse.
    fn spawn_particle_typed(
        &mut self,
        world: wt::WorldId,
        pos: wt::Vec3,
        particle: String,
        data: wt::ParticleData,
        count: i32,
        offset: wt::Vec3,
        speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        if !particle_args_finite(&pos, &offset, speed) {
            return Ok(());
        }
        let Some(parsed) = typed_particle(&particle, data) else {
            return Ok(());
        };
        let api = self.api()?;
        let level = api
            .r()
            .server
            .level_by_dimension(&world)
            .unwrap_or(beichen_state::level::LevelId::OVERWORLD);
        api.r().server.send_particles(ParticleReq::AtOptions {
            level,
            pos: Vec3::new(pos.x, pos.y, pos.z),
            particle: parsed,
            count,
            offset: Vec3::new(offset.x, offset.y, offset.z),
            speed,
            force: override_limiter,
            viewer: None,
        });
        Ok(())
    }

    /// `spawn-particle-typed` for one player's connection (`particles_to`).
    fn spawn_particle_typed_to(
        &mut self,
        player: wt::PlayerId,
        world: wt::WorldId,
        pos: wt::Vec3,
        particle: String,
        data: wt::ParticleData,
        count: i32,
        offset: wt::Vec3,
        speed: f32,
        override_limiter: bool,
    ) -> R<()> {
        if !particle_args_finite(&pos, &offset, speed) {
            return Ok(());
        }
        let Some(parsed) = typed_particle(&particle, data) else {
            return Ok(());
        };
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.particles_to(
            uuid,
            &world,
            Vec3::new(pos.x, pos.y, pos.z),
            parsed,
            count,
            Vec3::new(offset.x, offset.y, offset.z),
            speed,
            override_limiter,
        );
        Ok(())
    }

    /// `ParticleBuilder.receivers(distance).spawn()`: `spawn-particle` with the recipient radius
    /// named (`send_particles_within`). An unknown particle is refused, as in `spawn_particle`.
    fn spawn_particle_radius(
        &mut self,
        world: wt::WorldId,
        pos: wt::Vec3,
        particle: String,
        count: i32,
        offset: wt::Vec3,
        speed: f32,
        override_limiter: bool,
        radius: f64,
    ) -> R<()> {
        if !particle_args_finite(&pos, &offset, speed) || !radius.is_finite() {
            return Ok(());
        }
        let api = self.api()?;
        let level = api
            .r()
            .server
            .level_by_dimension(&world)
            .unwrap_or(beichen_state::level::LevelId::OVERWORLD);
        api.r().server.send_particles(ParticleReq::Within {
            level,
            pos: Vec3::new(pos.x, pos.y, pos.z),
            particle: &particle,
            count,
            offset: Vec3::new(offset.x, offset.y, offset.z),
            speed,
            force: override_limiter,
            radius,
        });
        Ok(())
    }

    fn spawn_firework(&mut self, world: wt::WorldId, pos: wt::Vec3, spec: wt::FireworkSpec) -> R<()> {
        let mut api = self.api()?;
        api.spawn_firework(
            &world,
            Vec3::new(pos.x, pos.y, pos.z),
            FireworkSpec {
                shape: match spec.shape {
                    wt::FireworkShape::SmallBall => FireworkShape::SmallBall,
                    wt::FireworkShape::LargeBall => FireworkShape::LargeBall,
                    wt::FireworkShape::Star => FireworkShape::Star,
                    wt::FireworkShape::Creeper => FireworkShape::Creeper,
                    wt::FireworkShape::Burst => FireworkShape::Burst,
                },
                colors: spec.colors,
                fade_colors: spec.fade_colors,
                trail: spec.trail,
                flicker: spec.flicker,
                flight_duration: spec.flight_duration,
                lifetime_ticks: spec.lifetime_ticks,
            },
        );
        Ok(())
    }

    fn get_max_players(&mut self) -> R<i32> {
        let _pc = beichen_plugin_host::stats::clock();
        let out = {
            let api = self.api()?;
            api.r().max_players()
        };
        beichen_plugin_host::stats::import(&self.plugin, "max_players", _pc);
        Ok(out)
    }

    fn tps(&mut self) -> R<f64> {
        let _pc = beichen_plugin_host::stats::clock();
        let out = {
            let api = self.api()?;
            api.r().tps()
        };
        beichen_plugin_host::stats::import(&self.plugin, "tps", _pc);
        Ok(out)
    }

    fn online_players(&mut self) -> R<Vec<wt::PlayerInfo>> {
        let api = self.api()?;
        Ok(api.r().player_infos())
    }

    fn get_player_info(&mut self, player: String) -> R<Option<wt::PlayerInfo>> {
        let api = self.api()?;
        Ok(api.r().player_info_by_any(&player))
    }

    fn offline_uuid(&mut self, name: String) -> R<String> {
        Ok(beichen_net::offline_uuid(&name).to_string())
    }

    fn set_permission_cache(&mut self, player: wt::PlayerId, node: String, value: bool) -> R<()> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player).or_else(|| uuid::Uuid::parse_str(&player).ok()) else {
            return Ok(());
        };
        let previous = api.shared.perm_cache.write().expect("permission cache")
            .entry(uuid).or_default().insert(node, value);
        api.shared
            .perm_cache_nonempty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if previous != Some(value) && let Some(&eid) = api.server.players().player_uuid_index.get(&uuid) {
            api.server.send_permission_level(eid);
        }
        Ok(())
    }

    /// `server.run-command-as-console` — gated by the manifest's
    /// `[server] allow-console-commands` capability (S15): without it the
    /// call is a one-shot WARN and a no-op — an unscoped op-4 line is not
    /// a default a guest should get.
    fn run_command_as_console(&mut self, command: String) -> R<()> {
        if !self.state.console_commands {
            if !self.state.console_warned {
                self.state.console_warned = true;
                tracing::warn!(
                    "[{}] run-command-as-console refused — not granted by the \
                     manifest ([server] allow-console-commands = true)",
                    self.plugin
                );
            }
            return Ok(());
        }
        let mut api = self.api()?;
        api.run_command_as_console(&command);
        Ok(())
    }

    /// `[chat]`'s team prefix (R83) — none while the plugin is disabled.
    fn chat_team_prefix(&mut self) -> R<Option<String>> {
        let api = self.api()?;
        Ok(api.chat_team_prefix())
    }
    /// The `chat` guest publishes its team prefix (`none` while its `enabled` is off).
    fn set_chat_team_prefix(&mut self, prefix: Option<String>) -> R<()> {
        let mut api = self.api()?;
        api.set_chat_team_prefix(prefix);
        Ok(())
    }

    /// AutoTeamChat's `/chat team` membership (R83).
    fn chat_auto_team_chat(&mut self, player: wt::PlayerId) -> R<bool> {
        let api = self.api()?;
        Ok(uuid_by_any(api.server, &player).is_some_and(|u| api.chat_auto_team_chat(u)))
    }
    /// `server.env-var` — the manifest's `[env] allow` gates the read; an
    /// unlisted name is `None` plus one WARN per plugin and name.
    /// State-only, so it also runs outside a `Server` call window.
    fn env_var(&mut self, name: String) -> R<Option<String>> {
        Ok(self.state.env_var(&self.plugin, &name))
    }
}

impl PluginState {
    /// `server.env-var` — `std::env::var` for the names the plugin's
    /// manifest lists under `[env] allow`; any other name is `None` and
    /// warns once per plugin and name (`env_warned` dedups).
    pub fn env_var(&mut self, plugin: &str, name: &str) -> Option<String> {
        if self.env_allow.iter().any(|n| n == name) {
            return std::env::var(name).ok();
        }
        if self.env_warned.insert(name.to_string()) {
            tracing::warn!(
                "[{plugin}] env-var {name:?} refused — not in the manifest's [env] allow list"
            );
        }
        None
    }
}

#[cfg(test)]
mod particle_float_tests {
    use super::{particle_args_finite, typed_particle, wt};

    /// R6-48: a NaN or infinite payload float is refused like a payload of the wrong kind; finite ones still parse.
    #[test]
    fn typed_particle_refuses_non_finite_payload_floats() {
        assert!(typed_particle("dust", wt::ParticleData::Dust((0x00ff_0000, 1.0))).is_some(), "control: a finite dust");
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(typed_particle("dust", wt::ParticleData::Dust((0x00ff_0000, bad))).is_none(), "dust {bad}");
            assert!(
                typed_particle("dust_color_transition", wt::ParticleData::DustTransition((1, 2, bad))).is_none(),
                "transition {bad}"
            );
            assert!(typed_particle("effect", wt::ParticleData::Spell((1, bad))).is_none(), "spell {bad}");
            assert!(typed_particle("dragon_breath", wt::ParticleData::Power(bad)).is_none(), "power {bad}");
        }
    }

    #[test]
    fn particle_call_arguments_must_be_finite() {
        let v = |x, y, z| wt::Vec3 { x, y, z };
        assert!(particle_args_finite(&v(0.0, 64.0, 0.0), &v(0.1, 0.1, 0.1), 0.5));
        assert!(!particle_args_finite(&v(f64::NAN, 64.0, 0.0), &v(0.0, 0.0, 0.0), 0.0));
        assert!(!particle_args_finite(&v(0.0, 64.0, 0.0), &v(0.0, f64::INFINITY, 0.0), 0.0));
        assert!(!particle_args_finite(&v(0.0, 64.0, 0.0), &v(0.0, 0.0, 0.0), f32::NAN));
    }
}
