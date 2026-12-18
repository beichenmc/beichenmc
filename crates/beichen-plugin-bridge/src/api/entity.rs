//! `entity` interface — `GameHost` spawn/sweep methods moved from
//! `modes/meetups/host.rs`, plus the 0.2 `/summon`-shaped spawn and the
//! mount/dismount/pose carry-overs (immediate effect — the entity store is
//! written in the call).

use std::collections::HashSet;

use beichen_state::hooks::HostOps;

use mc_data::math::Vec3;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use beichen_plugin_types::host::BoundingBox;

use beichen_player::entity::store::EntData;
use beichen_state::hooks::PassengerOp;

use super::super::ctx::{
    ServerCtx, json_text, pose_id, stack_from_bytes, stack_to_bytes, uuid_by_any,
};
use super::Api;
use super::SpawnReq;
use super::level_id_for;

use beichen_player::entity::living::MobVariant;
use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use mc_protocol::item::{DataComponentExactPredicate, ItemCost};
use mc_protocol::{Decode, Encode};
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl Api<'_> {
    /// Scenario world mutations (`ArenaPreparer`/`armageddon`/`aerobombs` …),
    /// in the overworld. A mob naming another world is refused here: only the
    /// `spawn-in`/`spawn-tracked` path ([`Self::spawn_at`]) picks the level.
    pub fn spawn(&mut self, kind: SpawnReq) {
        if let SpawnReq::Mob {
            world: Some(world), ..
        } = &kind
        {
            if world.as_str() != "world" {
                self.log(&format!(
                    "mob spawn in world {world} unimplemented for the meetups mode"
                ));
                return;
            }
        }
        self.spawn_at(beichen_state::level::LevelId::OVERWORLD, kind);
    }

    /// [`Self::spawn`] into `level` — the shared path of `spawn-in` and
    /// `spawn-tracked`. The `Mob` arm places at `level` and ignores the
    /// variant's own `world` field.
    pub fn spawn_at(&mut self, level: beichen_state::level::LevelId, kind: SpawnReq) -> SpawnOutcome {
        match kind {
            SpawnReq::TntMinecart { pos } => {
                let eid = self.server.spawn_entity(
                    level,
                    EntData::MinecartTnt {
                        // `MinecartTNT` is an `AbstractMinecart`: the plugin spawn
                        // carries the shared cart state (`MinecartTNT`).
                        cart: Box::new(beichen_player::entity::vehicle::MinecartData::tnt()),
                        fuse: 80,
                        owner: None,
                    },
                    pos,
                    Vec3::default(),
                    0.0,
                    0.0,
                    None,
                );
                SpawnOutcome::entity(Some(eid))
            }
            // Billboard `TextDisplay` hologram: Java clients use `NoopRenderer` for
            // `AreaEffectCloud` (hiding nametags completely), whereas `TextDisplay`
            // with `billboard = Center (3)` renders the floating text directly and
            // projects cleanly across Java, Via, and Bedrock clients. Also persist
            // `custom_name` / `custom_name_visible` for late trackers and callers
            // that inspect or update the hologram via `set_custom_name*`.
            SpawnReq::Hologram { pos, name } => {
                let eid = self.spawn_text_display(level, pos, name.clone(), 0, 3);
                if let Some(e) = self.server.entity_of_mut(eid) {
                    e.custom_name = Some(Box::new(name.clone()));
                    e.custom_name_visible = true;
                    e.push_meta(EntityDataItem::new(
                        2,
                        EntityDataValue::OptionalComponent(Some(Box::new(name))),
                    ));
                    e.push_meta(EntityDataItem::new(3, EntityDataValue::Boolean(true)));
                }
                SpawnOutcome::entity(Some(eid))
            }
            SpawnReq::SplashPotion { pos, potion } => {
                // The thrown stack carries `potion_contents` —
                // `splash_potion_hit` reads the effect set off it.
                let mut patch = mc_protocol::item::DataComponentPatch::default();
                let pname = if potion.contains(':') {
                    potion
                } else {
                    format!("minecraft:{potion}")
                };
                if let Some(id) = mc_data::registry::protocol_id("minecraft:potion", &pname) {
                    // Plain entry id (`Potion.STREAM_CODEC` = holderRegistry).
                    patch.set(mc_data::components::POTION_CONTENTS,
                        mc_protocol::item::DataComponent::PotionContents(
                            mc_protocol::item::PotionContents {
                                potion: Some(id),
                                custom_color: None,
                                custom_effects: Vec::new(),
                                custom_name: None,
                            },
                        ),
                    );
                }
                let eid = self.server.spawn_entity(
                    level,
                    EntData::Throwable {
                        kind: beichen_player::entity::store::ThrowableKind::ThrownPotion,
                        owner: None,
                        life: 0,
                        stack: mc_protocol::item::ItemStack {
                            item: mc_data::item::Item::from_name("minecraft:splash_potion")
                                .unwrap_or(mc_data::item::Item::AIR),
                            count: 1,
                            patch,
                        },
                        accel: 0.0,
                    },
                    pos,
                    Vec3::new(0.0, -0.3, 0.0),
                    0.0,
                    90.0,
                    None,
                );
                SpawnOutcome::entity(Some(eid))
            }
            SpawnReq::FallingBlock {
                pos,
                block,
                cancel_drop,
            } => {
                let Some(state) =
                    mc_data::block::Block::from_name(&block).map(|b| b.default_state())
                else {
                    self.log(&format!("spawn falling_block: unknown block {block}"));
                    return SpawnOutcome::none();
                };
                let eid = self.server.spawn_entity(
                    level,
                    EntData::FallingBlock {
                        state: state.0,
                        fall_damage_per_dist: 0.0,
                        max_damage: 0,
                        drop_item: false,
                        hurt_entities: false,
                        cancel_drop,
                        fall_distance: 0.0,
                        owner: None,
                    },
                    pos,
                    Vec3::default(),
                    0.0,
                    0.0,
                    None,
                );
                SpawnOutcome::entity(Some(eid))
            }
            SpawnReq::Projectile {
                kind,
                pos,
                velocity,
            } => {
                let data = match kind.as_str() {
                    "arrow" => Some(EntData::Arrow {
                        base_damage: 2.0,
                        crit: false,
                        pickup: 0,
                        life: 0,
                        in_ground: false,
                        in_ground_time: 0,
                        in_block_state: None,
                        pierce: 0,
                        owner: None,
                        spectral: false,
                        potion: None,
                        potion_scale: 1.0,
                        fired_from_weapon: None,
                        pierced_killed: Vec::new(),
                        pickup_item: None,
                    }),
                    "snowball" => Some(EntData::Throwable {
                        kind: beichen_player::entity::store::ThrowableKind::Snowball,
                        owner: None,
                        life: 0,
                        stack: mc_protocol::item::ItemStack {
                            item: mc_data::item::Item::from_name("minecraft:snowball")
                                .unwrap_or(mc_data::item::Item::AIR),
                            count: 1,
                            patch: Default::default(),
                        },
                        accel: 0.0,
                    }),
                    "egg" => Some(EntData::Throwable {
                        kind: beichen_player::entity::store::ThrowableKind::Egg,
                        owner: None,
                        life: 0,
                        stack: mc_protocol::item::ItemStack {
                            item: mc_data::item::Item::from_name("minecraft:egg")
                                .unwrap_or(mc_data::item::Item::AIR),
                            count: 1,
                            patch: Default::default(),
                        },
                        accel: 0.0,
                    }),
                    "ender_pearl" => Some(EntData::Throwable {
                        kind: beichen_player::entity::store::ThrowableKind::EnderPearl,
                        owner: None,
                        life: 0,
                        stack: mc_protocol::item::ItemStack {
                            item: mc_data::item::Item::from_name("minecraft:ender_pearl")
                                .unwrap_or(mc_data::item::Item::AIR),
                            count: 1,
                            patch: Default::default(),
                        },
                        accel: 0.0,
                    }),
                    "fireball" | "large_fireball" => Some(EntData::LargeFireball {
                        owner: None,
                        explosion_power: 2,
                        biden_blast: None,
                    }),
                    "wind_charge" => Some(EntData::Throwable {
                        kind: beichen_player::entity::store::ThrowableKind::WindCharge,
                        owner: None,
                        life: 0,
                        stack: mc_protocol::item::ItemStack {
                            item: mc_data::item::Item::from_name("minecraft:wind_charge")
                                .unwrap_or(mc_data::item::Item::AIR),
                            count: 1,
                            patch: Default::default(),
                        },
                        accel: 0.0,
                    }),
                    _ => None,
                };
                match data {
                    Some(d) => {
                        let eid = self.server.spawn_entity(
                            level,
                            d,
                            pos,
                            velocity,
                            0.0,
                            0.0,
                            None,
                        );
                        SpawnOutcome::entity(Some(eid))
                    }
                    None => {
                        self.log(&format!("spawn projectile '{kind}' unimplemented"));
                        SpawnOutcome::none()
                    }
                }
            }
            SpawnReq::Explosion {
                pos,
                power,
                set_fire,
                break_blocks,
            } => {
                // A plugin power is untrusted: NaN or infinity has no radius (every ray runs to the height limit), and
                // a NaN centre would floor to block (0, 0, 0). Both refuse the call; a finite power is capped.
                let Some(power) = plugin_explosion_power(power).filter(|_| super::finite3(pos)) else {
                    return SpawnOutcome::none();
                };
                if set_fire {
                    self.log("spawn explosion set_fire=true unsupported (no fire spread)");
                }
                let interaction = if break_blocks {
                    mc_rules::explosion::BlockInteraction::Destroy
                } else {
                    mc_rules::explosion::BlockInteraction::Keep
                };
                self.server.explode_at(
                    level,
                    pos,
                    power,
                    "minecraft:explosion",
                    interaction,
                );
                // An explosion leaves no entity behind, but it does spawn.
                SpawnOutcome {
                    spawned: true,
                    eid: None,
                }
            }
            // Bukkit's `World.dropItem` (`CraftWorld.dropItem`, Paper): a bare `ItemEntity` at the location with
            // `pickupDelay = 10`. Guests that want `dropItemNaturally` add its ±0.25 scatter themselves.
            SpawnReq::DroppedItem { pos, stack } => {
                SpawnOutcome::entity(self.server.spawn_item_ctor(level, pos, 10, stack))
            }
            // `place structure` needs a jigsaw engine the server lacks —
            // log loud rather than silently skip.
            SpawnReq::Structure { id, pos } => {
                self.log(&format!(
                    "spawn structure {id} at {pos:?}: structure placement unsupported"
                ));
                SpawnOutcome::none()
            }
            // `world.spawn(location, <mob>)` — plugin-driven mob spawns
            // (`summon_mob` semantics, `finalizeSpawn` included), placed in
            // the level the caller picked. A plugin's own spawn is
            // `SpawnReason.CUSTOM` (`CraftRegionAccessor`), the
            // reason the UHC lobby's spawn veto exempts.
            SpawnReq::Mob { name, pos, .. } => {
                SpawnOutcome::entity(self.server.summon_mob_with_reason(
                    level,
                    &name,
                    pos,
                    "custom",
                ))
            }
            SpawnReq::XpOrb { pos, xp } => {
                // `spawn_experience_orb` returns -1 when there is nothing to
                // award (xp <= 0); otherwise the eid of the last orb.
                let eid = self.server.spawn_experience_orb(level, pos, xp);
                SpawnOutcome::entity((xp > 0).then_some(eid))
            }
        }
    }

    /// `finishRound` dropped-item sweep — remove `minecraft:item` entities
    /// inside the region (uses spatial grid index for bounded regions).
    pub fn clear_dropped_items(&mut self, region: BoundingBox) -> usize {
        let gone: Vec<i32> = {
            let entities = &mut self.server.overworld_mut().entities;
            if spatial_region_small(&region) {
                let aabb = mc_data::math::Aabb::new(
                    region.min.x,
                    region.min.y,
                    region.min.z,
                    region.max.x,
                    region.max.y,
                    region.max.z,
                );
                let mut candidates = Vec::new();
                entities.nearby_item_eids(aabb, &mut candidates);
                candidates.retain(|&eid| {
                    entities
                        .get(eid)
                        .is_some_and(|e| !e.removed && inside(&region, e.pos))
                });
                candidates
            } else {
                entities
                    .iter()
                    .filter(|e| {
                        !e.removed
                            && matches!(e.data, EntData::Item { .. })
                            && inside(&region, e.pos)
                    })
                    .map(|e| e.eid)
                    .collect()
            }
        };
        let count = gone.len();
        for eid in gone {
            self.server.mark_entity_removed(
                eid,
                beichen_player::entity::store::RemovalCause::Plugin,
            );
        }
        count
    }

    /// `armageddon` cap check — live players OUTSIDE the region (trait doc).
    pub fn count_entities(&mut self, _kind: &str, region: BoundingBox) -> usize {
        self.server
            .players().players
            .values()
            .filter(|p| {
                !p.dead
                    && (p.pos.x < region.min.x
                        || p.pos.x > region.max.x
                        || p.pos.y < region.min.y
                        || p.pos.y > region.max.y
                        || p.pos.z < region.min.z
                        || p.pos.z > region.max.z)
            })
            .count()
    }

    /// `Block.breakNaturally()` with the drops returned (`entity.break-block-naturally`,
    /// R62): the block at `pos` is destroyed with no experience, and its loot, rolled with
    /// `tool`, comes back instead of spawning, so the caller can run its drop event over
    /// it. `None` for an unknown world, an air block, or a block that cannot be destroyed
    /// (the block stays as it was then). Mirrors the retired compiled adapter's `break_block_naturally`.
    pub fn break_natural_drops(
        &mut self,
        world: &str,
        pos: mc_data::math::BlockPos,
        tool: Option<&mc_protocol::item::ItemStack>,
    ) -> Option<Vec<mc_protocol::item::ItemStack>> {
        let level = super::level_id_for(self.server, world)?;
        self.server.break_block_collect_drops(level, pos, tool)
    }

    /// `MobHatManager.equip` for the player with this uuid (R63): see [`spawn_mob_hat_on`].
    /// `None` for an unknown player or a spawn the host refuses.
    pub fn spawn_mob_hat(
        &mut self,
        player: uuid::Uuid,
        kind: &str,
        scale: f64,
        ageable: bool,
    ) -> Option<i32> {
        let player_eid = self.eid(player)?;
        spawn_mob_hat_on(self.server, player_eid, kind, scale, ageable)
    }

    /// `world.spawn(pos, TextDisplay.class)` with the `/summon text_display` defaults
    /// (line width 200, background `0x40000000`, full opacity) and the caller's text,
    /// style flags and billboard (R64). Mirrors the retired compiled adapter's `spawn_text_display`.
    pub fn spawn_text_display(
        &mut self,
        level: beichen_state::level::LevelId,
        pos: Vec3,
        text: mc_protocol::text::Text,
        style_flags: i8,
        billboard: u8,
    ) -> i32 {
        use beichen_player::entity::store::DisplayKind;
        let data = EntData::Display {
            kind: Box::new(DisplayKind::Text {
                text: Some(text),
                line_width: 200,
                background: 0x4000_0000,
                text_opacity: -1,
                style_flags,
            }),
            translation: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            right_rotation: [0.0, 0.0, 0.0, 1.0],
            left_rotation: [0.0, 0.0, 0.0, 1.0],
            billboard,
            brightness: -1,
            view_range: 1.0,
            shadow_radius: 0.0,
            shadow_strength: 1.0,
            width: 0.0,
            height: 0.0,
            glow_color: -1,
            pos_rot_interpolation_duration: 0,
            interpolation_start: 0,
            interpolation_duration: 0,
        };
        self.server.spawn_entity(
            level,
            data,
            pos,
            Vec3::default(),
            0.0,
            0.0,
            None,
        )
    }

    /// `BidenBlastScen`'s soul fireball (R65): see [`spawn_fireball_on`].
    pub fn spawn_fireball(
        &mut self,
        shooter: i32,
        pos: Vec3,
        dir: Vec3,
        speed: f64,
        yield_power: f32,
        charged: bool,
    ) -> Option<i32> {
        spawn_fireball_on(self.server, shooter, pos, dir, speed, yield_power, charged)
    }

    /// The generic entity `set-velocity`: a player target takes the player path ([`Self::set_velocity`]); any other
    /// entity sets its `vel`.
    pub fn set_entity_velocity(&mut self, id: i32, velocity: Vec3) -> bool {
        // `Entity.setDeltaMovement(Vec3)` ignores a non-finite vector (`Entity`); Paper's
        // `Vector.checkFinite` throws. Either way a NaN velocity never reaches `vel` (it would become the position).
        if !super::finite3(velocity) {
            return false;
        }
        if let Some(uuid) = self.server.players().players.get(&id).map(|p| p.identity.uuid) {
            // `CraftPlayer.setVelocity` (`CraftPlayer`): the same delta, hurt flag and `velocity_sync` the
            // player API sets, so the tracker's velocity tail sends the motion to the player and its viewers.
            self.set_velocity(uuid, velocity);
            return true;
        }
        let Some(e) = self.server.entity_of_mut(id) else {
            return false;
        };
        e.vel = velocity;
        true
    }

    /// `BidenBlastScen`'s deflection (R65): see [`redirect_fireball_on`].
    pub fn redirect_fireball(&mut self, fireball: i32, owner: i32, dir: Vec3, speed: f64) -> bool {
        redirect_fireball_on(self.server, fireball, owner, dir, speed)
    }

    /// Paper `Entity#teleport(Location)` for a non-player (the body of the WIT `entity.teleport`): a same-level
    /// `move_entity_across`. A player, an unknown id, or a `world` that is not the entity's own is refused, and so is a
    /// non-finite position or angle (Paper `CraftEntity.teleport` → `Location.checkFinite`); a finite one is bounded like
    /// every teleport (`Entity.setXRot` clamps the pitch, `ServerGamePacketListenerImpl.clampHorizontal` the position).
    pub fn teleport_entity(&mut self, id: i32, world: &str, pos: Vec3, yaw: f32, pitch: f32) -> bool {
        let server = &mut *self.server;
        if server.players().players.contains_key(&id) {
            return false;
        }
        let Some(level) = super::level_id_for(server, world) else {
            return false;
        };
        let Some(e) = server.entity_of(id) else {
            return false;
        };
        if e.level != level {
            return false;
        }
        let vel = e.vel;
        let Some((pos, yaw, pitch)) = super::plugin_location(pos, yaw, pitch) else {
            return false;
        };
        let moved = server.move_entity_across(
            id,
            level,
            level,
            pos,
            vel,
            Some((yaw, pitch)),
            false,
            None,
            false,
        );
        server.players_mut().tracker.mark_dirty(id);
        moved
    }
}

