//! `player` interface — the `GameHost` player methods moved from
//! `modes/meetups/host.rs`, plus the 0.2 player lookups. Every body runs
//! with immediate effect on `Server`.

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{ItemStack, Slot};
use mc_protocol::text::Text;
use uuid::Uuid;

use beichen_plugin_types::host::{EffectSpec, GameMode as RustGameMode, PlayerSnapshot, TitleSpec};

use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::hooks::HostOps;
use beichen_world::stats::{CATEGORY_SEP, StatCategory};
use mc_rules::attributes::AttributeModifier;

use super::super::ctx::{ServerCtx, json_text, stack_from_bytes, stack_to_bytes, text_to_json, uuid_by_any};
use super::effect_id;
use super::level_id_for;
use super::{Api, ApiR};

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// Precomputed O(1) check matching `.block().name().ends_with("water")` without string scans (`ET6`).
#[inline]
pub(crate) fn is_water_block(block: mc_data::block::Block) -> bool {
    static LUT: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        let n = mc_data::block::block_count();
        let mut lut = vec![0u8; n];
        for id in 0..n {
            let b = mc_data::block::Block(id as u16);
            if b.name().ends_with("water") {
                lut[id] = 1;
            }
        }
        lut
    });
    LUT.get(block.0 as usize).copied().unwrap_or(0) != 0
}

impl ApiR<'_> {
    // ------------------------------------------------------------- players

    /// `Bukkit.getOnlinePlayers` — join-order parity (eids are monotonic
    /// per join, so sort by eid).
    pub fn online_players(&self) -> Vec<PlayerSnapshot> {
        let host_node = format!("{}.host", self.plugin);
        let staff_node = format!("{}.staff", self.plugin);
        let mut rows: Vec<(i32, PlayerSnapshot)> = self
            .server
            .players().players
            .iter()
            .filter(|(_, p)| !p.is_bot)
            .map(|(eid, p)| {
                (
                    *eid,
                    PlayerSnapshot {
                        uuid: p.identity.uuid,
                        name: p.identity.name.clone(),
                        gamemode: match p.gamemode {
                            1 => RustGameMode::Creative,
                            2 => RustGameMode::Adventure,
                            3 => RustGameMode::Spectator,
                            _ => RustGameMode::Survival,
                        },
                        pos: p.pos,
                        health: p.health,
                        absorption: p.absorption,
                        max_health: p
                            .attributes
                            .get("max_health")
                            .map(|i| i.value_now() as f32)
                            .unwrap_or(20.0),
                        food_level: p.food,
                        held_slot: p.inventory.selected,
                        main_hand: p
                            .inventory
                            .slots
                            .get(36 + p.inventory.selected.max(0) as usize)
                            .and_then(|s| s.0.clone()),
                        ping_ms: p.keepalive.latency.max(0) as i64,
                        team: self.team_of(p),
                        // `Entity.isInWater` ≈ water at feet.
                        in_water: is_water_block(
                            self.server
                                .level(p.level)
                                .world
                                .block_state(BlockPos::new(
                                    p.pos.x.floor() as i32,
                                    p.pos.y.floor() as i32,
                                    p.pos.z.floor() as i32,
                                ))
                                .block(),
                        ),
                        // Duel membership lives inside the meetups crate
                        // (DuelManager); the host mirrors `false`.
                        in_duel: false,
                        // Snapshot role hints use the calling plugin's namespace.
                        // An explicit deny does not override the ops-file tier.
                        has_host_permission: p.op_level >= 4
                            || p.perms.as_ref().and_then(|pm| pm.has(&host_node)) == Some(true),
                        is_staff: p.op_level >= 2
                            || p.perms.as_ref().and_then(|pm| pm.has(&staff_node)) == Some(true),
                    },
                )
            })
            .collect();
        rows.sort_by_key(|(eid, _)| *eid);
        rows.into_iter().map(|(_, s)| s).collect()
    }

    /// Direct WIT conversion of `online_players` avoiding the intermediate `Vec<PlayerSnapshot>`,
    /// `ItemStack` clones, and per-call permission-node string allocations.
    pub(crate) fn online_players_wit(
        &self,
        host_node: &str,
        staff_node: &str,
    ) -> Vec<wt::PlayerSnapshot> {
        let mut rows: Vec<(i32, &beichen_player::Player)> = self
            .server
            .players().players
            .iter()
            .filter(|(_, p)| !p.is_bot)
            .map(|(&eid, p)| (eid, p))
            .collect();
        rows.sort_unstable_by_key(|(eid, _)| *eid);
        let mut out = Vec::with_capacity(rows.len());
        let mut uuid_buf = [0u8; 36];
        for (_, p) in rows {
            let player_id = p.identity.uuid.hyphenated().encode_lower(&mut uuid_buf).to_owned();
            let in_water = is_water_block(
                self.server
                    .level(p.level)
                    .world
                    .block_state(BlockPos::new(
                        p.pos.x.floor() as i32,
                        p.pos.y.floor() as i32,
                        p.pos.z.floor() as i32,
                    ))
                    .block(),
            );
            out.push(wt::PlayerSnapshot {
                player: player_id,
                name: p.identity.name.clone(),
                game_mode: match p.gamemode {
                    1 => wt::GameMode::Creative,
                    2 => wt::GameMode::Adventure,
                    3 => wt::GameMode::Spectator,
                    _ => wt::GameMode::Survival,
                },
                pos: wt::Vec3 {
                    x: p.pos.x,
                    y: p.pos.y,
                    z: p.pos.z,
                },
                health: p.health,
                absorption: p.absorption,
                max_health: p
                    .attributes
                    .get("max_health")
                    .map(|i| i.value_now() as f32)
                    .unwrap_or(20.0),
                food_level: p.food,
                held_slot: p.inventory.selected,
                main_hand: p
                    .inventory
                    .slots
                    .get(36 + p.inventory.selected.max(0) as usize)
                    .and_then(|s| s.0.as_ref())
                    .map(stack_to_bytes),
                ping_ms: p.keepalive.latency.max(0) as i64,
                team: self.team_of(p),
                in_water,
                in_duel: false,
                has_host_permission: p.op_level >= 4
                    || p.perms.as_ref().and_then(|pm| pm.has(host_node)) == Some(true),
                is_staff: p.op_level >= 2
                    || p.perms.as_ref().and_then(|pm| pm.has(staff_node)) == Some(true),
            });
        }
        out
    }

    /// Effect presence for tick guards → (amplifier, duration).
    pub fn has_effect(&self, player: Uuid, effect: &str) -> Option<(i32, i32)> {
        let eid = self.eid(player)?;
        self.server
            .players().players
            .get(&eid)?
            .effects
            .get(&effect_id(effect))
            .map(|i| (i.amplifier, i.duration))
    }

    /// `player.getLevel`.
    pub fn xp_level(&self, player: Uuid) -> i32 {
        self.eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
            .map(|p| p.xp_level)
            .unwrap_or(0)
    }

    /// Bound a guest-supplied ray distance: host imports pause guest CPU
    /// accounting (plugin-host lib.rs), so an unbounded march is a tick
    /// stall a rogue guest can pick (`f64::INFINITY` loops forever). The
    /// cap is the generous side of vanilla block reach — Survival's
    /// `InteractionRange` attribute is 4.5 blocks, `/tp` distance is
    /// unbounded, and first-party guests march at most 64
    /// (`plugins/lib/uhc/src/plugin_items.rs:451`). `None` for NaN/negative
    /// (no march).
    fn bounded_reach(max_dist: f64) -> Option<f64> {
        if max_dist.is_nan() || max_dist < 0.0 {
            return None;
        }
        Some(max_dist.min(256.0))
    }

    /// `getTargetBlockExact` — eye-ray march in 0.25 steps until the first
    /// non-air, non-fluid block or `max_dist`.
    pub fn raycast_block(&self, player: Uuid, max_dist: f64) -> Option<BlockPos> {
        let max_dist = Self::bounded_reach(max_dist)?;
        let eid = self.eid(player)?;
        let p = self.server.players().players.get(&eid)?;
        let eye = p.eye_pos();
        // `Entity.calculateViewVector` (`Entity`).
        let dir = mc_rules::projectile::calculate_view_vector(p.x_rot, p.y_rot);
        let mut d = 0.25;
        while d <= max_dist {
            let bp = BlockPos::new(
                (eye.x + dir.x * d).floor() as i32,
                (eye.y + dir.y * d).floor() as i32,
                (eye.z + dir.z * d).floor() as i32,
            );
            let st = self.server.level(p.level).world.block_state(bp);
            if !st.is_air() && !st.physics().has_fluid {
                return Some(bp);
            }
            d += 0.25;
        }
        None
    }

    /// `player.getClientBrandName()` — the brand `join_player` stored on the
    /// `Player` from `NetEvent::Join`.
    pub fn player_brand(&self, player: Uuid) -> Option<String> {
        let eid = self.eid(player)?;
        self.server.players().players.get(&eid)?.brand.clone()
    }

    /// `Bukkit.getOfflinePlayer(name)` + `hasPlayedBefore()` (`StatsCommand`). A name in
    /// `usercache.json` answers from the cache; otherwise the offline UUID of the typed name (the
    /// join path's identity) is tried, and a new cache entry is written only for a player who has
    /// played. Either way the player needs playerdata on this server.
    pub fn offline_player(&self, name: &str) -> Option<(Uuid, String)> {
        let world = &self.server.overworld().world.dir;
        let cache = &self.server.core().usercache;
        match cache.get_by_name(name) {
            Some((uuid, display)) => {
                beichen_world::playerdata::exists(world, &uuid).then_some((uuid, display))
            }
            None => {
                let uuid = beichen_net::offline_uuid(name);
                if !beichen_world::playerdata::exists(world, &uuid) {
                    return None;
                }
                cache.add(uuid, name);
                Some((uuid, name.to_string()))
            }
        }
    }

    /// `Player.hasPermission(node)` — resolution order:
    ///
    /// 1. an explicit LuckPerms verdict from the player's snapshot wins;
    /// 2. then a `server.set-permission-cache` hint
    ///    (`PermissibleBase.permissions` style explicit attachments);
    /// 3. then the node's `plugin.yml` default (`default: true` → everyone;
    ///    `default: op` → ops), matching LuckPerms' default-on
    ///    `apply-bukkit-default-permissions`;
    /// 4. otherwise Bukkit's "ops have everything" fallback (0.2
    ///    semantics — a node nothing declared is true for ops).
    ///
    /// Mirrored call sites (Java file:line → Rust) are listed on the
    /// compiled host's original body (`modes/meetups/host.rs` history).
    pub fn has_permission(&self, player: Uuid, node: &str) -> bool {
        self.has_permission_with(player, node, false)
    }

    /// The 0.2 `server.has-permission` face: undeclared nodes fall back to
    /// Bukkit's "ops have everything" (the compiled-mode face keeps
    /// `_ => false`).
    pub fn has_permission_bukkit(&self, player: Uuid, node: &str) -> bool {
        self.has_permission_with(player, node, true)
    }

    /// The explicit verdict for `node`: the LuckPerms snapshot, then the permission cache. `None` when
    /// neither has one; ops' implicit grants and plugin.yml defaults are not part of it.
    pub fn explicit_permission(&self, player: Uuid, node: &str) -> Option<bool> {
        let ps = self.server.players();
        let p = ps
            .player_uuid_index
            .get(&player)
            .and_then(|eid| ps.players.get(eid))
            .or_else(|| ps.players.values().find(|p| p.identity.uuid == player))?;
        p.perms.as_ref().and_then(|pm| pm.has(node)).or_else(|| {
            if self
                .shared
                .perm_cache_nonempty
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                crate::ctx::permission_hint(&self.shared.perm_cache, player, node)
            } else {
                None
            }
        })
    }

    fn has_permission_with(&self, player: Uuid, node: &str, ops_have_everything: bool) -> bool {
        // O(1) `player_uuid_index` first, linear fallback only if a synthetic test roster omitted it (`ET6`).
        let ps = self.server.players();
        let Some(p) = ps
            .player_uuid_index
            .get(&player)
            .and_then(|eid| ps.players.get(eid))
            .or_else(|| ps.players.values().find(|p| p.identity.uuid == player))
        else {
            return false;
        };
        let check_cache = self
            .shared
            .perm_cache_nonempty
            .load(std::sync::atomic::Ordering::Relaxed);
        let explicit_of = |n: &str| {
            p.perms.as_ref().and_then(|pm| pm.has(n)).or_else(|| {
                if check_cache {
                    crate::ctx::permission_hint(&self.shared.perm_cache, player, n)
                } else {
                    None
                }
            })
        };
        beichen_state::permissions::permission_verdict_inherited(
            node,
            explicit_of(node),
            &explicit_of,
            &self.shared.perm_inheritance,
            p.op_level > 0,
            self.shared.perm_defaults.get(node).copied(),
            ops_have_everything,
        )
    }

    /// `player.getWorld()` — the dimension id of the level the player is in.
    /// None when the player is offline.
    pub fn world_of(&self, player: Uuid) -> Option<String> {
        let p = self
            .eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))?;
        Some(self.server.level(p.level).dimension_name.clone())
    }

    /// `player.getLocation()` — the level's dimension id, the feet position and
    /// the view (yaw, pitch). None when the player is offline.
    pub fn position(&self, player: Uuid) -> Option<(String, Vec3, f32, f32)> {
        let p = self
            .eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))?;
        Some((
            self.server.level(p.level).dimension_name.clone(),
            p.pos,
            p.y_rot,
            p.x_rot,
        ))
    }

    /// `player.getVelocity()` — the server-sent `deltaMovement`.
    pub fn velocity(&self, player: Uuid) -> Option<Vec3> {
        self.eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
            .map(|p| p.delta)
    }

    /// `player.getFallDistance()`.
    pub fn fall_distance(&self, player: Uuid) -> Option<f64> {
        self.eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
            .map(|p| p.fall_distance)
    }

    /// `player.getAbsorptionAmount()`.
    pub fn absorption(&self, player: Uuid) -> Option<f32> {
        self.eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
            .map(|p| p.absorption)
    }

    /// `player.getAllowFlight()`, `isFlying()` and `getFlySpeed()` (Bukkit's
    /// fly speed, which is twice the vanilla abilities value).
    pub fn flight(&self, player: Uuid) -> Option<(bool, bool, f32)> {
        let p = self
            .eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))?;
        let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
        let spectator = p.gamemode == beichen_player::GAMEMODE_SPECTATOR;
        Some((
            p.may_fly.unwrap_or(creative || spectator),
            p.is_flying,
            p.fly_speed * 2.0,
        ))
    }

    /// `player.isSneaking()` — the SHIFT bit of the synced shared flags.
    pub fn is_sneaking(&self, player: Uuid) -> bool {
        self.eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
            .is_some_and(|p| (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0)
    }

    /// `Bukkit.getOfflinePlayer(uuid).hasPlayedBefore()`: true for an online
    /// player, or when `<world>/players/data/<uuid>.dat` exists or is queued.
    pub fn has_played_before(&self, player: Uuid) -> bool {
        self.eid(player).is_some()
            || beichen_world::playerdata::exists(&self.server.core().config.world_dir, &player)
    }

    /// `player.getItemOnCursor()`: the open menu's carried stack when a menu is
    /// open (`AbstractContainerMenu.getCarried`), else the inventory cursor. The
    /// outer option is the player (None when offline), the inner the stack
    /// (None = air).
    pub fn cursor_stack(&self, player: Uuid) -> Option<Option<ItemStack>> {
        let p = self
            .eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))?;
        let slot = match p.open_menu.as_ref() {
            Some(m) => m.carried.clone(),
            None => p.inventory.carried.clone(),
        };
        Some(slot.0)
    }

    /// `countCurrency` (`GameLifecycleService`): the total count
    /// of `item` over the storage contents (flats 9..=44) and the offhand
    /// (flat 45). A bare name is namespaced first.
    pub fn count_item(&self, player: Uuid, item: &str) -> i32 {
        let Some(target) = mc_data::item::Item::from_name(item) else {
            return 0;
        };
        let Some(p) = self
            .eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
        else {
            return 0;
        };
        p.inventory.slots[9..46]
            .iter()
            .filter_map(|s| s.0.as_ref())
            .filter(|st| st.item == target)
            .map(|st| st.count)
            .sum()
    }

    /// `player.getCooldown(group)` — ticks left on an item cooldown group; 0
    /// when none.
    pub fn item_cooldown(&self, player: Uuid, group: &str) -> i32 {
        self.eid(player)
            .and_then(|eid| self.server.players().players.get(&eid))
            .and_then(|p| p.item_cooldowns.get(group).copied())
            .unwrap_or(0)
    }
}

