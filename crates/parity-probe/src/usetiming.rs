//! `parity-probe usetiming <resources> <cases.jsonl> <out.txt>` — the Rust side of the use-timing differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaUseTimingOracle.java`, driver `tools/parity/test_usetiming_parity.py`).
//!
//! Both ops run on the real server through a test client, so the timings and packets are the ones a player receives:
//! - `use`: the client starts the item (`ServerboundUseItemPacket`) and the server ticks once per line. Each line reads
//!   the use state after that tick: `LivingEntity.startUsingItem` + `updatingUsingItem` in the server's tick.
//! - `cooldown`: `ItemCooldowns` through `items::after_use_side_effects` (the `UseCooldown.apply` of the item's use).
//!   Each line is the group's remaining ticks as a percent, and the `ClientboundCooldownPacket`s the client received.
//!
//! Floats are printed as IEEE bits, so the two outputs diff byte for byte.

use beichen_server::gameplay::health::{set_health, stop_using_item};
use beichen_server::gameplay::items::after_use_side_effects;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode as _;
use serde_json::Value;
use beichen_player::entity::store::EntData;

const PLAYER: &str = "UseTiming";
/// The second test client that hits the victim with an axe (the `disable` op).
const ATTACKER: &str = "AxeHit";
/// Flat slot of the selected hotbar slot 0 (`PlayerInventory` `36 + selected`).
const HELD: usize = 36;

fn int(case: &Value, key: &str) -> Result<i64, String> {
    case.get(key).and_then(Value::as_i64).ok_or_else(|| format!("no int {key}"))
}

fn text<'a>(case: &'a Value, key: &str) -> Result<&'a str, String> {
    case.get(key).and_then(Value::as_str).ok_or_else(|| format!("no string {key}"))
}

fn hex(value: f32) -> String {
    format!("{:08x}", value.to_bits())
}

/// The held stack's registry name and count, as the oracle prints them (`none 0` for an empty hand).
fn held_view(srv: &TestServer) -> (String, i32) {
    match srv.player(PLAYER).inventory.slots[HELD].0.as_ref() {
        Some(stack) => (stack.item.name().to_string(), stack.count),
        None => ("none".to_string(), 0),
    }
}

/// `effects` as the oracle prints them: `id:amplifier`, sorted, comma-joined.
fn effects_view(srv: &TestServer) -> String {
    let mut out: Vec<String> = srv
        .player(PLAYER)
        .effects
        .values()
        .map(|e| format!("{}:{}", mc_rules::effects::MOB_EFFECTS[e.effect as usize].name, e.amplifier))
        .collect();
    out.sort();
    out.join(",")
}

/// `item replace` into one hotbar slot (the oracle's `Inventory.setItem`).
fn set_hotbar(srv: &mut TestServer, slot: u8, item: &str, count: i32) {
    srv.cmd(&format!("item replace entity {PLAYER} hotbar.{slot} with minecraft:{item} {count}"));
}

/// Puts `item` in the selected hotbar slot with a clean inventory, food, effects and full health, and no cooldown or
/// use state. Non-player entities are removed first: the oracle's level has no mobs, and a hostile mob that reaches the
/// stationary player kills it mid-case (seed-dependent through natural spawning). A bow or crossbow gets 64 arrows in
/// hotbar slot 8, where the oracle's `ammo` puts them.
fn reset(srv: &mut TestServer, c: &mut FakeClient, item: &str, count: i32, food: i32) {
    let eid = srv.player(PLAYER).eid;
    stop_using_item(&mut srv.server, eid);
    srv.cmd(&format!("clear {PLAYER}"));
    srv.cmd(&format!("effect clear {PLAYER}"));
    srv.cmd("kill @e[type=!player]");
    set_health(&mut srv.server, eid, 20.0);
    srv.player_mut(PLAYER).item_cooldowns.clear();
    srv.give(PLAYER, item, count);
    // The mirror must list the clear and the fresh give before `hold` picks the slot.
    c.sync(srv, 2);
    c.hold(srv, item);
    if item == "bow" || item == "crossbow" {
        set_hotbar(srv, 8, "arrow", 64);
    }
    srv.set_food(PLAYER, food, 5.0);
    // The view straight up: a bow release's arrow flies free. Facing the floor, the arrow lands in the same tick and its
    // crit clears (AbstractArrow), and facing the axe attacker a disable case left, it hits the attacker.
    let p = srv.player(PLAYER).pos;
    c.look_at(srv, mc_data::math::Vec3 { x: p.x, y: p.y + 5.0, z: p.z });
    c.sync(srv, 1);
}