/// The launch velocity of a Biden fireball (`BidenBlastScen`, `LargeFireball`): `dir`
/// normalised (a length under `1.0E-4` gives the zero vector), times `speed * 0.1`, the
/// acceleration power of `AbstractHurtingProjectile`. Mirrors the retired compiled adapter.
fn fireball_velocity(dir: Vec3, speed: f64) -> Vec3 {
    let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
    let n = if len < 1.0e-4 {
        Vec3::default()
    } else {
        Vec3::new(dir.x / len, dir.y / len, dir.z / len)
    };
    Vec3::new(n.x * speed * 0.1, n.y * speed * 0.1, n.z * speed * 0.1)
}

/// `MobHatManager.equip` (`MobHatManager`, R63) for the donor `player_eid`:
/// `world.spawn(player.getLocation(), kind)` with the hat configuration baked in at spawn
/// (silent, invulnerable, weightless, AI-less, never removed when far away, `SCALE`, a baby
/// when `ageable` and the type ages), then `player.addPassenger(mob)`. `None` for a spawn the
/// host refuses: the peaceful and `CreatureSpawnEvent` gates inside `summon_mob` are the Java
/// `null` / `!isValid()` rejection (`MobHatManager`). A spawn that is not a mob is
/// removed again. Shared by the wasm API and the retired compiled adapter.
pub fn spawn_mob_hat_on(
    server: &mut dyn HostOps,
    player_eid: i32,
    kind: &str,
    scale: f64,
    ageable: bool,
) -> Option<i32> {
    use beichen_player::entity::living::MobVariant;
    let (level, pos) = server.players().players.get(&player_eid).map(|p| (p.level, p.pos))?;
    // A hat is a plugin's own deliberate spawn: the Bukkit `SpawnReason.CUSTOM`
    // `World.spawn(Location, Class)` uses (`CraftRegionAccessor`), which
    // the UHC lobby's spawn veto exempts (`LobbyWorldService`).
    let eid = server.summon_mob_with_reason(
        level,
        kind,
        pos,
        "custom",
    )?;
    let configured = match server.entity_of_mut(eid) {
        Some(e) => {
            e.silent = true;
            e.no_gravity = true;
            e.collidable = false;
            e.permanently_invulnerable = true;
            // `setCustomNameVisible(false)` and no name.
            e.custom_name = None;
            e.custom_name_visible = false;
            match &mut e.data {
                EntData::Mob(mob) => {
                    mob.no_ai = true;
                    // `setRemoveWhenFarAway(false)`: `Mob.checkDespawn` skips it.
                    mob.persistence_required = true;
                    mob.living
                        .attributes
                        .ensure(&mc_rules::attributes::SCALE)
                        .set_base_value(scale);
                    if ageable {
                        match &mut mob.variant {
                            MobVariant::Zombie { baby, .. }
                            | MobVariant::Husk { baby }
                            | MobVariant::Drowned { baby }
                            | MobVariant::Frostbite { baby }
                            | MobVariant::ZombifiedPiglin { baby, .. }
                            | MobVariant::Piglin { baby, .. } => *baby = true,
                            _ => {}
                        }
                        // `AgeableMob.setBaby`: the negative age every ageable reads.
                        mob.age = -24000;
                    }
                    true
                }
                _ => false,
            }
        }
        None => false,
    };
    if !configured {
        server.remove_entity(eid);
        return None;
    }
    // `player.addPassenger(mob)`: the link on both ends, then the `SetPassengers`
    // broadcast that seats it for the owner too.
    if let Some(e) = server.entity_of_mut(eid) {
        e.vehicle = Some(player_eid);
    }
    if let Some(p) = server.players_mut().players.get_mut(&player_eid) {
        if !p.passengers.contains(&eid) {
            p.passengers.push(eid);
        }
    }
    server.players_mut().tracker.mark_riders_dirty(player_eid);
    server.passenger_op(PassengerOp::BroadcastSetPassengers {
        vehicle: player_eid,
        extra_viewer: Some(player_eid),
    });
    server.sync_mob_attributes(eid);
    Some(eid)
}