/// Latest queued cross-level `MovePlayer` destination `(level, yaw)` for `eid`
/// in the current tick, if any. Used so same-tick `set_respawn_point` and
/// `teleport` calls after `teleport_in` target the destination dimension rather
/// than the player's pre-transition `p.level`.
fn pending_player_move(
    ops: &[beichen_state::level::CrossLevelOp],
    eid: i32,
) -> Option<(LevelId, f32)> {
    ops.iter().rev().find_map(|op| match *op {
        beichen_state::level::CrossLevelOp::MovePlayer { eid: op_eid, to, yaw, .. } if op_eid == eid => {
            Some((to, yaw))
        }
        _ => None,
    })
}

impl Api<'_> {
    /// `Player.teleport` — `teleport_player` keeps view/tracker coherent.
    pub fn teleport(&mut self, player: Uuid, pos: Vec3) {
        let Some((pos, _, _)) = super::plugin_location(pos, 0.0, 0.0) else {
            return;
        };
        if let Some(eid) = self.eid(player) {
            if let Some(beichen_state::level::CrossLevelOp::MovePlayer { pos: pending_pos, .. }) =
                self.server.effects_mut().cross_level.iter_mut().rev().find(|op| {
                    matches!(
                        op,
                        beichen_state::level::CrossLevelOp::MovePlayer { eid: op_eid, .. } if *op_eid == eid
                    )
                })
            {
                *pending_pos = pos;
                return;
            }
            let lvl = self.server.player_level(eid);
            self.server.teleport_player(eid, lvl, pos, 0.0, 0.0);
        }
    }

    /// `player.setGameMode` — `ServerPlayerGameMode.setGameModeForPlayer`:
    /// `game_event` 3 + `player_info` gamemode + abilities resend.
    pub fn set_gamemode(&mut self, player: Uuid, mode: RustGameMode) {
        let Some(eid) = self.eid(player) else { return };
        let gm = match mode {
            RustGameMode::Survival => 0,
            RustGameMode::Creative => 1,
            RustGameMode::Adventure => 2,
            RustGameMode::Spectator => 3,
        };
        self.server.set_gamemode(eid, gm);
    }

    /// `inventory.addItem` — merge into stacks, fill empties, drop the
    /// overflow at the player's feet (`MeetupKit.give` parity).
    ///
    /// No immediate full sync: a kit is 20+ `addItem` calls. `player_tick`
    /// reconciles the active menu once per tick, batching all those mutations.
    pub fn give_item(&mut self, player: Uuid, stack: ItemStack) {
        let Some(eid) = self.eid(player) else { return };
        let leftover = {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return;
            };
            let leftover = p.inventory.add(stack);
            p.inventory.dirty.extend(0usize..46);
            leftover
        };
        if let Some(rest) = leftover {
            if rest.count > 0 {
                // `GiveCommand` overflow: `createItemStackToDrop(stack, false, false)` then `setNoPickUpDelay`
                // (`GiveCommand`), the thrown drop from the player.
                self.server.drop_player_item(eid, rest);
            }
        }
    }

    /// `inv.setHelmet/Chestplate/Leggings/Boots` — flat slots 5..8 +
    /// `set_equipment` to trackers (`equipment_dirty` covers the diff).
    pub fn equip_armor(&mut self, player: Uuid, slot: &str, stack: ItemStack) {
        let Some(eid) = self.eid(player) else { return };
        let flat = match slot {
            "helmet" | "head" => 5,
            "chestplate" | "chest" => 6,
            "leggings" | "legs" => 7,
            "boots" | "feet" => 8,
            _ => return,
        };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.inventory.slots[flat] = mc_protocol::item::Slot(Some(stack));
        p.inventory.dirty.insert(flat);
        p.equipment_dirty = true;
    }

    /// `inventory.clear()` + `clearActivePotionEffects()` + `setFireTicks(0)`
    /// (`MeetupsGame.resetPlayer` shape — vitals handled separately).
    pub fn clear_player(&mut self, player: Uuid) {
        let Some(eid) = self.eid(player) else { return };
        {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return;
            };
            for s in p.inventory.slots.iter_mut() {
                *s = mc_protocol::item::Slot(None);
            }
            p.inventory.dirty.extend(0usize..46);
            p.inventory.carried = mc_protocol::item::Slot(None);
            p.equipment_dirty = true;
            p.fire_ticks = 0;
            p.shared_flag_bits &= !beichen_player::shared_flags::ON_FIRE;
            p.meta_dirty = true;
            // `inventory.dirty` is flushed once by `player_tick` this tick —
            // an immediate sync here doubled with the kit give's (see
            // `give_item`).
        }
        self.server.clear_player_effects(eid);
    }

    /// `setMaxHealth` — `minecraft:max_health` base + `update_attributes`.
    /// `refresh_attributes` rebuilds the map from equipment/effects, so a
    /// direct base-value set + packet is the durable path.
    pub fn set_max_health(&mut self, player: Uuid, value: f64) {
        let Some(eid) = self.eid(player) else { return };
        set_attribute_base(self.server, eid, "max_health", value);
    }

    /// `SCALE` attribute (`health_to_size` / class passives).
    pub fn set_scale(&mut self, player: Uuid, scale: f64) {
        let Some(eid) = self.eid(player) else { return };
        set_attribute_base(self.server, eid, "scale", scale);
    }

    /// `LivingEntity.setHealth` clamped to `max_health` — with CraftBukkit's
    /// kill on the zero write: `CraftLivingEntity.setHealth` writes the health
    /// first and then, when it is exactly 0, runs
    /// `this.getHandle().die(this.getHandle().damageSources().generic())`
    /// (Paper `paper-server/src/main/java/org/bukkit/craftbukkit/entity/CraftLivingEntity`),
    /// vanilla `LivingEntity.die` (`LivingEntity`).
    /// The Java plugins rely on it: `BloodDiamondsScen` and
    /// `RiskyBatsScen` write `setHealth(max(0, health - cost))` and the
    /// zero write must kill through the normal death pipeline — drops, the
    /// death event, elimination.
    ///
    /// An out-of-range request is refused before anything is written, never
    /// clamped into a death: `CraftLivingEntity.setHealth` runs
    /// `Preconditions.checkArgument(health >= 0 && health <= this.getMaxHealth())`,
    /// and its `health == 0` die test sees the value that passed
    /// that check. The check runs on the f64 the WIT boundary carried, before
    /// the lossy `(float)` narrowing: a finite non-negative double passes, so
    /// NaN and both infinities are refused. The upper end keeps the port's
    /// pre-existing clamp.
    ///
    /// The `!p.dead` guard is the port's own, deviating in the safe
    /// direction: Paper's `ServerPlayer.die` guard is only `isRemoved()`
    /// (`.paper/paper-server/patches/sources/ServerPlayer`),
    /// so Java would re-run the whole death sequence (second death screen,
    /// second `PlayerDeathEvent`) on a repeated zero write; the port's `dead`
    /// flag is the killing blow (`LivingEntity`), so the
    /// repeated write stays a plain write.
    pub fn set_health(&mut self, player: Uuid, value: f64) {
        // Validate the value the WIT boundary was handed, not its f32
        // narrowing: `-1e-50` rounds to `-0.0` (which passes `>= 0.0`) and
        // `1e-50` to `0.0` (which would read as an explicit zero write and
        // kill). Java's `Preconditions.checkArgument(health >= 0 …)` and its
        // `health == 0` die test both see the double, before
        // `setHealth((float) health)` (`CraftLivingEntity`).
        if !value.is_finite() || value < 0.0 {
            return;
        }
        let requested = value as f32;
        let Some(eid) = self.eid(player) else { return };
        let dies = {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return;
            };
            let max = p.attributes.value("max_health").max(0.0) as f32;
            p.health = requested.min(max);
            p.meta_dirty = true;
            p.sync_health();
            value == 0.0 && !p.dead
        };
        if dies {
            self.server.kill_player_generic(eid);
        }
    }

    /// `setFoodLevel` + `setSaturation` (`LobbyManager.applyLobbyState` uses
    /// saturation 20; round setup 5 — both feed the same vanilla fields, so
    /// the authoritative `food_data` must follow, or starvation heals/damage
    /// diverge from the client's hunger bar).
    pub fn set_food(&mut self, player: Uuid, level: i32, saturation: f32) {
        let (food, saturation) = plugin_food(level, saturation);
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.food = food;
        p.saturation = saturation;
        p.food_data.food_level = p.food;
        p.food_data.saturation_level = p.saturation;
        p.sync_health();
    }

    /// `addPotionEffect` — registry lookup → `MobEffectInstance` → apply.
    pub fn apply_effect(&mut self, player: Uuid, effect: EffectSpec) {
        let Some(eid) = self.eid(player) else { return };
        let name = effect
            .effect
            .strip_prefix("minecraft:")
            .unwrap_or(&effect.effect);
        let Some(def) = mc_rules::effects::MobEffect::from_name(name) else {
            tracing::warn!("[{}]: unknown effect '{}'", self.plugin, effect.effect);
            return;
        };
        let mut inst = mc_rules::effects::MobEffectInstance::new(def, effect.duration_ticks);
        inst.amplifier = effect.amplifier;
        inst.ambient = effect.ambient;
        inst.visible = effect.show_particles;
        // The WIT spec carries the icon flag (`EffectSpec.show_icon`,
        // `PotionEffect.hasIcon`); `MobEffectInstance::new` defaults it to true,
        // so it has to be written or a caller's `icon=false` is silently lost.
        inst.show_icon = effect.show_icon;
        self.server.apply_player_effect(eid, inst);
    }

    /// `removePotionEffect` by mob-effect registry name.
    pub fn clear_effect(&mut self, player: Uuid, effect: &str) {
        let Some(eid) = self.eid(player) else { return };
        self.server.remove_player_effect(eid, effect_id(effect));
    }

    /// `giveExpLevels` — level delta (negative allowed).
    pub fn add_xp_levels(&mut self, player: Uuid, levels: i32) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        let (level, progress, total) =
            apply_xp_levels_delta(p.xp_level, p.xp_progress, p.xp_total, levels);
        p.xp_level = level;
        p.xp_progress = progress;
        p.xp_total = total;
        p.sync_xp();
    }

    /// `setRespawnLocation` → `Player.respawn_point` (`health::respawn`
    /// resolves it through `findRespawnPositionAndUseSpawnBlock`). The mode
    /// API has no dimension/angle, so the player's current level and yaw
    /// stand in; `forced = true` matches `/spawnpoint`
    /// (`SetSpawnCommand`) — the config survives a non-spawnable
    /// block at the arena spawn.
    pub fn set_respawn_point(&mut self, player: Uuid, pos: BlockPos) {
        let Some(eid) = self.eid(player) else { return };
        let pending = pending_player_move(&self.server.effects_mut().cross_level, eid);
        let Some((dimension, y_rot)) = self
            .server
            .players().players
            .get(&eid)
            .map(|p| {
                let (lvl, yaw) = pending.unwrap_or((p.level, p.y_rot));
                (self.server.level(lvl).dimension.to_string(), yaw)
            })
        else {
            return;
        };
        if let Some(p) = self.server.players_mut().players.get_mut(&eid) {
            p.respawn_point = Some(beichen_player::RespawnConfig {
                pos,
                dimension,
                angle: y_rot,
                pitch: 0.0,
                forced: true,
            });
        }
    }

    /// `Player.spigot().respawn()` / the vanilla `ServerPlayer` respawn
    /// (`PlayerList.respawn`, `PlayerList`). False, changing nothing,
    /// when the player is not dead or not online.
    ///
    /// A Bukkit respawn fires `PlayerRespawnEvent`, which re-applies the mode's
    /// respawn shape and every scenario's respawn state (Random Size, Health to
    /// Size, Superheroes). [`health::respawn_killed`] is the one death-respawn
    /// path shared with the client's `PERFORM_RESPAWN` and the immediate-respawn
    /// compatibility branch: hook first, then the vanilla state reset. Inside a
    /// guest call the game slot holds the capture proxy (`plugins/mod.rs`
    /// `window_once`), so the hook reaches the guests once the call returns —
    /// `SecondLifeScen.revivePlayer`'s `player.spigot().respawn()`
    /// (`SecondLifeScen`).
    pub fn respawn_player(&mut self, player: Uuid) -> bool {
        let Some(eid) = self.eid(player) else {
            return false;
        };
        self.server.respawn_killed_player(eid)
    }

    /// `player.setVelocity` (Paper `CraftPlayer.setVelocity`): delta + `hurt_marked` + `velocity_sync`, so the
    /// tracker pass's velocity tail sends the motion to the player and its viewers (`ServerEntity`).
    pub fn set_velocity(&mut self, player: Uuid, velocity: Vec3) {
        // `Entity.setDeltaMovement(Vec3)` ignores a non-finite vector (`Entity`): the delta, the hurt mark
        // and the velocity sync all stay as they were.
        if !super::finite3(velocity) {
            return;
        }
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.delta = velocity;
        p.hurt_marked = true;
        // `CraftPlayer.setVelocity` (Paper) sets `hurtMarked`, which is vanilla `markHurt` → `syncVelocity`
        // (`Entity`). The tracker pass's tail sends it to the player and the viewers (`ServerEntity`).
        p.velocity_sync = true;
    }

    /// `setFireTicks` — `Entity.fireTicks` + shared-flag bit.
    pub fn set_fire_ticks(&mut self, player: Uuid, ticks: i32) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.fire_ticks = ticks;
        if ticks > 0 {
            p.shared_flag_bits |= beichen_player::shared_flags::ON_FIRE;
        } else {
            p.shared_flag_bits &= !beichen_player::shared_flags::ON_FIRE;
        }
        p.meta_dirty = true;
    }

    /// `Player.kick` — queue the terminal disconnect and let `Disconnected`
    /// run the normal removal. A WIT host call can run from `PlayerJoin`,
    /// `PlayerMove`, or a scheduler task while the plugin game owns the hook;
    /// removing here deletes the player before those callers resume.
    ///
    /// `ServerCommonPacketListenerImpl.disconnect` sends the terminal packet,
    /// closes the connection, and schedules `handleDisconnection`
    /// (`ServerCommonPacketListenerImpl`, `Connection`).
    pub fn kick(&mut self, player: Uuid, reason: &Text) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players().players.get(&eid) else { return };
        let msg = crate::api::plain(reason);
        // `ConnExt::disconnect` queues the terminal packet and now cancels the
        // writer, so the connection task ends even when the peer stopped
        // reading; `NetEvent::Disconnected` then runs the normal removal on
        // the following tick (`ServerGamePacketListenerImpl`).
        // Removing here would delete the player inside a `PlayerJoin`/
        // `PlayerMove` guest call, before its caller resumes.
        p.conn.disconnect(&msg);
    }

    /// Generic attribute base write (`step_height`, reach ranges, `scale`…).
    pub fn set_attribute(&mut self, player: Uuid, attribute: &str, value: f64) {
        let Some(eid) = self.eid(player) else { return };
        set_attribute_base(self.server, eid, attribute, value);
    }

    /// `AttributeHelper.resetAttribute(player, attribute)` — resets the base value
    /// to its supplier default and clears all modifiers (`AttributeInstance.removeModifiers`).
    /// False for an unknown attribute or one the player does not carry.
    pub fn reset_attribute(&mut self, player: Uuid, attribute: &str) -> bool {
        let Some(def) = mc_rules::attributes::by_name(attribute) else {
            return false;
        };
        let Some(eid) = self.eid(player) else {
            return false;
        };
        let snap = {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return false;
            };
            let Some(pos) = p
                .attributes
                .instances()
                .iter()
                .position(|i| i.def.name == def.name)
            else {
                return false;
            };
            let inst = &mut p.attributes.instances_mut()[pos];
            inst.remove_all_modifiers();
            let base = inst.supplier_base();
            inst.set_base_value(base);
            let snap = beichen_state::hooks::attribute_snapshot(inst);
            p.attributes.mark_dirty_masks(def);
            snap
        };
        clamp_vital_attribute_caps(self.server, eid, def.name);
        send_attribute_snapshot(self.server, eid, snap);
        true
    }

    /// `teleportAsync` + facing — same path as `teleport` plus yaw/pitch.
    pub fn teleport_facing(&mut self, player: Uuid, pos: Vec3, yaw_deg: f32, pitch_deg: f32) {
        // Paper `Location.checkFinite`: a NaN or infinite position or angle is refused, so the NaN is never stored as the
        // player's position and anchors, sent to the client or saved (see [`super::plugin_location`]).
        let Some((pos, yaw_deg, pitch_deg)) = super::plugin_location(pos, yaw_deg, pitch_deg) else {
            return;
        };
        if let Some(eid) = self.eid(player) {
            let lvl = self.server.player_level(eid);
            self.server
                .teleport_player(eid, lvl, pos, yaw_deg, pitch_deg);
        }
    }

    /// `getNearbyEntities` (players only) — golem hammer target set.
    pub fn players_within(&mut self, center: Vec3, radius: f64, exclude: Uuid) -> Vec<Uuid> {
        self.server
            .players().players
            .values()
            .filter(|p| {
                p.identity.uuid != exclude
                    && !p.dead
                    && (p.pos.x - center.x).powi(2)
                        + (p.pos.y - center.y).powi(2)
                        + (p.pos.z - center.z).powi(2)
                        <= radius * radius
            })
            .map(|p| p.identity.uuid)
            .collect()
    }

    /// `player.damage(amount)` — plain generic source through `hurt_player`
    /// so the death pipeline (`die` → `on_death_ctx`) still fires.
    pub fn damage(&mut self, player: Uuid, amount: f32) {
        // `Player.hurt` with NaN subtracts NaN from the health, which is then NaN for good; a non-finite amount has no meaning.
        if !amount.is_finite() {
            return;
        }
        let Some(eid) = self.eid(player) else { return };
        self.server.hurt_player_generic(eid, amount);
    }

    /// `player.set-chat-name`: the plugin's chat identity, stored on
    /// the player record (`Player::chat_name`) for `GameMode::chat_name` to
    /// answer. `None` restores the profile name. Last writer wins: the guest
    /// that delivered the line published its answer just before.
    pub fn set_chat_name(&mut self, player: Uuid, name: Option<&Text>) {
        let Some(eid) = self.eid(player) else { return };
        if let Some(p) = self.server.players_mut().players.get_mut(&eid) {
            p.chat_name = name.cloned();
        }
    }

    /// `Player::chat_name`: the chat-name answer the guest published with `set-chat-name`.
    pub fn chat_name(&self, player: Uuid) -> Option<Text> {
        let eid = self.eid(player)?;
        self.server.players().players.get(&eid)?.chat_name.clone()
    }

    /// AutoTeamChat's `/chat team` flag, mirrored from the `chat` guest (`Server.team_chat`).
    pub fn set_chat_team_channel(&mut self, player: Uuid, on: bool) {
        if on {
            self.server.players_mut().team_chat.insert(player);
        } else {
            self.server.players_mut().team_chat.remove(&player);
        }
    }

    /// `Player.performCommand` as `player`: runs `command` with the player's own op level and
    /// returns the lines it printed to the sender, joined with `\n`.
    pub fn perform_command(&mut self, player: Uuid, command: &str) -> String {
        let Some(eid) = self.eid(player) else { return String::new() };
        let Some(p) = self.server.players().players.get(&eid) else { return String::new() };
        let (name, op) = (p.identity.name.clone(), p.op_level);
        self.server.run_command_as(Some(eid), &name, command, op)
    }

    /// `broadcastChatMessage`'s spam count for a line a plugin delivered itself
    /// (`ServerGamePacketListenerImpl`, `detectChatRateSpam`).
    pub fn count_chat_spam(&mut self, player: Uuid) {
        if let Some(eid) = self.eid(player) {
            self.server.detect_chat_rate_spam(eid);
        }
    }

    // ------------------------------------------------------------ messaging

    /// `sendActionBar` — `set_action_bar_text`.
    pub fn send_action_bar(&mut self, player: Uuid, message: &Text) {
        self.send_to(
            player,
            mc_protocol::packets::play_clientbound_ui::SetActionBarText::ID,
            &mc_protocol::packets::play_clientbound_ui::SetActionBarText {
                text: message.clone(),
            },
        );
    }

    /// `Title` — animation + title + subtitle packet triple.
    pub fn send_title(&mut self, player: Uuid, title: TitleSpec) {
        use mc_protocol::packets::play_clientbound_ui as cbui;
        self.send_to(
            player,
            cbui::SetTitlesAnimation::ID,
            &cbui::SetTitlesAnimation {
                fade_in: title.fade_in_ticks,
                stay: title.stay_ticks,
                fade_out: title.fade_out_ticks,
            },
        );
        self.send_to(
            player,
            cbui::SetTitleText::ID,
            &cbui::SetTitleText {
                text: title.title.clone(),
            },
        );
        if !crate::api::plain(&title.subtitle).is_empty() {
            self.send_to(
                player,
                cbui::SetSubtitleText::ID,
                &cbui::SetSubtitleText {
                    text: title.subtitle.clone(),
                },
            );
        }
    }

    // --------------------------------------------- 0.2 inventory carry-over

    /// `Inventory.removeItem` for an exact count — remove up to `count`
    /// stacks' worth of `item` (bare or namespaced name), returning how
    /// many items were actually removed.
    pub fn remove_item_count(&mut self, player: Uuid, item: &str, count: i32) -> i32 {
        let Some(eid) = self.eid(player) else {
            return 0;
        };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return 0;
        };
        let target = mc_data::item::Item::from_name(item);
        let want = count.max(0);
        let mut removed = 0;
        for s in p.inventory.slots.iter_mut() {
            if removed >= want {
                break;
            }
            let Some(st) = &mut s.0 else { continue };
            let matched = match target {
                Some(t) => st.item == t,
                None => {
                    let n = st.item.name();
                    n == item
                        || (n.len() > item.len()
                            && n.as_bytes()[n.len() - item.len() - 1] == b':'
                            && n.ends_with(item))
                }
            };
            if !matched {
                continue;
            }
            let take = (st.count).min(want - removed);
            st.count -= take;
            removed += take;
            if st.count <= 0 {
                *s = mc_protocol::item::Slot(None);
            }
        }
        if removed > 0 {
            p.inventory.dirty.extend(0usize..46);
            p.equipment_dirty = true;
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        }
        removed
    }

    /// `player.teleport(location)` into `to`, Bukkit's cross-world teleport. A
    /// same-level move happens at once; a dimension change queues
    /// `CrossLevelOp::MovePlayer`, drained by the cross-level system (the UHC
    /// host's `teleport_in`). False when the player is offline.
    pub fn teleport_in(
        &mut self,
        player: Uuid,
        to: LevelId,
        pos: Vec3,
        yaw: f32,
        pitch: f32,
    ) -> bool {
        // Paper `Location.checkFinite`: a non-finite position or angle is refused (see [`super::plugin_location`]).
        let Some((pos, yaw, pitch)) = super::plugin_location(pos, yaw, pitch) else {
            return false;
        };
        let Some(eid) = self.eid(player) else {
            return false;
        };
        // Supersede any earlier queued cross-level move for this player in the
        // same tick so repeated `teleport_in` calls coalesce cleanly and a
        // same-tick return to `p.level` cancels the stale cross-level op.
        self.server.effects_mut().cross_level.retain(|op| {
            !matches!(
                op,
                beichen_state::level::CrossLevelOp::MovePlayer { eid: op_eid, .. } if *op_eid == eid
            )
        });
        if self.server.player_level(eid) == to {
            self.server.teleport_player(eid, to, pos, yaw, pitch);
        } else {
            self.server
                .effects_mut()
                .cross_level
                .push(beichen_state::level::CrossLevelOp::MovePlayer {
                    eid,
                    to,
                    pos,
                    yaw,
                    pitch,
                });
        }
        true
    }

    /// `player.setFallDistance(distance)`.
    pub fn set_fall_distance(&mut self, player: Uuid, distance: f64) {
        // A NaN fall distance is saved (`fall_distance`) and disables fall damage for good; an infinite one kills on the
        // next landing. Neither has a meaning, so the write is refused.
        if !distance.is_finite() {
            return;
        }
        let Some(eid) = self.eid(player) else { return };
        if let Some(p) = self.server.players_mut().players.get_mut(&eid) {
            p.fall_distance = distance;
        }
    }

    /// `player.setAbsorptionAmount(amount)`: a negative amount is stored as 0,
    /// and the absorption metadata is queued for the trackers.
    pub fn set_absorption(&mut self, player: Uuid, amount: f32) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.absorption = amount.max(0.0);
        p.sync_meta_absorption();
    }

    /// `setAllowFlight` + `setFlying` + `setFlySpeed` (`fly_speed` in Bukkit's
    /// scale). `flying` is clamped to `allow`, and the abilities packet is
    /// re-sent.
    pub fn set_flight(&mut self, player: Uuid, allow: bool, flying: bool, fly_speed: f32) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.may_fly = Some(allow);
        p.is_flying = flying && allow;
        p.fly_speed = plugin_fly_speed(fly_speed);
        p.update_abilities();
    }

    /// `player.setStatistic(statistic, value)`. A typed statistic is
    /// `"<category>:<entry>"`; anything else is a custom statistic id. The
    /// difference goes through `statistics::award_stat`, which keeps the
    /// scoreboard criteria in step with the counter.
    pub fn set_statistic(&mut self, player: Uuid, name: &str, value: i32) {
        let Some(eid) = self.eid(player) else { return };
        let (category, entry) = match name.split_once(CATEGORY_SEP).and_then(|(cat, entry)| {
            StatCategory::by_name(cat)
                .filter(|c| *c != StatCategory::CUSTOM)
                .map(|c| (c, entry))
        }) {
            Some(typed) => typed,
            None => (StatCategory::CUSTOM, name),
        };
        let Some(current) = self.server.players().players.get(&eid).map(|p| {
            if category == StatCategory::CUSTOM {
                p.stats.get(entry)
            } else {
                p.stats.get_stat(category, entry)
            }
        }) else {
            return;
        };
        self.server.award_stat(
            eid,
            category,
            entry,
            value.saturating_sub(current),
        );
    }

    /// `setItemOnCursor`: writes the open menu's carried slot when a menu is
    /// open, else the inventory cursor, then sends the carried diff.
    pub fn set_cursor_stack(&mut self, player: Uuid, stack: Option<ItemStack>) {
        let Some(eid) = self.eid(player) else { return };
        {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return;
            };
            match p.open_menu.as_mut() {
                Some(m) => m.carried = Slot(stack),
                None => p.inventory.carried = Slot(stack),
            }
        }
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
    }

    /// R-NEW-WasmSuiteMisc — `AbstractContainerMenu.getSlot(raw).set(stack)`
    /// for a slot the menu itself owns (`menu::Backing::Local`): the
    /// grindstone's two inputs and its result
    /// (`GrindstoneExploitListener.clearGrinder`). Marks the menu's
    /// inputs dirty and pushes the slot diff, the same tail the compiled
    /// adapter relies on. Returns whether the slot was written; false when no
    /// menu is open, the index is out of range, or the slot backs a player
    /// inventory index (use `inventory.set-item` for those).
    pub fn set_open_menu_slot(
        &mut self,
        player: Uuid,
        slot: usize,
        stack: Option<ItemStack>,
    ) -> bool {
        let Some(eid) = self.eid(player) else {
            return false;
        };
        // A plugin team holder (`TeamInventory`): refresh from the store before the write and write through
        // after, as `gui.set-item` does, so the next per-tick refresh cannot drop the slot. A no-op for any other menu.
        crate::team_inventory_sync(self.server, eid, true);
        {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return false;
            };
            let Some(menu) = p.open_menu.as_mut() else {
                return false;
            };
            if slot >= menu.slots.len()
                || !matches!(menu.slots[slot].backing, beichen_menu::Backing::Local(_))
            {
                return false;
            }
            beichen_menu::slot_set(
                menu,
                &mut p.inventory,
                slot,
                stack.unwrap_or(ItemStack {
                    item: mc_data::item::Item::AIR,
                    count: 0,
                    patch: Default::default(),
                }),
            );
            menu.inputs_dirty = true;
        }
        crate::team_inventory_sync(self.server, eid, false);
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        true
    }

    /// `AttributeInstance.addPermanentModifier`. False when the player has no
    /// such attribute or the modifier id is already present; on success the
    /// `UpdateAttributes` snapshot goes to the player and its trackers.
    pub fn add_attribute_modifier(
        &mut self,
        player: Uuid,
        attribute: &str,
        modifier: AttributeModifier,
    ) -> bool {
        let Some(eid) = self.eid(player) else {
            return false;
        };
        let Some(def) = mc_rules::attributes::by_name(attribute) else {
            return false;
        };
        let snap = self.server.players_mut().players.get_mut(&eid).and_then(|p| {
            let inst = p
                .attributes
                .instances_mut()
                .iter_mut()
                .find(|i| i.def.name == def.name)?;
            inst.add_permanent_modifier(modifier)
                .then(|| beichen_state::hooks::attribute_snapshot(inst))
        });
        let Some(snap) = snap else { return false };
        send_attribute_snapshot(self.server, eid, snap);
        true
    }

    /// `AttributeInstance.removeModifier(id)`. False when the attribute or the
    /// modifier is absent; on success the snapshot is sent as for `add`.
    pub fn remove_attribute_modifier(&mut self, player: Uuid, attribute: &str, id: &str) -> bool {
        let Some(eid) = self.eid(player) else {
            return false;
        };
        let Some(def) = mc_rules::attributes::by_name(attribute) else {
            return false;
        };
        let snap = self.server.players_mut().players.get_mut(&eid).and_then(|p| {
            let inst = p
                .attributes
                .instances_mut()
                .iter_mut()
                .find(|i| i.def.name == def.name)?;
            inst.remove_modifier(id)
                .then(|| beichen_state::hooks::attribute_snapshot(inst))
        });
        let Some(snap) = snap else { return false };
        send_attribute_snapshot(self.server, eid, snap);
        true
    }

    /// `player.setCooldown(group, ticks)`: the `ItemCooldowns` entry and the
    /// `ClientboundCooldown` packet. An invalid group identifier or an offline
    /// player does nothing.
    pub fn set_item_cooldown(&mut self, player: Uuid, group: &str, ticks: i32) {
        let Some(eid) = self.eid(player) else { return };
        if group.parse::<mc_protocol::Identifier>().is_err() {
            return;
        }
        self.server.add_item_cooldown( eid, group.to_string(), ticks.max(0));
    }
}

