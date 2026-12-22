//! The single `ServerboundPlay` dispatch — one `match` routing every packet
//! to its `gameplay::<area>` handler (ARCHITECTURE.md: every play packet
//! routed through one match). Movement gating mirrors
//! `ServerGamePacketListenerImpl` (vanilla):
//! - `handleAcceptTeleportPacket` (ServerGamePacketListenerImpl).
//! - `handleMovePlayer` (+`updateAwaitingTeleport`, move-rate gate,
//!   firstGood/lastGood anchors).

use crate::world::fluid::{fluid_cell, fluid_surface_height};
use mc_data::math::Vec3;
use mc_physics::AabbExt;
use mc_protocol::packets::configuration::ClientInformation;
use mc_protocol::packets::play_serverbound::ServerboundPlay;
use mc_protocol::packets::{extra, play_clientbound_ui as up};
use mc_protocol::Encode;
use crate::gameplay::{beacon, blocks, book, combat, inventory, items};
use crate::player::conn::ConnExt;
use crate::player::{movement, shared_flags, GAMEMODE_SPECTATOR};
use crate::server::Server;

/// One decoded play packet for `eid`'s connection.
///
/// `UseItem` wraps its packet rotation before `absSnapRotationTo`; the underlying
/// `Entity.setYRot`/`setXRot` discard non-finite values rather than kicking
/// (`ServerGamePacketListenerImpl`;
/// `Entity`).
pub fn handle(server: &mut Server, eid: i32, pkt: ServerboundPlay) {
    // `lastActionTime` is reset only by the action handlers that call `resetLastActionTime`
    // (ServerGamePacketListenerImpl PlayerInput, PlayerAction, UseItemOn, UseItem,
    //  SetCarriedItem, Punch, PlayerCommand, Attack, Interact, SpectatorAction,
    //  ClientCommand, ContainerClick, PlaceRecipe, ContainerButtonClick, SignUpdate) and by
    // real movement in `move_player`. Every other packet leaves it alone: heartbeats (KeepAlive, Pong,
    // ClientTickEnd: `handleClientTickEnd` never resets), chat, menus, recipe book, tag queries and plugin
    // messages included.
    if matches!(
        pkt,
        ServerboundPlay::PlayerInput(_)
            | ServerboundPlay::PlayerAction(_)
            | ServerboundPlay::UseItemOn(_)
            | ServerboundPlay::UseItem(_)
            | ServerboundPlay::SetCarriedItem(_)
            | ServerboundPlay::Punch(_)
            | ServerboundPlay::PlayerCommand(_)
            | ServerboundPlay::Attack(_)
            | ServerboundPlay::Interact(_)
            | ServerboundPlay::SpectatorAction(_)
            | ServerboundPlay::ClientCommand(_)
            | ServerboundPlay::ContainerClick(_)
            | ServerboundPlay::PlaceRecipe(_)
            | ServerboundPlay::ContainerButtonClick(_)
            | ServerboundPlay::SignUpdate(_)
    ) {
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            p.last_action = std::time::Instant::now();
        }
    }
    match pkt {
        // --- movement (ServerGamePacketListenerImpl.handleMovePlayer) ---
        ServerboundPlay::AcceptTeleportation(p) => {
            accept_teleportation(server, eid, p.id, p.x, p.y, p.z, p.y_rot, p.x_rot)
        }
        ServerboundPlay::MovePlayerPos(p) => {
            move_player(server, eid, Some((p.x, p.y, p.z)), None, p.on_ground, p.horizontal_collision)
        }
        ServerboundPlay::MovePlayerPosRot(p) => move_player(
            server,
            eid,
            Some((p.x, p.y, p.z)),
            Some((p.y_rot, p.x_rot)),
            p.on_ground,
            p.horizontal_collision,
        ),
        ServerboundPlay::MovePlayerRot(p) => {
            move_player(server, eid, None, Some((p.y_rot, p.x_rot)), p.on_ground, p.horizontal_collision)
        }
        ServerboundPlay::MovePlayerStatusOnly(p) => {
            move_player(server, eid, None, None, p.on_ground, p.horizontal_collision)
        }
        ServerboundPlay::PlayerLoaded(_) => {
            // `markClientLoaded` — `clientLoadedTimeoutTimer = 0`.
            if let Some(p) = server.0.players.players.get_mut(&eid) {
                p.client_load_timeout = 0;
                p.client_loaded = true;
            }
        }
        // Vehicles: `handleMoveVehicle` (`ServerGamePacketListenerImpl:
        // 440-519`) and `handlePaddleBoat`.
        ServerboundPlay::MoveVehicle(p) => {
            handle_move_vehicle(server, eid, &p);
        }
        ServerboundPlay::PaddleBoat(p) => {
            crate::gameplay::vehicle::boat::handle_paddle_boat(server, eid, p.left, p.right);
        }

        // --- keepalive / ping ---
        ServerboundPlay::KeepAlive(p) => {
            let now = server.millis();
            let mut answered_latency = None;
            let mut mismatch_disconnect = false;
            if let Some(pl) = server.0.players.players.get_mut(&eid) {
                // `ServerCommonPacketListenerImpl.handleKeepAlive`: a response matching any outstanding challenge
                // clears it (and older superseded challenges); an unknown id disconnects with `disconnect.timeout`.
                if let Some(sent_ms) = pl.keepalive.answer_with_sent_ms(p.id) {
                    let lat = (now - sent_ms).max(0) as i32;
                    pl.keepalive.latency = lat;
                    answered_latency = Some(lat);
                } else {
                    tracing::warn!(
                        eid,
                        got_id = p.id,
                        pending = pl.keepalive.pending,
                        pending_id = pl.keepalive.pending_id,
                        idle_ticks = pl.keepalive.idle_ticks,
                        "keepalive response did not match any pending challenge — disconnecting"
                    );
                    mismatch_disconnect = true;
                }
            }
            if mismatch_disconnect {
                server.disconnect_player(eid, mc_protocol::text::Text::translatable("disconnect.timeout"));
            }
            if let Some(lat) = answered_latency {
                if let Some(uuid) = server.0.players.players.get(&eid).map(|pl| pl.identity.uuid) {
                    server
                        .0
                        .services
                        .telemetry
                        .network()
                        .record_pong_rtt(uuid, (lat.max(0) as u32).saturating_mul(1_000));
                }
                crate::anticheat_bridge::on_keepalive_pong(server, eid, lat);
            }
        }
        ServerboundPlay::PingRequest(p) => {
            if let Some(pl) = server.0.players.players.get(&eid) {
                pl.conn.send(extra::PongResponse::ID, &extra::PongResponse { time: p.time });
            }
        }
        ServerboundPlay::Pong(p) => {
            crate::anticheat_bridge::on_player_pong(server, eid, p.id);
        }

        // --- chunk flow ---
        ServerboundPlay::ChunkBatchReceived(p) => {
            if let Some(pl) = server.0.players.players.get_mut(&eid) {
                pl.chunk_sender.on_batch_received(p.desired_chunks_per_tick);
            }
        }

        // --- combat / interaction ---
        ServerboundPlay::Attack(p) => {
            // `CombatPacketTimer`'s `ATTACK` arm (2.3.100-B): the
            // ring is stamped on packet arrival, before the hit resolves, so
            // the shield-break record can bind its own swap-back timing.
            if server.listens(crate::gameplay::EventKind::CombatTelemetry) {
                let mut g = server.0.services.game.take();
                if let Some(g) = g.as_mut() {
                    g.on_attack_packet(server, eid);
                }
                server.0.services.game = g;
            }
            if !crate::anticheat_bridge::check_attack(server, eid, p.entity_id) {
                return;
            }
            // Bedrock clients report melee attacks on entities via `InventoryTransaction`
            // (mapped to `Attack`) rather than Java 26.4 `PlayerAction::STAB`, so route a
            // Bedrock player wielding a piercing spear straight into `spear::handle_stab`.
            let bedrock_spear = server.0.players.players.get(&eid).is_some_and(|pl| {
                pl.conn.is_bedrock()
                    && pl.inventory.slots[pl.inventory.selected_flat()]
                        .0
                        .as_ref()
                        .is_some_and(crate::gameplay::spear::is_piercing_weapon)
            });
            if bedrock_spear {
                server.with_acting(eid, |server| crate::gameplay::spear::handle_stab(server, eid));
            } else {
                server.with_acting(eid, |server| combat::handle_attack(server, eid, p.entity_id));
            }
        }
        // `handleSelectTrade` (`ServerGamePacketListenerImpl`) —
        // `MerchantMenu.setSelectionHint` + `tryMoveItems`.
        ServerboundPlay::SelectTrade(p) => {
            crate::gameplay::merchant::select_trade(server, eid, p.item)
        }
        // `handlePunch` (`ServerGamePacketListenerImpl`): 26.3's packet is
        // empty; the handler always swings the main hand with the held item's
        // attack animation and resets the attack-strength ticker.
        ServerboundPlay::Punch(_) => {
            let bedrock_spear = server.0.players.players.get(&eid).is_some_and(|pl| {
                pl.conn.is_bedrock()
                    && pl.inventory.slots[pl.inventory.selected_flat()]
                        .0
                        .as_ref()
                        .is_some_and(crate::gameplay::spear::is_piercing_weapon)
            });
            if bedrock_spear {
                server.with_acting(eid, |server| crate::gameplay::spear::handle_stab(server, eid));
            } else {
                server.with_acting(eid, |server| combat::handle_punch(server, eid));
            }
        }
        ServerboundPlay::Interact(p) => {
            // `handleInteract` (`ServerGamePacketListenerImpl`).
            server.with_acting(eid, |server| {
                crate::gameplay::mobs::interact::handle_interact(
                    server, eid, p.entity_id, p.hand as u8, p.using_secondary_action, p.location,
                )
            });
            if server
                .0
                .players
                .players
                .get(&eid)
                .is_some_and(|pl| pl.conn.is_bedrock() && pl.open_menu.is_some())
            {
                crate::bedrock_play::on_bedrock_container_open(server, eid);
            }
        }
        ServerboundPlay::UseItemOn(p) => {
            // `useItemOn`. A PASS (non-block item, bucket) does nothing more:
            // vanilla `handleUseItemOn` never calls `useItem`; the client sends
            // its own `ServerboundUseItemPacket` after the PASS.
            // The whole handler, including its block-change ack, runs only
            // while `hasClientLoaded()`.
            let (loaded, is_bedrock) = server
                .0
                .players
                .players
                .get(&eid)
                .map(|pl| (pl.has_client_loaded(), pl.conn.is_bedrock()))
                .unwrap_or((false, false));
            if loaded {
                let consumed = server.with_acting(eid, |server| {
                    blocks::handle_use_item_on_consumed(server, eid, p.block_hit, p.sequence, p.hand)
                });
                if is_bedrock {
                    if server
                        .0
                        .players
                        .players
                        .get(&eid)
                        .is_some_and(|pl| pl.open_menu.is_some())
                    {
                        crate::bedrock_play::on_bedrock_container_open(server, eid);
                    } else if !consumed {
                        crate::bedrock_play::handle_use_item_on_fallback(server, eid, p.block_hit, p.hand);
                    }
                }
            }
        }
        ServerboundPlay::UseItem(p) => {
            // `handleUseItem` applies rotation, acks the sequence and uses
            // the item only while `hasClientLoaded()`
            // (`ServerGamePacketListenerImpl`).
            let (loaded, is_bedrock) = server
                .0
                .players
                .players
                .get(&eid)
                .map(|pl| (pl.has_client_loaded(), pl.conn.is_bedrock()))
                .unwrap_or((false, false));
            if loaded {
                // `handleUseItem` also applies the supplied rotation. Vanilla wraps
                // yaw/pitch, clamps pitch, and `Entity.setYRot`/`setXRot` discard a
                // non-finite axis independently (`Entity`).
                if let Some(pl) = server.0.players.players.get_mut(&eid) {
                    if p.y_rot.is_finite() {
                        pl.y_rot = movement::wrap_degrees(p.y_rot);
                    }
                    if p.x_rot.is_finite() {
                        pl.x_rot = movement::wrap_degrees(p.x_rot).clamp(-90.0, 90.0);
                    }
                }
                if is_bedrock {
                    let _ = crate::bedrock_play::start_bedrock_use_item(server, eid, p.hand, p.sequence);
                } else {
                    server.with_acting(eid, |server| items::handle_use_item(server, eid, p.hand, p.sequence));
                }
            }
        }
        ServerboundPlay::PlayerAction(p) => {
            // `handlePlayerAction` runs the WHOLE action switch only while
            // `hasClientLoaded()` is true. A dead player stays waiting-for-respawn until it
            // requests respawn; the respawn starts a 60-tick load window. Drop,
            // swap-offhand, stab, release-use and block-dig packets inside that
            // window must all be ignored, not merely `ContainerClick`.
            if server.0.players.players.get(&eid).is_some_and(|p| p.has_client_loaded()) {
                // Drop/swap-offhand run before the dig handler (vanilla;
                // the dig handler ignores non-dig actions anyway).
                // The ordinals come from `ServerboundPlayerActionPacket.Action`
                // (`ServerboundPlayerActionPacket`); 26.3's
                // `CHANGE_DESTROY_DIRECTION` shifted every action after
                // START_DESTROY_BLOCK by one, so these must stay symbolic.
                match p.action {
                    // DROP_ALL_ITEMS / DROP_ITEM.
                    blocks::action::DROP_ALL_ITEMS | blocks::action::DROP_ITEM => {
                        crate::bedrock_play::cancel_or_clear_bedrock_use(server, eid, true);
                        inventory::handle_drop_items(server, eid, p.action == blocks::action::DROP_ALL_ITEMS);
                    }
                    // RELEASE_USE_ITEM → `Item.releaseUsing` on the using stack
                    // (bow/trident release, default `stopUsingItem`).
                    blocks::action::RELEASE_USE_ITEM => {
                        server.with_acting(eid, |server| items::handle_release_use_item(server, eid));
                        crate::bedrock_play::cancel_or_clear_bedrock_use(server, eid, false);
                    }
                    // CANCEL_USE_ITEM (new in 26.4) → `player.cancelUsingItem()`
                    blocks::action::CANCEL_USE_ITEM => {
                        crate::gameplay::health::stop_using_item(server, eid);
                        crate::bedrock_play::cancel_or_clear_bedrock_use(server, eid, false);
                    }
                    // SWAP_ITEM_WITH_OFFHAND.
                    blocks::action::SWAP_ITEM_WITH_OFFHAND => {
                        inventory::handle_swap_offhand(server, eid);
                        crate::bedrock_play::cancel_or_clear_bedrock_use(server, eid, false);
                    }
                    // STAB — `PiercingWeapon.attack`
                    // (`ServerGamePacketListenerImpl`).
                    blocks::action::STAB => server.with_acting(eid, |server| crate::gameplay::spear::handle_stab(server, eid)),
                    _ => {}
                }
                server.with_acting(eid, |server| {
                    blocks::handle_player_action(server, eid, p.action, p.pos, p.direction as i32, p.sequence)
                })
            }
        }

        // --- player state ---
        ServerboundPlay::PlayerInput(p) => {
            let loaded = server.0.players.players.get(&eid).is_some_and(|p| p.has_client_loaded());
            let mut shift_changed = false;
            if let Some(pl) = server.0.players.players.get_mut(&eid) {
                // `Player.setLastClientInput` is unconditional
                // (`ServerGamePacketListenerImpl`), including
                // while waiting for respawn/loading; only resetLastActionTime
                // and setShiftKeyDown are inside the loaded branch.
                pl.input_forward = p.forward;
                pl.input_backward = p.backward;
                pl.input_left = p.left;
                pl.input_right = p.right;
                pl.input_jump = p.jump;
                pl.input_sprint = p.sprint;
                // Declared input for the anticheat exact-input path: ONLY a
                // real `ServerboundPlayerInput` writes this (unconditionally,
                // like `setLastClientInput` above). Sprint commands
                // (`START_SPRINTING`/`STOP_SPRINTING` -> `set_sprinting`)
                // write `input_sprint`, the actual sprinting state, and must
                // never overwrite the declared sprint key here. Until the
                // first real on-foot input packet this stays gated, so legacy /
                // translated clients get no fabricated all-zero input.
                let decl = Some(movement::PlayerDeclaredInput {
                    forward: p.forward,
                    backward: p.backward,
                    left: p.left,
                    right: p.right,
                    jump: p.jump,
                    shift: p.shift,
                    sprint: p.sprint,
                });
                pl.declared_input = decl;
                if let Some(pend) = pl.ac_pending_move.as_mut() {
                    pend.declared_input = decl;
                }
                if pl.vehicle.is_none() {
                    server
                        .0
                        .services
                        .anticheat
                        .seen_player_input
                        .insert(beichen_anticheat::PlayerId(eid as u64));
                }
                if loaded {
                    pl.last_action = std::time::Instant::now();
                    let changed = pl.input_shift != p.shift;
                    pl.input_shift = p.shift;
                    shift_changed = changed;
                    if changed {
                        // `handlePlayerInput` calls ONLY `setShiftKeyDown`
                        // (`ServerGamePacketListenerImpl`): the sprint
                        // bit in `player_input` is `Player.getLastClientInput`
                        // state, not a request to sprint. `START_SPRINTING` /
                        // `STOP_SPRINTING` are what move the SPRINTING shared flag
                        // (`player.setSprinting`, → `LivingEntity
                        // .setSprinting`, `LivingEntity`). Writing
                        // the flag from this bit made the first swim flush carry
                        // `flags=24` where the oracle sends `flags=8` and then
                        // `flags=24` with the pose, one flush later.
                        pl.shared_flag_bits =
                            if p.shift { pl.shared_flag_bits | shared_flags::SHIFT } else { pl.shared_flag_bits & !shared_flags::SHIFT };
                        pl.meta_dirty = true;
                    }
                }
            }
            // Bukkit `PlayerToggleSneakEvent` (Paper fires it from `handlePlayerInput` when the shift
            // key changes); the hook observes the new state.
            if shift_changed && server.listens(crate::gameplay::EventKind::Sneak) {
                let mut g = server.0.services.game.take();
                if let Some(g) = g.as_mut() {
                    g.on_sneak(server, eid, p.shift);
                }
                server.0.services.game = g;
            }
            // The pose itself is NOT refreshed here: vanilla runs
            // `Entity.baseTick` → `updateSwimming` and `Player.tick` →
            // `updatePlayerPose` once per TICK (`Entity`,
            // `Player`), not once per packet. Refreshing on the input
            // packet made the metadata flush carry the pose in the same
            // `set_entity_data` as the just-changed shared flags, one flush
            // ahead of vanilla — a wire difference the observer can see.
        }
        ServerboundPlay::PlayerCommand(p) => {
            // The entire command switch is inside `hasClientLoaded()`
            // (`ServerGamePacketListenerImpl`). Dead players
            // and players in the post-respawn 60-tick window cannot sprint,
            // stop sleeping, steer a mount, open its inventory or start
            // elytra flight.
            if !server.0.players.players.get(&eid).is_some_and(|p| p.has_client_loaded()) {
                return;
            }
            // `ServerboundPlayerCommandPacket.Action.STOP_SLEEPING` (ordinal 0,
            // `ServerGamePacketListenerImpl`): a sleeper with the client
            // loaded leaves the bed (`stopSleepInBed(false, true)`).
            if p.action == 0 {
                let leaves = server
                    .players.players
                    .get(&eid)
                    .is_some_and(|pl| pl.has_client_loaded() && pl.sleeping_pos.is_some());
                if leaves {
                    crate::gameplay::sleep::stop_sleep_in_bed(server, eid, false, true);
                }
            }
            // `ServerboundPlayerCommandPacket.Action` ordinals.
            // The ride commands (3/4/5) borrow the whole server, so
            // they run outside the `pl` borrow; 1/2/6 stay under it.
            if matches!(p.action, 3 | 4 | 5) {
                let v = crate::gameplay::vehicle::controlled_vehicle(server, eid);
                // `ServerGamePacketListenerImpl`.
                match p.action {
                    // `ServerGamePacketListenerImpl`:
                    // START_RIDING_JUMP → `canJump() && data > 0` →
                    // `handleStartJump(data)`; STOP_RIDING_JUMP →
                    // `handleStopJump`; OPEN_INVENTORY →
                    // `openCustomInventoryScreen`.
                    3 => {
                        if let Some(v) = v {
                            // `AbstractNautilus.handleStartJump` (`AbstractNautilus`)
                            // for a saddled nautilus (`PlayerRideableJumping.canJump`).
                            if p.data > 0
                                && crate::gameplay::mobs::nautilus::is_nautilus_family(server, v)
                                && crate::gameplay::mobs::nautilus::is_saddled(server, v)
                            {
                                crate::gameplay::mobs::nautilus::handle_start_jump(server, v);
                            }
                        }
                        if let Some(v) = v {
                            if p.data > 0
                                && crate::gameplay::mobs::horse::can_jump(server, v)
                                && crate::gameplay::mobs::horse::is_horse_family(server, v)
                            {
                                // `AbstractHorse.handleStartJump` — the
                                // server half of the vanilla jump packet.
                                // `Camel.handleStartJump` (`Camel`)
                                // overrides the sound and sets DASH; it runs
                                // from `camel::on_player_jump` below.
                                crate::gameplay::mobs::horse::handle_start_jump(server, v);
                                // `AbstractHorse.onPlayerJump` — the
                                // client-side `LocalPlayer` call mirrored
                                // here so the server-side pending scale
                                // (`playerJumpPendingScale`) tracks the
                                // client-authoritative jump.
                                // `Camel.onPlayerJump` (`Camel`)
                                // replaces the horse jump when the mount is a
                                // camel.
                                let is_camel = server
                                    .entity_of(v)
                                    .map(|e| {
                                        matches!(
                                            &e.data,
                                            crate::entity::store::EntData::Mob(m)
                                                if matches!(
                                                    m.variant,
                                                    beichen_player::entity::living::MobVariant::Camel { .. }
                                                        | beichen_player::entity::living::MobVariant::CamelHusk { .. }
                                                )
                                        )
                                    })
                                    .unwrap_or(false);
                                if is_camel
                                    && crate::gameplay::mobs::camel::on_player_jump(
                                        server,
                                        v,
                                        p.data as f32 / 100.0,
                                    )
                                {
                                    // The camel's own jump consumed the packet.
                                } else {
                                    crate::gameplay::mobs::horse::on_player_jump(server, v, p.data);
                                }
                            }
                        }
                    }
                    4 => {
                        if let Some(v) = v {
                            crate::gameplay::mobs::horse::handle_stop_jump(server, v);
                        }
                    }
                    5 => {
                        // `OPEN_INVENTORY` — a tamed horse-family mount,
                        // nautilus, or chest boat answers.
                        if let Some(v) = v {
                            let is_chest_boat = server.entity_of(v).is_some_and(|e| {
                                matches!(&e.data, crate::entity::store::EntData::Boat(b) if b.is_chest())
                            });
                            if is_chest_boat {
                                crate::gameplay::vehicle::interact::open_chest_vehicle_menu(
                                    server, eid, v,
                                );
                            } else {
                                let name = server
                                    .entity_of(v)
                                    .map(|e| match &e.data {
                                        crate::entity::store::EntData::Mob(m) => m.type_name().to_string(),
                                        _ => String::new(),
                                    })
                                    .unwrap_or_default();
                                if matches!(
                                    name.as_str(),
                                    "minecraft:horse"
                                    | "minecraft:donkey"
                                    | "minecraft:mule"
                                    | "minecraft:skeleton_horse"
                                    | "minecraft:zombie_horse"
                                    | "minecraft:llama"
                                    | "minecraft:trader_llama"
                                    | "minecraft:camel"
                                    | "minecraft:camel_husk"
                                ) {
                                    // `AbstractHorse.openCustomInventoryScreen` (`AbstractHorse`):
                                    // only a TAMED mount opens its menu (`&& this.isTamed()`).
                                    if crate::gameplay::mobs::horse::is_tamed(server, v) {
                                        crate::gameplay::vehicle::interact::open_mount_inventory_menu(
                                            server, eid, v,
                                        );
                                    }
                                } else if matches!(name.as_str(), "minecraft:nautilus" | "minecraft:zombie_nautilus") {
                                    // `AbstractNautilus.openCustomInventoryScreen` (`AbstractNautilus`).
                                    crate::gameplay::mobs::nautilus::open_custom_inventory(server, eid, v);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let mut start_fall_flying_request = false;
            let mut sprint_change: Option<bool> = None;
            if server.0.players.players.contains_key(&eid) {
                match p.action {
                    // START_SPRINTING / STOP_SPRINTING
                    // (`ServerGamePacketListenerImpl.handlePlayerCommand`
                    // → `player.setSprinting`, `LivingEntity`).
                    1 => sprint_change = Some(true),
                    2 => sprint_change = Some(false),
                    // START_FALL_FLYING (`ServerGamePacketListenerImpl:
                    // 1748-1752`): `tryToStartFallFlying`, else
                    // `stopFallFlying` — the client asks, the server decides
                    // from the equipment and the player's own state.
                    6 => start_fall_flying_request = true,
                    _ => {}
                }
            }
            // `setSprinting` writes the movement_speed modifier and syncs it
            // to the player and its trackers, so it runs after the `pl` borrow.
            if let Some(sprinting) = sprint_change {
                crate::gameplay::health::set_sprinting(server, eid, sprinting);
            }
            // The elytra gate borrows the whole server (equipment, water,
            // gamerules), so it runs after the `pl` borrow ends.
            if start_fall_flying_request {
                if !crate::gameplay::glide::try_to_start_fall_flying(server, eid) {
                    // `this.player.stopFallFlying()`.
                    crate::gameplay::glide::stop_fall_flying(server, eid);
                    if server
                        .0
                        .players
                        .players
                        .get(&eid)
                        .is_some_and(|pl| pl.conn.is_bedrock())
                    {
                        crate::anticheat_bridge::on_firework_cancel(server, eid);
                    }
                }
            }
            if p.action == 5
                && server
                    .0
                    .players
                    .players
                    .get(&eid)
                    .is_some_and(|pl| pl.conn.is_bedrock() && pl.open_menu.is_some())
            {
                crate::bedrock_play::on_bedrock_container_open(server, eid);
            }
        }
        ServerboundPlay::PlayerAbilities(p) => {
            // `handlePlayerAbilities` (ServerGamePacketListenerImpl, 26.3):
            // `flying = isFlying && mayfly`, and nothing else. A flight claim is not a kick:
            // vanilla enforces flight only in `tickPlayer`, where the floating
            // counter kicks `multiplayer.disconnect.flying` after `getMaximumFlyingTicks`
            // ticks above ground. The port's per-tick check is the same (`client_is_floating`).
            // mayfly ≈ creative/spectator here (no separate abilities tracking).
            if let Some(pl) = server.0.players.players.get_mut(&eid) {
                let spectator = pl.gamemode == GAMEMODE_SPECTATOR;
                let may = spectator
                    || pl.may_fly.unwrap_or(pl.gamemode == crate::player::GAMEMODE_CREATIVE);
                pl.is_flying = spectator || (p.is_flying && may);
            }
        }
        ServerboundPlay::ClientInformation(p) => {
            client_information(server, eid, p.information);
        }
        ServerboundPlay::ClientCommand(p) => {
            // `ServerGamePacketListenerImpl.handleClientCommand`: 0 =
            // PERFORM_RESPAWN (`PlayerList` respawn flow), 1 = REQUEST_STATS
            // (`stats().sendStats(this)`), 2 =
            // REQUEST_GAMERULE_VALUES (`sendGameRuleValues`).
            if p.action == 0 {
                crate::bedrock_play::cancel_or_clear_bedrock_use(server, eid, true);
                crate::gameplay::health::handle_respawn_packet(server, eid);
            } else if p.action == 1 {
                crate::gameplay::statistics::send_stats(server, eid);
            } else if p.action == 2 {
                crate::gameplay::gamerule_values::send_gamerule_values(server, eid);
            }
        }

        // --- inventory ---
        ServerboundPlay::SetCarriedItem(p) => {
            let slot_changed = server
                .0
                .players
                .players
                .get(&eid)
                .is_some_and(|pl| pl.conn.is_bedrock() && pl.inventory.selected != i32::from(p.slot));
            if slot_changed {
                crate::bedrock_play::cancel_or_clear_bedrock_use(server, eid, true);
            }
            inventory::handle_set_carried_item(server, eid, p.slot);
        }
        ServerboundPlay::SetCreativeModeSlot(p) => {
            inventory::handle_creative_slot(server, eid, p.slot_num, p.item_stack)
        }
        ServerboundPlay::ContainerClick(p) => {
            server.with_acting(eid, |server| {
                inventory::handle_container_click(
                    server, eid, p.container_id, p.state_id, p.slot_num,
                    p.button_num, p.container_input, p.changed_slots, p.carried_item,
                )
            })
        }
        ServerboundPlay::ContainerClose(p) => {
            inventory::handle_container_close(server, eid, p.container_id);
            crate::bedrock_play::on_bedrock_container_close(eid);
        }
        ServerboundPlay::PickItemFromBlock(p) => {
            inventory::handle_pick_item_block(server, eid, p.pos, p.include_data)
        }
        ServerboundPlay::PickItemFromEntity(p) => {
            inventory::handle_pick_item_entity(server, eid, p.id)
        }
        ServerboundPlay::ContainerButtonClick(p) => {
            server.with_acting(eid, |server| inventory::handle_container_button(server, eid, p.container_id, p.button_id))
        }
        // `handlePlaceRecipe` (`ServerGamePacketListenerImpl`).
        ServerboundPlay::PlaceRecipe(p) => {
            crate::gameplay::recipebook::handle_place_recipe(server, eid, p.container_id, p.recipe, p.use_max_items)
        }
        // `handleRecipeBookChangeSettingsPacket`.
        ServerboundPlay::RecipeBookChangeSettings(p) => {
            crate::gameplay::recipebook::handle_change_settings(server, eid, p.book_type, p.is_open, p.is_filtering)
        }
        // `handleRecipeBookSeenRecipePacket`.
        ServerboundPlay::RecipeBookSeenRecipe(p) => {
            crate::gameplay::recipebook::handle_seen_recipe(server, eid, p.recipe)
        }
        // `handleBundleItemSelectedPacket` (`ServerGamePacketListenerImpl`):
        // `player.containerMenu.setSelectedBundleItemIndex(slotId, index)`.
        ServerboundPlay::BundleItemSelected(p) => {
            items::handle_select_bundle_item(server, eid, p.slot_id, p.selected_item_index)
        }
        // `ServerGamePacketListenerImpl.handleContainerSlotStateChanged`
        // (`ServerGamePacketListenerImpl`).
        ServerboundPlay::ContainerSlotStateChanged(p) => {
            crate::gameplay::containers::handle_crafter_slot_state(
                server,
                eid,
                p.slot_id,
                p.container_id,
                p.new_state,
            )
        }
        // `ServerGamePacketListenerImpl.handleEditBook`
        // (`ServerGamePacketListenerImpl`) — page updates +
        // signing.
        ServerboundPlay::EditBook(p) => {
            book::handle_edit_book(server, eid, p.slot, p.pages, p.title)
        }
        ServerboundPlay::RenameItem(p) => {
            inventory::handle_rename_item(server, eid, &p.name)
        }
        ServerboundPlay::SignUpdate(p) => {
            // `SignTextSlot`: BACK(0), FRONT(1) (`SignTextSlot`). The
            // `SignBlockEntity.updateSignText` gate (the sign's allowed editor,
            // `SignBlockEntity`) lives inside `handle_sign_update`, so
            // every caller of the write path gets it, not just this one.
            blocks::handle_sign_update(
                server,
                eid,
                p.pos,
                p.slot == mc_protocol::packets::play_clientbound_world::SIGN_TEXT_SLOT_FRONT,
                p.lines,
            )
        }
        ServerboundPlay::SetBeacon(p) => {
            beacon::handle_set_beacon(server, eid, p.primary, p.secondary)
        }

        // --- chat / commands ---
        ServerboundPlay::Chat(p) => chat(server, eid, &p.message, p.time_stamp.0, p.salt),
        ServerboundPlay::ChatCommand(p) => chat_command(server, eid, &p.command),
        ServerboundPlay::ChatCommandSigned(p) => chat_command(server, eid, &p.command),
        ServerboundPlay::ChatAck(_) | ServerboundPlay::ChatSessionUpdate(_) => {}
        ServerboundPlay::CommandSuggestion(p) => command_suggestion(server, eid, p.id, &p.command),
        // Dialog button clicks (`ServerboundCustomClickActionPacket`) — the
        // mode-owned dialogs (`ui/`) route by action id + merged inputs.
        ServerboundPlay::CustomClickAction(p) => {
            if server.listens(crate::gameplay::EventKind::CustomClick) {
                let payload = p.payload.as_deref().and_then(|bytes| {
                    let mut slice = bytes;
                    mc_nbt::binary::read_network(&mut slice).ok().and_then(|tag| match tag {
                        mc_nbt::Tag::Compound(c) => Some(c),
                        _ => None,
                    })
                });
                let id = p.id.to_string();
                let mut g = server.0.services.game.take();
                if let Some(g) = g.as_mut() {
                    g.on_custom_click(server, eid, &id, payload.as_ref());
                }
                server.0.services.game = g;
            }
        }
        ServerboundPlay::CustomPayload(p) => custom_payload(server, eid, &p),
        ServerboundPlay::ResourcePack(p) => resource_pack_response(server, eid, &p),

        ServerboundPlay::SeenAdvancements(p) => {
            crate::gameplay::advancements::seen(server, eid, p.action, p.tab.as_ref());
        }

        // --- op/admin requests (honor only with operator permission) ---
        ServerboundPlay::ChangeGameMode(p) => {
            if let Some(pl) = server.0.players.players.get(&eid)
                && pl.op_level >= 2
            {
                server.set_gamemode(eid, p.game_type);
            }
        }
        ServerboundPlay::ChangeDifficulty(_) | ServerboundPlay::LockDifficulty(_) => {}

        // `ServerGamePacketListenerImpl.handleSetCommandBlock`:
        // OP-gated (`advMode.notAllowed` otherwise), sets the command, the
        // track-output flag and the automatic flag, swaps the block type for
        // the requested mode and answers with `advMode.setCommand.*`.
        ServerboundPlay::SetCommandBlock(p) => {
            crate::gameplay::command_block::handle_set_command(server, eid, &p);
        }

        // `ServerGamePacketListenerImpl.handleSpectatorAction`:
        // a spectator's camera follows the named entity, gated on the world
        // border, the interaction range and `isPickable`.
        ServerboundPlay::SpectatorAction(p) => {
            crate::gameplay::spectator::handle_spectator_action(
                server,
                eid,
                p.spectate_entity_id,
            );
        }

        // `ServerGamePacketListenerImpl.handleTeleportToEntityPacket`
        // : a spectator teleports to whichever level resolves
        // the uuid.
        ServerboundPlay::TeleportToEntity(p) => {
            crate::gameplay::spectator::handle_teleport_to_entity(
                server,
                eid,
                p.uuid.as_u128(),
            );
        }

        // `ServerboundClientTickEndPacket` — vanilla has no behaviour of its
        // own (the packet exists so the client's tick loop has a beat). The
        // combat telemetry packet clock counts client ticks off it
        // (`CombatPacketTimer`, 2.3.100-B).
        ServerboundPlay::ClientTickEnd(_) => {
            if let Some(p) = server.0.players.players.get_mut(&eid) {
                p.received_position_this_tick = false;
                p.ac_seen_client_tick_end = true;
            }
            // Diagnostics clock: exactly once per ClientTickEnd packet.
            server
                .0
                .services
                .anticheat
                .engine
                .note_client_tick_end(beichen_anticheat::PlayerId(eid as u64));
            // Client-tick boundary: flush the buffered anticheat move now
            // (with this tick's PlayerInput transitions already applied),
            // before any movement plugin batch delivery at pump end.
            if let Some(back) = crate::anticheat_bridge::flush_pending_move(server, eid) {
                let (y_rot, x_rot) = server
                    .0
                    .players
                    .players
                    .get(&eid)
                    .map(|p| (p.y_rot, p.x_rot))
                    .unwrap_or((0.0, 0.0));
                apply_ac_setback(server, eid, back, y_rot, x_rot);
            }
            if server.listens(crate::gameplay::EventKind::CombatTelemetry) {
                let (want_batch, want_sync) = server
                    .services
                    .game
                    .as_deref()
                    .map_or((false, true), |g| {
                        let b = g.supports_tick_batch();
                        let s = !b || g.has_unbatched_client_tick_end_handler();
                        (b, s)
                    });
                if want_batch {
                    server.0.effects.client_tick_ends.push(eid);
                }
                if want_sync {
                    let mut g = server.0.services.game.take();
                    if let Some(g) = g.as_mut() {
                        g.on_client_tick_end(server, eid);
                    }
                    server.0.services.game = g;
                }
            }
        }

        // --- no-op sinks (debug/query/admin packets we don't use) ---
        ServerboundPlay::BlockEntityTagQuery(_)
        | ServerboundPlay::EntityTagQuery(_)
        | ServerboundPlay::ConfigurationAcknowledged(_)
        | ServerboundPlay::CookieResponse(_)
        | ServerboundPlay::DebugSubscriptionRequest(_)
        | ServerboundPlay::JigsawGenerate(_)
        | ServerboundPlay::SetCommandMinecart(_)
        | ServerboundPlay::SetGameRule(_)
        | ServerboundPlay::SetJigsawBlock(_)
        | ServerboundPlay::SetStructureBlock(_)
        | ServerboundPlay::SetTestBlock(_)
        | ServerboundPlay::TestInstanceBlockAction(_)
        | ServerboundPlay::Other { .. }
        | ServerboundPlay::Unknown { .. } => {}
    }
}

// ---------------------------------------------------------------------------
// Movement
// ---------------------------------------------------------------------------

/// `ServerGamePacketListenerImpl.handleAcceptTeleportPacket`:
/// on a matching id, snap the server-side position to the pending
/// `awaiting_pos`; mismatch or missing pos → kick.
/// `ServerGamePacketListenerImpl.handleAcceptTeleportPacket`
/// (`ServerGamePacketListenerImpl`): the 26.3 packet echoes the
/// client's own position and rotation; a non-finite or out-of-world echo (or a
/// missing `awaitingPositionFromClient`) disconnects with
/// `multiplayer.disconnect.invalid_player_movement`, and otherwise the player
/// is snapped to the position the server sent.
#[allow(clippy::too_many_arguments)]
fn accept_teleportation(
    server: &mut Server,
    eid: i32,
    teleport_id: i32,
    x: f64,
    y: f64,
    z: f64,
    y_rot: f32,
    x_rot: f32,
) {
    server.mob_ai_players_changed();
    let Some(p) = server.0.players.players.get_mut(&eid) else { return };
    if p.awaiting_teleport != teleport_id {
        return;
    }
    if p.awaiting_pos.is_none() || contains_invalid(x, y, z, y_rot, x_rot) {
        server.disconnect_player(eid, mc_protocol::text::Text::translatable("multiplayer.disconnect.invalid_player_movement"));
        return;
    }
    let Some(pos) = p.awaiting_pos.take() else {
        server.disconnect_player(eid, mc_protocol::text::Text::translatable("multiplayer.disconnect.invalid_player_movement"));
        return;
    };
    let level = p.level;
    p.pos = pos;
    p.step_contact_dy = 0.0;
    p.last_good = pos;
    p.delta = Vec3::default();
    // The 26.3+ ack echoes the rotation the client actually ended at after
    // applying the teleport (relative teleports resolve against the client's
    // rotation). Adopt it so the tracker's next head/body sync matches the
    // client instead of snapping a player seen by other viewers.
    p.y_rot = movement::wrap_degrees(y_rot);
    p.x_rot = beichen_player::rotation::snap_x_rot(movement::wrap_degrees(x_rot));
    // A teleport ack resets the authoritative position under any buffered
    // anticheat move: the stale claim must never be evaluated after it.
    p.ac_pending_move = None;
    server.0.sync_waypoint_transmitter_pos(level, eid, pos);
    crate::anticheat_bridge::on_player_teleport_ack(server, eid, pos);
    server.check_chunk_crossing(eid);
}

/// `updateAwaitingTeleport` (`ServerGamePacketListenerImpl`):
/// while an ack is outstanding the position fields are ignored; >20 ticks
/// without the ack re-sends the teleport. Returns true when gated.
///
/// The re-send is `ServerGamePacketListenerImpl.teleport(x, y, z, yRot, xRot)`
/// → `teleport(PositionMoveRotation, Collections.emptySet())` →
/// `ServerPlayer.teleportSetPosition`, i.e. the connection-
/// teleport path and NOT `teleportTo`. That matters for a sleeper: the port
/// used to call `teleport_player`, the `/tp` path, whose
/// `ServerPlayer.teleportTo` wakes the player
/// (`ServerPlayer` `stopSleepInBed(true, true)`), so a merely slow
/// ack ejected a sleeping player from the bed after 21 ticks — a wake vanilla
/// never sends.
fn update_awaiting_teleport(server: &mut Server, eid: i32) -> bool {
    let Some(p) = server.0.players.players.get(&eid) else { return true };
    if p.awaiting_pos.is_some() {
        if server.0.core.tick_count - p.awaiting_teleport_time > 20 {
            let pos = p.awaiting_pos.unwrap();
            let (yr, xr) = (p.y_rot, p.x_rot);
            server.send_connection_teleport(eid, pos, yr, xr);
        }
        return true;
    }
    false
}

/// `clampHorizontal`/`clampVertical` (PacketUtils: clamp to ±3.0e7 / build).
fn clamp_horizontal(v: f64) -> f64 {
    v.clamp(-3.0e7, 3.0e7)
}

/// `containsInvalidValues` (`ServerGamePacketListenerImpl`): NaN coordinates are the only rejected
/// positions (an infinite coordinate is clamped, not a kick), while rotations are rejected when non-finite —
/// `!Floats.isFinite` catches both NaN and ±Inf.
fn contains_invalid(x: f64, y: f64, z: f64, y_rot: f32, x_rot: f32) -> bool {
    x.is_nan() || y.is_nan() || z.is_nan() || !y_rot.is_finite() || !x_rot.is_finite()
}

/// Shared `handleMovePlayer` body for the four serverbound move variants.
/// `pos`/`rot` absent = keep current (MovePlayerRot/StatusOnly).
pub(crate) fn move_player(
    server: &mut Server,
    eid: i32,
    pos: Option<(f64, f64, f64)>,
    rot: Option<(f32, f32)>,
    on_ground: bool,
    horizontal_collision: bool,
) {
    let _prof_move_total = crate::movement_profile::Guard::new(crate::movement_profile::MOVE_TOTAL);
    let prof_gate = crate::movement_profile::Guard::new(crate::movement_profile::GATE);
    let drop_second_position = server.0.core.config.drop_second_position_packet;
    let Some(p) = server.0.players.players.get_mut(&eid) else { return };
    let target = pos.map(|(x, y, z)| Vec3 { x, y, z }).unwrap_or(p.pos);
    let (dx, dy, dz) = (target.x - p.pos.x, target.y - p.pos.y, target.z - p.pos.z);
    if dx * dx + dy * dy + dz * dz > 1e-5 {
        p.last_action = std::time::Instant::now();
    }
    let (y_rot, x_rot) = rot.unwrap_or((p.y_rot, p.x_rot));
    if contains_invalid(target.x, target.y, target.z, y_rot, x_rot) {
        server.disconnect_player(eid, mc_protocol::text::Text::translatable("multiplayer.disconnect.invalid_player_movement"));
        return;
    }
    // `handleMovePlayer` (`ServerGamePacketListenerImpl`): a second position packet within one client
    // tick disconnects, unless `drop_second_position_packet` drops it; the flag clears on `ClientTickEnd`.
    if pos.is_some() {
        if p.received_position_this_tick {
            if drop_second_position {
                // The drop still takes the packet's rotation: a dropped pos+rot packet carries a fresh yaw/pitch
                // the server owns (thrown items, head yaw), like the awaiting-teleport branch, which ignores the
                // position while an ack is outstanding but applies the rotation (`ServerGamePacketListenerImpl.
                // `, `absSnapRotationTo`).
                tracing::debug!(eid, "dropped a second position packet in one client tick (drop_second_position_packet)");
                if rot.is_some() && p.has_client_loaded() {
                    p.y_rot = movement::wrap_degrees(y_rot);
                    p.x_rot = beichen_player::rotation::snap_x_rot(movement::wrap_degrees(x_rot));
                }
                return;
            }
            server.disconnect_player(eid, mc_protocol::text::Text::translatable("multiplayer.disconnect.invalid_player_movement"));
            return;
        }
        p.received_position_this_tick = true;
    }
    if !p.has_client_loaded() {
        return;
    }
    // `Mth.wrapDegrees` on the incoming rotation
    // (`ServerGamePacketListenerImpl`); every branch below stores it through `absSnapRotationTo`, which
    // clamps the pitch to ±90 (`Entity`), so a modified client cannot park a pitch of 170 on the player.
    let y_rot = movement::wrap_degrees(y_rot);
    let x_rot = beichen_player::rotation::snap_x_rot(movement::wrap_degrees(x_rot));
    p.received_move_packet_count += 1;
    // `updateAwaitingTeleport` — pos updates are ignored while an ack is
    // pending (rotation still applies).
    if update_awaiting_teleport(server, eid) {
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            p.y_rot = y_rot;
            p.x_rot = x_rot;
        }
        return;
    }
    let p = server.0.players.players.get_mut(&eid).unwrap();
    // Riders: the vehicle owns the position (`Entity.rideTick` →
    // `positionRider`, `Entity`) — `passengers::tick_riders`
    // writes the authoritative position every tick, so the client's
    // predicted mount position is discarded here. Rotation still applies
    // (the packet may carry a fresh yaw/pitch).
    if p.vehicle.is_some() {
        p.y_rot = y_rot;
        p.x_rot = x_rot;
        return;
    }
    let target = Vec3 {
        x: clamp_horizontal(target.x),
        y: target.y.clamp(-2.0e7, 2.0e7),
        z: clamp_horizontal(target.z),
    };
    // `movedDist` over (target - firstGood): NaN/inf anchors (a stale
    // `last_good` can't leak in — both anchors re-snap every tick and on
    // every teleport) or a non-finite claim would poison the subtraction, so
    // reject before simulating, like vanilla's `containsInvalidValues` +
    // moved-too-quickly ordering (collide over a huge swept box burns the
    // tick; the sneak-backoff probe loop can also spin on NaN/absurd dx).
    if !(p.first_good.x.is_finite() && p.first_good.y.is_finite() && p.first_good.z.is_finite()) {
        let back = p.pos;
        let (yr, xr) = (p.y_rot, p.x_rot);
        server.teleport_player(eid, server.player_level(eid), back, yr, xr);
        return;
    }
    let start = p.pos;
    let p_level = p.level;
    if pos.is_some()
        && (target.x != start.x || target.z != start.z)
        && server.level_knobs(p_level).paper_world.prevent_moving_into_unloaded_chunks
    {
        let target_chunk = mc_data::math::ChunkPos::new(
            target.x.floor() as i32 >> 4,
            target.z.floor() as i32 >> 4,
        );
        if !server.level(p_level).world.chunks.contains_key(&target_chunk) {
            // A movement demand inside the current view must not wait behind
            // the far edge. Do not generate terrain for arbitrary packet targets
            // or opt a non-loading spectator into loading chunks.
            let p = &server.0.players.players[&eid];
            let tracked = p.view.contains(target_chunk.x, target_chunk.z);
            let loading = p.view_loads;
            let seen = p.chunk_sender.seen.contains(&target_chunk);
            tracing::debug!(tracked, loading, seen, "move corrected: target column not resident");
            if tracked && loading {
                let world = &mut server.0.worlds.levels[p_level.0 as usize].world;
                if world.is_loaded(target_chunk) {
                    world.thaw_cold_chunk(target_chunk);
                } else if !world.is_loading(target_chunk) {
                    let p = server.0.players.players.get_mut(&eid).unwrap();
                    p.chunk_sender.prioritize_load(target_chunk);
                }
            }
            if !server.level(p_level).world.chunks.contains_key(&target_chunk) {
                server.send_connection_teleport(eid, start, y_rot, x_rot);
                return;
            }
        }
    }
    let p = server.0.players.players.get_mut(&eid).unwrap();
    let dist_first = (target.x - p.first_good.x, target.y - p.first_good.y, target.z - p.first_good.z);
    let moved_dist = dist_first.0 * dist_first.0 + dist_first.1 * dist_first.1 + dist_first.2 * dist_first.2;
    if !moved_dist.is_finite() {
        let back = p.pos;
        let (yr, xr) = (p.y_rot, p.x_rot);
        server.teleport_player(eid, server.player_level(eid), back, yr, xr);
        return;
    }
    // `if (this.player.isSleeping())` (`ServerGamePacketListenerImpl`):
    // a sleeper's position is not taken from the client. A claim more than one block
    // from the first-good anchor is snapped back to the server position through the
    // connection teleport, which does not wake the sleeper (`ServerPlayer.teleport`
    // does). Vanilla applies no rotation on this branch either.
    if p.sleeping_pos.is_some() {
        if moved_dist > 1.0 {
            let back = p.pos;
            server.send_connection_teleport(eid, back, y_rot, x_rot);
        }
        return;
    }
    // `expectedDist` — vanilla reads `player.getDeltaMovement().lengthSqr()`.
    // The port keeps that yardstick on its own field: `p.delta` is what the
    // server SENDS as the player's `Motion`, and an impulse applied between
    // the client's predicted move and this comparison (an entity push, which
    // vanilla orders by the network) must not retroactively make that move
    // illegal. `expected_dist` is seeded by the same impulses and decayed on
    // the tick boundary instead of by the `travelInAir` friction tail.
    let expected = p.expected_dist.x * p.expected_dist.x
        + p.expected_dist.y * p.expected_dist.y
        + p.expected_dist.z * p.expected_dist.z;
    // Rate gate (`tick` resets `known` to `received`; >5 extra move packets
    // per tick only count as one).
    let mut delta_packets = p.received_move_packet_count - p.known_move_packet_count;
    if delta_packets > 5 {
        delta_packets = 1;
    }
    // `moved too quickly` — 100 m/tick, 300 elytra. No
    // singleplayer/dimension/gamerule switches (always checked); fall-flying
    // is the synced pose.
    let fall_flying = crate::gameplay::glide::player_is_fall_flying(p);
    // `shouldCheckPlayerMovement(isFallFlying)` (`ServerGamePacketListenerImpl:
    // 1206-1216`): `PLAYER_MOVEMENT_CHECK` gates the whole check, and a gliding
    // player is only checked when `ELYTRA_MOVEMENT_CHECK` is on. (The
    // singleplayer-owner and dimension-change arms never apply here.)
    let movement_checked = crate::world::gamerules::get_bool(
        &server.0.core.gamerules,
        crate::world::gamerules::rules::PLAYER_MOVEMENT_CHECK,
    ) && (!fall_flying
        || crate::world::gamerules::get_bool(
            &server.0.core.gamerules,
            crate::world::gamerules::rules::ELYTRA_MOVEMENT_CHECK,
        ));
    let movement_bypass = server.0.players.movement_bypass_players.contains(&p.identity.uuid);
    let meters_per_tick = if fall_flying { movement::ELYTRA_METERS_PER_TICK } else { movement::METERS_PER_TICK };
    if movement_checked
        && !movement_bypass
        && moved_dist - expected > meters_per_tick * delta_packets as f64
    {
        let back = p.pos;
        let (yr, xr) = (p.y_rot, p.x_rot);
        if p.conn.is_bedrock() {
            p.first_good = back;
            p.last_good = back;
            p.delta = Vec3::default();
        } else {
            server.send_connection_teleport(eid, back, yr, xr);
        }
        return;
    }
    // `PlayerMoveEvent` gate — false cancels (combat locks, dome walls).
    // Old `p` borrow ends here; `target`/`start` are plain copies.
    // Opting-in `beichenmc:tick-batch@0.1.0` guests defer delivery to a single
    // `on_tick_batch` crossing at the end of `pump_events`; legacy unbatched
    // guests keep immediate synchronous `on_move_allowed` delivery.
    let mut batch_move = false;
    if server.listens(crate::gameplay::EventKind::MoveAllowed) {
        let (want_batch, want_sync) = server
            .services
            .game
            .as_deref()
            .map_or((false, true), |g| {
                let b = g.supports_tick_batch();
                let s = !b || g.has_unbatched_move_handler();
                (b, s)
            });
        if want_batch {
            batch_move = true;
        }
        if want_sync {
            let mut g = server.0.services.game.take();
            let allow = g
                .as_mut()
                .map(|g| g.on_move_allowed(server, eid, target))
                .unwrap_or(true);
            server.0.services.game = g;
            if !allow {
                let (pos, yr, xr) = {
                    let p = server.0.players.players.get(&eid).unwrap();
                    (p.pos, p.y_rot, p.x_rot)
                };
                server.teleport_player(eid, server.player_level(eid), pos, yr, xr);
                return;
            }
        }
    }
    // --- vanilla move simulation ---
    // `Player.updatePlayerPose` runs at the TARGET position before the move
    // is validated, so the box `isEntityCollidingWithAnythingNew` and the
    // moved-wrongly check use is the pose's own: a player crawling under a
    // trapdoor validates as 0.6x1.5, not 0.6x1.8. Without this the standing
    // box intersects the trapdoor and the move is rejected — the client shows
    // the crawl while the server pushes the player back out.
    //
    // Computed as a PURE read (`poses::pose_at`): nothing is stored, and in
    // particular the SWIMMING shared flag does NOT move here. Vanilla sets that
    // flag in the tick (`Entity.baseTick` → `updateSwimming`, `Entity`)
    // and publishes the pose in the same tick, so a packet-time flag write put
    // `flags=8|16` on the wire in ONE flush where the oracle shows `flags=8`
    // first and the swim pose+flag on the next.
    let trial_pose_for_validation = {
        let level = server.player_level(eid);
        let target_pos = Vec3::new(target.x, target.y, target.z);
        let spectator = server
            .players.players
            .get(&eid)
            .is_some_and(|p| p.gamemode == crate::player::GAMEMODE_SPECTATOR);
        let world_ptr: *const crate::world::World = &server.level(level).world;
        // SAFETY: `world_ptr` points into the level table, a different field of
        // the same `Server` the player map is borrowed from, and `pose_at` only
        // reads it.
        let world = unsafe { &*world_ptr };
        server
            .players.players
            .get(&eid)
            .map(|p| crate::gameplay::poses::pose_at(world, p, target_pos, spectator))
    };
    // Snapshot the pre-move state the checks need. `isInPostImpulseGraceTime()`
    // (`ServerGamePacketListenerImpl`, `LivingEntity`): a move inside the post-impulse
    // grace window is exempt from the moved-wrongly set-back — the impulse (mace smash, wind charge, enchantment
    // impulse) is server-side velocity the client's claim cannot predict, so a clip against a wall is accepted.
    let (cur_pos, cur_on_ground, gamemode, is_flying, orig_pose, pose_id, in_impulse_grace, bypass, is_bedrock, last_good) = {
        let p = server.0.players.players.get(&eid).unwrap();
        (
            p.pos,
            p.on_ground,
            p.gamemode,
            p.is_flying,
            p.pose,
            trial_pose_for_validation.unwrap_or(p.pose),
            p.impulse_grace > 0,
            server.0.players.movement_bypass_players.contains(&p.identity.uuid),
            p.conn.is_bedrock(),
            p.last_good,
        )
    };
    // `noPhysics`: spectator (`Player.tick` sets `noPhysics = isSpectator()`,
    // Player), or an authorized flying movement-bypass session (e.g.
    // creative no-clip / arcball camera). Sleeping short-circuits the same way.
    let no_physics = gamemode == crate::player::GAMEMODE_SPECTATOR || (bypass && is_flying);
    let sleeping = pose_id == crate::player::pose::SLEEPING;
    // Delta the client claims from the last authoritative anchor. The
    // moved-too-quickly gate above already rejected absurd claims, but a
    // stale `last_good` would still send a huge swept box into `collide`
    // (chunk-scan cost scales with its volume — a teleport-stale anchor
    // wedges the tick). Clamp the sim delta to the same per-tick budget:
    // legit moves pass through untouched, only the wedge path is cut.
    let mut delta_claim = Vec3::new(target.x - last_good.x, target.y - last_good.y, target.z - last_good.z);
    if !delta_claim.x.is_finite() || !delta_claim.y.is_finite() || !delta_claim.z.is_finite() {
        let back = server.0.players.players.get(&eid).unwrap().pos;
        let (yr, xr) = server.0.players.players.get(&eid).map(|p| (p.y_rot, p.x_rot)).unwrap_or((0.0, 0.0));
        server.send_connection_teleport(eid, back, yr, xr);
        return;
    }
    // Per-tick speed budget, same units as moved-too-quickly (metres, not
    // squared): >100 (300 elytra) in one packet is never legit — clamp the
    // physics delta so the swept-box scan stays bounded.
    let max_d = if pose_id == crate::player::pose::FALL_FLYING { 300.0 } else { 100.0 };
    let claim_len = (delta_claim.x * delta_claim.x + delta_claim.y * delta_claim.y + delta_claim.z * delta_claim.z).sqrt();
    if claim_len > max_d {
        let k = max_d / claim_len;
        delta_claim.x *= k;
        delta_claim.y *= k;
        delta_claim.z *= k;
    }
    let exempt = movement::moved_wrongly_exempt(gamemode) || in_impulse_grace;
    // Zero-delta fast path for `MovePlayerRot` / `MovePlayerStatusOnly` when
    // stationary (`pos.is_none()`, anchor == current pos, and pose unchanged):
    // `collide(box, ZERO)` returns `ZERO`, residual is `0.0` (`fail == false`),
    // and `collides_with_anything_new(old_box, old_box)` is vacuously `false`.
    let zero_delta_stationary =
        pos.is_none() && target == last_good && target == cur_pos && pose_id == orig_pose;
    // `player.move(MoverType.PLAYER, delta)`: sneak edge backoff (players
    // only) + `collide` with the step-height attribute. Skipped for
    // spectator/no-physics and sleeping (short-circuits there).
    prof_gate.stop();
    let mut collided: Option<(Vec3, Vec3)> = None;
    // Set when the physics sweep below filled `ac_move_colliders` for
    // this move's anticheat snapshot (reused colliders, no second query).
    let mut ac_colliders_filled = false;
    let accepted = if no_physics || sleeping {
        true
    } else if zero_delta_stationary {
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            p.stuck_speed_multiplier = Vec3::ZERO;
        }
        collided = Some((Vec3::ZERO, Vec3::ZERO));
        true
    } else {
        // `Entity.move` (`Entity`): a pending
        // `stuckSpeedMultiplier` (`makeStuckInBlock`,
        // `Entity` — powder snow, cobwebs, sweet berries)
        // scales this move's delta and clears — taken here, at move entry.
        let (stuck, sneaking, step, scale, fall_dist, walk_powder) = server
            .0
            .players
            .players
            .get_mut(&eid)
            .map(|p| {
                let m = p.stuck_speed_multiplier;
                p.stuck_speed_multiplier = Vec3::ZERO;
                (
                    m,
                    p.input_shift,
                    movement::step_height_for(p),
                    p.scale(),
                    p.fall_distance,
                    crate::player::can_walk_on_powder_snow(p),
                )
            })
            .unwrap_or((Vec3::ZERO, false, movement::STEP_HEIGHT, 1.0, 0.0, false));
        let prof_collide = crate::movement_profile::Guard::new(crate::movement_profile::PHYSICS_COLLIDE);
        let old_box = movement::player_box_scaled(pose_id, cur_pos, scale);
        // `Entity.collide` (`Entity`) and the post-move checks read the entity colliders of the swept box
        // (`EntityGetter.getEntityCollisions`, `EntityGetter`). The sweep is the claimed move, reaching the
        // target too, grown by the step-up reach (`aabb.expandTowards(movement).expandTowards(0, maxUpStep, 0)`).
        let to_target = Vec3::new(target.x - cur_pos.x, target.y - cur_pos.y, target.z - cur_pos.z);
        let sweep = old_box
            .expanded_towards_vec(delta_claim)
            .expanded_towards_vec(to_target)
            .expanded_towards(0.0, step as f64, 0.0);
        thread_local! {
            static MOVE_COLLIDERS: std::cell::RefCell<Vec<mc_data::math::Aabb>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        let mut colliders = MOVE_COLLIDERS.with(|c| std::mem::take(&mut *c.borrow_mut()));
        colliders.clear();
        crate::gameplay::mobs::player_entity_colliders(server, p_level, eid, sweep, &mut colliders);
        let getter = beichen_world::state::CachedWorld4x4::new(&server.level(p_level).world);
        // `Player.maybeBackOffFromEdge` (Player): only when
        // sneaking, not moving upward, and above ground. Creative flyers are
        // exempt via `abilities.flying`; approximate with the gamemode.
        //
        // `EntityCollisionContext.of(player)` (EntityCollisionContext:
        // the `new EntityCollisionContext(entity, false, false)` branch):
        // `entityBottom` = the pre-move `entity.getY()` (feet), `descending`
        // = `isShiftKeyDown`. Scaffolding + powder snow read this.
        let mut ctx = mc_physics::EntityCtx::moving(cur_pos.y, sneaking);
        ctx.fall_distance = fall_dist;
        ctx.can_walk_on_powder_snow = walk_powder;
        let mut d = delta_claim;
        if !is_bedrock && sneaking && d.y <= 0.0 && cur_on_ground && gamemode != crate::player::GAMEMODE_CREATIVE {
            d = sneak_backoff(d, step, &old_box, &getter, &colliders, ctx);
        }
        // `Entity.move` (`Entity`): the stuck multiplier scales
        // the delta the move receives.
        if stuck.x * stuck.x + stuck.y * stuck.y + stuck.z * stuck.z > 1.0e-7 {
            d = Vec3::new(d.x * stuck.x, d.y * stuck.y, d.z * stuck.z);
        }
        let start_box = movement::player_box_scaled(pose_id, cur_pos, scale);
        let (movement, _) = mc_physics::collide(start_box, d, step, cur_on_ground, &getter, &colliders, Some(ctx));
        collided = Some((d, movement));
        prof_collide.stop();
        let prof_validate = crate::movement_profile::Guard::new(crate::movement_profile::PHYSICS_VALIDATE);
        let sim = Vec3::new(cur_pos.x + movement.x, cur_pos.y + movement.y, cur_pos.z + movement.z);
        // `moved wrongly` residual + fail bit (`ServerGamePacketListenerImpl`).
        // For Bedrock clients, use BDS's `movement-correction-threshold` (`0.5` blocks -> `0.25` sq)
        // to absorb step-height (`0.5625` vs `0.6`) and water-acceleration differences without rubber-banding.
        let mc = movement::validate_move(target, sim);
        let moved_wrongly = if is_bedrock {
            mc.residual_sq > 0.25
        } else {
            mc.fail
        };
        let fail = moved_wrongly && !exempt;
        // `isEntityCollidingWithAnythingNew(level, player, oldAABB, target)`.
        // Bedrock transmits `PlayerAuthInput` in `f32`, whose ULP quantization (~1e-4 at large coords)
        // can graze a floor or adjacent wall by a fraction of a millimeter; shrink `new_box` by 1 mm
        // for Bedrock players so legitimate walking/swimming never false-rejects on flat floors or corners.
        let mut new_box = movement::player_box_scaled(pose_id, target, scale);
        if is_bedrock {
            const EPS: f64 = 1.0e-3;
            new_box = mc_data::math::Aabb::new(
                new_box.min_x + EPS,
                new_box.min_y + EPS,
                new_box.min_z + EPS,
                new_box.max_x - EPS,
                new_box.max_y - EPS,
                new_box.max_z - EPS,
            );
        }
        let any_new = mc_physics::collides_with_anything_new(old_box, new_box, &getter, &colliders, Some(ctx));
        // Defer `level.noCollision(player, oldAABB)` lazily: `accept_move` only reads
        // `old_collides` when `fail && !any_new` (<0.1% of moves).
        let old_collides = if fail && !any_new {
            mc_physics::box_collides(old_box, &getter, &colliders, Some(ctx))
                || mc_physics::collide::box_hits_border(old_box, &getter)
        } else {
            false
        };
        prof_validate.stop();
        // Hand the validated entity colliders to the anticheat snapshot
        // (copied into the player's spare buffer): evaluation — possibly
        // deferred to ClientTickEnd — must not re-query entity colliders.
        if server.0.services.anticheat.engine.config.enabled {
            ac_colliders_filled = true;
            if let Some(p) = server.0.players.players.get_mut(&eid) {
                p.ac_move_colliders.clear();
                p.ac_move_colliders.extend_from_slice(&colliders);
            }
        }
        colliders.clear();
        MOVE_COLLIDERS.with(|c| {
            let mut slot = c.borrow_mut();
            if slot.capacity() < colliders.capacity() {
                *slot = colliders;
            }
        });
        movement::accept_move(fail, old_collides, any_new, no_physics, sleeping)
    };
    if !accepted {
        // `player.move(MoverType.PLAYER, …)` runs before the validation (`ServerGamePacketListenerImpl`), so the
        // simulated collision has already set the flags on a rejected claim: `verticalCollisionBelow` refreshes on-ground
        // when the delta has a vertical part, and `horizontalCollision` always refreshes (`Entity`). The
        // teleport back does not touch them.
        if let Some((d, m)) = collided {
            let below = d.y != m.y && d.y < 0.0;
            if let Some(p) = server.0.players.players.get_mut(&eid) {
                if d.y != 0.0 {
                    p.on_ground = below;
                }
                p.horizontal_collision = d.x != m.x || d.z != m.z;
            }
        }
        // `this.teleport(startX, startY, startZ, targetYRot, targetXRot)`: the connection teleport, which
        // leaves fall distance alone (`Entity.teleportSetPosition`). The `doCheckFallDamage` that follows in vanilla
        // runs on the zero delta from the restored position, so the rejected downward delta banks nothing.
        let mut rejected_fall_from = None;
        if on_ground
            && let Some(p) = server.0.players.players.get_mut(&eid)
        {
            // `doCheckFallDamage(getX() - startX, …, isOnGround)` after the restoring teleport: the delta is zero, so
            // nothing is banked, but a claimed landing still resets the fall distance through `ServerPlayer.resetFallDistance`.
            if p.fall_distance > 0.0 {
                p.last_fall_distance = p.last_fall_distance.max(p.fall_distance);
            }
            if let Some(start_pos) = p.starting_to_fall_position.take()
                && p.health > 0.0
            {
                rejected_fall_from = Some(start_pos);
            }
            p.fall_distance = 0.0;
        }
        if is_bedrock {
            // Bedrock handles movement setbacks via native `CorrectPlayerMovePrediction` in `bedrock_play.rs`;
            // avoid sending Java `MovePlayer::Teleport` + `awaiting_pos` stalls that cause double rollbacks.
            let mut setback_level = None;
            if let Some(p) = server.0.players.players.get_mut(&eid) {
                p.pos = start;
                p.first_good = start;
                p.last_good = start;
                p.delta = Vec3::default();
                setback_level = Some(p.level);
            }
            if let Some(lvl) = setback_level {
                server.0.sync_waypoint_transmitter_pos(lvl, eid, start);
            }
        } else {
            server.send_connection_teleport(eid, start, y_rot, x_rot);
        }
        if let Some(start_pos) = rejected_fall_from {
            crate::gameplay::advancements::fall_from_height(server, eid, [start_pos.x, start_pos.y, start_pos.z]);
        }
        return;
    }
    // Accept: `absSnapTo(target)` + ground/fall/stats.
    // Fuse water, lava, cobweb, climbable, and flight-check inputs over a single
    // `CachedWorld4x4` pass (instead of 4 separate AABB world scans per move).
    server.mob_ai_players_changed();
    let delta = Vec3 { x: target.x - start.x, y: target.y - start.y, z: target.z - start.z };
    let server_allows_flight = server.0.core.config.allow_flight;
    let prof_fluids = crate::movement_profile::Guard::new(crate::movement_profile::FLUIDS);
    let (in_water, in_lava, in_liquid, in_cobweb, on_climbable, impulse_reset, may_be_floating) = match server.0.players.players.get(&eid) {
        Some(p0) => {
            let world = &server.level(p0.level).world;
            let cached = beichen_world::state::CachedWorld4x4::new(world);
            // Cobweb only clears `fall_distance`/`last_fall_distance` or skips `delta.y < 0` accumulation.
            let need_cobweb = p0.fall_distance > 0.0 || p0.last_fall_distance > 0.0 || delta.y < 0.0;
            let (in_water, in_lava, in_cobweb) =
                scan_player_fluid_and_cobweb(&cached, target, need_cobweb);
            let in_liquid = in_water || in_lava;
            let landed_in_liquid = in_liquid && p0.delta.y < 9.999999747378752E-6;
            let spectator = p0.gamemode == crate::player::GAMEMODE_SPECTATOR;
            let fall_flying = crate::gameplay::glide::player_is_fall_flying(p0);
            let spin = p0.auto_spin_attack_ticks > 0;
            // `LivingEntity.onClimbable` (`LivingEntity`), evaluated the way
            // `ServerGamePacketListenerImpl` does for the impulse reset. The
            // scan is skipped whenever ground contact or a fluid landing already
            // resets the fall distance (`handleOnClimbable`'s `resetFallDistance`,
            // `LivingEntity`, can add nothing to those) — the exact cases the
            // climbable state matters for are airborne, fluid-free moves.
            let on_climbable = if on_ground || landed_in_liquid || spectator || fall_flying || spin {
                false
            } else {
                let feet = mc_data::math::BlockPos::new(
                    target.x.floor() as i32,
                    target.y.floor() as i32,
                    target.z.floor() as i32,
                );
                crate::gameplay::vehicle::living_on_climbable(world, feet, spectator, fall_flying)
            };
            let reset = on_ground || landed_in_liquid || spectator || fall_flying || spin || on_climbable;
            let oy_dist = delta.y as f32;
            static LEVITATION_ID: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
            let levitation_id = *LEVITATION_ID
                .get_or_init(|| crate::gameplay::health::effect_id("minecraft:levitation"));
            let levitating = !p0.effects.is_empty() && p0.effects.contains_key(&levitation_id);
            let mayfly = p0.may_fly.unwrap_or(
                p0.gamemode == crate::player::GAMEMODE_CREATIVE
                    || p0.gamemode == crate::player::GAMEMODE_SPECTATOR,
            );
            let may_be_floating = oy_dist >= -0.03125
                && !on_ground
                && !spectator
                && !server_allows_flight
                && !mayfly
                && !levitating
                && !fall_flying
                && !spin;
            (in_water, in_lava, in_liquid, in_cobweb, on_climbable, reset, may_be_floating)
        }
        None => (false, false, false, false, false, false, false),
    };
    // Gate `no_blocks_around_player` on the exact flight-check predicate (>98% skipped!).
    let no_blocks = if may_be_floating {
        crate::gameplay::vehicle::no_blocks_around_player(server, eid, pose_id, target)
    } else {
        false
    };
    prof_fluids.stop();
    // `ServerPlayer.resetFallDistance`'s trigger input — taken
    // inside the borrow below, fired after it ends.
    let mut fall_from_height_start: Option<Vec3> = None;
    // `ServerPlayer.trackStartFallingPosition`'s FALL_AFTER_EXPLOSION input.
    let mut explosion_fall: Option<(Vec3, Option<beichen_player::ExplosionCause>)> = None;
    // `Entity.move` → `recordMovement(moverType, movement)` (Entity, 787-789, 26.3): a PLAYER
    // move feeds the player's stepped tracker as predicted movement (`applyPredictedMovement`). The
    // physics branch records the resolved movement when it is non-trivial (Entity); the
    // noPhysics branch records the claimed delta (Entity).
    let recorded = match collided {
        Some((d, m)) => {
            let m_len = m.x * m.x + m.y * m.y + m.z * m.z;
            let d_len = d.x * d.x + d.y * d.y + d.z * d.z;
            (m_len > 1.0e-7 || d_len - m_len < 1.0e-7).then_some(m)
        }
        None if no_physics => Some(delta),
        None => None,
    };
    if let (Some(m), Some(tr)) = (recorded, server.0.players.tracker.tracked.get_mut(&eid))
        && (m.x != 0.0 || m.y != 0.0 || m.z != 0.0)
    {
        tr.record_movement(m);
    }
    // A knockback folded into the delta and not yet sent: `hurt_marked` (`Entity.syncVelocity`) leaves on the tracker
    // pass's velocity tail, and a `needs_sync` push (`Entity.push`) on its motion send. The sync must send that
    // knockback, so the writeback below keeps it (see there).
    let knockback_pending = server.0.players.players.get(&eid).is_some_and(|p| p.velocity_sync)
        || server.0.players.tracker.tracked.get(&eid).is_some_and(|t| t.needs_sync);
    let p = server.0.players.players.get_mut(&eid).unwrap();
    // `ServerGamePacketListenerImpl` jump detection: was
    // on-ground, now airborne + moving up → `ServerPlayer.jumpFromGround`
    // (exhaustion 0.2 sprint / 0.05 walk + stat). Read pre-apply state here;
    // the exhaustion lands after the position write below.
    let was_on_ground = p.on_ground;
    let sprinting = p.is_sprinting();
    let jumping = was_on_ground && !on_ground && delta.y > 0.0;
    // `player.absSnapTo(targetX, targetY, targetZ, yRot, xRot)` — the claim
    // becomes authoritative (the sim only gates, never rewrites).
    let move_level = p.level;
    p.pos = target;
    p.step_contact_dy = 0.0;
    p.y_rot = y_rot;
    p.x_rot = x_rot;
    p.on_ground = on_ground;
    p.horizontal_collision = horizontal_collision;
    p.client_is_floating = may_be_floating && no_blocks;
    if !p.client_is_floating {
        p.above_ground_tick_count = 0;
    }
    static SLOW_FALLING_ID: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    let slow_falling_id =
        *SLOW_FALLING_ID.get_or_init(|| crate::gameplay::health::effect_id("minecraft:slow_falling"));
    let slow_falling = !p.effects.is_empty() && p.effects.contains_key(&slow_falling_id);
    if in_water || in_cobweb || on_climbable || (slow_falling && delta.y <= 0.0) {
        // `LivingEntity.handleOnClimbable` (`LivingEntity`) opens with
        // `resetFallDistance()` for any climber, and `LivingEntity.travelInAir`
        // calls `resetFallDistance()` whenever falling (`delta.y <= 0`) under
        // `SLOW_FALLING`, so fall distance stays 0 (preventing both fall damage
        // and critical/smash hits while slow-falling).
        p.fall_distance = 0.0;
        p.last_fall_distance = 0.0;
    } else if delta.y < 0.0 {
        // `Entity.checkFallDamage` accumulation (`Entity`), through the rules path with its `(float)` cast.
        p.fall_distance = mc_rules::fall::accumulate_fall_distance(p.fall_distance, delta.y, false);
        // `Entity.checkFallDistanceAccumulation` (`Entity`): a descent slower
        // than 0.5 per tick caps the banked distance at one block. Vanilla runs
        // it for the glide of `updateFallFlying` (`LivingEntity`) and leash
        // pulls, never for free fall — a free fall passes `-0.5` within a few
        // ticks and a cap there would under-measure every landing.
        if crate::gameplay::glide::player_is_fall_flying(p) {
            p.fall_distance = mc_rules::fall::check_fall_distance_accumulation(p.fall_distance, delta.y);
        }
    }
    // `ServerPlayer.trackStartFallingPosition` (`ServerPlayer`) runs
    // once per tick, AFTER `Player.aiStep`'s flying reset (`Player`).
    // A flying player (creative flight, spectator) therefore never has a positive
    // fall distance at that point and records no start. This port runs the check
    // at packet time, so the flying gate reproduces the tick-time outcome: the
    // move's descent is banked into `fall_distance` above and cleared by
    // `health::tick_player` before the tick-time track would read it.
    // The first moment with a positive fall distance records where the fall
    // began, for `resetFallDistance`'s `fall_from_height`; when the last blast that touched the
    // player went off at or below that point, FALL_AFTER_EXPLOSION fires with its cause.
    if p.fall_distance > 0.0 && !p.is_flying && p.starting_to_fall_position.is_none() {
        p.starting_to_fall_position = Some(p.pos);
        if let Some(impact) = p.current_explosion_impact_pos
            && impact.y <= p.pos.y
        {
            explosion_fall = Some((impact, p.current_explosion_cause.take()));
        }
        p.current_explosion_impact_pos = None;
        p.current_explosion_cause = None;
    }
    let mut landed_with_fall = false;
    if on_ground {
        if p.fall_distance > 0.0 {
            p.last_fall_distance = p.last_fall_distance.max(p.fall_distance);
            landed_with_fall = true;
        }
        // `resetFallDistance`: `getHealth() > 0 && startingToFallPosition != null`
        // → `FALL_FROM_HEIGHT.trigger(this, startingToFallPosition)`, then the
        // start clears regardless of health.
        if p.health > 0.0 {
            fall_from_height_start = p.starting_to_fall_position.take();
        } else {
            p.starting_to_fall_position = None;
        }
        p.fall_distance = 0.0;
    }
    // `if (movedUpwards) this.player.resetFallDistance();` (`ServerGamePacketListenerImpl`), where
    // `yDist` is measured from the last good position. Through `ServerPlayer.resetFallDistance` (`ServerPlayer`):
    // FALL_FROM_HEIGHT fires for a live player with a recorded fall start, and the start is cleared either way.
    if target.y - p.last_good.y > 0.0 {
        p.fall_distance = 0.0;
        if let Some(start_pos) = p.starting_to_fall_position.take()
            && p.health > 0.0
        {
            fall_from_height_start = Some(start_pos);
        }
    }
    // `Entity.move`'s deltaMovement writeback (Entity): the
    // SERVER-side velocity — horizontal collisions zero that axis
    // (`xCollision ? 0 : delta.x`), a vertical collision
    // (`delta.y != movement.y`) runs `Block.updateEntityMovementAfterFallOn`
    // which zeroes `delta.y` (Block). Uncollided horizontal
    // axes take the accepted move's displacement — the client runs the
    // same travel integration vanilla's server does, so it is the same
    // number up to f32 rounding — while `delta.y` keeps the server
    // bookkeeping (`travelInAir` gravity lands it at -0.0784 for a
    // standing player; `player_tick` advances it once per tick).
    // Except while a deferred knockback is pending: vanilla never writes the
    // displacement into `deltaMovement`, so the next sync sends the knockback
    // the hit folded in (0.2184 along an arrow's flight). Taking the
    // displacement there sent a standing victim zero and a running one its own
    // speed instead of the push.
    // `collided=None` is vanilla's `noPhysics` early branch in `move`
    // (Entity) — no writeback at all.
    let mut step_clipped = None;
    if let Some((move_in, movement)) = collided {
        p.delta.x = if (move_in.x - movement.x).abs() >= 9.999999747378752E-6 {
            0.0
        } else if knockback_pending {
            p.delta.x
        } else {
            delta.x
        };
        p.delta.z = if (move_in.z - movement.z).abs() >= 9.999999747378752E-6 {
            0.0
        } else if knockback_pending {
            p.delta.z
        } else {
            delta.z
        };
        if move_in.y != movement.y {
            p.delta.y = 0.0;
        } else if !knockback_pending && (delta.y > 1.0e-7 || (in_liquid && delta.y.abs() > 1.0e-7)) {
            // Track upward jumps/climbs and fluid vertical movement so lava/fire
            // `markHurt` velocity syncs never overwrite an ascending or swimming
            // player with stale free-fall gravity. Standing-still moves keep
            // `p.delta.y` untouched (`-0.0784` on ground).
            p.delta.y = delta.y;
        }
        step_clipped = Some(movement);
    }
    p.last_good = p.pos;
    // `tryResetCurrentImpulseContext` (`LivingEntity`): clears the impact only
    // once the post-impulse grace has run out (`resetCurrentImpulseContext`).
    // Vanilla runs it inside `causeFallDamage` — *after* the landing damage is
    // computed — but the packet listener reaches it ahead of the fall check,
    // so a ground landing that banks fall distance for `tick_fall` must not
    // drop the impact here: `hurt_player_cause`'s landing path reads
    // `impulse_impact` first and then clears it in the same cases
    // (`damage > 0`, or a step-out at/above the impact point with the grace
    // over — `tryReset`'s `effectiveDistance <= 0` branch). A reset trigger
    // that is not a banked landing — grabbing a ladder, touching water,
    // gliding — still clears an expired impact immediately, since the player
    // never took the fall the impulse was protecting against.
    let lava_fall_preserved = in_lava
        && !in_water
        && !in_cobweb
        && !on_climbable
        && (p.fall_distance > 0.0 || p.last_fall_distance > 0.0);
    if impulse_reset
        && p.impulse_grace == 0
        && !(on_ground && p.last_fall_distance > 0.0)
        && !lava_fall_preserved
    {
        p.impulse_impact = None;
    }
    server.0.sync_waypoint_transmitter_pos(move_level, eid, target);
    if let Some(start) = fall_from_height_start {
        crate::gameplay::advancements::fall_from_height(server, eid, [start.x, start.y, start.z]);
    }
    if let Some((impact, cause)) = explosion_fall {
        crate::gameplay::advancements::fall_after_explosion(
            server,
            eid,
            [impact.x, impact.y, impact.z],
            cause.as_ref(),
        );
    }
    server.check_move_tracking(eid, start, target);
    // `Entity.move`'s side-effect tail (`Entity`): the
    // `checkFallDamage` ground-branch `gameEvent(HIT_GROUND)`
    // and `applyMovementEmissionAndPlaySound`'s
    // `gameEvent(STEP)` — both skipped on the `noPhysics`
    // early branch (`collided = None`) and, for STEP, on riders
    // (`!isPassenger()`).
    // ET4: advance `StepTracker` directly via pure `step_movement_deferred` and
    // only construct `LevelCtx` (O(P) probe snapshot) when a vibration actually
    // triggers AND `world.game_event_listeners` is non-empty!
    let prof_effects = crate::movement_profile::Guard::new(crate::movement_profile::EFFECTS_STEP);
    {
        let level = server.player_level(eid);
        let effect_pos = crate::gameplay::entities::block_pos_of(Vec3 {
            x: target.x,
            y: target.y - 0.20000000298023224,
            z: target.z,
        });
        let (effect, has_listeners) = {
            let world = &server.level(level).world;
            (world.block_state(effect_pos), !world.game_event_listeners.is_empty())
        };
        if landed_with_fall && has_listeners {
            // `gameEvent(HIT_GROUND, this.position, Context.of(this,
            // onState))` (`Entity`) — `onState` is the
            // `getOnPosLegacy` state.
            use beichen_world::LevelAccess as _;
            server.level_ctx(level).game_event(
                beichen_world::game_event::GameEvent::HIT_GROUND,
                target,
                beichen_world::game_event::GameEventCtx::of(Some(eid), Some(effect)),
            );
        }
        if let Some(clipped) = step_clipped {
            let (mut tracker, crouching, emits_sounds) = server
                .0
                .players
                .players
                .get(&eid)
                .map(|p| (p.step, p.is_crouching(), p.gamemode != crate::player::GAMEMODE_SPECTATOR))
                .unwrap_or((Default::default(), false, true));
            let step_out = beichen_world::game_event::step_movement_deferred(
                &mut tracker,
                clipped,
                effect,
                beichen_world::game_event::StepFlags {
                    emits_sounds,
                    on_ground,
                    crouching,
                    swimming: pose_id == crate::player::pose::SWIMMING,
                    in_water,
                    // `Entity.isFlapping()` is `false` for players
                    // (`Entity`).
                    flapping: false,
                },
            );
            if let Some(p) = server.0.players.players.get_mut(&eid) {
                p.step = tracker;
            }
            if has_listeners && (step_out.splash || step_out.flap || step_out.step || step_out.swim) {
                use beichen_world::LevelAccess as _;
                let mut ctx = server.level_ctx(level);
                if step_out.splash {
                    ctx.game_event(
                        beichen_world::game_event::GameEvent::SPLASH,
                        target,
                        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
                    );
                }
                if step_out.flap {
                    ctx.game_event(
                        beichen_world::game_event::GameEvent::FLAP,
                        target,
                        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
                    );
                }
                if step_out.step {
                    ctx.game_event(
                        beichen_world::game_event::GameEvent::STEP,
                        target,
                        beichen_world::game_event::GameEventCtx::of(Some(eid), Some(effect)),
                    );
                }
                if step_out.swim {
                    ctx.game_event(
                        beichen_world::game_event::GameEvent::SWIM,
                        target,
                        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
                    );
                }
            }
            let sounds = step_out.sounds;
            // The sounds reach the other players only (`Player.playSound`, `Player`).
            if sounds.splash {
                crate::gameplay::mobs::step_sounds::play_player_splash_sound(server, eid, target);
            }
            if sounds.walk {
                crate::gameplay::mobs::step_sounds::play_player_walk_sounds(server, eid, target, effect_pos, effect, in_water);
                crate::gameplay::mobs::step_sounds::play_player_amethyst_chime(server, eid, target, effect);
            } else if sounds.swim {
                crate::gameplay::mobs::step_sounds::play_player_swim_sound(server, eid, target);
            }
        }
    }
    prof_effects.stop();
    let prof_stats = crate::movement_profile::Guard::new(crate::movement_profile::MOVE_STATS);
    // `ServerPlayer.checkMovementStatistics` (ServerPlayer)
    // → `causeFoodExhaustion`: sprint 0.1/m, swim/water 0.01/m, walk/crouch
    // 0.0/m, airborne nothing. Jump handled above (`jumpFromGround` —
    // ServerPlayer). All no-op in creative/spectator via
    // `cause_exhaustion`. Uses actual client deltas (move-packet deltas),
    // like vanilla's `clientDeltaMovement`.
    if jumping {
        crate::gameplay::health::cause_exhaustion(
            server,
            eid,
            if sprinting { 0.2 } else { 0.05 },
        );
    }
    {
        let dx = delta.x;
        let dy = delta.y;
        let dz = delta.z;
        if dx != 0.0 || dy != 0.0 || dz != 0.0 {
            let (sprinting_now, eye_height) = server
                .players.players
                .get(&eid)
                .map(|p| (p.is_sprinting(), p.eye_height()))
                .unwrap_or((false, 1.62));
            // `ServerPlayer.checkMovementStatistics` (ServerPlayer), in vanilla's order: swimming
            // and eye-in-water cost 0.01/m of the full 3D distance; standing in water costs
            // 0.01/m horizontally; on the ground only sprinting costs 0.1/m, walking and
            // crouching 0.0. Lava is not water and takes the ground branch.
            // The eye sits at the pose-dependent eye height (`Player.getEyeHeight`); the water test reads the
            // block the point lies in and its surface, as `Entity.isEyeInFluid` does.
            let (in_water, eye_water) = {
                let level = server.level(server.player_level(eid));
                let get = |pos: mc_data::math::BlockPos| level.world.block_state(pos);
                let feet = crate::gameplay::entities::block_pos_of(target);
                let in_water = fluid_cell(get(feet)).is_some_and(|c| c.kind.is_water());
                let eye = Vec3 { x: target.x, y: target.y + eye_height, z: target.z };
                let eye_pos = crate::gameplay::entities::block_pos_of(eye);
                let eye_water = fluid_cell(get(eye_pos)).is_some_and(|c| {
                    c.kind.is_water() && eye.y < eye_pos.y as f64 + fluid_surface_height(&get, eye_pos, c) as f64
                });
                (in_water, eye_water)
            };
            // `ServerPlayer.checkMovementStatistics` tests `isSwimming()` first: the SWIMMING shared flag,
            // which `updateSwimming` sets while sprinting in water, and costs the 3D distance as the eye branch does.
            let swimming = server
                .players.players
                .get(&eid)
                .is_some_and(|p| p.shared_flag_bits & crate::player::shared_flags::SWIMMING != 0);
            if swimming || eye_water {
                let dist_cm = ((dx * dx + dy * dy + dz * dz).sqrt() * 100.0).round() as i32;
                if dist_cm > 0 {
                    crate::gameplay::health::cause_exhaustion(server, eid, 0.01 * dist_cm as f32 * 0.01);
                }
            } else if in_water {
                let dist_cm = ((dx * dx + dz * dz).sqrt() * 100.0).round() as i32;
                if dist_cm > 0 {
                    crate::gameplay::health::cause_exhaustion(server, eid, 0.01 * dist_cm as f32 * 0.01);
                }
            } else if on_ground {
                let dist_cm = ((dx * dx + dz * dz).sqrt() * 100.0).round() as i32;
                if dist_cm > 0 && sprinting_now {
                    crate::gameplay::health::cause_exhaustion(server, eid, 0.1 * dist_cm as f32 * 0.01);
                }
            }
        }
    }
    prof_stats.stop();
    // `Entity.setPos` → `levelCallback.onMove` (`Entity`): a
    // moved player re-evaluates its own waypoint connections and, as a
    // transmitter, refreshes the others (`ServerChunkCache.move`,
    // `ServerChunkCache`).
    // `Entity.setPos` → `levelCallback.onMove` (`Entity`): re-evaluate waypoints
    // only on block crossings (sub-block motion never changes block/chunk/azimuth waypoints).
    if start.x.floor() as i32 != target.x.floor() as i32
        || start.y.floor() as i32 != target.y.floor() as i32
        || start.z.floor() as i32 != target.z.floor() as i32
    {
        let prof_chunk = crate::movement_profile::Guard::new(crate::movement_profile::CHUNK_CROSS);
        crate::gameplay::waypoints::on_move(server, eid);
        prof_chunk.stop();
    }
    // Anticheat feed, synchronized to client-tick boundaries: snapshot the
    // packet-time state the engine needs (actual sprint flag, authoritative
    // sneak input, trial pose, server tick, packet timestamp). The bridge
    // evaluates modern Java positional moves at `ClientTickEnd` (except
    // under Mitigate, where they evaluate now), legacy/Bedrock moves
    // immediately, and never lets rotation/status-only packets advance
    // movement prediction.
    let prof_anticheat = crate::movement_profile::Guard::new(crate::movement_profile::ANTICHEAT);
    let mut ac_setback = None;
    if server.0.services.anticheat.engine.config.enabled {
        let (ac_sprinting, ac_sneaking, ac_level, ac_declared_input, ac_use_item) =
            match server.0.players.players.get(&eid) {
                Some(p) => (
                    (p.shared_flag_bits & shared_flags::SPRINTING) != 0,
                    p.input_shift || (p.shared_flag_bits & shared_flags::SHIFT) != 0,
                    p.level,
                    p.declared_input,
                    crate::anticheat_bridge::snapshot_use_item(p),
                ),
                None => (
                    false,
                    false,
                    beichen_world::LevelId::OVERWORLD,
                    None,
                    (false, 0.2, false),
                ),
            };
        // Colliders captured by this move's physics sweep (spare taken
        // only when filled this call, so a rejected earlier move's
        // boxes can never leak into this snapshot).
        let ac_extra_boxes = if ac_colliders_filled {
            server
                .0
                .players
                .players
                .get_mut(&eid)
                .map(|p| std::mem::take(&mut p.ac_move_colliders))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let ac_move = movement::AcPendingMove {
            prev_pos: start,
            pos: target,
            y_rot,
            x_rot,
            on_ground,
            has_pos: pos.is_some(),
            has_rot: rot.is_some(),
            sprinting: ac_sprinting,
            sneaking: ac_sneaking,
            pose_id,
            level: ac_level,
            tick: server.0.core.tick_count,
            ts_us: server.0.services.anticheat.now_us(),
            declared_input: ac_declared_input,
            use_item: ac_use_item,
            extra_boxes: ac_extra_boxes,
        };
        ac_setback = crate::anticheat_bridge::submit_move(server, eid, ac_move);
    }
    prof_anticheat.stop();
    if let Some(back) = ac_setback {
        apply_ac_setback(server, eid, back, y_rot, x_rot);
        if is_bedrock {
            server.check_move_tracking(eid, start, target);
        }
    } else if batch_move {
        server.0.effects.move_batch.push((eid, start, target));
    }
}

/// Apply an anticheat movement setback: Bedrock snaps the authoritative
/// position and queues a native correction (never a Java connection
/// teleport, which would double-rollback against `CorrectPlayerMovePrediction`);
/// Java sends the connection teleport the client acks.
fn apply_ac_setback(server: &mut Server, eid: i32, back: Vec3, y_rot: f32, x_rot: f32) {
    let is_bedrock = server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.conn.is_bedrock());
    if is_bedrock {
        let mut setback_level = None;
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            p.pos = back;
            p.first_good = back;
            p.last_good = back;
            p.delta = Vec3::default();
            setback_level = Some(p.level);
        }
        if let Some(lvl) = setback_level {
            server.0.sync_waypoint_transmitter_pos(lvl, eid, back);
        }
        server
            .0
            .services
            .anticheat
            .engine
            .push_teleport(beichen_anticheat::PlayerId(eid as u64), back);
    } else {
        server.send_connection_teleport(eid, back, y_rot, x_rot);
    }
}

/// Single-pass `CachedWorld4x4` check for `is_in_water`, `is_in_lava`, and `in_cobweb`
/// around a player standing box at `target`, bit-exact with `mc_physics::is_in_water` +
/// `mc_physics::is_in_lava` + `player_hitbox` cobweb overlap.
fn scan_player_fluid_and_cobweb(
    cached: &beichen_world::state::CachedWorld4x4<'_>,
    target: Vec3,
    check_cobweb: bool,
) -> (bool, bool, bool) {
    use mc_physics::{AabbExt as _, BlockGetter as _};
    static COBWEB_BLOCK: std::sync::OnceLock<mc_data::block::Block> = std::sync::OnceLock::new();
    let cobweb_block = *COBWEB_BLOCK.get_or_init(|| {
        mc_data::block::Block::from_name("minecraft:cobweb").expect("minecraft:cobweb exists")
    });
    let aabb = mc_data::math::Aabb::new(
        target.x - 0.3,
        target.y,
        target.z - 0.3,
        target.x + 0.3,
        target.y + 1.8,
        target.z + 0.3,
    );
    let shrunk = aabb.deflated(0.001, 0.001, 0.001);
    let fx0 = shrunk.min_x.floor() as i32;
    let fy0 = shrunk.min_y.floor() as i32;
    let fz0 = shrunk.min_z.floor() as i32;
    let fx1 = shrunk.max_x.ceil() as i32 - 1;
    let fy1 = shrunk.max_y.ceil() as i32 - 1;
    let fz1 = shrunk.max_z.ceil() as i32 - 1;

    let (wx0, wy0, wz0, wx1, wy1, wz1) = if check_cobweb {
        let hitbox = crate::gameplay::health::player_hitbox(target);
        (
            (hitbox.min_x + 1.0e-5).floor() as i32,
            (hitbox.min_y + 1.0e-5).floor() as i32,
            (hitbox.min_z + 1.0e-5).floor() as i32,
            (hitbox.max_x - 1.0e-5).floor() as i32,
            (hitbox.max_y - 1.0e-5).floor() as i32,
            (hitbox.max_z - 1.0e-5).floor() as i32,
        )
    } else {
        (fx0, fy0, fz0, fx1, fy1, fz1)
    };

    let x0 = fx0.min(wx0);
    let y0 = fy0.min(wy0);
    let z0 = fz0.min(wz0);
    let x1 = fx1.max(wx1);
    let y1 = fy1.max(wy1);
    let z1 = fz1.max(wz1);

    let mut in_water = false;
    let mut in_lava = false;
    let mut in_cobweb = false;
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                let pos = mc_data::math::BlockPos::new(x, y, z);
                let state = cached.block_state(pos);
                if state.is_air() {
                    continue;
                }
                if check_cobweb
                    && !in_cobweb
                    && state.block() == cobweb_block
                    && x >= wx0
                    && x <= wx1
                    && y >= wy0
                    && y <= wy1
                    && z >= wz0
                    && z <= wz1
                {
                    in_cobweb = true;
                }
                if (!in_water || !in_lava)
                    && x >= fx0
                    && x <= fx1
                    && y >= fy0
                    && y <= fy1
                    && z >= fz0
                    && z <= fz1
                {
                    let phys = state.physics();
                    if phys.has_fluid {
                        let ft = phys.fluid_type;
                        if (ft == 1 && !in_water) || (ft == 2 && !in_lava) {
                            let h = cached.fluid_height_at(pos);
                            let top = y as f64 + h;
                            if top >= shrunk.min_y && top > aabb.min_y {
                                if ft == 1 {
                                    in_water = true;
                                } else {
                                    in_lava = true;
                                }
                            }
                        }
                    }
                }
                if in_water && in_lava && (!check_cobweb || in_cobweb) {
                    return (in_water, in_lava, in_cobweb);
                }
            }
        }
    }
    (in_water, in_lava, in_cobweb)
}