/// `BidenBlastScen`'s soul fireball (`BidenBlastScen.launchBlast`, `LargeFireball`, R65):
/// a `LargeFireball` owned by `shooter`, launched along `dir` at `speed * 0.1`, with the
/// explosion `yield_power` and the Biden blast marker `(charged, speed)`. It spawns in the
/// shooter's level. `None`, with nothing spawned, for a shooter that is neither a player nor a
/// tracked entity: an owner that does not exist would leave the fireball with no shooter.
/// Shared by the wasm API and the retired compiled UHC adapter.
pub fn spawn_fireball_on(
    server: &mut dyn HostOps,
    shooter: i32,
    pos: Vec3,
    dir: Vec3,
    speed: f64,
    yield_power: f32,
    charged: bool,
) -> Option<i32> {
    // `dir` and `speed` build the launch velocity, `yield_power` the explosion radius: a non-finite value of either would
    // become the fireball's velocity (so its position) or an unbounded blast.
    if !super::finite3(pos) || !super::finite3(dir) || !speed.is_finite() {
        return None;
    }
    let yield_power = plugin_explosion_power(yield_power)?;
    if !server.players().players.contains_key(&shooter) && server.entity_of(shooter).is_none() {
        return None;
    }
    let level = server.entity_level(shooter);
    let half = mc_physics::Kinematics::default_half_extents("minecraft:fireball");
    Some(server.spawn_entity(
        level,
        EntData::LargeFireball {
            owner: Some(shooter),
            explosion_power: yield_power as i32,
            biden_blast: Some((charged, speed)),
        },
        Vec3::new(pos.x, pos.y + half.y, pos.z),
        fireball_velocity(dir, speed),
        0.0,
        0.0,
        Some(shooter),
    ))
}

/// `BidenBlastScen`'s deflection (`BidenBlastScen.onDeflect`, R65): re-owns the fireball to
/// `owner`, aims it along `dir` at `speed * 0.1` and updates the marker's speed. `false`, with
/// nothing changed, for an entity that is not a fireball: Java returns at its
/// `victim instanceof Fireball` guard before any write. Shared by the wasm API and the
/// retired compiled adapter.
pub fn redirect_fireball_on(
    server: &mut dyn HostOps,
    fireball: i32,
    owner: i32,
    dir: Vec3,
    speed: f64,
) -> bool {
    if !super::finite3(dir) || !speed.is_finite() {
        return false;
    }
    if !matches!(
        server.entity_of(fireball).map(|e| &e.data),
        Some(EntData::LargeFireball { .. })
    ) {
        return false;
    }
    let Some(e) = server.entity_of_mut(fireball) else {
        return false;
    };
    e.vel = fireball_velocity(dir, speed);
    e.owner = Some(owner);
    if let EntData::LargeFireball {
        owner: data_owner,
        biden_blast,
        ..
    } = &mut e.data
    {
        *data_owner = Some(owner);
        if let Some((charged, _)) = biden_blast {
            *biden_blast = Some((*charged, speed));
        }
    }
    true
}

/// What one [`Api::spawn_at`] call placed.
pub struct SpawnOutcome {
    /// Something spawned: an entity, or an explosion (which leaves none).
    pub spawned: bool,
    /// Network eid of the entity made, when the variant makes one.
    pub eid: Option<i32>,
}

impl SpawnOutcome {
    /// Outcome of a variant that made `eid`; `None` means nothing spawned.
    fn entity(eid: Option<i32>) -> Self {
        Self {
            spawned: eid.is_some(),
            eid,
        }
    }

    /// Outcome of a variant that is unimplemented or was refused.
    fn none() -> Self {
        Self {
            spawned: false,
            eid: None,
        }
    }
}

/// `true` when `entity.summon` may materialize `type_name`: the type must be
/// `status = "ported"` in `coverage/entities.toml` (embedded at build time —
/// the allowlist is a compile-time policy) *and* have a constructible
/// non-mob model.
pub fn plugin_spawnable(type_name: &str) -> bool {
    spawn_data_for(type_name).is_some()
}

/// `EntData` for a plugin-spawnable non-mob type — `None` for anything the
/// host handles via mob summoning or has no model for.
pub fn spawn_data_for(type_name: &str) -> Option<EntData> {
    if !coverage_ported_entities().contains(type_name) {
        return None;
    }
    let throwable = |kind, item_name| {
        EntData::Throwable {
            kind,
            owner: None,
            life: 0,
            stack: mc_protocol::item::ItemStack {
                item: mc_data::item::Item::from_name(item_name)
                    .unwrap_or(mc_data::item::Item::AIR),
                count: 1,
                patch: Default::default(),
            },
            accel: 0.0,
        }
    };
    match type_name {
        "minecraft:armor_stand" => Some(EntData::ArmorStand {
            invisible: true,
            marker: true,
            no_gravity: true,
            small: false,
            show_arms: false,
            no_base_plate: false,
            disabled_slots: 0,
            health: beichen_player::entity::store::ARMOR_STAND_MAX_HEALTH,
            last_hit: 0,
            equipment: Box::new(std::array::from_fn(|_| beichen_world::items_nbt::empty_stack())),
            pose: beichen_player::entity::store::ARMOR_STAND_DEFAULT_POSE,
            saved_extras: None,
        }),
        "minecraft:snowball" => Some(throwable(
            beichen_player::entity::store::ThrowableKind::Snowball,
            "minecraft:snowball",
        )),
        "minecraft:egg" => Some(throwable(
            beichen_player::entity::store::ThrowableKind::Egg,
            "minecraft:egg",
        )),
        "minecraft:ender_pearl" => Some(throwable(
            beichen_player::entity::store::ThrowableKind::EnderPearl,
            "minecraft:ender_pearl",
        )),
        "minecraft:wind_charge" => Some(throwable(
            beichen_player::entity::store::ThrowableKind::WindCharge,
            "minecraft:wind_charge",
        )),
        "minecraft:tnt" => Some(EntData::Tnt {
            fuse: 80,
            owner: None,
        }),
        _ => None,
    }
}

/// Entity names `coverage/entities.toml` marks `ported` — parsed once from
/// the build-time-embedded coverage file. Parse failure fails closed (no
/// plugin spawns).
fn coverage_ported_entities() -> &'static HashSet<String> {
    static PORTED: std::sync::LazyLock<HashSet<String>> = std::sync::LazyLock::new(|| {
        const COVERAGE: &str = include_str!("../../../../coverage/entities.toml");
        let mut out = HashSet::new();
        let doc: toml::Table = match COVERAGE.parse() {
            Ok(doc) => doc,
            Err(e) => {
                tracing::error!("plugin api: coverage/entities.toml unreadable: {e}");
                return out;
            }
        };
        let Some(entities) = doc.get("entity").and_then(|v| v.as_table()) else {
            return out;
        };
        for (name, entry) in entities {
            if entry.get("status").and_then(|s| s.as_str()) == Some("ported") {
                out.insert(name.clone());
            }
        }
        out
    });
    &PORTED
}

// ---------------------------------------------------------------------------
// WIT `entity` interface
// ---------------------------------------------------------------------------

fn wit_bbox(b: wt::BoundingBox) -> BoundingBox {
    BoundingBox {
        min: Vec3::new(b.min.x, b.min.y, b.min.z),
        max: Vec3::new(b.max.x, b.max.y, b.max.z),
    }
}

/// `Entity.setCustomName(name)` on a non-player (`Entity`): the record and synched
/// slot 2. `None` clears the name. When the target is a `TextDisplay` (including
/// `SpawnReq::Hologram` countdown/status labels), also updates `DisplayKind::Text.text`
/// and pushes `DATA_TEXT_ID` (slot 23) so live viewers and late trackers see the new text.
pub fn write_custom_name(
    e: &mut beichen_player::entity::store::NonPlayerEntity,
    name: Option<mc_protocol::text::Text>,
) {
    e.custom_name = name.clone().map(Box::new);
    e.push_meta(EntityDataItem::new(
        2,
        EntityDataValue::OptionalComponent(name.clone().map(Box::new)),
    ));
    if let EntData::Display { kind, .. } = &mut e.data
        && let DisplayKind::Text { text, .. } = &mut **kind
    {
        let wire = name.clone().unwrap_or_default();
        *text = name;
        e.push_meta(EntityDataItem::new(
            23,
            EntityDataValue::Component(Box::new(wire)),
        ));
    }
}

/// `Entity.setCustomNameVisible(visible)` on a non-player (`Entity`): synched slot 3.
/// Shared with the retired compiled UHC adapter.
pub fn write_custom_name_visible(e: &mut beichen_player::entity::store::NonPlayerEntity, visible: bool) {
    e.custom_name_visible = visible;
    e.push_meta(EntityDataItem::new(3, EntityDataValue::Boolean(visible)));
}

/// `LootTable.populateLoot` with a killer context, as `UhcCommand.runTestLoot`
/// builds it (`UhcCommand`): one roll of the full `table` key
/// with `origin` as `ORIGIN`, luck 0, and the `subject` player as
/// `THIS_ENTITY`, `ATTACKING_ENTITY` and `LAST_DAMAGE_PLAYER`
/// (`.killer(target).lootedEntity(target)` — a killer-gated predicate sees the
/// same player a real kill would). `None` when the table does not exist
/// (`Bukkit.getLootTable(key) == null`).
///
/// One helper for the two callers: the `entity.roll-loot-table-for` WIT arm
/// (R97) and `/uhc testloot` through the guest host.
pub fn roll_loot_table_for(
    server: &mut dyn beichen_state::hooks::HostOps,
    table: &str,
    origin: [f64; 3],
    subject: uuid::Uuid,
) -> Option<Vec<mc_protocol::item::ItemStack>> {
    server.roll_loot_table_for(table, origin, subject)
}

fn wit_spawn_kind(kind: wt::SpawnKind) -> SpawnReq {
    match kind {
        wt::SpawnKind::TntMinecart(pos) => SpawnReq::TntMinecart {
            pos: Vec3::new(pos.x, pos.y, pos.z),
        },
        wt::SpawnKind::Hologram((pos, name)) => SpawnReq::Hologram {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            name: super::super::ctx::json_text(&name),
        },
        wt::SpawnKind::SplashPotion((pos, potion)) => SpawnReq::SplashPotion {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            potion,
        },
        wt::SpawnKind::FallingBlock((pos, block)) => SpawnReq::FallingBlock {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            block,
            cancel_drop: false,
        },
        wt::SpawnKind::FallingBlockNoDrop((pos, block)) => SpawnReq::FallingBlock {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            block,
            cancel_drop: true,
        },
        wt::SpawnKind::Projectile((kind, pos, velocity)) => SpawnReq::Projectile {
            kind,
            pos: Vec3::new(pos.x, pos.y, pos.z),
            velocity: Vec3::new(velocity.x, velocity.y, velocity.z),
        },
        wt::SpawnKind::Explosion((pos, power, set_fire, break_blocks)) => SpawnReq::Explosion {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            power,
            set_fire,
            break_blocks,
        },
        wt::SpawnKind::DroppedItem((pos, stack)) => SpawnReq::DroppedItem {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            stack: stack_from_bytes(&stack).unwrap_or(mc_protocol::item::ItemStack {
                item: mc_data::item::Item::AIR,
                count: 0,
                patch: Default::default(),
            }),
        },
        wt::SpawnKind::Structure((id, pos)) => SpawnReq::Structure {
            id,
            pos: mc_data::math::BlockPos::new(pos.x, pos.y, pos.z),
        },
        wt::SpawnKind::Mob((name, pos, world)) => SpawnReq::Mob {
            name,
            pos: Vec3::new(pos.x, pos.y, pos.z),
            world,
        },
        wt::SpawnKind::XpOrb((pos, xp)) => SpawnReq::XpOrb {
            pos: Vec3::new(pos.x, pos.y, pos.z),
            xp,
        },
    }
}