/// `setFoodLevel` + `setSaturation` values from WIT, clamped to the vanilla
/// ranges with NaN mapped to the lower bound (`f32::clamp` would keep NaN).
fn plugin_food(level: i32, saturation: f32) -> (i32, f32) {
    let food = level.clamp(0, 20);
    (food, mc_rules::mth::clamp_finite(saturation, 0.0, food as f32))
}

/// Bukkit's `setFlySpeed` scale is `[-1, 1]`; the player field is half that.
fn plugin_fly_speed(value: f32) -> f32 {
    mc_rules::mth::clamp_finite(value, -1.0, 1.0) / 2.0
}

/// Clamp current health/absorption after modifying `max_health`/`max_absorption`.
fn clamp_vital_attribute_caps(server: &mut dyn HostOps, eid: i32, name: &str) {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        if short == "max_health" {
            let max_h = (p.attributes.value_now("max_health") as f32).max(0.0);
            if p.health > max_h {
                p.health = max_h;
                p.meta_dirty = true;
                p.sync_health();
            }
        } else if short == "max_absorption" {
            let max_a = (p.attributes.value_now("max_absorption") as f32).max(0.0);
            if p.absorption > max_a {
                p.absorption = max_a;
                p.sync_meta_absorption();
            }
        }
    }
}