/// `Player.maybeBackOffFromEdge` (Player): while sneaking, trim
/// the horizontal delta in 0.05 steps so the player can't walk off a ledge.
/// `max_down_step` = `maxUpStep()` (step-height attribute). Each probe asks
/// whether the trimmed box could fall `minHeight` — vanilla's `canFallAtLeast`
/// (Player): `noCollision(shrunk box lowered by minHeight)`.
fn sneak_backoff<G: mc_physics::BlockGetter>(
    delta: Vec3,
    max_down_step: f32,
    box_now: &mc_data::math::Aabb,
    getter: &G,
    colliders: &[mc_data::math::Aabb],
    ctx: mc_physics::EntityCtx,
) -> Vec3 {
    // `maybeBackOffFromEdge` walks the delta down in 0.05 steps — iterations
    // scale with |delta|. Non-finite or absurd claims (stale-anchor spikes
    // that slipped the moved-too-quickly gate) would spin here and in the
    // `can_fall_at_least` world probes, so bail to the clamped delta: the
    // caller's per-tick budget (100/300 m) already bounds the honest path,
    // and this keeps the loop at ≤2000 iterations worst-case regardless.
    if !delta.x.is_finite() || !delta.z.is_finite() {
        return Vec3::new(0.0, delta.y, 0.0);
    }
    let mut dx = delta.x.clamp(-100.0, 100.0);
    let mut dz = delta.z.clamp(-100.0, 100.0);
    let step = max_down_step as f64;
    // Only back off when currently supported above ground (not already falling
    // over empty air, which would freeze horizontal movement mid-air).
    if can_fall_at_least(box_now, 0.0, 0.0, step, getter, colliders, ctx) {
        return Vec3::new(dx, delta.y, dz);
    }
    let sx = dx.signum() * 0.05;
    let sz = dz.signum() * 0.05;
    let mut guard = 0u32;
    while dx != 0.0 && guard < 4000 && can_fall_at_least(box_now, dx, 0.0, step, getter, colliders, ctx) {
        if dx.abs() <= 0.05 {
            dx = 0.0;
            break;
        }
        dx -= sx;
        guard += 1;
    }
    guard = 0;
    while dz != 0.0 && guard < 4000 && can_fall_at_least(box_now, 0.0, dz, step, getter, colliders, ctx) {
        if dz.abs() <= 0.05 {
            dz = 0.0;
            break;
        }
        dz -= sz;
        guard += 1;
    }
    guard = 0;
    while dx != 0.0 && dz != 0.0 && guard < 4000 && can_fall_at_least(box_now, dx, dz, step, getter, colliders, ctx) {
        if dx.abs() <= 0.05 {
            dx = 0.0;
        } else {
            dx -= sx;
        }
        if dz.abs() <= 0.05 {
            dz = 0.0;
        } else {
            dz -= sz;
        }
        guard += 1;
    }
    Vec3::new(dx, delta.y, dz)
}