impl wit::entity::Host for ServerCtx {
    fn spawn(&mut self, kind: wt::SpawnKind) -> R<()> {
        let mut api = self.api()?;
        api.spawn(wit_spawn_kind(kind));
        Ok(())
    }

    fn summon(
        &mut self,
        world: wt::WorldId,
        kind: String,
        pos: wt::Vec3,
    ) -> R<Option<wt::EntityId>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let feet = Vec3::new(pos.x, pos.y, pos.z);
        let canonical = if kind.contains(':') {
            kind.clone()
        } else {
            format!("minecraft:{kind}")
        };
        if let Some(data) = spawn_data_for(&canonical) {
            let eid = api.server.alloc_eid();
            let half_y = mc_physics::Kinematics::default_half_extents(&canonical).y;
            api.server.spawn_entity_reserved(
                level,
                eid,
                data,
                Vec3::new(pos.x, pos.y + half_y, pos.z),
                Vec3::default(),
                0.0,
                0.0,
                None,
            );
            return Ok(Some(eid));
        }
        if canonical == "minecraft:ender_dragon" {
            return Ok(api.server.spawn_dragon_at(level, feet, false, 0.0));
        }
        if let Some(eid) = api.server.summon_mob_with_reason(
            level,
            &canonical,
            feet,
            "scripted",
        ) {
            return Ok(Some(eid));
        }
        Ok(None)
    }

    fn remove(&mut self, id: wt::EntityId) -> R<()> {
        let api = self.api()?;
        if !api.server.players().players.contains_key(&id) {
            api.server.remove_entity_with_cause(
                id,
                beichen_player::entity::store::RemovalCause::Plugin,
            );
        }
        Ok(())
    }

    fn mount(&mut self, passenger: wt::EntityId, vehicle: wt::EntityId) -> R<bool> {
        let api = self.api()?;
        if api.server.players().players.contains_key(&vehicle) {
            return Ok(api.server.passenger_op(PassengerOp::MountOnPlayer { passenger, vehicle }));
        }
        if passenger == vehicle
            || api.server.entity_of(vehicle).is_none()
            || (!api.server.players().players.contains_key(&passenger)
                && api.server.entity_of(passenger).is_none())
            || api.server.vehicle_of(passenger).is_some()
            || !api.server.passenger_op(PassengerOp::CanAddPassenger { vehicle, passenger })
        {
            return Ok(false);
        }
        Ok(api.server.passenger_op(PassengerOp::Mount { passenger, vehicle }))
    }

    fn dismount(&mut self, id: wt::EntityId) -> R<()> {
        let api = self.api()?;
        api.server.passenger_op(PassengerOp::Dismount { entity: id });
        Ok(())
    }

    fn set_pose(&mut self, id: wt::EntityId, pose: String) -> R<()> {
        let Some(pose) = pose_id(&pose) else {
            return Ok(());
        };
        let api = self.api()?;
        if let Some(p) = api.server.players_mut().players.get_mut(&id) {
            // `Entity.setPose` on a player — the metadata flush in
            // `player_tick` sends POSE (index 6).
            p.pose = pose;
            p.meta_dirty = true;
        } else if let Some(e) = api.server.entity_of_mut(id) {
            e.push_meta(EntityDataItem::new(6, EntityDataValue::Pose(pose)));
        }
        Ok(())
    }

    fn clear_dropped_items(&mut self, region: wt::BoundingBox) -> R<u32> {
        let mut api = self.api()?;
        Ok(api.clear_dropped_items(wit_bbox(region)) as u32)
    }

    // --- mob attributes and equipment ------------------------------------

    fn get_attribute(&mut self, id: wt::EntityId, attribute: String) -> R<Option<f64>> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of(id) else {
            return Ok(None);
        };
        let EntData::Mob(mob) = &e.data else {
            return Ok(None);
        };
        Ok(attribute_instance(mob, &attribute).map(|v| v))
    }

    fn set_attribute(&mut self, id: wt::EntityId, attribute: String, value: f64) -> R<bool> {
        let api = self.api()?;
        let Some(def) = attribute_def(&attribute) else {
            return Ok(false);
        };
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        // The health write and the meta push both need the entity, so the
        // mob borrow is scoped to the attribute work and the health value is
        // carried out.
        let health_after = {
            let EntData::Mob(mob) = &mut e.data else {
                return Ok(false);
            };
            mob.living.attributes.ensure(def).set_base_value(value);
            if attribute.ends_with("max_health") {
                let max = mob.living.attributes.value("max_health") as f32;
                if mob.living.health > max {
                    mob.living.health = max;
                }
                Some(mob.living.health)
            } else {
                None
            }
        };
        if let Some(h) = health_after {
            e.push_meta(EntityDataItem::new(9, EntityDataValue::Float(h)));
        }
        Ok(true)
    }

    fn get_equipment(&mut self, id: wt::EntityId, slot: String) -> R<Option<wt::ItemStack>> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of(id) else {
            return Ok(None);
        };
        let EntData::Mob(mob) = &e.data else {
            return Ok(None);
        };
        let Some(slot) = equip_slot(&slot) else {
            return Ok(None);
        };
        let stack = &mob.living.equipment[slot];
        if stack.is_empty() {
            return Ok(None);
        }
        Ok(Some(super::super::ctx::stack_to_bytes(stack)))
    }

    fn set_equipment(
        &mut self,
        id: wt::EntityId,
        slot: String,
        stack: wt::ItemStack,
        drop_chance: f32,
    ) -> R<bool> {
        let api = self.api()?;
        let Some(slot) = equip_slot(&slot) else {
            return Ok(false);
        };
        // Decode before borrowing the entity mutably.
        let decoded = super::super::ctx::stack_from_bytes(&stack);
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        let level = e.level;
        let EntData::Mob(mob) = &mut e.data else {
            return Ok(false);
        };
        mob.living.equipment[slot] = decoded.unwrap_or_else(beichen_player::entity::living::empty_stack);
        // `drop_chance` is saved (`drop_chances`): NaN would never drop and survive a restart; it reads as 0 and an
        // infinity as the largest finite chance (`mth::clamp_finite`).
        mob.living.drop_chances[slot] = mc_rules::mth::clamp_finite(drop_chance, 0.0, f32::MAX);
        // Equipment is synced metadata (`DATA_SHARED_FLAGS_ID` +
        // `setItemSlot`'s equipment packet) — mark the tracker dirty so the
        // change reaches viewers.
        api.server.players_mut().tracker.mark_dirty(id);
        let _ = level;
        Ok(true)
    }

    fn set_health(&mut self, id: wt::EntityId, health: f32) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        let EntData::Mob(mob) = &mut e.data else {
            return Ok(false);
        };
        let max = mob.living.attributes.value("max_health") as f32;
        let Some(health) = plugin_mob_health(health, max) else {
            return Ok(false);
        };
        mob.living.health = health;
        let now = mob.living.health;
        e.push_meta(EntityDataItem::new(9, EntityDataValue::Float(now)));
        Ok(true)
    }

    fn get_health(&mut self, id: wt::EntityId) -> R<Option<f32>> {
        let api = self.api()?;
        if let Some(player) = api.server.players().players.get(&id) {
            return Ok(Some(player.health));
        }
        let Some(e) = api.server.entity_of(id) else {
            return Ok(None);
        };
        let EntData::Mob(mob) = &e.data else {
            return Ok(None);
        };
        Ok(Some(mob.living.health))
    }

    fn count_entities(&mut self, kind: String, region: wt::BoundingBox) -> R<u32> {
        let mut api = self.api()?;
        Ok(api.count_entities(&kind, wit_bbox(region)) as u32)
    }

    /// Paper `Entity#teleport(Location)` for a non-player: the same-level move that
    /// `move_entity_across` runs for a same-dimension teleport (`Entity.teleportSameDimension`).
    /// It sets position and rotation and forces a position sync; the tracker then re-pairs the
    /// viewers in the new chunks. A player, an unknown id, or a `to` in another world is refused.
    fn teleport(&mut self, id: wt::EntityId, to: wt::Location) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.teleport_entity(id, &to.world, Vec3::new(to.pos.x, to.pos.y, to.pos.z), to.yaw, to.pitch))
    }

    /// `world.spawn(pos, <Display>.class)` with every property from `spec` (`disp_apply`).
    fn spawn_display(
        &mut self,
        world: wt::WorldId,
        pos: wt::Vec3,
        spec: wit::entity::DisplaySpec,
    ) -> R<Option<wt::EntityId>> {
        let text_parsed = match spec.content.as_ref() {
            Some(wit::entity::DisplayContent::Text(t)) => Some(self.json_text_memo(&t.text)),
            _ => None,
        };
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let Some(content) = spec.content.as_ref() else {
            return Ok(None);
        };
        let mut data = disp_defaults(content);
        if !disp_apply(&mut data, &spec, text_parsed) {
            return Ok(None);
        }
        let eid = api.server.spawn_entity(
            level,
            data,
            Vec3::new(pos.x, pos.y, pos.z),
            Vec3::default(),
            0.0,
            0.0,
            None,
        );
        Ok(Some(eid))
    }

    /// `Display` setters: the properties `spec` names change, and only their metadata entries
    /// are queued (`SynchedEntityData` sends the items whose value changed).
    fn set_display(&mut self, id: wt::EntityId, spec: wit::entity::DisplaySpec) -> R<bool> {
        let text_parsed = match spec.content.as_ref() {
            Some(wit::entity::DisplayContent::Text(t)) => Some(self.json_text_memo(&t.text)),
            _ => None,
        };
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        let before = e.full_meta();
        if !disp_apply(&mut e.data, &spec, text_parsed) {
            return Ok(false);
        }
        let after = e.full_meta();
        if before.len() == after.len()
            && before
                .iter()
                .zip(after.iter())
                .all(|(b, a)| b.index == a.index)
        {
            for (b, a) in before.into_iter().zip(after) {
                if b.value != a.value {
                    e.push_meta(a);
                }
            }
        } else {
            let mut by_idx: [Option<EntityDataValue>; 32] = std::array::from_fn(|_| None);
            for b in before {
                if (b.index as usize) < by_idx.len() {
                    by_idx[b.index as usize] = Some(b.value);
                }
            }
            for item in after {
                let unchanged = by_idx
                    .get(item.index as usize)
                    .and_then(|v| v.as_ref())
                    .is_some_and(|v| v == &item.value);
                if !unchanged {
                    e.push_meta(item);
                }
            }
        }
        Ok(true)
    }

    /// Every `Display` property of `id` (`disp_spec_of`); None for a non-display.
    fn get_display(&mut self, id: wt::EntityId) -> R<Option<wit::entity::DisplaySpec>> {
        let api = self.api()?;
        Ok(api.server.entity_of(id).and_then(|e| disp_spec_of(&e.data)))
    }

    /// `spawn` into the named world (R2): the same vanilla path, in that level.
    fn spawn_in(&mut self, world: wt::WorldId, kind: wt::SpawnKind) -> R<bool> {
        let mut api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            api.log(&format!("spawn-in: unknown world {world}"));
            return Ok(false);
        };
        Ok(api.spawn_at(level, wit_spawn_kind(kind)).spawned)
    }

    /// `spawn-in` that also returns the eid of the entity it made.
    fn spawn_tracked(
        &mut self,
        world: wt::WorldId,
        kind: wt::SpawnKind,
    ) -> R<Option<wt::EntityId>> {
        let mut api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            api.log(&format!("spawn-tracked: unknown world {world}"));
            return Ok(None);
        };
        Ok(api.spawn_at(level, wit_spawn_kind(kind)).eid)
    }

    fn entities_of_kind(&mut self, world: wt::WorldId, kind: String) -> R<Vec<wt::EntityId>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(Vec::new());
        };
        Ok(api
            .server
            .level(level)
            .entities
            .iter()
            .filter(|e| !e.removed && kind_matches(e.kind.type_name(), &kind))
            .map(|e| e.eid)
            .collect())
    }

    fn get_entity_info(&mut self, id: wt::EntityId) -> R<Option<wit::entity::EntityInfo>> {
        let api = self.api()?;
        let server: &dyn beichen_state::hooks::HostOps = api.server;
        if let Some(p) = server.players().players.get(&id) {
            let Some(world) = world_id_of(server, p.level) else {
                return Ok(None);
            };
            return Ok(Some(wit::entity::EntityInfo {
                kind: "minecraft:player".to_string(),
                uuid: p.identity.uuid.to_string(),
                world,
                pos: wt_vec(p.pos),
                velocity: wt_vec(p.delta),
                vehicle: p.vehicle,
                passengers: p.passengers.clone(),
            }));
        }
        let Some(e) = server.entity_of(id) else {
            return Ok(None);
        };
        let Some(world) = world_id_of(server, e.level) else {
            return Ok(None);
        };
        Ok(Some(wit::entity::EntityInfo {
            kind: e.kind.type_name().to_string(),
            uuid: e.uuid.to_string(),
            world,
            pos: wt_vec(e.pos),
            velocity: wt_vec(e.vel),
            vehicle: e.vehicle,
            passengers: e.passengers.clone(),
        }))
    }

    fn set_entity_velocity(&mut self, id: wt::EntityId, velocity: wt::Vec3) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.set_entity_velocity(id, Vec3::new(velocity.x, velocity.y, velocity.z)))
    }

    fn set_custom_name(
        &mut self,
        id: wt::EntityId,
        name: Option<wt::Text>,
        visible: bool,
    ) -> R<bool> {
        let name = name.as_deref().map(|s| self.json_text_memo(s));
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        write_custom_name(e, name);
        write_custom_name_visible(e, visible);
        Ok(true)
    }

    fn set_mob_target(&mut self, mob: wt::EntityId, target: Option<wt::EntityId>) -> R<bool> {
        let api = self.api()?;
        Ok(api.server.set_mob_target_player(mob, target))
    }

    fn tame(&mut self, mob: wt::EntityId, owner: wt::PlayerId) -> R<bool> {
        let api = self.api()?;
        let Ok(owner) = uuid::Uuid::parse_str(&owner) else {
            return Ok(false);
        };
        let Some(e) = api.server.entity_of_mut(mob) else {
            return Ok(false);
        };
        let EntData::Mob(m) = &mut e.data else {
            return Ok(false);
        };
        match &mut m.variant {
            MobVariant::Wolf {
                tame, owner: slot, ..
            }
            | MobVariant::Cat {
                tame, owner: slot, ..
            } => {
                *tame = true;
                *slot = Some(owner);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn add_mob_effect(&mut self, mob: wt::EntityId, effect: wt::EffectSpec) -> R<bool> {
        let api = self.api()?;
        let name = effect
            .effect
            .strip_prefix("minecraft:")
            .unwrap_or(&effect.effect);
        let Some(def) = mc_rules::effects::MobEffect::from_name(name) else {
            return Ok(false);
        };
        let mut inst = mc_rules::effects::MobEffectInstance::new(def, effect.duration_ticks);
        inst.amplifier = effect.amplifier;
        inst.ambient = effect.ambient;
        inst.visible = effect.show_particles;
        inst.show_icon = effect.show_icon;
        let Some(e) = api.server.entity_of_mut(mob) else {
            return Ok(false);
        };
        let EntData::Mob(m) = &mut e.data else {
            return Ok(false);
        };
        let Some(entity_type) = mc_data::entity::EntityType::from_name(m.type_name()) else {
            return Ok(false);
        };
        let can_be_affected = mc_rules::effects::can_be_affected(entity_type, &inst);
        Ok(mc_rules::effects::add_effect(
            &mut m.living.effects,
            inst,
            can_be_affected,
        ))
    }

    fn set_invulnerable(&mut self, id: wt::EntityId, invulnerable: bool) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        e.permanently_invulnerable = invulnerable;
        Ok(true)
    }

    fn item_entities(
        &mut self,
        world: wt::WorldId,
        region: wt::BoundingBox,
    ) -> R<Vec<wit::entity::ItemEntityInfo>> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(Vec::new());
        };
        let region = wit_bbox(region);
        let entities = &mut api.server.level_mut(level).entities;
        if spatial_region_small(&region) {
            let aabb = mc_data::math::Aabb::new(
                region.min.x,
                region.min.y,
                region.min.z,
                region.max.x,
                region.max.y,
                region.max.z,
            );
            let mut eids = Vec::new();
            entities.nearby_item_eids(aabb, &mut eids);
            let mut out = Vec::with_capacity(eids.len());
            for eid in eids {
                if let Some(e) = entities.get(eid)
                    && !e.removed
                    && inside(&region, e.pos)
                    && let EntData::Item { stack, .. } = &e.data
                {
                    out.push(wit::entity::ItemEntityInfo {
                        id: e.eid,
                        pos: wt_vec(e.pos),
                        stack: stack_to_bytes(stack),
                    });
                }
            }
            return Ok(out);
        }
        Ok(entities
            .iter()
            .filter(|e| !e.removed && inside(&region, e.pos))
            .filter_map(|e| match &e.data {
                EntData::Item { stack, .. } => Some(wit::entity::ItemEntityInfo {
                    id: e.eid,
                    pos: wt_vec(e.pos),
                    stack: stack_to_bytes(stack),
                }),
                _ => None,
            })
            .collect())
    }

    fn set_item_entity_stack(&mut self, id: wt::EntityId, stack: wt::ItemStack) -> R<bool> {
        let api = self.api()?;
        let decoded = stack_from_bytes(&stack);
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        let EntData::Item { stack: slot, .. } = &mut e.data else {
            return Ok(false);
        };
        *slot = decoded
            .clone()
            .unwrap_or_else(beichen_player::entity::living::empty_stack);
        // `ItemEntity.setItem` re-sends the item slot (synched index 8).
        e.push_meta(EntityDataItem::new(
            8,
            EntityDataValue::ItemStack(mc_protocol::item::Slot(decoded)),
        ));
        Ok(true)
    }

    fn remove_entities_of_kind(
        &mut self,
        world: wt::WorldId,
        kind: String,
        region: wt::BoundingBox,
    ) -> R<u32> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0);
        };
        let region = wit_bbox(region);
        let gone: Vec<i32> = {
            let entities = &mut api.server.level_mut(level).entities;
            if spatial_region_small(&region) {
                let aabb = mc_data::math::Aabb::new(
                    region.min.x,
                    region.min.y,
                    region.min.z,
                    region.max.x,
                    region.max.y,
                    region.max.z,
                );
                let mut eids = Vec::new();
                entities.nearby_entity_eids(aabb, &mut eids);
                eids.retain(|&eid| {
                    entities.get(eid).is_some_and(|e| {
                        !e.removed
                            && kind_matches(e.kind.type_name(), &kind)
                            && inside(&region, e.pos)
                    })
                });
                eids
            } else {
                entities
                    .iter()
                    .filter(|e| {
                        !e.removed
                            && kind_matches(e.kind.type_name(), &kind)
                            && inside(&region, e.pos)
                    })
                    .map(|e| e.eid)
                    .collect()
            }
        };
        for &eid in &gone {
            api.server.mark_entity_removed(
                eid,
                beichen_player::entity::store::RemovalCause::Plugin,
            );
        }
        Ok(gone.len() as u32)
    }

    fn break_block_naturally(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        tool: Option<wt::ItemStack>,
    ) -> R<bool> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let tool = tool.as_deref().and_then(stack_from_bytes);
        Ok(api.server.break_block_naturally(
            level,
            mc_data::math::BlockPos::new(pos.x, pos.y, pos.z),
            tool.as_ref(),
        ))
    }

    fn set_sign_text(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        lines: Vec<wt::Text>,
        front: bool,
    ) -> R<bool> {
        let parsed_lines: Vec<mc_protocol::text::Text> = lines
            .iter()
            .map(|line| self.json_text_memo(line))
            .collect();
        let mut api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(false);
        };
        let pos = mc_data::math::BlockPos::new(pos.x, pos.y, pos.z);
        let Some(mut tag) = api.server.level(level).world.block_entity(pos).cloned() else {
            return Ok(false);
        };
        let id = tag
            .get("id")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string();
        if id != "minecraft:sign" && id != "minecraft:hanging_sign" {
            return Ok(false);
        }
        // `SignBlockEntity` keeps each side as a compound of four `messages`.
        let side_key = if front { "front_text" } else { "back_text" };
        let mut side = match tag.get(side_key) {
            Some(mc_nbt::Tag::Compound(c)) => c.clone(),
            _ => mc_nbt::Compound::new(),
        };
        let mut messages = match side.get("messages") {
            Some(mc_nbt::Tag::List(list)) => list.0.clone(),
            _ => Vec::new(),
        };
        messages.resize(4, mc_nbt::Tag::String(String::new()));
        for (slot, parsed) in messages.iter_mut().zip(&parsed_lines) {
            *slot = mc_protocol::text::Text::to_nbt(parsed);
        }
        side.insert(
            "messages".to_string(),
            mc_nbt::Tag::List(mc_nbt::List(messages)),
        );
        tag.insert(side_key.to_string(), mc_nbt::Tag::Compound(side));
        api.server
            .level_mut(level)
            .world
            .set_block_entity(pos, tag.clone());
        if let Some((entity_type, tag)) = api.server.block_entity_update(level, pos, &tag) {
            api.broadcast_level(
                level,
                mc_protocol::packets::play_clientbound_world::BlockEntityData::ID,
                &mc_protocol::packets::play_clientbound_world::BlockEntityData { pos, entity_type, tag },
            );
        }
        Ok(true)
    }

    fn swing_main_hand(&mut self, player: wt::PlayerId) -> R<()> {
        let api = self.api()?;
        let Some(eid) = uuid::Uuid::parse_str(&player).ok().and_then(|u| api.eid(u)) else {
            return Ok(());
        };
        api.server.swing_main_hand(eid);
        Ok(())
    }

    fn villager_offers(&mut self, id: wt::EntityId) -> R<Vec<wit::entity::MerchantOffer>> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of(id) else {
            return Ok(Vec::new());
        };
        let EntData::Mob(m) = &e.data else {
            return Ok(Vec::new());
        };
        let offers = match &m.variant {
            MobVariant::Villager { offers, .. } | MobVariant::WanderingTrader { offers, .. } => {
                offers
            }
            _ => return Ok(Vec::new()),
        };
        Ok(offers.0.iter().map(offer_to_wit).collect())
    }

    fn set_villager_offers(
        &mut self,
        id: wt::EntityId,
        offers: Vec<wit::entity::MerchantOffer>,
    ) -> R<bool> {
        let api = self.api()?;
        // A malformed predicate refuses the whole list: nothing is written.
        let Some(offers) = offers
            .into_iter()
            .map(offer_from_wit)
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(false);
        };
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        let EntData::Mob(m) = &mut e.data else {
            return Ok(false);
        };
        match &mut m.variant {
            MobVariant::Villager {
                offers: live,
                offers_init,
                ..
            }
            | MobVariant::WanderingTrader {
                offers: live,
                offers_init,
                ..
            } => {
                live.0 = offers;
                *offers_init = true;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn roll_loot_table(
        &mut self,
        table: String,
        context: wit::entity::LootContext,
    ) -> R<Vec<wt::ItemStack>> {
        let api = self.api()?;
        let killer_eid = context
            .killer
            .and_then(|u| uuid::Uuid::parse_str(&u).ok())
            .and_then(|u| api.eid(u));
        let tool = context.tool.as_deref().and_then(stack_from_bytes);
        let drops = api.server.eval_loot_table(
            &table,
            killer_eid,
            tool.as_ref(),
            context.killed_by_lightning,
            context.origin.map(|v| [v.x, v.y, v.z]),
        );
        Ok(drops.iter().map(stack_to_bytes).collect())
    }

    /// R97 — one roll of `table` with the QA killer context
    /// ([`roll_loot_table_for`]). `None` = the table does not exist; an
    /// existing table that rolled nothing answers `Some(vec![])`.
    fn roll_loot_table_for(
        &mut self,
        table: String,
        origin: wt::Vec3,
        subject: wt::PlayerId,
    ) -> R<Option<Vec<wt::ItemStack>>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(&*api.server, &subject) else {
            return Ok(None);
        };
        Ok(roll_loot_table_for(
            &mut *api.server,
            &table,
            [origin.x, origin.y, origin.z],
            uuid,
        )
        .map(|drops| drops.iter().map(stack_to_bytes).collect()))
    }

    /// `world.getEntityCount()`: every entity the level holds, as the UHC adapter
    /// counts them (`MobHatManager`). Zero for an unknown world.
    fn count_in_world(&mut self, world: wt::WorldId) -> R<u32> {
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0);
        };
        Ok(api.server.level(level).entities.len() as u32)
    }

    /// `Villager.getProfession()` and `getVillagerLevel()` (`VillagerNerf`).
    /// Only the `Villager` variant answers, as `getEntitiesByClass(Villager.class)` does.
    fn villager_info(&mut self, id: wt::EntityId) -> R<Option<(String, i32)>> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of(id) else {
            return Ok(None);
        };
        let EntData::Mob(m) = &e.data else {
            return Ok(None);
        };
        let MobVariant::Villager {
            profession, level, ..
        } = &m.variant
        else {
            return Ok(None);
        };
        Ok(Some((profession.clone(), *level)))
    }

    /// `Entity.setCustomName` on its own (synched slot 2): the visibility is untouched.
    fn set_custom_name_text(&mut self, id: wt::EntityId, name: Option<wt::Text>) -> R<bool> {
        let api = self.api()?;
        let name = name.as_deref().map(json_text);
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        write_custom_name(e, name);
        Ok(true)
    }

    /// `Entity.setCustomNameVisible` on its own (synched slot 3): the name is untouched.
    fn set_custom_name_visible(&mut self, id: wt::EntityId, visible: bool) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else {
            return Ok(false);
        };
        write_custom_name_visible(e, visible);
        Ok(true)
    }

    /// `Block.breakNaturally()` with the drops returned (`Api::break_natural_drops`).
    fn break_natural_drops(
        &mut self,
        world: wt::WorldId,
        pos: wt::BlockPos,
        tool: Option<wt::ItemStack>,
    ) -> R<Option<Vec<wt::ItemStack>>> {
        let mut api = self.api()?;
        let tool = tool.as_deref().and_then(stack_from_bytes);
        Ok(api
            .break_natural_drops(
                &world,
                mc_data::math::BlockPos::new(pos.x, pos.y, pos.z),
                tool.as_ref(),
            )
            .map(|drops| drops.iter().map(stack_to_bytes).collect()))
    }

    /// `MobHatManager.equip` for the player with this uuid (`Api::spawn_mob_hat`).
    fn spawn_hat(
        &mut self,
        player: wt::PlayerId,
        kind: String,
        scale: f64,
        ageable: bool,
    ) -> R<Option<wt::EntityId>> {
        let mut api = self.api()?;
        let Ok(uuid) = uuid::Uuid::parse_str(&player) else {
            return Ok(None);
        };
        Ok(api.spawn_mob_hat(uuid, &kind, scale, ageable))
    }

    /// `Entity.setNoGravity` (`Entity`),
    /// inverted as Bukkit `Entity#setGravity`. Players use their own API.
    fn set_gravity(&mut self, id: wt::EntityId, gravity: bool) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else { return Ok(false) };
        if e.no_gravity == gravity {
            e.no_gravity = !gravity;
            e.push_meta(EntityDataItem::new(5, EntityDataValue::Boolean(!gravity)));
        }
        Ok(true)
    }

    /// `Mob.setNoAi` (`Mob`),
    /// inverted as Bukkit `LivingEntity#setAI`.
    fn set_ai(&mut self, id: wt::EntityId, ai: bool) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else { return Ok(false) };
        let EntData::Mob(mob) = &mut e.data else { return Ok(false) };
        if mob.no_ai == ai {
            mob.no_ai = !ai;
            let flags = mob.mob_flags_byte();
            e.push_meta(EntityDataItem::new(15, EntityDataValue::Byte(flags)));
        }
        Ok(true)
    }

    /// Paper `LivingEntity#setCollidable`: runtime entity pushing only; block
    /// collision and vanilla collision shapes are deliberately unchanged.
    fn set_collidable(&mut self, id: wt::EntityId, collidable: bool) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else { return Ok(false) };
        if !matches!(e.data, EntData::Mob(_)) { return Ok(false) }
        e.collidable = collidable;
        Ok(true)
    }

    /// `AgeableMob.setAgeLocked` (`AgeableMob`),
    /// the same flag Paper `Ageable#setAgeLock` writes (no age reset/particles).
    /// Tadpoles expose the equivalent `Tadpole#setAgeLock`
    /// (`Tadpole`).
    fn set_age_lock(&mut self, id: wt::EntityId, locked: bool) -> R<bool> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of_mut(id) else { return Ok(false) };
        let EntData::Mob(mob) = &mut e.data else { return Ok(false) };
        if !mob.is_ageable() && !matches!(mob.variant, MobVariant::Tadpole { .. }) {
            return Ok(false);
        }
        if mob.age_locked != locked {
            mob.age_locked = locked;
            e.push_meta(EntityDataItem::new(17, EntityDataValue::Boolean(locked)));
        }
        Ok(true)
    }

    /// Paper `Pathfinder#moveTo(LivingEntity, double)`: `findPath(target)` uses
    /// reach 0, then `PathNavigation.moveTo(Path, speed)`
    /// (`PathNavigation`).
    fn move_to(&mut self, id: wt::EntityId, target: wt::EntityId, speed: f64) -> R<bool> {
        let api = self.api()?;
        Ok(api.server.mob_nav_move_to(id, target, speed))
    }

    /// `world.spawn(pos, TextDisplay.class)` in `world` (`Api::spawn_text_display`).
    fn spawn_text_display(
        &mut self,
        world: wt::WorldId,
        pos: wt::Vec3,
        text: wt::Text,
        style_flags: i8,
        billboard: u8,
    ) -> R<Option<wt::EntityId>> {
        let text = self.json_text_memo(&text);
        let mut api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        Ok(Some(api.spawn_text_display(
            level,
            Vec3::new(pos.x, pos.y, pos.z),
            text,
            style_flags,
            billboard,
        )))
    }

    /// A `LargeFireball` owned by `shooter` (`Api::spawn_fireball`).
    fn spawn_fireball(
        &mut self,
        shooter: wt::EntityId,
        pos: wt::Vec3,
        dir: wt::Vec3,
        speed: f64,
        yield_power: f32,
        charged: bool,
    ) -> R<Option<wt::EntityId>> {
        let mut api = self.api()?;
        Ok(api.spawn_fireball(
            shooter,
            Vec3::new(pos.x, pos.y, pos.z),
            Vec3::new(dir.x, dir.y, dir.z),
            speed,
            yield_power,
            charged,
        ))
    }

    /// The owner and the Biden blast marker of a fireball; `None` for anything else.
    fn fireball_info(
        &mut self,
        id: wt::EntityId,
    ) -> R<Option<(Option<wt::EntityId>, Option<(bool, f64)>)>> {
        let api = self.api()?;
        let Some(e) = api.server.entity_of(id) else {
            return Ok(None);
        };
        let EntData::LargeFireball {
            owner, biden_blast, ..
        } = &e.data
        else {
            return Ok(None);
        };
        Ok(Some((*owner, *biden_blast)))
    }

    /// `Api::redirect_fireball`: `false`, with nothing changed, for a non-fireball.
    fn redirect_fireball(
        &mut self,
        id: wt::EntityId,
        owner: wt::EntityId,
        dir: wt::Vec3,
        speed: f64,
    ) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.redirect_fireball(id, owner, Vec3::new(dir.x, dir.y, dir.z), speed))
    }
}