/// `CrossbowItem.isCharged` of the held stack, 0 for any other item.
fn charged(srv: &TestServer) -> i32 {
    match srv.player(PLAYER).inventory.slots[HELD].0.as_ref() {
        Some(s) => matches!(
            s.patch.get_named("charged_projectiles"),
            Some(mc_protocol::item::DataComponent::ItemStackTemplates(t)) if !t.is_empty()
        ) as i32,
        None => 0,
    }
}

/// Arrow entities and the crit ones among them: a bow release fired when the count grows, and crit when a new one is crit.
fn arrow_counts(srv: &TestServer) -> (usize, usize) {
    let mut all = 0;
    let mut crit = 0;
    for e in srv.server.overworld().entities.iter().filter(|e| !e.removed) {
        if let EntData::Arrow { crit: is_crit, .. } = &e.data {
            all += 1;
            crit += *is_crit as usize;
        }
    }
    (all, crit)
}

/// One interrupt, applied at its tick: `set_held` and `swap_offhand` send their packet and run the tick; the replacement
/// is an inventory command, and the tick then sees the new held stack.
fn apply_interrupt(srv: &mut TestServer, c: &mut FakeClient, kind: &str) -> Result<(), String> {
    match kind {
        "slot_same" | "slot_other" => c.set_held(srv, 1),
        "swap" => c.swap_offhand(srv),
        "replace" => {
            srv.cmd(&format!("item replace entity {PLAYER} weapon.mainhand with minecraft:stone 1"));
            c.sync(srv, 1);
        }
        other => return Err(format!("interrupt {other}")),
    }
    Ok(())
}

fn use_case(srv: &mut TestServer, c: &mut FakeClient, case: &Value) -> Result<String, String> {
    let item = text(case, "item")?;
    reset(srv, c, item, int(case, "count")? as i32, int(case, "food")? as i32);
    set_hotbar(srv, 1, text(case, "slot_item")?, 1);
    let ticks = int(case, "ticks")?;
    let release = int(case, "release")?;
    let interrupt_tick = int(case, "interrupt_tick")?;
    let interrupt = text(case, "interrupt")?;
    c.begin_use_item(0);
    let mut lines = Vec::new();
    for t in 1..=ticks {
        // Per tick the oracle applies the release, then the interrupt, then the update: each probe action is that tick.
        let was_using = srv.player(PLAYER).use_item_stack.is_some();
        let before = arrow_counts(srv);
        let mut tail = String::new();
        if t == release {
            c.release_use(srv);
            if was_using {
                let after = arrow_counts(srv);
                tail = format!(" fired={} crit={}", (after.0 > before.0) as i32, (after.1 > before.1) as i32);
            }
        } else if t == interrupt_tick && !interrupt.is_empty() {
            apply_interrupt(srv, c, interrupt)?;
        } else {
            c.sync(srv, 1);
        }
        let p = srv.player(PLAYER);
        let using = p.use_item_stack.is_some() as i32;
        let remaining = p.use_item_remaining;
        let food = p.food_data.food_level;
        let sat = p.food_data.saturation_level;
        let (name, count) = held_view(srv);
        lines.push(format!(
            "tick {t} using={using} remaining={remaining} count={count} item={name} food={food} sat={} effects={} charged={}{tail}",
            hex(sat),
            effects_view(srv),
            charged(srv)
        ));
    }
    Ok(lines.join("\n"))
}

/// The `ClientboundCooldownPacket`s the client has received since the last call, as `group duration` strings.
fn drain_cooldown_packets(c: &mut FakeClient) -> Vec<String> {
    let mut out = Vec::new();
    for (id, body) in c.packets() {
        if id != wp::Cooldown::ID {
            continue;
        }
        let mut r: &[u8] = &body;
        if let Ok(p) = wp::Cooldown::decode(&mut r) {
            out.push(format!("{} {}", p.group, p.duration_ticks));
        }
    }
    c.clear_journal();
    out
}