/// `Player.canFallAtLeast` (Player).
fn can_fall_at_least<G: mc_physics::BlockGetter>(
    box_now: &mc_data::math::Aabb,
    dx: f64,
    dz: f64,
    min_height: f64,
    getter: &G,
    colliders: &[mc_data::math::Aabb],
    ctx: mc_physics::EntityCtx,
) -> bool {
    let probe = mc_data::math::Aabb::new(
        box_now.min_x + 1.0e-7 + dx,
        box_now.min_y - min_height - 1.0e-7,
        box_now.min_z + 1.0e-7 + dz,
        box_now.max_x - 1.0e-7 + dx,
        box_now.min_y,
        box_now.max_z - 1.0e-7 + dz,
    );
    !mc_physics::box_collides(probe, getter, colliders, Some(ctx))
}

// ---------------------------------------------------------------------------
// Chat / commands
// ---------------------------------------------------------------------------

/// `ServerGamePacketListenerImpl.handleChat` — unsigned path: rebroadcast
/// the raw message via `PlayerChat` with `unsigned_content` mirroring the
/// decorated component (the client renders `<name> msg` via the chat type).
/// WASM plugins get first veto through the `chat` event (rewrite/cancel);
/// then the game hook can still cancel the (possibly rewritten) text.
/// The `chat` guest (`plugins/chat`) takes a line over from `on-chat`: it cancels this
/// vanilla path, delivers the line itself and counts it with `player.count-chat-spam`.
fn chat(server: &mut Server, eid: i32, message: &str, timestamp: i64, salt: i64) {
    if disconnect_for_illegal_chat(server, eid, message) {
        return;
    }
    // Chat hook (`GameMode::on_chat` — plugins first rewrite/cancel, then
    // the compiled mode; `message` carries the merged text).
    let mut message = message.to_string();
    let cancelled = if server.listens(crate::gameplay::EventKind::Chat) {
        let mut g = server.0.services.game.take();
        let c = g
            .as_mut()
            .map(|g| g.on_chat(server, eid, &mut message))
            .unwrap_or(false);
        server.0.services.game = g;
        c
    } else {
        false
    };
    if cancelled {
        return;
    }
    chat_deliver(server, eid, &message, timestamp, salt);
    // `broadcastChatMessage` tail (`ServerGamePacketListenerImpl`,
    // 26.2): every delivered chat consumes the chat spam budget.
    detect_rate_spam(server, eid, true);
}