/// `set_attribute_base` + `update_attributes` — durable base-value write
/// (`refresh_attributes` rebuilds from equipment/effects and would erase a
/// bare map write).
pub fn set_attribute_base(server: &mut dyn HostOps, eid: i32, name: &str, value: f64) {
    // `AttributeInstance.setBaseValue` takes a plain `Codec.DOUBLE` from
    // WIT; NaN/Inf has no valid attribute value and would poison every
    // derived health/speed read (`setHealth`, movement).
    if !value.is_finite() {
        return;
    }
    let changed = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.attributes
            .instances_mut()
            .iter_mut()
            .find(|i| i.def.name == name || i.def.name.ends_with(name))
            .map(|inst| {
                let def = inst.def;
                inst.set_base_value(value);
                let snap = beichen_state::hooks::attribute_snapshot(inst);
                (def, snap)
            })
            .inspect(|&(def, _)| {
                p.attributes.mark_dirty_masks(def);
            })
            .map(|(_, snap)| snap)
    };
    // `LivingEntity.onAttributeUpdated` (`LivingEntity`) runs
    // on the same `onAttributeModified` edge a `setBaseValue` produces:
    // dropping `max_health` clamps the health into `[0, max]`, dropping
    // `max_absorption` clamps the absorption hearts. Without this a plugin
    // lowering `max_health` left health above the cap until the next
    // unrelated attribute rebuild happened to clamp it.
    if changed.is_some() {
        clamp_vital_attribute_caps(server, eid, name);
    }
    if let Some(snap) = changed {
        send_attribute_snapshot(server, eid, snap);
    }
}