/// `minecraft:attribute` registry entry by name (both the bare and the
/// namespaced spelling, since a guest may pass either).
fn attribute_def(name: &str) -> Option<&'static mc_rules::attributes::AttributeDef> {
    let full = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    mc_rules::attributes::by_name(&full)
}

/// `LivingEntity.getAttribute(name).getValue()` — the base value plus
/// modifiers. `None` when the mob has no such attribute instance.
#[inline]
fn attribute_instance(mob: &beichen_player::entity::living::MobData, name: &str) -> Option<f64> {
    let def = attribute_def(name)?;
    Some(mob.living.attributes.value_of_now(def))
}

/// Bukkit `EquipmentSlot` name → the port's slot index
/// (`entity::living::SLOT_*`). A mob's `body` (wolf armour) and `saddle` (ghast
/// harness) are included (R61).
fn equip_slot(slot: &str) -> Option<usize> {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND,
        SLOT_SADDLE,
    };
    Some(match slot {
        "mainhand" | "hand" => SLOT_MAINHAND,
        "offhand" => SLOT_OFFHAND,
        "head" | "helmet" => SLOT_HEAD,
        "chest" | "chestplate" => SLOT_CHEST,
        "legs" | "leggings" => SLOT_LEGS,
        "feet" | "boots" => SLOT_FEET,
        "body" => SLOT_BODY,
        "saddle" => SLOT_SADDLE,
        _ => return None,
    })
}