/// The vanilla signed `PlayerChat` rebroadcast (`ServerGamePacketListenerImpl.chat`), for a
/// line no plugin took over. LuckPerms Chat rendering, the `@` route and AutoTeamChat are the
/// `chat` guest's.
fn chat_deliver(server: &mut Server, eid: i32, message: &str, timestamp: i64, salt: i64) {
    let Some(p) = server.0.players.players.get(&eid) else { return };
    tracing::info!("[chat] <{}> {message}", p.identity.name);
    let sender = p.identity.uuid;
    // The chat-type name argument: the mode's chat identity when it overrides
    // it (`GameMode::chat_name` — Teams Reveal's `<obf>` scramble,
    // `ChatListener.playerIdentity` `ChatListener`, 2.3.98-B),
    // else the profile name vanilla uses (`ServerGamePacketListenerImpl.chat`).
    let name = server
        .services.game
        .as_ref()
        .and_then(|g| g.chat_name(server, eid))
        .unwrap_or_else(|| mc_protocol::text::Text::literal(p.identity.name.clone()));
    // Unsigned chat: `SignedMessageLink.unsigned` → link index 0. Encode once
    // with globalIndex 0 (one VarInt byte), then stamp each receiver's own
    // `ServerGamePacketListenerImpl.nextChatIndex++` (starts at 0 per
    // connection; the client disconnects on a gap) in front of the tail.
    let mut body = Vec::with_capacity(64 + message.len());
    up::PlayerChat {
        global_index: 0,
        sender,
        index: 0,
        signature: None,
        body: up::SignedMessageBodyPacked {
            content: message.to_string(),
            timestamp: mc_protocol::Instant(timestamp),
            salt,
            last_seen: up::PackedLastSeen::default(),
        },
        unsigned_content: Some(if message.contains('§') {
            crate::gameplay::inventory::legacy_to_text(message)
        } else {
            mc_protocol::text::Text::literal(message)
        }),
        filter_mask: up::FilterMask::PassThrough,
        chat_type: up::ChatBoundField::reference(up::ChatBoundField::CHAT, name),
    }
    .encode(&mut body);
    let tail = &body[1..];
    for p in server.0.players.players.values_mut() {
        let global_index = p.next_chat_index;
        p.next_chat_index = p.next_chat_index.wrapping_add(1);
        p.conn.send(up::PlayerChat::ID, &StampedChat { global_index, tail });
    }
}