/// Sends one attribute's `UpdateAttributes` snapshot to `eid` and its trackers.
fn send_attribute_snapshot(
    server: &mut dyn HostOps,
    eid: i32,
    snap: mc_protocol::packets::play_clientbound_world::AttributeSnapshot,
) {
    use bytes::Bytes;
    use mc_protocol::Encode;
    use mc_protocol::packets::play_clientbound_world as wp;

    let mut body = Vec::with_capacity(48);
    wp::UpdateAttributes {
        entity_id: eid,
        attributes: vec![snap],
    }
    .encode(&mut body);
    server.send_entity_packet_to_trackers(
        eid,
        wp::UpdateAttributes::ID,
        Bytes::from(body),
        true,
    );
}

pub use beichen_state::permissions::{PermDefault, permission_verdict};

#[cfg(test)]
mod tests {
    use super::{ApiR, PermDefault, permission_verdict, plugin_fly_speed, plugin_food};

    /// WIT carries raw f32/f64: every float reaching player state must be
    /// finite, and `f32::clamp` alone is not (`NaN.clamp` is NaN).
    #[test]
    fn wit_float_setters_never_store_nonfinite_values() {
        for saturation in [f32::NAN, f32::NEG_INFINITY, -1.0, f32::INFINITY, 99.0] {
            for level in [-5, 0, 10, 20, 99] {
                let (food, saturation) = plugin_food(level, saturation);
                assert!((0..=20).contains(&food));
                assert!(saturation.is_finite());
                assert!((0.0..=food as f32).contains(&saturation));
            }
        }
        for value in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -3.0, 3.0] {
            let speed = plugin_fly_speed(value);
            assert!(speed.is_finite());
            assert!((-0.5..=0.5).contains(&speed));
        }
    }

    /// `has_permission` order: LuckPerms verdict → cache hint → plugin.yml
    /// default → op fallback.
    #[test]
    fn has_permission_prefers_luckperms_then_cache_then_op() {
        // Explicit snapshot verdicts win…
        assert!(permission_verdict(
            Some(true),
            None,
            false,
            Some(PermDefault::Op),
            false
        ));
        assert!(!permission_verdict(
            Some(false),
            None,
            false,
            Some(PermDefault::Op),
            false
        ));
        // …and outrank cache hints.
        assert!(permission_verdict(
            Some(true),
            Some(false),
            false,
            Some(PermDefault::Op),
            false
        ));
        // Cache hints fill nodes the snapshot leaves open…
        assert!(permission_verdict(None, Some(true), false, None, false));
        // …but an unknown node + non-op stays false with no hints.
        assert!(!permission_verdict(None, None, false, None, false));
        // `plugin.yml` defaults: `meetups.vote` is everyone, `default: op`
        // nodes are ops only.
        assert!(permission_verdict(
            None,
            None,
            false,
            Some(PermDefault::True),
            false
        ));
        assert!(!permission_verdict(
            None,
            None,
            false,
            Some(PermDefault::Op),
            false
        ));
        assert!(permission_verdict(
            None,
            None,
            true,
            Some(PermDefault::Op),
            false
        ));
        // The compiled-mode default for undeclared nodes is `false`, op
        // or not (GameHost::has_permission, unchanged).
        assert!(!permission_verdict(None, None, true, None, false));
        // The 0.2 Bukkit face keeps "ops have everything".
        assert!(permission_verdict(None, None, true, None, true));
        assert!(!permission_verdict(None, None, false, None, true));
        assert!(!permission_verdict(
            None,
            None,
            true,
            Some(PermDefault::False),
            true
        ));
    }

    /// S14 — `raycast_block`'s distance clamp: an infinite or huge request
    /// reaches the finite cap (the march is bounded: 256 / 0.25 = 1024
    /// steps), NaN and negative distances refuse the march outright.
    #[test]
    fn raycast_distance_is_bounded() {
        assert_eq!(ApiR::bounded_reach(f64::INFINITY), Some(256.0));
        assert_eq!(ApiR::bounded_reach(1.0e300), Some(256.0));
        assert_eq!(ApiR::bounded_reach(5.0), Some(5.0));
        assert_eq!(ApiR::bounded_reach(f64::NAN), None);
        assert_eq!(ApiR::bounded_reach(-1.0), None);
    }

    /// Regression: `teleport_in` queues `CrossLevelOp::MovePlayer` for Phase 10,
    /// so same-tick `set_respawn_point` / `teleport` must resolve the latest
    /// queued destination level instead of the player's stale pre-transition level.
    #[test]
    fn pending_player_move_resolves_latest_queued_destination_level() {
        use super::pending_player_move;
        use beichen_state::level::{CrossLevelOp, LevelId};
        use mc_data::math::Vec3;

        let overworld = LevelId(0);
        let duels = LevelId(3);
        let nether = LevelId(1);
        let ops = vec![
            CrossLevelOp::MovePlayer {
                eid: 7,
                to: duels,
                pos: Vec3::new(1024.5, 101.0, 7.5),
                yaw: 180.0,
                pitch: 0.0,
            },
            CrossLevelOp::MovePlayer {
                eid: 99,
                to: nether,
                pos: Vec3::ZERO,
                yaw: 45.0,
                pitch: 0.0,
            },
            CrossLevelOp::MovePlayer {
                eid: 7,
                to: overworld,
                pos: Vec3::new(600.5, 64.0, 5400.5),
                yaw: 90.0,
                pitch: 0.0,
            },
        ];

        assert_eq!(pending_player_move(&ops, 7), Some((overworld, 90.0)));
        assert_eq!(pending_player_move(&ops, 99), Some((nether, 45.0)));
        assert_eq!(pending_player_move(&ops, 123), None);
    }
}