fn cooldown_case(srv: &mut TestServer, c: &mut FakeClient, case: &Value) -> Result<String, String> {
    let item = text(case, "item")?;
    reset(srv, c, item, 1, 20);
    let stack = srv.player(PLAYER).inventory.slots[HELD].0.clone().ok_or("no held stack")?;
    if beichen_server::menu::defaults::for_item(stack.item).patch.get("minecraft:use_cooldown").is_none() {
        return Ok("value none".to_string());
    }
    let ticks = int(case, "ticks")?;
    let eid = srv.player(PLAYER).eid;
    c.clear_journal();
    after_use_side_effects(&mut srv.server, eid, HELD, &stack);
    let mut lines = Vec::new();
    let mut duration: i32 = 0;
    for t in 0..=ticks {
        if t > 0 {
            c.sync(srv, 1);
        }
        // The add is sent with the first tick's frames, so line 0 has no packets (`ItemCooldowns` is driven between ticks).
        let packets = if t == 0 { Vec::new() } else { drain_cooldown_packets(c) };
        // The group's remaining ticks (`endTime - tickCount`) over its duration (`endTime - startTime`), at line 0 the
        // full duration: the float math of getCooldownPercent.
        let remaining = srv.player(PLAYER).item_cooldowns.values().copied().next().unwrap_or(0);
        if t == 0 {
            duration = remaining;
        }
        let percent = if remaining > 0 && duration > 0 {
            (remaining as f32 / duration as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        lines.push(format!("tick {t} percent={} packets={}", hex(percent), packets.join(";")));
    }
    Ok(lines.join("\n"))
}

/// A raised shield hit by an axe, as in `an_axe_hit_stops_the_block_and_disables_the_shield` (shield_blocking.rs): the
/// attacker stands two blocks in front of the victim. Line 0 is the state after the hit's tick (the packets arrive first,
/// then Player.tick decrements the cooldown once); the percent is over the duration of the start packet.
fn disable_case(srv: &mut TestServer, c: &mut FakeClient, ax: &mut FakeClient, case: &Value) -> Result<String, String> {
    let axe = text(case, "axe")?;
    reset(srv, c, "shield", 1, 20);
    srv.cmd(&format!("clear {ATTACKER}"));
    srv.give(ATTACKER, axe, 1);
    ax.hold(srv, axe);
    let v = srv.player(PLAYER).pos;
    srv.tp(ATTACKER, v.x, v.y, v.z + 2.0);
    ax.sync(srv, 2);
    c.look_at(srv, mc_data::math::Vec3 { x: v.x, y: v.y + 1.2, z: v.z + 2.0 });
    ax.look_at(srv, mc_data::math::Vec3 { x: v.x, y: v.y + 1.2, z: v.z });
    c.begin_use_item(0);
    c.sync(srv, int(case, "raise")? as u32);
    c.clear_journal();
    let veid = srv.eid(PLAYER);
    ax.attack_queued(veid);
    // The hit lands in this tick: its packets come first, then Player.tick decrements the cooldown once, and the frames
    // (the start packet among them) are read by the same sync. So line 0 below is this tick.
    c.sync(srv, 1);
    let ticks = int(case, "ticks")?;
    let mut duration = 0;
    let mut lines = Vec::new();
    for t in 0..=ticks {
        if t > 0 {
            c.sync(srv, 1);
        }
        let packets = drain_cooldown_packets(c);
        if duration == 0 {
            duration = packets
                .iter()
                .find_map(|p| p.rsplit_once(' ').and_then(|(_, d)| d.parse::<i32>().ok()).filter(|d| *d > 0))
                .unwrap_or(0);
        }
        let remaining = srv.player(PLAYER).item_cooldowns.values().copied().next().unwrap_or(0);
        let percent = if remaining > 0 && duration > 0 {
            (remaining as f32 / duration as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let using = srv.player(PLAYER).use_item_stack.is_some() as i32;
        lines.push(format!("tick {t} using={using} percent={} packets={}", hex(percent), packets.join(";")));
    }
    Ok(lines.join("\n"))
}

fn run_case(srv: &mut TestServer, c: &mut FakeClient, ax: &mut FakeClient, case: &Value) -> Result<String, String> {
    match case.get("op").and_then(Value::as_str) {
        Some("use") => use_case(srv, c, case),
        Some("cooldown") => cooldown_case(srv, c, case),
        Some("disable") => disable_case(srv, c, ax, case),
        other => Err(format!("op {other:?}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe usetiming <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot the vanilla server");
    let mut c = FakeClient::connect(&mut srv, PLAYER);
    c.sync(&mut srv, 8);
    let mut ax = FakeClient::connect(&mut srv, ATTACKER);
    ax.sync(&mut srv, 8);
    // Natural regeneration spends saturation through exhaustion while the server ticks; the oracle does not tick food.
    srv.cmd("gamerule natural_health_regeneration false");
    // No mob spawns (the oracle level has none): a hostile mob can kill the stationary player mid-case.
    srv.cmd("gamerule spawn_mobs false");
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<Value>(line) {
            Ok(case) => match run_case(&mut srv, &mut c, &mut ax, &case) {
                Ok(value) => out.push_str(&format!("{value}\n")),
                Err(error) => out.push_str(&format!("probe error {error}\n")),
            },
            Err(error) => out.push_str(&format!("probe error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