/// `PlayerChat` body with a per-receiver globalIndex prefix.
struct StampedChat<'a> {
    global_index: i32,
    tail: &'a [u8],
}

impl mc_protocol::Encode for StampedChat<'_> {
    fn encode(&self, out: &mut Vec<u8>) {
        mc_protocol::VarInt(self.global_index).encode(out);
        out.extend_from_slice(self.tail);
    }
}

/// `StringUtil.isAllowedChatCharacter` (`StringUtil`): not `§`, not a control character below 32, not 127.
fn is_allowed_chat_character(c: char) -> bool {
    c != '\u{a7}' && c >= ' ' && c != '\u{7f}'
}

/// `ServerGamePacketListenerImpl.tryHandleChat` with `isChatMessageIllegal`: a chat line or
/// chat command holding a character that is not allowed disconnects the sender with
/// `multiplayer.disconnect.illegal_characters` and the line is not handled. `true` when it did. This is also what keeps a
/// `§` colour code out of chat, past the word filter, which matches the raw line.
fn disconnect_for_illegal_chat(server: &mut Server, eid: i32, text: &str) -> bool {
    use crate::player::conn::ConnExt;
    if text.chars().all(is_allowed_chat_character) {
        return false;
    }
    let Some(p) = server.0.players.players.get(&eid) else { return true };
    let (conn, conn_id) = (p.conn.clone(), p.conn_id);
    conn.disconnect_text(mc_protocol::text::Text::translatable("multiplayer.disconnect.illegal_characters"));
    server.remove_player(conn_id, eid);
    true
}