// ---------------------------------------------------------------------------
// WIT `player` interface
// ---------------------------------------------------------------------------

fn wit_gamemode(m: wt::GameMode) -> RustGameMode {
    match m {
        wt::GameMode::Survival => RustGameMode::Survival,
        wt::GameMode::Creative => RustGameMode::Creative,
        wt::GameMode::Adventure => RustGameMode::Adventure,
        wt::GameMode::Spectator => RustGameMode::Spectator,
    }
}

fn wit_effect(e: wt::EffectSpec) -> EffectSpec {
    EffectSpec {
        effect: e.effect,
        duration_ticks: e.duration_ticks,
        amplifier: e.amplifier,
        ambient: e.ambient,
        show_particles: e.show_particles,
        show_icon: e.show_icon,
    }
}

fn wit_vec(v: wt::Vec3) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn wit_pos(p: wt::BlockPos) -> BlockPos {
    BlockPos::new(p.x, p.y, p.z)
}

fn wit_out_vec(v: Vec3) -> wt::Vec3 {
    wt::Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    }
}

fn wit_attribute_op(op: wt::AttributeOperation) -> mc_rules::attributes::ModifierOp {
    use mc_rules::attributes::ModifierOp;
    match op {
        wt::AttributeOperation::AddValue => ModifierOp::AddValue,
        wt::AttributeOperation::AddMultipliedBase => ModifierOp::AddMultipliedBase,
        wt::AttributeOperation::AddMultipliedTotal => ModifierOp::AddMultipliedTotal,
    }
}

impl wit::player::Host for ServerCtx {
    fn online_players(&mut self) -> R<Vec<wt::PlayerSnapshot>> {
        let _pc = beichen_plugin_host::stats::clock();
        let out = {
            let host_node = std::sync::Arc::clone(&self.host_perm_node);
            let staff_node = std::sync::Arc::clone(&self.staff_perm_node);
            let api = self.api()?;
            api.r().online_players_wit(&host_node, &staff_node)
        };
        beichen_plugin_host::stats::import(&self.plugin, "online_players", _pc);
        Ok(out)
    }