/// `p` lies inside `region`, both bounds inclusive (the `finishRound` sweep test).
fn inside(region: &BoundingBox, p: Vec3) -> bool {
    p.x >= region.min.x
        && p.x <= region.max.x
        && p.y >= region.min.y
        && p.y <= region.max.y
        && p.z >= region.min.z
        && p.z <= region.max.z
}

/// Registry kind match: a bare kind name means the `minecraft` namespace.
fn kind_matches(type_name: &str, kind: &str) -> bool {
    type_name == kind || (!kind.contains(':') && type_name.strip_prefix("minecraft:") == Some(kind))
}

/// True when a bounding box is compact enough for the 16-block spatial grid
/// (`nearby_entity_eids` / `nearby_item_eids`) to beat a linear scan.
#[inline]
fn spatial_region_small(region: &BoundingBox) -> bool {
    let dx = region.max.x - region.min.x;
    let dz = region.max.z - region.min.z;
    dx.is_finite() && dz.is_finite() && dx >= 0.0 && dz >= 0.0 && dx <= 1024.0 && dz <= 1024.0
}

/// Dimension id (`namespace:path`) of a level, the form `level_id_for` reads back.
#[inline]
fn world_id_of(server: &dyn beichen_state::hooks::HostOps, level: beichen_state::level::LevelId) -> Option<String> {
    server
        .worlds()
        .levels
        .get(level.0 as usize)
        .map(|l| l.dimension_name.clone())
}