/// `chat_command` (unsigned) + `chat_command_signed` (signatures ignored —
/// we validate server-side anyway). Source-level: the player's op level.
pub(crate) fn chat_command(server: &mut Server, eid: i32, command: &str) {
    if disconnect_for_illegal_chat(server, eid, command) {
        return;
    }
    let (name, op) = match server.0.players.players.get(&eid) {
        Some(p) => (p.identity.name.clone(), p.op_level),
        None => return,
    };
    let lines = server.run_command_for_player(eid, &name, command, op);
    if let Some(p) = server.0.players.players.get(&eid) {
        for content in lines {
            p.conn.send(up::SystemChat::ID, &up::SystemChat { content, overlay: false });
        }
    }
    // `handleChatCommand`/`handleSignedChatCommand`
    // (`ServerGamePacketListenerImpl`, 26.2): every dispatched
    // chat command consumes the command spam budget unless exempted by
    // Spigot `commands.enable-spam-exclusions` / `commands.spam-exclusions`.
    let excluded = server.0.core.knobs.spigot.enable_spam_exclusions
        && is_spam_excluded(command, &server.0.core.knobs.spigot.spam_exclusions);
    if !excluded {
        detect_rate_spam(server, eid, false);
    }
}

fn is_spam_excluded(command: &str, exclusions: &[String]) -> bool {
    let trimmed = command.trim_start();
    let without_slash = trimmed.strip_prefix('/').unwrap_or(trimmed);
    for excl in exclusions {
        let ex = excl.trim();
        if ex.is_empty() {
            continue;
        }
        let ex_no_slash = ex.strip_prefix('/').unwrap_or(ex);
        // A byte offset from a different string may fall inside a code point.
        if let Some((prefix, rest)) = without_slash.split_at_checked(ex_no_slash.len())
            && prefix.eq_ignore_ascii_case(ex_no_slash)
            && rest.chars().next().is_none_or(char::is_whitespace)
        {
            return true;
        }
    }
    false
}