    fn explicit_permission(&mut self, player: wt::PlayerId, node: String) -> R<Option<bool>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().explicit_permission(uuid, &node))
    }

    fn op_level(&mut self, player: wt::PlayerId) -> R<u8> {
        let api = self.api()?;
        Ok(super::super::ctx::eid_by_any(api.server, &player)
            .and_then(|(eid, _)| api.server.players().players.get(&eid))
            .map_or(0, |p| p.op_level))
    }

    fn give_item(&mut self, player: wt::PlayerId, item: String, count: u32) -> R<Result<(), String>> {
        let api = self.api()?;
        let Some((eid, _)) = super::super::ctx::eid_by_any(api.server, &player) else {
            return Ok(Err("Unknown player.".into()));
        };
        let count = i32::try_from(count).unwrap_or(i32::MAX);
        Ok(api.server.give_item(eid, &item, count).map_err(|e| e.to_string()))
    }

    fn is_op(&mut self, player: wt::PlayerId) -> R<bool> {
        let api = self.api()?;
        Ok(super::super::ctx::eid_by_any(api.server, &player)
            .and_then(|(eid, _)| api.server.players().players.get(&eid))
            .is_some_and(|p| p.op_level > 0))
    }

    fn has_permission(&mut self, player: wt::PlayerId, node: String) -> R<bool> {
        let _pc = beichen_plugin_host::stats::clock();
        let out = {
            let api = self.api()?;
            match super::super::ctx::eid_by_any(api.server, &player) {
                Some((eid, uuid)) => {
                    let ps = api.server.players();
                    if let Some(p) = ps.players.get(&eid) {
                        let check_cache = api
                            .shared
                            .perm_cache_nonempty
                            .load(std::sync::atomic::Ordering::Relaxed);
                        let explicit_of = |n: &str| {
                            p.perms.as_ref().and_then(|pm| pm.has(n)).or_else(|| {
                                if check_cache {
                                    crate::ctx::permission_hint(&api.shared.perm_cache, uuid, n)
                                } else {
                                    None
                                }
                            })
                        };
                        beichen_state::permissions::permission_verdict_inherited(
                            &node,
                            explicit_of(&node),
                            &explicit_of,
                            &api.shared.perm_inheritance,
                            p.op_level > 0,
                            api.shared.perm_defaults.get(&node).copied(),
                            false,
                        )
                    } else {
                        false
                    }
                }
                None => false,
            }
        };
        beichen_plugin_host::stats::import(&self.plugin, "has_permission", _pc);
        Ok(out)
    }

    fn primary_group(&mut self, player: wt::PlayerId) -> R<Option<String>> {
        let api = self.api()?;
        Ok(super::super::ctx::eid_by_any(api.server, &player)
            .and_then(|(eid, _)| api.server.players().players.get(&eid))
            .and_then(|p| p.perms.as_deref())
            .map(|perms| perms.primary_group.clone()))
    }

    fn teleport(&mut self, player: wt::PlayerId, to: wt::Location) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        // One WIT function serves `GameHost::teleport` and `teleport_facing`
        // — the location's yaw/pitch reset the view.
        api.teleport_facing(uuid, wit_vec(to.pos), to.yaw, to.pitch);
        Ok(())
    }

    fn set_game_mode(&mut self, player: wt::PlayerId, mode: wt::GameMode) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_gamemode(uuid, wit_gamemode(mode));
        Ok(())
    }

    fn clear_player(&mut self, player: wt::PlayerId) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.clear_player(uuid);
        Ok(())
    }

    fn set_max_health(&mut self, player: wt::PlayerId, value: f64) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_max_health(uuid, value);
        Ok(())
    }

    fn set_scale(&mut self, player: wt::PlayerId, scale: f64) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_scale(uuid, scale);
        Ok(())
    }

    fn set_health(&mut self, player: wt::PlayerId, value: f64) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_health(uuid, value);
        Ok(())
    }

    fn set_food(&mut self, player: wt::PlayerId, level: i32, saturation: f32) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_food(uuid, level, saturation);
        Ok(())
    }

    fn add_potion_effect(&mut self, player: wt::PlayerId, effect: wt::EffectSpec) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.apply_effect(uuid, wit_effect(effect));
        Ok(())
    }

    fn remove_potion_effect(&mut self, player: wt::PlayerId, effect: String) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.clear_effect(uuid, &effect);
        Ok(())
    }

    fn has_effect(&mut self, player: wt::PlayerId, effect: String) -> R<Option<(i32, i32)>> {
        let _pc = beichen_plugin_host::stats::clock();
        let out = {
            let api = self.api()?;
            match uuid_by_any(api.server, &player) {
                Some(uuid) => api.r().has_effect(uuid, &effect),
                None => None,
            }
        };
        beichen_plugin_host::stats::import(&self.plugin, "has_effect", _pc);
        Ok(out)
    }

    fn xp_level(&mut self, player: wt::PlayerId) -> R<i32> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        Ok(api.r().xp_level(uuid))
    }

    fn give_exp_levels(&mut self, player: wt::PlayerId, levels: i32) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.add_xp_levels(uuid, levels);
        Ok(())
    }

    fn set_respawn_location(&mut self, player: wt::PlayerId, pos: wt::BlockPos) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_respawn_point(uuid, wit_pos(pos));
        Ok(())
    }

    fn set_velocity(&mut self, player: wt::PlayerId, velocity: wt::Vec3) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_velocity(uuid, wit_vec(velocity));
        Ok(())
    }

    fn set_fire_ticks(&mut self, player: wt::PlayerId, ticks: i32) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_fire_ticks(uuid, ticks);
        Ok(())
    }

    fn kick(&mut self, player: wt::PlayerId, reason: wt::Text) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let reason = json_text(&reason);
        api.kick(uuid, &reason);
        Ok(())
    }

    fn set_attribute(&mut self, player: wt::PlayerId, attribute: String, value: f64) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_attribute(uuid, &attribute, value);
        Ok(())
    }

    /// `AttributeHelper.resetAttribute`: the attribute's base value back to its
    /// vanilla default. False for an unknown player or an attribute the player
    /// does not carry, which changes nothing.
    fn reset_attribute(&mut self, player: wt::PlayerId, attribute: String) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        Ok(api.reset_attribute(uuid, &attribute))
    }

    fn players_within(
        &mut self,
        center: wt::Vec3,
        radius: f64,
        exclude: wt::PlayerId,
    ) -> R<Vec<wt::PlayerId>> {
        let mut api = self.api()?;
        let exclude = uuid_by_any(api.server, &exclude).unwrap_or(Uuid::nil());
        Ok(api
            .players_within(wit_vec(center), radius, exclude)
            .iter()
            .map(|u| u.to_string())
            .collect())
    }

    fn get_target_block_exact(
        &mut self,
        player: wt::PlayerId,
        max_dist: f64,
    ) -> R<Option<wt::BlockPos>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().raycast_block(uuid, max_dist).map(|p| wt::BlockPos {
            x: p.x,
            y: p.y,
            z: p.z,
        }))
    }

    fn damage(&mut self, player: wt::PlayerId, amount: f32) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.damage(uuid, amount);
        Ok(())
    }

    /// The guest's `chat_name` override, stored on the
    /// player record; the bridge reads it back on the next chat delivery.
    fn set_chat_name(&mut self, player: wt::PlayerId, name: Option<wt::Text>) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let text = name.as_deref().map(json_text);
        api.set_chat_name(uuid, text.as_ref());
        Ok(())
    }

    fn set_advancement_name(&mut self, player: wt::PlayerId, name: Option<wt::Text>) -> R<()> {
        let guest = self.plugin.to_string();
        let api = self.api()?;
        if let Some((eid, _)) = super::super::ctx::player_by_any(api.server, &player)
            && let Some(p) = api.server.players_mut().players.get_mut(&eid)
        {
            p.advancement_guest = name.as_ref().map(|_| guest);
            p.advancement_name = name.as_deref().map(json_text);
        }
        Ok(())
    }

    /// The chat-name answer the guest published with `set-chat-name`, as JSON.
    fn chat_name(&mut self, player: wt::PlayerId) -> R<Option<String>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.chat_name(uuid).map(|t| text_to_json(&t)))
    }
    fn set_chat_team_channel(&mut self, player: wt::PlayerId, on: bool) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_chat_team_channel(uuid, on);
        }
        Ok(())
    }
    fn perform_command(&mut self, player: wt::PlayerId, command: String) -> R<String> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(String::new());
        };
        Ok(api.perform_command(uuid, &command))
    }
    fn count_chat_spam(&mut self, player: wt::PlayerId) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.count_chat_spam(uuid);
        }
        Ok(())
    }
    fn send_action_bar(&mut self, player: wt::PlayerId, message: wt::Text) -> R<()> {
        let text = self.json_text_memo(&message);
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_action_bar(uuid, &text);
        Ok(())
    }

    fn send_title(&mut self, player: wt::PlayerId, title: wt::TitleSpec) -> R<()> {
        let spec = TitleSpec {
            title: self.json_text_memo(&title.title),
            subtitle: self.json_text_memo(&title.subtitle),
            fade_in_ticks: title.fade_in_ticks,
            stay_ticks: title.stay_ticks,
            fade_out_ticks: title.fade_out_ticks,
        };
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_title(uuid, spec);
        Ok(())
    }

    fn get_client_brand_name(&mut self, player: wt::PlayerId) -> R<Option<String>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().player_brand(uuid))
    }

    fn offline_player(&mut self, name: String) -> R<Option<(wt::PlayerId, String)>> {
        let api = self.api()?;
        Ok(api
            .r()
            .offline_player(&name)
            .map(|(u, n)| (u.to_string(), n)))
    }

    fn teleport_in(&mut self, player: wt::PlayerId, to: wt::Location) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        let Some(level) = level_id_for(api.server, &to.world) else {
            return Ok(false);
        };
        Ok(api.teleport_in(uuid, level, wit_vec(to.pos), to.yaw, to.pitch))
    }

    fn world_of(&mut self, player: wt::PlayerId) -> R<Option<wt::WorldId>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().world_of(uuid))
    }

    fn position(&mut self, player: wt::PlayerId) -> R<Option<wt::Location>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api
            .r()
            .position(uuid)
            .map(|(world, pos, yaw, pitch)| wt::Location {
                world,
                pos: wit_out_vec(pos),
                yaw,
                pitch,
            }))
    }

    fn velocity(&mut self, player: wt::PlayerId) -> R<Option<wt::Vec3>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().velocity(uuid).map(wit_out_vec))
    }

    fn get_fall_distance(&mut self, player: wt::PlayerId) -> R<Option<f64>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().fall_distance(uuid))
    }

    fn set_fall_distance(&mut self, player: wt::PlayerId, distance: f64) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_fall_distance(uuid, distance);
        }
        Ok(())
    }

    fn get_absorption(&mut self, player: wt::PlayerId) -> R<Option<f32>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().absorption(uuid))
    }

    fn set_absorption(&mut self, player: wt::PlayerId, amount: f32) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_absorption(uuid, amount);
        }
        Ok(())
    }

    fn get_flight(&mut self, player: wt::PlayerId) -> R<Option<wt::Flight>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api
            .r()
            .flight(uuid)
            .map(|(allow, flying, fly_speed)| wt::Flight {
                allow,
                flying,
                fly_speed,
            }))
    }

    fn set_flight(&mut self, player: wt::PlayerId, flight: wt::Flight) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_flight(uuid, flight.allow, flight.flying, flight.fly_speed);
        }
        Ok(())
    }

    fn set_statistic(&mut self, player: wt::PlayerId, name: String, value: i32) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_statistic(uuid, &name, value);
        }
        Ok(())
    }

    fn is_sneaking(&mut self, player: wt::PlayerId) -> R<bool> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        Ok(api.r().is_sneaking(uuid))
    }

    fn has_played_before(&mut self, player: wt::PlayerId) -> R<bool> {
        let api = self.api()?;
        let Ok(uuid) = Uuid::parse_str(&player) else {
            return Ok(false);
        };
        Ok(api.r().has_played_before(uuid))
    }

    fn get_cursor_stack(&mut self, player: wt::PlayerId) -> R<Option<wt::ItemStack>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api
            .r()
            .cursor_stack(uuid)
            .map(|stack| stack.as_ref().map(stack_to_bytes).unwrap_or_default()))
    }

    fn set_cursor_stack(&mut self, player: wt::PlayerId, stack: wt::ItemStack) -> R<()> {
        let mut api = self.api()?;
        // A zero-length list is air; bytes that do not decode are refused
        // rather than read as air.
        let stack = if stack.is_empty() {
            None
        } else {
            match stack_from_bytes(&stack) {
                Some(decoded) => Some(decoded),
                None => return Ok(()),
            }
        };
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_cursor_stack(uuid, stack);
        }
        Ok(())
    }

    fn count_item(&mut self, player: wt::PlayerId, item: String) -> R<i32> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        Ok(api.r().count_item(uuid, &item))
    }

    /// R-NEW-WasmSuiteMisc — `AbstractContainerMenu.getSlot(raw).set(stack)` on
    /// the player's open menu (`GrindstoneExploitListener.clearGrinder`,
    /// and the MANUAL_ZERO_XP handout). Only the menu's
    /// own grid is written; player-inventory indices go through
    /// `inventory.set-item`.
    fn set_open_menu_slot(
        &mut self,
        player: wt::PlayerId,
        slot: u32,
        stack: wt::ItemStack,
    ) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        let stack = if stack.is_empty() {
            None
        } else {
            match stack_from_bytes(&stack) {
                Some(decoded) => Some(decoded),
                None => return Ok(false),
            }
        };
        Ok(api.set_open_menu_slot(uuid, slot as usize, stack))
    }

    fn add_attribute_modifier(
        &mut self,
        player: wt::PlayerId,
        attribute: String,
        modifier: wt::AttributeModifier,
    ) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        let modifier = AttributeModifier {
            id: modifier.id,
            amount: modifier.amount,
            operation: wit_attribute_op(modifier.operation),
        };
        Ok(api.add_attribute_modifier(uuid, &attribute, modifier))
    }

    fn remove_attribute_modifier(
        &mut self,
        player: wt::PlayerId,
        attribute: String,
        id: String,
    ) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        Ok(api.remove_attribute_modifier(uuid, &attribute, &id))
    }

    /// `ClientInformation` as the client declared it (`Player#getClientOption`): the engine's copy,
    /// which `client_information` refreshes on every options resend. `None` when offline.
    fn get_client_options(&mut self, player: wt::PlayerId) -> R<Option<wt::ClientOptions>> {
        let api = self.api()?;
        let r = api.r();
        let Some(p) = r.online_player(&player) else {
            return Ok(None);
        };
        let o = p.client_options;
        Ok(Some(wt::ClientOptions {
            locale: p.locale.clone(),
            view_distance: i32::from(o.view_distance),
            chat_visibility: match o.chat_visibility {
                1 => wt::ChatVisibility::System,
                2 => wt::ChatVisibility::Hidden,
                _ => wt::ChatVisibility::Full,
            },
            chat_colors: o.chat_colors,
            skin_parts: p.model_customisation,
            main_hand: if p.main_hand == 0 { wt::MainHand::Left } else { wt::MainHand::Right },
            text_filtering: o.text_filtering,
            allow_listings: o.allows_listing,
            particle_status: match o.particle_status {
                1 => wt::ParticleStatus::Decreased,
                2 => wt::ParticleStatus::Minimal,
                _ => wt::ParticleStatus::All,
            },
        }))
    }

    /// The plugin-message channels the client registered, sorted. Empty when offline.
    fn get_plugin_channels(&mut self, player: wt::PlayerId) -> R<Vec<String>> {
        let api = self.api()?;
        Ok(api
            .r()
            .online_player(&player)
            .map(|p| p.plugin_channels.iter().cloned().collect())
            .unwrap_or_default())
    }

    /// The client's real protocol version at the edge. Behind the
    /// translating proxy the backend handshake is the proxy's own
    /// backend-facing protocol (the same for every client), so the
    /// HMAC-authenticated `beichen:client_meta` the proxy pushes after
    /// login outranks it when present; a direct connection answers its
    /// negotiated session protocol (native Bedrock wire version, else
    /// the handshake). None when offline. See
    /// `beichen_player::effective_protocol_version`.
    fn get_protocol_version(&mut self, player: wt::PlayerId) -> R<Option<i32>> {
        let api = self.api()?;
        Ok(api
            .r()
            .online_player(&player)
            .map(|p| p.effective_client_protocol_version()))
    }

    /// The host and port the client typed to reach the server. None when offline.
    fn get_connect_host(&mut self, player: wt::PlayerId) -> R<Option<wt::ConnectHost>> {
        let api = self.api()?;
        Ok(api.r().online_player(&player).map(|p| wt::ConnectHost {
            host: p.handshake.host.clone(),
            port: p.handshake.port,
        }))
    }

    /// Paper `Player#hideEntity`: see [`Api::set_entity_hidden`].
    fn hide_entity(&mut self, viewer: wt::PlayerId, entity: i32) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &viewer) else {
            return Ok(false);
        };
        Ok(api.set_entity_hidden(uuid, entity, true))
    }

    /// Paper `Player#showEntity`: see [`Api::set_entity_hidden`].
    fn show_entity(&mut self, viewer: wt::PlayerId, entity: i32) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &viewer) else {
            return Ok(false);
        };
        Ok(api.set_entity_hidden(uuid, entity, false))
    }

    /// `hide-tab-entry`: see [`Api::set_tab_hidden`].
    fn hide_tab_entry(&mut self, viewer: wt::PlayerId, subject: i32) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &viewer) else {
            return Ok(false);
        };
        Ok(api.set_tab_hidden(uuid, subject, true))
    }

    /// `show-tab-entry`: see [`Api::set_tab_hidden`].
    fn show_tab_entry(&mut self, viewer: wt::PlayerId, subject: i32) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &viewer) else {
            return Ok(false);
        };
        Ok(api.set_tab_hidden(uuid, subject, false))
    }

    /// `set-hidden-by-default`: see [`Api::set_hidden_by_default`].
    fn set_hidden_by_default(&mut self, uuid: String, hidden: bool) -> R<bool> {
        let mut api = self.api()?;
        let Ok(uuid) = uuid::Uuid::parse_str(&uuid) else {
            return Ok(false);
        };
        Ok(api.set_hidden_by_default(uuid, hidden))
    }

    /// `is-hidden-by-default`: the flag `set-hidden-by-default` keeps. False for an unparseable uuid.
    fn is_hidden_by_default(&mut self, uuid: String) -> R<bool> {
        let api = self.api()?;
        let Ok(uuid) = uuid::Uuid::parse_str(&uuid) else {
            return Ok(false);
        };
        Ok(api.server.players().hidden_by_default.contains(&uuid))
    }

    /// `Player#getAddress`: the connection's IP and port, the forwarded address behind a proxy.
    fn get_remote_address(&mut self, player: wt::PlayerId) -> R<Option<(String, u16)>> {
        let api = self.api()?;
        Ok(api
            .r()
            .online_player(&player)
            .map(|p| (p.identity.address.ip().to_string(), p.identity.address.port())))
    }

    /// `Player#getPlayerProfile().getProperties()`, in login order.
    fn get_profile_properties(&mut self, player: wt::PlayerId) -> R<Vec<wit::player::ProfileProperty>> {
        let api = self.api()?;
        Ok(api
            .r()
            .online_player(&player)
            .map(|p| {
                p.identity
                    .properties
                    .iter()
                    .map(|pp| wit::player::ProfileProperty {
                        name: pp.name.clone(),
                        value: pp.value.clone(),
                        signature: pp.signature.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn get_item_cooldown(&mut self, player: wt::PlayerId, group: String) -> R<i32> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        Ok(api.r().item_cooldown(uuid, &group))
    }

    fn set_item_cooldown(&mut self, player: wt::PlayerId, group: String, ticks: i32) -> R<()> {
        let mut api = self.api()?;
        if let Some(uuid) = uuid_by_any(api.server, &player) {
            api.set_item_cooldown(uuid, &group, ticks);
        }
        Ok(())
    }

    /// `Player.spigot().respawn()` (R82) — a dead player comes back alive at its
    /// respawn location with the vitals reset (`PlayerList`, the
    /// server's `gameplay::health::respawn`, `health.rs:2312`). False for a player
    /// that is not dead or not online.
    fn respawn(&mut self, player: wt::PlayerId) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        Ok(api.respawn_player(uuid))
    }

    /// `Player.transfer(host, port)`: the vanilla
    /// `ClientboundTransferPacket` (`Transfer24hCommand`).
    fn transfer(&mut self, player: wt::PlayerId, host: String, port: u32) -> R<()> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let Some(eid) = api.eid(uuid) else {
            return Ok(());
        };
        let Some(p) = api.server.players().players.get(&eid) else {
            return Ok(());
        };
        p.conn.send(
            mc_protocol::packets::play_clientbound_ui::Transfer::ID,
            &mc_protocol::packets::play_clientbound_ui::Transfer {
                host,
                port: port as i32,
                properties: Vec::new(),
            },
        );
        Ok(())
    }

    /// `player.push-resource-pack`: the play-state pack push to one online player. False for an offline
    /// player, a malformed UUID or a hash longer than the 40-character wire limit.
    fn push_resource_pack(
        &mut self,
        player: wt::PlayerId,
        id: String,
        url: String,
        hash: String,
        required: bool,
        prompt: Option<wt::Text>,
    ) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        let Ok(id) = Uuid::parse_str(&id) else {
            return Ok(false);
        };
        Ok(api.push_resource_pack(uuid, id, url, hash, required, prompt.as_deref().map(json_text)))
    }

    /// `player.pop-resource-pack`: pops one pack (`id`) or every pushed pack (`None`).
    fn pop_resource_pack(&mut self, player: wt::PlayerId, id: Option<String>) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let id = match id.map(|s| Uuid::parse_str(&s)) {
            Some(Ok(u)) => Some(u),
            Some(Err(_)) => return Ok(()),
            None => None,
        };
        api.pop_resource_pack(uuid, id);
        Ok(())
    }

    /// `player.set-forced-pose`: the pose `poses::update_player_pose` keeps while set. The pose is
    /// applied now, so the box and the metadata flush of this tick already follow it.
    fn set_forced_pose(&mut self, player: wt::PlayerId, pose: Option<String>) -> R<bool> {
        use beichen_player::pose as P;
        let forced = match pose.as_deref() {
            None => None,
            Some(name) => match super::super::ctx::pose_id(name) {
                Some(id @ (P::STANDING | P::CROUCHING | P::SWIMMING | P::SLEEPING)) => Some(id),
                _ => return Ok(false),
            },
        };
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        let Some(eid) = api.eid(uuid) else {
            return Ok(false);
        };
        let Some(p) = api.server.players_mut().players.get_mut(&eid) else {
            return Ok(false);
        };
        p.forced_pose = forced;
        if let Some(id) = forced
            && p.pose != id
        {
            p.pose = id;
            p.meta_dirty = true;
        }
        Ok(true)
    }

    /// `player.send-block-change`: one `ClientboundBlockUpdate` to one client; the world is untouched.
    fn send_block_change(&mut self, player: wt::PlayerId, pos: wt::BlockPos, state: wt::BlockState) -> R<bool> {
        use beichen_player::conn::ConnExt as _;
        use mc_protocol::packets::play_clientbound_world as wp;
        let Some(state) = super::super::ctx::parse_block_state_str(&state) else {
            return Ok(false);
        };
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        let Some(eid) = api.eid(uuid) else {
            return Ok(false);
        };
        let Some(p) = api.server.players().players.get(&eid) else {
            return Ok(false);
        };
        let pos = BlockPos::new(pos.x, pos.y, pos.z);
        p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos, state });
        Ok(true)
    }
}