fn wt_vec(v: Vec3) -> wt::Vec3 {
    wt::Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    }
}

/// A `merchant-offer`'s stored form (`MerchantOffer`). Each cost travels as its
/// item stack, and its component predicate also travels as its own encoded
/// field (R72), so a guest reads it without a patch.
fn offer_to_wit(o: &mc_protocol::item::MerchantOffer) -> wit::entity::MerchantOffer {
    wit::entity::MerchantOffer {
        base_cost_a: stack_to_bytes(&o.base_cost_a.item_stack()),
        cost_b: o.cost_b.as_ref().map(|c| stack_to_bytes(&c.item_stack())),
        result: stack_to_bytes(&o.result),
        uses: o.uses,
        max_uses: o.max_uses,
        xp: o.xp,
        reward_exp: o.reward_exp,
        special_price_diff: o.special_price_diff,
        demand: o.demand,
        price_multiplier: o.price_multiplier,
        base_cost_a_predicate: predicate_to_wire(&o.base_cost_a.components),
        cost_b_predicate: o
            .cost_b
            .as_ref()
            .and_then(|c| predicate_to_wire(&c.components)),
    }
}

/// A guest's `merchant-offer` as the stored form. `None` when a predicate does
/// not decode or the price multiplier is NaN or infinite (it is saved with the offer and
/// multiplies every price the villager quotes), so the whole list is refused.
fn offer_from_wit(o: wit::entity::MerchantOffer) -> Option<mc_protocol::item::MerchantOffer> {
    if !o.price_multiplier.is_finite() {
        return None;
    }
    let base_cost_a = cost_from_wire(&o.base_cost_a, o.base_cost_a_predicate.as_deref())?;
    let cost_b = match &o.cost_b {
        Some(b) => Some(cost_from_wire(b, o.cost_b_predicate.as_deref())?),
        None => None,
    };
    Some(mc_protocol::item::MerchantOffer {
        base_cost_a,
        cost_b,
        result: stack_from_bytes(&o.result).unwrap_or_else(beichen_player::entity::living::empty_stack),
        uses: o.uses,
        max_uses: o.max_uses,
        xp: o.xp,
        reward_exp: o.reward_exp,
        special_price_diff: o.special_price_diff,
        demand: o.demand,
        price_multiplier: o.price_multiplier,
    })
}

/// A cost's component predicate, encoded as `DataComponentExactPredicate`;
/// `None` when it is empty.
fn predicate_to_wire(p: &DataComponentExactPredicate) -> Option<Vec<u8>> {
    if *p == DataComponentExactPredicate::EMPTY {
        return None;
    }
    let mut out = Vec::new();
    p.encode(&mut out);
    Some(out)
}

/// An `item-stack` and its predicate as an `ItemCost` (the inverse of
/// `ItemCost::item_stack`). Without a predicate, the stack's patch is the
/// predicate. `None` when the predicate is not exactly one encoded
/// `DataComponentExactPredicate`, so nothing is written.
fn cost_from_wire(bytes: &[u8], predicate: Option<&[u8]>) -> Option<ItemCost> {
    let mut stack = stack_from_bytes(bytes).unwrap_or_else(beichen_player::entity::living::empty_stack);
    let components = match predicate {
        Some(mut raw) => {
            let decoded = DataComponentExactPredicate::decode(&mut raw).ok()?;
            if !raw.is_empty() {
                return None;
            }
            decoded
        }
        None => DataComponentExactPredicate {
            entries: stack.patch.take_added(),
        },
    };
    Some(ItemCost {
        item: stack.item,
        count: stack.count,
        components,
    })
}

/// `LivingEntity.setHealth` from WIT: non-finite values have no valid
/// meaning, so the call reports failure instead of poisoning the mob.
fn plugin_mob_health(health: f32, max: f32) -> Option<f32> {
    health.is_finite().then(|| mc_rules::mth::clamp_finite(health, 0.0, max))
}

/// The largest explosion power a plugin can request: 127, a design cap. It is the largest power vanilla data can set
/// directly (a creeper's `ExplosionRadius` and a fireball's `ExplosionPower` are bytes, `Creeper`,
/// `LargeFireball`); a charged creeper doubles its radius to 254 (`Creeper`), which a plugin asking for
/// more than 127 can still reach by spawning the creeper. The ray march costs `O(power^3)` block reads, so an unbounded
/// value (`Float.POSITIVE_INFINITY` marches every ray to the height limit) is a tick stall and a wipe of the world.
pub const MAX_PLUGIN_EXPLOSION_POWER: f32 = 127.0;

/// `ServerExplosion` power from a WIT guest (`spawn-explosion`, `spawn-fireball`'s yield, an `explosion-prime` radius):
/// `None` for NaN or an infinity, else the value clamped to `[0, MAX_PLUGIN_EXPLOSION_POWER]` (a power under `1e-5` does
/// nothing, `ServerExplosion`).
pub(crate) fn plugin_explosion_power(power: f32) -> Option<f32> {
    power.is_finite().then(|| power.clamp(0.0, MAX_PLUGIN_EXPLOSION_POWER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::pose_id;

    /// The `entity.summon` allowlist follows `coverage/entities.toml`
    /// (embedded at build time): armor_stand ported, everything else out.
    #[test]
    fn spawn_allowlist_follows_coverage() {
        for ported in [
            "minecraft:armor_stand",
            "minecraft:snowball",
            "minecraft:egg",
            "minecraft:ender_pearl",
            "minecraft:wind_charge",
            "minecraft:tnt",
        ] {
            assert!(plugin_spawnable(ported), "{ported} should be spawnable");
            assert!(spawn_data_for(ported).is_some(), "{ported} data");
        }
        assert!(!plugin_spawnable("minecraft:zombie"));
        assert!(spawn_data_for("minecraft:zombie").is_none());
        assert_eq!(pose_id("sitting"), Some(10));
        assert_eq!(pose_id("crouching"), Some(5));
        assert_eq!(pose_id("nope"), None);
    }

    /// WIT `set_health` rejects every non-finite f32 instead of clamping it
    /// into the mob (`NaN.clamp` stays NaN).
    #[test]
    fn wit_mob_health_rejects_nonfinite_values() {
        for value in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY] {
            assert_eq!(plugin_mob_health(value, 20.0), None, "{value}");
        }
        assert_eq!(plugin_mob_health(-1.0, 20.0), Some(0.0));
        assert_eq!(plugin_mob_health(25.0, 20.0), Some(20.0));
        assert_eq!(plugin_mob_health(7.5, 20.0), Some(7.5));
    }

    /// R6-17: a plugin explosion power is refused when non-finite and capped otherwise.
    #[test]
    fn plugin_explosion_power_is_finite_and_capped() {
        for value in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY] {
            assert_eq!(plugin_explosion_power(value), None, "{value}");
        }
        assert_eq!(plugin_explosion_power(4.0), Some(4.0));
        assert_eq!(plugin_explosion_power(-3.0), Some(0.0));
        assert_eq!(plugin_explosion_power(1.0e9), Some(MAX_PLUGIN_EXPLOSION_POWER));
    }

    /// C8: `write_custom_name` on a `TextDisplay` updates both `custom_name` (slot 2)
    /// and `DisplayKind::Text.text` + `DATA_TEXT_ID` (slot 23) so hologram countdowns
    /// update live for viewers and late trackers.
    #[test]
    fn write_custom_name_updates_text_display_content_and_pushes_slot_23() {
        use beichen_player::entity::store::{
            DisplayKind, EntData, EntityKind, INITIAL_ACCELERATION_POWER, NonPlayerEntity,
        };
        use mc_protocol::text::Text;

        let initial = Text::literal("Explodes in 30s");
        let updated = Text::literal("Explodes in 29s");
        let mut e = NonPlayerEntity {
            eid: 42,
            uuid: uuid::Uuid::from_u128(42),
            kind: EntityKind::TextDisplay,
            data: EntData::Display {
                kind: Box::new(DisplayKind::Text {
                    text: Some(initial.clone()),
                    line_width: 200,
                    background: 0x4000_0000,
                    text_opacity: -1,
                    style_flags: 0,
                }),
                translation: [0.0; 3],
                scale: [1.0; 3],
                right_rotation: [0.0, 0.0, 0.0, 1.0],
                left_rotation: [0.0, 0.0, 0.0, 1.0],
                billboard: 3,
                brightness: -1,
                view_range: 1.0,
                shadow_radius: 0.0,
                shadow_strength: 1.0,
                width: 0.0,
                height: 0.0,
                glow_color: -1,
                pos_rot_interpolation_duration: 0,
                interpolation_start: 0,
                interpolation_duration: 0,
            },
            random: mc_random::GameRng::stream(0, 42),
            pos: Vec3::new(0.0, 64.0, 0.0),
            vel: Vec3::default(),
            level: beichen_state::level::LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: INITIAL_ACCELERATION_POWER,
            passengers: Vec::new(),
            passenger_save_order: Vec::new(),
            vehicle: None,
            meta_dirty: Vec::new(),
            meta_rev: 0,
            removed: false,
            spawn_data: 0,
            tick_count: 0,
            remaining_fire_ticks: 0,
            fire_bit_sent: false,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            first_tick: true,
            item_last_move: None,
            last_known_speed: Vec3::ZERO,
            last_known_position: None,
            recent_kinetic_enemies: Default::default(),
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            custom_name: Some(Box::new(initial)),
            custom_name_visible: true,
            silent: false,
            no_gravity: false,
            glowing: false,
            collidable: true,
            permanently_invulnerable: false,
            invulnerable_time: 0,
            portal_cooldown: 0,
            portal_process: None,
            tags: Vec::new(),
            check_interval: 0,
        };

        write_custom_name(&mut e, Some(updated.clone()));

        assert_eq!(e.custom_name.as_deref(), Some(&updated));
        match &e.data {
            EntData::Display { kind, .. } => match &**kind {
                DisplayKind::Text { text, .. } => assert_eq!(text.as_ref(), Some(&updated)),
                _ => panic!("expected Text display"),
            },
            _ => panic!("expected Display entity"),
        }
        assert!(
            e.meta_dirty.iter().any(|item| item.index == 23
                && item.value == EntityDataValue::Component(Box::new(updated.clone()))),
            "DATA_TEXT_ID (slot 23) must be queued for live viewers: {:?}",
            e.meta_dirty
        );
        assert_eq!(
            e.meta_value_at(23),
            Some(EntityDataValue::Component(Box::new(updated.clone()))),
            "late trackers reading full_meta/meta_value_at(23) must see updated text"
        );
        assert_eq!(
            e.meta_value_at(15),
            Some(EntityDataValue::Byte(3)),
            "billboard remains Center (3)"
        );
    }
}