/// Vanilla `detectRateSpam` (`ServerGamePacketListenerImpl`,
/// 26.2) over the per-connection `TickThrottler(20, 20 * thresholdSeconds)`
/// pair: each delivered chat (`detectChatRateSpam`) or
/// dispatched chat command (`detectCommandRateSpam`) adds `incrementStep` 20
/// to its count; at the budget the sender is disconnected with the
/// `disconnect.spam` translation unless they are an operator (`isOp` — the
/// singleplayer-owner exemption has no dedicated-server equivalent).
/// `threshold <= 0` disables the limiter (`TickThrottler.isUnderThreshold`,
/// `TickThrottler`); the counts decay one per tick in the player
/// tick (`server.rs`).
pub(crate) fn detect_rate_spam(server: &mut Server, eid: i32, chat: bool) {
    use crate::player::conn::ConnExt;
    // `TickThrottler(20, 20 * thresholdSeconds)` — the budget is 20 counts
    // per configured second (`ServerGamePacketListenerImpl`).
    // `saturating_mul` so an absurd configured second count cannot overflow (`20 * seconds`
    // in Java wraps silently; a debug build would panic here).
    let threshold = (if chat {
        server.0.core.config.chat_spam_threshold_seconds
    } else {
        server.0.core.config.command_spam_threshold_seconds
    })
    .saturating_mul(20);
    let (conn, conn_id, over) = {
        let Some(p) = server.0.players.players.get_mut(&eid) else { return };
        let count = if chat { &mut p.chat_spam_count } else { &mut p.command_spam_count };
        *count += 20;
        let over = threshold > 0 && *count >= threshold && p.op_level == 0;
        (p.conn.clone(), p.conn_id, over)
    };
    if over {
        conn.disconnect_text(mc_protocol::text::Text::translatable("disconnect.spam"));
        server.remove_player(conn_id, eid);
    }
}