impl Api<'_> {
    /// `Player#hideEntity` / `showEntity` for one viewer: the viewer's hidden set changes, then
    /// the entity's pairings are re-evaluated, so a hide removes the entity from the viewer's
    /// client and a show adds it back when it is in range. False for an unknown viewer or a
    /// self-hide.
    pub fn set_entity_hidden(&mut self, viewer: uuid::Uuid, entity: i32, hidden: bool) -> bool {
        let Some(veid) = self.eid(viewer) else {
            return false;
        };
        if veid == entity {
            return false;
        }
        let Some(p) = self.server.players_mut().players.get_mut(&veid) else {
            return false;
        };
        let changed = if hidden {
            p.hidden_entities.insert(entity)
        } else {
            p.hidden_entities.remove(&entity)
        };
        if changed {
            let threshold = self.server.play_threshold();
            self.server.reeval_entity_viewers(entity, threshold);
            self.server.waypoint_hide_changed( veid);
        }
        true
    }

    /// `Server::set_tab_hidden` for the viewer's uuid (the tab-list side of `hide-tab-entry`).
    pub fn set_tab_hidden(&mut self, viewer: uuid::Uuid, subject: i32, hidden: bool) -> bool {
        let Some(veid) = self.eid(viewer) else {
            return false;
        };
        self.server.set_tab_hidden(veid, subject, hidden)
    }

    /// `player.set-hidden-by-default`: the flag `Server::join_player` reads for a newcomer. No packet is sent for
    /// the pairs, because the subject is still shown to every viewer until the join. The server-list count and
    /// sample leave a flagged player out, so the status line is refreshed.
    pub fn set_hidden_by_default(&mut self, uuid: uuid::Uuid, hidden: bool) -> bool {
        self.server.set_hidden_by_default(uuid, hidden);
        self.server.refresh_status();
        true
    }

    /// `player.push-resource-pack`: sends the play-state push to the online player `uuid`. False when the
    /// player is offline or the hash exceeds the 40-character wire limit.
    pub fn push_resource_pack(
        &mut self,
        uuid: uuid::Uuid,
        id: uuid::Uuid,
        url: String,
        hash: String,
        required: bool,
        prompt: Option<Text>,
    ) -> bool {
        if hash.chars().count() > mc_protocol::packets::play_clientbound_ui::ResourcePackPush::MAX_HASH_LENGTH {
            return false;
        }
        let Some(eid) = self.eid(uuid) else {
            return false;
        };
        let Some(p) = self.server.players().players.get(&eid) else {
            return false;
        };
        p.conn.send(
            mc_protocol::packets::play_clientbound_ui::ResourcePackPush::ID,
            &mc_protocol::packets::play_clientbound_ui::ResourcePackPush { id, url, hash, required, prompt },
        );
        true
    }

    /// `player.pop-resource-pack`: `ClientboundResourcePackPopPacket` for `id` (`None` pops every pack).
    pub fn pop_resource_pack(&mut self, uuid: uuid::Uuid, id: Option<uuid::Uuid>) {
        let Some(eid) = self.eid(uuid) else {
            return;
        };
        if let Some(p) = self.server.players().players.get(&eid) {
            p.conn.send(
                mc_protocol::packets::play_clientbound_ui::ResourcePackPop::ID,
                &mc_protocol::packets::play_clientbound_ui::ResourcePackPop { id },
            );
        }
    }
}

impl Api<'_> {
    /// `skin-mask.set-skin-hidden` — presentation-only skin masking:
    /// suppress (or restore) the player's `textures` property in the
    /// player-info entries sent to viewers and re-broadcast the entry.
    /// The authoritative profile is untouched; repeating the current
    /// state sends nothing.
    pub fn set_player_skin_hidden(&mut self, uuid: Uuid, hidden: bool) {
        beichen_gameplay_world::skin_mask::set_skin_hidden(self.server, uuid, hidden);
    }

    /// `skin-mask-bypass.set-skin-mask-bypass` — grant or revoke a viewer's
    /// bypass of presentation-only skin masking and refresh currently
    /// skin-hidden subjects for that viewer alone.
    pub fn set_player_skin_mask_bypass(&mut self, viewer_uuid: Uuid, bypass: bool) {
        beichen_gameplay_world::skin_mask::set_skin_mask_bypass(self.server, viewer_uuid, bypass);
    }
}

impl beichen_plugin_host::skin_mask::beichenmc::skin_mask::skin_mask::Host for ServerCtx {
    fn set_skin_hidden(&mut self, player: String, hidden: bool) -> R<()> {
        // An unparseable player id is a guest bug, not a trap: masking is
        // cosmetic, so the call simply does nothing.
        if let Ok(uuid) = player.parse::<Uuid>() {
            self.api()?.set_player_skin_hidden(uuid, hidden);
        }
        Ok(())
    }
}

impl beichen_plugin_host::skin_mask_bypass::beichenmc::skin_mask_bypass::skin_mask_bypass::Host
    for ServerCtx
{
    fn set_skin_mask_bypass(&mut self, viewer: String, bypass: bool) -> R<()> {
        if let Ok(uuid) = viewer.parse::<Uuid>() {
            self.api()?.set_player_skin_mask_bypass(uuid, bypass);
        }
        Ok(())
    }
}

/// Apply a level delta matching vanilla `ExperienceBar::give_levels`:
/// underflowing below 0 resets level, progress bar, and total experience.
fn apply_xp_levels_delta(level: i32, progress: f32, total: i32, delta: i32) -> (i32, f32, i32) {
    let next = level.saturating_add(delta);
    if next < 0 {
        (0, 0.0, 0)
    } else {
        (next, progress, total)
    }
}

#[cfg(test)]
mod xp_tests {
    use super::apply_xp_levels_delta;

    #[test]
    fn underflow_resets_level_progress_and_total() {
        assert_eq!(apply_xp_levels_delta(5, 0.75, 120, -6), (0, 0.0, 0));
        assert_eq!(apply_xp_levels_delta(0, 0.6, 10, -1), (0, 0.0, 0));
        assert_eq!(apply_xp_levels_delta(5, 0.75, 120, -5), (0, 0.75, 120));
        assert_eq!(apply_xp_levels_delta(5, 0.25, 80, 3), (8, 0.25, 80));
        assert_eq!(apply_xp_levels_delta(i32::MIN, 0.5, 99, -1), (0, 0.0, 0));
    }
}