use super::super::ctx::{block_state_string, parse_block_state_str};
use beichen_player::entity::store::DisplayKind;

/// The payload a new display of `content`'s kind starts from: `Display.defineSynchedData`
/// defaults, and `TextDisplay`'s (`Display`, `TextDisplay` defaults).
fn disp_defaults(content: &wit::entity::DisplayContent) -> EntData {
    let kind = match content {
        wit::entity::DisplayContent::Block(_) => DisplayKind::Block(mc_data::block::BlockState::AIR),
        wit::entity::DisplayContent::Item(_) => DisplayKind::Item(None, 0),
        wit::entity::DisplayContent::Text(_) => DisplayKind::Text {
            text: None,
            line_width: 200,
            background: 1073741824,
            text_opacity: -1,
            style_flags: 0,
        },
    };
    EntData::Display {
        kind: Box::new(kind),
        translation: [0.0; 3],
        scale: [1.0; 3],
        right_rotation: [0.0, 0.0, 0.0, 1.0],
        left_rotation: [0.0, 0.0, 0.0, 1.0],
        billboard: 0,
        brightness: -1,
        view_range: 1.0,
        shadow_radius: 0.0,
        shadow_strength: 1.0,
        width: 0.0,
        height: 0.0,
        glow_color: -1,
        pos_rot_interpolation_duration: 0,
        interpolation_start: 0,
        interpolation_duration: 0,
    }
}

/// Writes every property `spec` names onto a display. Changes nothing and returns false when
/// `data` is not a display, when `spec.content` is another kind than the display's, or when a
/// block state does not parse.
fn disp_apply(
    data: &mut EntData,
    spec: &wit::entity::DisplaySpec,
    parsed_text: Option<mc_protocol::text::Text>,
) -> bool {
    let EntData::Display {
        kind,
        translation,
        scale,
        right_rotation,
        left_rotation,
        billboard,
        brightness,
        view_range,
        shadow_radius,
        shadow_strength,
        width,
        height,
        glow_color,
        pos_rot_interpolation_duration,
        interpolation_start,
        interpolation_duration,
    } = data
    else {
        return false;
    };
    let block_state = match spec.content.as_ref() {
        Some(wit::entity::DisplayContent::Block(s)) => match parse_block_state_str(s) {
            Some(state) => Some(state),
            None => return false,
        },
        _ => None,
    };
    let compatible = match (&**kind, spec.content.as_ref()) {
        (_, None) => true,
        (DisplayKind::Block(_), Some(wit::entity::DisplayContent::Block(_))) => true,
        (DisplayKind::Item(..), Some(wit::entity::DisplayContent::Item(_))) => true,
        (DisplayKind::Text { .. }, Some(wit::entity::DisplayContent::Text(_))) => true,
        _ => false,
    };
    if !compatible {
        return false;
    }
    if let Some(t) = &spec.transform {
        let tr = [t.translation.x as f32, t.translation.y as f32, t.translation.z as f32];
        let sc = [t.scale.x as f32, t.scale.y as f32, t.scale.z as f32];
        let lr = [t.left_rotation.0, t.left_rotation.1, t.left_rotation.2, t.left_rotation.3];
        let rr = [t.right_rotation.0, t.right_rotation.1, t.right_rotation.2, t.right_rotation.3];
        // A transform with a NaN or infinite component (or one that overflows `f32`) is skipped whole: the saved
        // `transformation` would hold it and the client's matrix would be garbage.
        if tr.iter().chain(&sc).chain(&lr).chain(&rr).all(|v| v.is_finite()) {
            *translation = tr;
            *scale = sc;
            *left_rotation = lr;
            *right_rotation = rr;
        }
    }
    if let Some(b) = spec.billboard {
        *billboard = match b {
            wit::entity::Billboard::Fixed => 0,
            wit::entity::Billboard::Vertical => 1,
            wit::entity::Billboard::Horizontal => 2,
            wit::entity::Billboard::Center => 3,
        };
    }
    if let Some(l) = spec.brightness {
        *brightness = (i32::from(l.block) << 4) | i32::from(l.sky);
    }
    // Every display float below is saved (`view_range`, `shadow_*`, `width`, `height`) and sent to viewers: a NaN or
    // infinite value from a guest is skipped, like the transform above.
    if let Some(v) = spec.view_range.filter(|v| v.is_finite()) {
        *view_range = v;
    }
    if let Some(v) = spec.shadow_radius.filter(|v| v.is_finite()) {
        *shadow_radius = v;
    }
    if let Some(v) = spec.shadow_strength.filter(|v| v.is_finite()) {
        *shadow_strength = v;
    }
    if let Some(v) = spec.width.filter(|v| v.is_finite()) {
        *width = v;
    }
    if let Some(v) = spec.height.filter(|v| v.is_finite()) {
        *height = v;
    }
    if let Some(v) = spec.glow_color {
        *glow_color = v;
    }
    if let Some(v) = spec.teleport_duration {
        *pos_rot_interpolation_duration = v.clamp(0, 59);
    }
    if let Some(v) = spec.interpolation_delay {
        *interpolation_start = v;
    }
    if let Some(v) = spec.interpolation_duration {
        *interpolation_duration = v;
    }
    match (&mut **kind, spec.content.as_ref()) {
        (DisplayKind::Block(state), Some(wit::entity::DisplayContent::Block(_))) => {
            if let Some(s) = block_state {
                *state = s;
            }
        }
        (DisplayKind::Item(stack, context), Some(wit::entity::DisplayContent::Item(it))) => {
            *stack = stack_from_bytes(&it.stack);
            *context = disp_item_context_id(it.context);
        }
        (
            DisplayKind::Text { text, line_width, background, text_opacity, style_flags },
            Some(wit::entity::DisplayContent::Text(t)),
        ) => {
            *text = Some(parsed_text.unwrap_or_else(|| json_text(&t.text)));
            *line_width = t.line_width;
            *background = t.background;
            *text_opacity = t.text_opacity;
            *style_flags = disp_style_flags(t);
        }
        _ => {}
    }
    true
}

/// `TextDisplay`'s style byte: shadow bit 0, see-through bit 1, default background bit 2, and
/// the alignment (`1` left, `2` right, centre otherwise) in bits 3-4.
fn disp_style_flags(t: &wit::entity::DisplayText) -> i8 {
    let align: i8 = match t.alignment {
        wit::entity::TextAlignment::Center => 0,
        wit::entity::TextAlignment::Left => 1,
        wit::entity::TextAlignment::Right => 2,
    };
    i8::from(t.shadow) | (i8::from(t.see_through) << 1) | (i8::from(t.default_background) << 2) | (align << 3)
}

/// `ItemDisplayContext` → its ordinal (`ItemDisplayContext`).
fn disp_item_context_id(c: wit::entity::ItemDisplayContext) -> u8 {
    use wit::entity::ItemDisplayContext as C;
    match c {
        C::None => 0,
        C::ThirdpersonLefthand => 1,
        C::ThirdpersonRighthand => 2,
        C::FirstpersonLefthand => 3,
        C::FirstpersonRighthand => 4,
        C::Head => 5,
        C::Gui => 6,
        C::Ground => 7,
        C::Fixed => 8,
    }
}

/// The ordinal → `ItemDisplayContext`; an unknown ordinal reads as `none`.
fn disp_item_context_of(id: u8) -> wit::entity::ItemDisplayContext {
    use wit::entity::ItemDisplayContext as C;
    match id {
        1 => C::ThirdpersonLefthand,
        2 => C::ThirdpersonRighthand,
        3 => C::FirstpersonLefthand,
        4 => C::FirstpersonRighthand,
        5 => C::Head,
        6 => C::Gui,
        7 => C::Ground,
        8 => C::Fixed,
        _ => C::None,
    }
}

/// Every property of a display, `content` included; None for a non-display.
fn disp_spec_of(data: &EntData) -> Option<wit::entity::DisplaySpec> {
    let EntData::Display {
        kind,
        translation,
        scale,
        right_rotation,
        left_rotation,
        billboard,
        brightness,
        view_range,
        shadow_radius,
        shadow_strength,
        width,
        height,
        glow_color,
        pos_rot_interpolation_duration,
        interpolation_start,
        interpolation_duration,
    } = data
    else {
        return None;
    };
    let v3 = |v: &[f32; 3]| wt::Vec3 { x: f64::from(v[0]), y: f64::from(v[1]), z: f64::from(v[2]) };
    let content = match &**kind {
        DisplayKind::Block(state) => wit::entity::DisplayContent::Block(block_state_string(*state)),
        DisplayKind::Item(stack, context) => wit::entity::DisplayContent::Item(wit::entity::DisplayItem {
            stack: stack.as_ref().map(stack_to_bytes).unwrap_or_default(),
            context: disp_item_context_of(*context),
        }),
        DisplayKind::Text { text, line_width, background, text_opacity, style_flags } => {
            let flags = *style_flags;
            wit::entity::DisplayContent::Text(wit::entity::DisplayText {
                text: text.as_ref().map(disp_text_json).unwrap_or_default(),
                line_width: *line_width,
                background: *background,
                text_opacity: *text_opacity,
                shadow: flags & 1 != 0,
                see_through: flags & 2 != 0,
                default_background: flags & 4 != 0,
                alignment: match (flags >> 3) & 3 {
                    1 => wit::entity::TextAlignment::Left,
                    2 => wit::entity::TextAlignment::Right,
                    _ => wit::entity::TextAlignment::Center,
                },
            })
        }
    };
    Some(wit::entity::DisplaySpec {
        content: Some(content),
        transform: Some(wit::entity::DisplayTransform {
            translation: v3(translation),
            scale: v3(scale),
            left_rotation: (left_rotation[0], left_rotation[1], left_rotation[2], left_rotation[3]),
            right_rotation: (right_rotation[0], right_rotation[1], right_rotation[2], right_rotation[3]),
        }),
        billboard: Some(match *billboard {
            0 => wit::entity::Billboard::Fixed,
            1 => wit::entity::Billboard::Vertical,
            2 => wit::entity::Billboard::Horizontal,
            _ => wit::entity::Billboard::Center,
        }),
        brightness: (*brightness >= 0).then(|| wit::entity::DisplayLight {
            block: (*brightness >> 4) as u8,
            sky: (*brightness & 15) as u8,
        }),
        view_range: Some(*view_range),
        shadow_radius: Some(*shadow_radius),
        shadow_strength: Some(*shadow_strength),
        width: Some(*width),
        height: Some(*height),
        glow_color: Some(*glow_color),
        teleport_duration: Some(*pos_rot_interpolation_duration),
        interpolation_delay: Some(*interpolation_start),
        interpolation_duration: Some(*interpolation_duration),
    })
}

/// A display's text component as the JSON the guest sent (`text` in `display-text`).
fn disp_text_json(t: &mc_protocol::Text) -> String {
    serde_json::to_string(&mc_nbt::nbt_to_json(&t.to_nbt())).unwrap_or_default()
}