/// `command_suggestion` — walk the declared command tree
/// (`command::suggest::suggest`) so the client gets the
/// vanilla completion values: enum/resource arguments
/// complete from their own parsers, entity arguments from
/// the online players, coordinate arguments from the
/// `~`/`^` partials. When the tree walk cannot answer
/// (an unknown first token — e.g. a WASM plugin command),
/// fall back to the manifest-declared root literals.
fn command_suggestion(server: &mut Server, eid: i32, id: i32, command: &str) {
    let Some(p) = server.0.players.players.get(&eid) else { return };
    let line = command.strip_prefix('/').unwrap_or(command);
    // `commands.hide-node`: a viewer gets no completions inside a path it hid, and none names a hidden path.
    let hidden = server.0.players.players.get(&eid).map(|p| p.hidden_command_paths.clone()).unwrap_or_default();
    let before = if hidden.is_empty() {
        Vec::new()
    } else {
        crate::command::viewer_hide::completed_words(line)
    };
    if !server.commands().plugin_path_visible(line, p)
        || crate::command::viewer_hide::names_hidden_path(&hidden, server.commands(), &before)
    {
        p.conn.send(up::CommandSuggestions::ID, &up::CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
        return;
    }
    // The owning guest's `on-tab-complete` first (`BasicCommand#tabComplete` →
    // the plugin's own provider, `HostConfigCommands`), then the
    // tree walk, then the manifest root literals.
    // Before the first argument separator the replacement span is the
    // command name itself, not the guest's first argument.
    let guest_suggestions = line.contains(' ').then(|| {
        let mut game = server.0.services.game.take();
        let res = game.as_mut().and_then(|g| g.suggest_command(server, Some(eid), command));
        server.0.services.game = game;
        res
    }).flatten();
    if let Some(mut values) = guest_suggestions {
        let Some(p) = server.0.players.players.get(&eid) else { return };
        let slash_utf16 = i32::from(command.starts_with('/'));
        let trimmed = command.strip_prefix('/').unwrap_or(command);
        let last_space = trimmed.rfind(' ').map(|i| i + 1).unwrap_or(0);
        // A provider can return an entire child name even though the typed
        // prefix is still incomplete. Apply the same node permissions as the
        // command tree to the replacement, not just to the input.
        let prefix = &trimmed[..last_space];
        values.retain(|t| {
            crate::command::viewer_hide::visible(&hidden, server.commands(), &before, t)
                && server.commands().plugin_completion_visible(prefix, t, p)
        });
        let (start, length) = if values.is_empty() {
            (0, 0)
        } else {
            crate::command::suggest::utf16_suggestion_span(trimmed, last_space, slash_utf16)
        };
        if let Some(p) = server.0.players.players.get(&eid) {
            p.conn.send(up::CommandSuggestions::ID, &up::CommandSuggestions {
                id,
                start,
                length,
                suggestions: values
                    .into_iter()
                    .map(|text| up::CommandSuggestionEntry { text, tooltip: None })
                    .collect(),
            });
        }
        return;
    }
    let Some(p) = server.0.players.players.get(&eid) else { return };
    // The completion parses as the player's own source (level, selector permission, granted nodes) with the player as the
    // executor, as the chat path does (`dispatch_line`), so a non-op does not complete operator commands.
    let src = server.commands().source(p.op_level, p.perms.as_deref()).with_entity(eid);
    let reply = crate::command::suggest::suggest_source(server, command, id, &src);
    if let Some(mut suggestions) = reply {
        suggestions.suggestions.retain(|e| crate::command::viewer_hide::visible(&hidden, server.commands(), &before, &e.text));
        p.conn.send(up::CommandSuggestions::ID, &suggestions);
        return;
    }
    // Root-literal fallback (plugin commands + builtins whose
    // first token the tree walk rejected).
    let slash_utf16 = i32::from(command.starts_with('/'));
    let trimmed = command.strip_prefix('/').unwrap_or(command).to_string();
    let last_space = trimmed.rfind(' ').map(|i| i + 1).unwrap_or(0);
    let (_head, partial) = trimmed.split_at(last_space);
    let mut suggestions = Vec::new();
    if last_space == 0 {
        // WASM plugin commands (manifest-declared) complete from the root.
        for lit in &server.0.services.plugin_commands {
            if crate::command::parser::starts_with_ignore_case_unicode(lit, partial)
                && server.commands().plugin_path_visible(lit, p)
                && crate::command::viewer_hide::visible(&hidden, server.commands(), &before, lit)
            {
                suggestions.push(up::CommandSuggestionEntry {
                    text: lit.clone(),
                    tooltip: None,
                });
            }
        }
    }
    let (start, length) = if suggestions.is_empty() {
        (0, 0)
    } else {
        crate::command::suggest::utf16_suggestion_span(&trimmed, last_space, slash_utf16)
    };
    p.conn.send(up::CommandSuggestions::ID, &up::CommandSuggestions {
        id,
        start,
        length,
        suggestions,
    });
}

/// `client_information` (play state) — refresh locale and the requested view distance (`ServerPlayer.updateOptions`,
/// ServerPlayer). The new view is applied through the view diff alone: no radius or center packet.
/// `Mth.clamp(player.requestedViewDistance(), 2, this.serverViewDistance)`
/// (`ChunkMap`), spelled with `max`/`min` exactly as `Mth.clamp(int, int, int)` is
/// (`Math.min(Math.max(value, min), max)`, `Mth`).
///
/// `i32::clamp` PANICS on `min > max`, so a configured `view-distance` below 2 used to panic
/// the join path and the `client_information` handler; `Mth.clamp` returns `max` there.
pub(crate) fn requested_view_distance(requested: i32, server_view: i32) -> i32 {
    requested.max(2).min(server_view)
}

/// Resize one player's active chunk tracking view to `new_vd` chunks, queuing
/// entering chunks nearest-first, dropping leaving chunks (`ForgetLevelChunk`
/// when alive), and marking entity tracking dirty. Returns `true` if the
/// player's active view distance changed.
///
/// Shared between client-initiated `ClientInformation` / `BedrockChunkRadius`
/// updates and server-initiated [`Server::set_view_distance`] broadcasts.
pub(crate) fn apply_player_view_resize(server: &mut Server, eid: i32, new_vd: i32) -> bool {
    let spectators_load =
        crate::level::spectators_load_chunks(&server.0.core.gamerules, &server.0.core.knobs);
    let Some(p) = server.0.players.players.get_mut(&eid) else {
        return false;
    };
    if new_vd == p.view.view_distance {
        return false;
    }
    let old = p.view;
    p.requested_view_distance = new_vd;
    p.view.view_distance = new_vd;
    let new_view = p.view;
    let conn = p.conn.clone();
    let mut enters = Vec::new();
    let mut leaves = Vec::new();
    crate::player::chunk_stream::TrackingView::difference(
        Some(old),
        new_view,
        |c| enters.push(c),
        |c| leaves.push(c),
    );
    // Nearest-first requests, as on the move path (server.rs): the IO
    // workers serve a region's queue FIFO, so entering chunks load and
    // promote roughly distance-ordered, like vanilla's
    // `ChunkTaskPriorityQueue` spread (ChunkMap).
    let ctr = new_view.center;
    enters.sort_by_key(|pos| {
        let dx = (pos.x - ctr.x) as i64;
        let dz = (pos.z - ctr.z) as i64;
        dx * dx + dz * dz
    });
    let loads = beichen_player::chunk_stream::view_loads_chunks(p.gamemode, spectators_load);
    let throttle_loads = p.chunk_sender.max_load_rate_per_sec > 0.0;
    for pos in &enters {
        // The player's own level streams its chunks — `levels[0]` would
        // pre-load overworld regions for a player standing elsewhere.
        let world = &mut server.0.worlds.levels[p.level.0 as usize].world;
        if world.is_sendable(*pos) && p.chunk_sender.level_id() == p.level.0 {
            p.chunk_sender.mark_pending(*pos);
        } else if loads {
            if throttle_loads {
                p.chunk_sender.queue_pending_load(*pos);
            } else {
                let prio = beichen_world::chunkio::LoadPriority::for_distance(ctr, *pos);
                world.request_load_with_priority(*pos, prio);
            }
        }
    }
    if !leaves.is_empty() {
        p.chunk_sender.retain_pending_loads_in_view(new_view);
        // `dropChunk` sends `ForgetLevelChunk` only for a living player (PlayerChunkSender).
        let alive = !p.dead && p.health > 0.0;
        for pos in &leaves {
            p.chunk_sender.drop_chunk(&conn, *pos, alive);
        }
    }
    server.0.players.tracker.mark_dirty(eid);
    server.0.players.tracker.mark_viewer_dirty(eid);
    true
}

fn client_information(server: &mut Server, eid: i32, info: ClientInformation) {
    let vd = requested_view_distance(info.view_distance as i32, server.0.core.config.view_distance);
    {
        let Some(p) = server.0.players.players.get_mut(&eid) else { return };
        p.locale = info.language.clone();
        // `ServerPlayer.updateOptions`: a changed skin-part or main-hand value is queued as entity
        // data; the tick flush sends it to the viewers and to the player (vanilla `sendChanges`).
        p.update_client_model_options(info.model_customisation, info.main_hand);
        p.client_options = beichen_player::ClientOptions {
            view_distance: info.view_distance,
            chat_visibility: info.chat_visibility,
            chat_colors: info.chat_colors,
            text_filtering: info.text_filtering_enabled,
            allows_listing: info.allows_listing,
            particle_status: info.particle_status,
        };
    }
    // No `SetChunkCacheRadius` and no `SetChunkCacheCenter` here. Vanilla's `ServerPlayer.updateOptions`
    // only stores `requestedViewDistance` (ServerPlayer); the view changes on the next
    // `ChunkMap.tick`, and `applyChunkTrackingView` sends a center only when the center moved
    // (ChunkMap). The radius packet is server-wide (`PlayerList.setViewDistance`, PlayerList).
    apply_player_view_resize(server, eid, vd);
}

/// `ServerGamePacketListenerImpl.handleCustomPayload` discards every payload; the server
/// keeps three: the plugin-channel registry Paper reads for `Player#getListeningPluginChannels`
/// (`minecraft:register` / `minecraft:unregister`), the client brand a play-state `minecraft:brand` sets
/// (`Player#getClientBrandName`, the shape Velocity forwards), and `sr:messagechannel`, the proxy's
/// SkinsRestorer pushing a refreshed `textures` property (`gameplay::skin_update`). A payload on a channel a
/// guest registered reaches the `plugin-message` hook.
fn custom_payload(server: &mut Server, eid: i32, p: &mc_protocol::packets::play_serverbound::CustomPayload) {
    let channel = p.channel.to_string();
    if channel == beichen_net::TCP_INFO_CHANNEL {
        crate::anticheat_bridge::on_tcp_info_payload(server, eid, &p.data);
        return;
    }
    if channel == beichen_net::CLIENT_META_CHANNEL {
        crate::anticheat_bridge::on_client_meta_payload(server, eid, &p.data);
        return;
    }
    let Some(pl) = server.0.players.players.get_mut(&eid) else { return };
    beichen_net::apply_channel_change(&mut pl.plugin_channels, &channel, &p.data);
    if channel == beichen_net::BRAND_CHANNEL {
        pl.brand = Some(beichen_net::brand_from_payload(&p.data));
    }
    crate::gameplay::skin_update::handle(server, eid, &channel, &p.data);
    if server.listens(crate::gameplay::EventKind::PluginMessage) {
        let mut g = server.0.services.game.take();
        if let Some(g) = g.as_mut() {
            g.on_plugin_message(server, eid, &channel, &p.data);
        }
        server.0.services.game = g;
    }
}

/// `ServerCommonPacketListenerImpl.handleResourcePackResponse` (`ServerCommonPacketListenerImpl`):
/// the status reaches plugins (`resource-pack-status`) first, then a decline kicks the player when the
/// server's own pack is required.
fn resource_pack_response(server: &mut Server, eid: i32, p: &mc_protocol::packets::play_serverbound::ResourcePack) {
    if server.listens(crate::gameplay::EventKind::ResourcePackStatus) {
        let mut g = server.0.services.game.take();
        if let Some(g) = g.as_mut() {
            g.on_resource_pack_status(server, eid, p.id, p.action);
        }
        server.0.services.game = g;
    }
    if p.action == mc_protocol::packets::configuration::resource_pack_action::DECLINED
        && server.0.core.config.is_resource_pack_required()
    {
        server.disconnect_player(
            eid,
            mc_protocol::text::Text::translatable("multiplayer.requiredTexturePrompt.disconnect"),
        );
    }
}

/// `ServerGamePacketListenerImpl.handleMoveVehicle`
/// (`ServerGamePacketListenerImpl`) — validates the client's
/// vehicle position against the server's authoritative cart/boat state.
///
/// The vehicle must be the root vehicle the player controls
/// (`getControllingPassenger() == player`), match `lastVehicle` from the last
/// player tick, and pass the moved-too-quickly / moved-wrongly /
/// collides-with-anything-new gates; failures snap the entity back and send
/// `ClientboundMoveVehicle` so the client re-syncs.
fn handle_move_vehicle(
    server: &mut Server,
    eid: i32,
    p: &mc_protocol::packets::play_serverbound::MoveVehicle,
) {
    use mc_protocol::packets::play_clientbound_world as wp;
    use crate::gameplay::vehicle as vehicle_shared;

    if contains_invalid(p.position.x, p.position.y, p.position.z, p.y_rot, p.x_rot) {
        server.disconnect_player(
            eid,
            mc_protocol::text::Text::translatable("multiplayer.disconnect.invalid_vehicle_movement"),
        );
        return;
    }
    if update_awaiting_teleport(server, eid) {
        return;
    }
    let (loaded, last_vehicle, first_good, last_good) = {
        let Some(pl) = server.0.players.players.get(&eid) else { return };
        (pl.has_client_loaded(), pl.last_vehicle, pl.vehicle_first_good, pl.vehicle_last_good)
    };
    if !loaded {
        return;
    }
    // `Entity vehicle = this.player.getRootVehicle()` (`ServerGamePacketListenerImpl:
    // 449`) and the controlled branch's guard `vehicle != player &&
    // vehicle.getControllingPassenger() == player && vehicle == lastVehicle`.
    let root = vehicle_shared::root_vehicle(server, eid);
    let root_first_passenger = server.entity_of(root).and_then(|v| v.passengers.first().copied());
    // `vehicle.getControllingPassenger() == player` is NOT "first passenger": a minecart, an unsaddled or untamed mount
    // have no controlling passenger (`Entity.getControllingPassenger` is `null`; `AbstractHorse` needs a saddle and
    // a rider; `controlling_player` models each), so their riders cannot drive them with `MoveVehicle` (BUG #23).
    let controlled = root != eid && vehicle_shared::controlling_player(server, root) == Some(eid);
    if !(controlled && last_vehicle == Some(root)) {
        // The 26.3 `else if` (`ServerGamePacketListenerImpl`): a rider who does not
        // control the root vehicle gets it snapped back to the server's position with
        // `ClientboundMoveVehiclePacket.fromEntity`, at most once per 20 ticks unless the packet
        // is more than one block away. The warn line has no server log sink on this path.
        if root == eid || root_first_passenger == Some(eid) {
            return;
        }
        let Some((tick, last_reset)) = server.0.players.players.get(&eid).map(|pl| (pl.tick_count, pl.vehicle_position_last_reset_at)) else {
            return;
        };
        let far = server.entity_of(root).is_some_and(|v| {
            let f = v.feet_pos();
            let (dx, dy, dz) = (f.x - p.position.x, f.y - p.position.y, f.z - p.position.z);
            dx * dx + dy * dy + dz * dz > 1.0
        });
        if tick - last_reset > 20 || far {
            vehicle_shared::send_move_vehicle(server, eid, root);
            if let Some(pl) = server.0.players.players.get_mut(&eid) {
                pl.vehicle_position_last_reset_at = tick;
            }
        }
        return;
    }
    let vehicle = root;
    let target_x = clamp_horizontal(p.position.x);
    let target_y = p.position.y.clamp(-2.0e7, 2.0e7);
    let target_z = clamp_horizontal(p.position.z);
    // `vehicle.absSnapTo(…, targetYRot, targetXRot)` → `absSnapRotationTo` clamps the pitch to ±90
    // (`ServerGamePacketListenerImpl`, `Entity`).
    let target_y_rot = wrap_degrees_f32(p.y_rot);
    let target_x_rot = beichen_player::rotation::snap_x_rot(wrap_degrees_f32(p.x_rot));

    // `movedDist - expectedDist > 100.0` → the client is way ahead of the
    // server's own motion (teleport/resync case).
    let (feet, vel, half_y, on_ground) = {
        let Some(e) = server.entity_of(vehicle) else { return };
        (
            e.feet_pos(),
            e.vel,
            mc_physics::Kinematics::default_half_extents(e.kind.type_name()).y,
            e.on_ground,
        )
    };
    let (ver_x, ver_y, ver_z) = (
        (target_x - feet.x).powi(2),
        (target_y - feet.y).powi(2),
        (target_z - feet.z).powi(2),
    );
    let _ = (ver_x, ver_y, ver_z);
    let x_dist = target_x - first_good.x;
    let y_dist = target_y - first_good.y;
    let z_dist = target_z - first_good.z;
    let expected_dist = crate::gameplay::vehicle::len_sqr(vel);
    let moved_dist = x_dist * x_dist + y_dist * y_dist + z_dist * z_dist;
    if moved_dist - expected_dist > 100.0 {
        vehicle_shared::send_move_vehicle(server, eid, vehicle);
        return;
    }

    // `vehicle.move(MoverType.PLAYER, target - lastGood)`.
    let old_box = vehicle_shared::entity_aabb_of(
        server
            .entity_of(vehicle)
            .map(|e| e.kind)
            .unwrap_or(crate::entity::store::EntityKind::Boat(0)),
        Vec3::new(feet.x, feet.y + half_y, feet.z),
    );
    let delta = Vec3::new(
        target_x - last_good.x,
        target_y - last_good.y,
        target_z - last_good.z,
    );
    let vehicle_rests_on_something = on_ground;
    let applied = {
        let Some((world, e)) = server.entity_and_world_mut(vehicle) else { return };
        let getter = crate::entity::store::PhysicsWorld { world };
        let aabb = vehicle_shared::entity_aabb_of(e.kind, e.pos);
        let (step_height, is_strider) = match &e.data {
            crate::entity::store::EntData::Mob(m) => {
                let is_strider = m.type_name() == "minecraft:strider";
                let sh = m.living.attributes.value_now("step_height");
                (if is_strider { sh.max(1.0) } else { sh }, is_strider)
            }
            _ => (0.0, false),
        };
        let mut ctx = mc_physics::EntityCtx::moving(e.pos.y - half_y, false);
        ctx.can_stand_on_lava = is_strider;
        let (movement, flags) = mc_physics::collide(aabb, delta, step_height as f32, e.on_ground, &getter, &[], Some(ctx));
        e.pos = Vec3::new(
            e.pos.x + movement.x,
            e.pos.y + movement.y,
            e.pos.z + movement.z,
        );
        e.on_ground = flags.on_ground;
        movement
    };
    let _ = applied;
    let new_feet = server.entity_of(vehicle).map(|e| e.feet_pos()).unwrap_or(feet);
    let x_dist2 = target_x - new_feet.x;
    let mut y_dist2 = target_y - new_feet.y;
    let z_dist2 = target_z - new_feet.z;
    // `double oyDist = yDist` is captured BEFORE the move in vanilla and `yDist` here is the
    // claimed delta (`targetY - vehicleLastGoodY`, `ServerGamePacketListenerImpl`) —
    // it, not the post-move residual, feeds `clientVehicleIsFloating`. The tautological
    // `if (yDist > -0.5 || yDist < 0.5) yDist = 0` zeroes only the residual that the
    // moved-wrongly distance below reads.
    let oy_dist = delta.y;
    if y_dist2 > -0.5 || y_dist2 < 0.5 {
        y_dist2 = 0.0;
    }
    let moved_dist2 = x_dist2 * x_dist2 + y_dist2 * y_dist2 + z_dist2 * z_dist2;
    let fail = moved_dist2 > 0.0625;

    let snap_back = (fail && !collides_at(server, vehicle, old_box))
        || vehicle_shared::colliding_with_anything_new(
            server,
            vehicle,
            old_box,
            Vec3::new(target_x, target_y + half_y, target_z),
        );
    if snap_back {
        if let Some(e) = server.entity_of_mut(vehicle) {
            e.pos = Vec3::new(
                old_box.min_x + (old_box.max_x - old_box.min_x) / 2.0,
                feet.y + half_y,
                old_box.min_z + (old_box.max_z - old_box.min_z) / 2.0,
            );
            e.vel = vel;
            e.y_rot = target_y_rot;
            e.x_rot = target_x_rot;
        }
        vehicle_shared::send_move_vehicle(server, eid, vehicle);
        return;
    }

    // `MH-062`: run live BoatFly / BoatSpeed check against the vehicle move.
    if let Some(back) = crate::anticheat_bridge::check_vehicle_move(
        server,
        eid,
        vehicle,
        feet,
        Vec3::new(target_x, target_y, target_z),
        p.on_ground,
    ) {
        if let Some(e) = server.entity_of_mut(vehicle) {
            e.pos = Vec3::new(back.x, back.y + half_y, back.z);
            e.vel = Vec3::ZERO;
            e.y_rot = target_y_rot;
            e.x_rot = target_x_rot;
        }
        vehicle_shared::send_move_vehicle(server, eid, vehicle);
        return;
    }

    // Accept: `vehicle.absSnapTo(target…)`.
    if let Some(e) = server.entity_of_mut(vehicle) {
        e.pos = Vec3::new(target_x, target_y + half_y, target_z);
        e.y_rot = target_y_rot;
        e.x_rot = target_x_rot;
    }
    // `Entity.positionRider` for the rider right away: following packets in
    // the same tick (`UseItem`, `Interact`, `ContainerClick`) read `p.pos`
    // for spawn/aim/reach/menu-validity, and must not see last tick's seat
    // while galloping.
    crate::gameplay::passengers::position_player_rider(server, eid, vehicle);
    let client_delta = Vec3::new(target_x - feet.x, target_y - feet.y, target_z - feet.z);
    // `vehicle.setOnGroundWithMovement(packet.onGround(), clientDeltaMovement)`
    // (`AbstractBoat.checkFallDamage` sets `lastYd`; ridden living mounts accumulate
    // `fall_distance` while airborne and trigger `cause_fall_damage_mob` on landing).
    let (in_water, in_lava, below_water) = server
        .entity_of(vehicle)
        .map(|e| {
            let feet_block = mc_data::math::BlockPos::new(
                target_x.floor() as i32,
                target_y.floor() as i32,
                target_z.floor() as i32,
            );
            let st = server.level(e.level).world.block_state(feet_block);
            let kind = beichen_world::fluid::FluidKind::of(st);
            let water = kind.is_some_and(|f| f.is_water());
            let below_st = server.level(e.level).world.block_state(mc_data::math::BlockPos::new(
                feet_block.x,
                feet_block.y - 1,
                feet_block.z,
            ));
            let below_water = beichen_gameplay_world::vehicle::is_water(below_st);
            let lava = kind.is_some_and(|f| f.is_lava())
                || beichen_world::fluid::FluidKind::of(below_st)
                    .is_some_and(|f| f.is_lava());
            (water, lava, below_water)
        })
        .unwrap_or((false, false, false));
    let mut mob_landing: Option<(f64, mc_data::math::BlockPos, beichen_world::LevelId)> = None;
    if let Some(e) = server.entity_of_mut(vehicle) {
        e.on_ground = p.on_ground;
        match &mut e.data {
            crate::entity::store::EntData::Boat(boat) => {
                // `AbstractBoat.checkFallDamage`: `lastYd` is always updated;
                // ground/water reset and non-water-below descent only when not riding.
                boat.last_yd = client_delta.y;
                if e.vehicle.is_none() {
                    if p.on_ground || in_water {
                        e.fall_distance = 0.0;
                    } else {
                        e.fall_distance = mc_rules::fall::accumulate_fall_distance(
                            e.fall_distance,
                            client_delta.y,
                            below_water,
                        );
                    }
                }
            }
            crate::entity::store::EntData::Mob(mob) => {
                let is_happy_ghast = mob.type_name() == "minecraft:happy_ghast";
                let is_strider = mob.type_name() == "minecraft:strider";
                if is_happy_ghast || in_water || mob.ai.state.in_water || (is_strider && in_lava) {
                    e.fall_distance = 0.0;
                } else {
                    e.fall_distance = mc_rules::fall::accumulate_fall_distance(
                        e.fall_distance,
                        client_delta.y,
                        false,
                    );
                }
                if p.on_ground && !is_happy_ghast {
                    let fell = e.fall_distance;
                    e.fall_distance = 0.0;
                    if fell > 0.0 {
                        let below = mc_data::math::BlockPos::new(
                            target_x.floor() as i32,
                            (target_y - 0.20000000298023224).floor() as i32,
                            target_z.floor() as i32,
                        );
                        mob_landing = Some((fell, below, e.level));
                    }
                }
                mob.living.fall_distance = e.fall_distance;
            }
            _ => {
                if p.on_ground {
                    e.fall_distance = 0.0;
                }
            }
        }
    }
    if let Some((fell, below, lvl)) = mob_landing {
        let land_on = server.level(lvl).world.block_state(below);
        beichen_gameplay_world::entities::farmland_fall_on(
            &mut server.0,
            lvl,
            below,
            fell,
            beichen_gameplay_world::entities::Lander::Entity(vehicle),
        );
        beichen_mobs::mobs::core::travel::cause_fall_damage_mob(
            &mut server.0,
            vehicle,
            fell,
            land_on,
        );
    }
    // `clientVehicleIsFloating` (`ServerGamePacketListenerImpl`): `oyDist` is the claimed Y delta,
    // so a falling vehicle (`oyDist < -0.03125`) is not floating; a rising or hovering one is.
    let floating = oy_dist >= -0.03125
        && !vehicle_rests_on_something
        && !server.0.core.config.allow_flight
        && !server
            .entity_of(vehicle)
            .map(|e| e.no_gravity)
            .unwrap_or(false)
        && vehicle_shared::no_blocks_around(server, vehicle);
    if let Some(pl) = server.0.players.players.get_mut(&eid) {
        pl.client_vehicle_is_floating = floating;
        pl.vehicle_last_good = Vec3::new(target_x, target_y, target_z);
    }
    let _ = x_dist2;
    let _ = z_dist2;
    let _ = wp::MoveVehicle::ID;
}

fn collides_at(server: &Server, eid: i32, box_: mc_data::math::Aabb) -> bool {
    let Some(e) = server.entity_of(eid) else { return true };
    let world = &server.level(e.level).world;
    let getter = crate::entity::store::PhysicsWorld { world };
    mc_physics::box_collides(box_, &getter, &[], None)
}

/// `Mth.wrapDegrees`.
fn wrap_degrees_f32(v: f32) -> f32 {
    let mut d = v % 360.0;
    if d >= 180.0 {
        d -= 360.0;
    }
    if d < -180.0 {
        d += 360.0;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spam_exclusions_match_whole_prefixes_across_unicode_boundaries() {
        let exclusions = ["/0123456789abcd".into(), "/mecánicas".into(), "msg José".into()];
        for input in ["0123456789abcé", "0123456789abc界", "0123456789abc𐐀", "msg Josét", "mecánicas2"] {
            assert!(!is_spam_excluded(input, &exclusions), "{input}");
        }
        for input in [" /MECánicas", "msg José\u{2003}hola", "/0123456789ABCD qué"] {
            assert!(is_spam_excluded(input, &exclusions), "{input}");
        }
    }

    /// `ChunkMap` clamps the client's requested view distance against the server's
    /// `view-distance`. `Mth.clamp(int, int, int)` is `Math.min(Math.max(value, min), max)`
    /// (`Mth`) and returns `max` when `min > max`; `i32::clamp(2, server_view)` PANICS
    /// there, so a configured `view-distance` of 0/1/negative killed the join path (tick thread)
    /// and every `client_information` packet. Fail-before: every case with `server_view < 2`
    /// panicked.
    #[test]
    fn requested_view_distance_cannot_panic_on_a_small_server_view() {
        for server_view in [-4, 0, 1] {
            assert_eq!(
                requested_view_distance(16, server_view),
                server_view,
                "Mth.clamp returns max when min > max (server_view {server_view})"
            );
            assert_eq!(requested_view_distance(-3, server_view), server_view);
        }
        assert_eq!(requested_view_distance(16, 10), 10, "the server view caps the request");
        assert_eq!(requested_view_distance(1, 10), 2, "the floor is 2");
        assert_eq!(requested_view_distance(6, 10), 6, "a request inside the window passes through");
    }
}
