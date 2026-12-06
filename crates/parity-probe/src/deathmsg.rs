//! `parity-probe deathmsg <resources> <cases.jsonl> <out.txt>` — the Rust side of the death-message harness
//! (`tools/parity/java/dev/beichen/parity/VanillaDeathMsgOracle.java`, driver `tools/parity/test_deathmsg_parity.py`).
//!
//! Each case is a timeline the oracle also runs on vanilla: `tick` (the `tickCount % 20` recheck), `hit`
//! (`CombatTracker.recordDamage`) and `death` (`getDeathMessage`, then `recheckStatus` with the victim dead). The probe
//! prints the same edges (`enter`, `end <duration>`) and the death component in the canonical form the oracle writes
//! (keys sorted, `c`/`s`/`x` as documented in the oracle). The death component is `CombatTracker::death_message`, the
//! Text the server sends in `ClientboundPlayerCombatKillPacket`.

use mc_protocol::text::{ClickEvent, HoverEvent, Style, Text, TextArg, TextContent};
use mc_rules::combat_tracker::{format_name_for_team, item_default_rarity, rarity_color, CombatEntryOwned, CombatTracker, EntityName, FallLocation, ItemName, TeamNameStyle};
use std::collections::HashMap;
use mc_rules::damage::{self, DamageSource};
use serde_json::{Map, Value};
use uuid::Uuid;

fn str_of<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v.get(key).and_then(Value::as_str).ok_or_else(|| format!("no string {key}"))
}

/// An entity from a case object (`Entity.getDisplayName` inputs). A player's name is its literal profile name; a
/// mob's is its custom name or its type's translatable name (`Entity.getName`, `Entity`).
fn entity(v: &Value, teams: &HashMap<String, TeamNameStyle>) -> Result<EntityName, String> {
    let uuid = Uuid::parse_str(str_of(v, "uuid")?).map_err(|e| format!("uuid: {e}"))?;
    if str_of(v, "kind")? == "player" {
        let name = str_of(v, "name")?.to_string();
        // `Player.getDisplayName` (`Player`): the team the name is on formats it (`formatNameForTeam`).
        let team = teams.get(&name);
        return Ok(EntityName {
            type_id: "minecraft:player".to_string(),
            uuid,
            name: format_name_for_team(team, Text::literal(name.clone())),
            player_name: Some(name),
        });
    }
    let type_id = str_of(v, "type")?.to_string();
    let name = match v.get("custom").and_then(Value::as_str) {
        Some(custom) => Text::literal(custom),
        None => Text::translatable(format!("entity.{}", type_id.replace(':', "."))),
    };
    Ok(EntityName { type_id, uuid, name, player_name: None })
}

/// The main-hand item of a living entity, when it carries a custom name (the only case the death message reads).
fn held_item(v: &Value) -> Result<Option<ItemName>, String> {
    let Some(held) = v.get("held").filter(|h| !h.is_null()) else { return Ok(None) };
    let Some(custom) = held.get("custom").and_then(Value::as_str) else { return Ok(None) };
    let enchanted = held.get("enchanted").and_then(Value::as_bool).unwrap_or(false);
    let item_id = str_of(held, "item")?.to_string();
    Ok(Some(ItemName {
        rarity_color: rarity_color(item_default_rarity(&item_id), enchanted),
        item_id,
        custom_name: Text::literal(custom),
    }))
}

/// The entity object of an optional field (`null` or absent is none).
fn optional_entity(op: &Value, key: &str, teams: &HashMap<String, TeamNameStyle>) -> Result<Option<EntityName>, String> {
    match op.get(key).filter(|v| !v.is_null()) {
        Some(v) => entity(v, teams).map(Some),
        None => Ok(None),
    }
}

/// The fall location of the victim's climbable state at a hit (`FallLocation.getCurrentFallLocation`,
/// `FallLocation`): a climbable block maps through `blockToFallLocation`, water with no climbable block.
fn fall_location(climb: Option<&str>) -> Option<FallLocation> {
    let block = match climb? {
        "water" => return Some(FallLocation::Water),
        "ladder" => ("minecraft:ladder", false),
        "trapdoor" => ("minecraft:oak_trapdoor", true),
        "vines" => ("minecraft:vine", false),
        "weeping_vines" => ("minecraft:weeping_vines", false),
        "twisting_vines" => ("minecraft:twisting_vines", false),
        "scaffolding" => ("minecraft:scaffolding", false),
        "other_climbable" => ("minecraft:cave_vines", false),
        _ => return None,
    };
    Some(FallLocation::of_climbable(block.0, block.1))
}

fn identifier_string(id: &mc_protocol::Identifier) -> String {
    format!("{}:{}", id.namespace, id.path)
}

/// The canonical component form (see `VanillaDeathMsgOracle.canon`).
fn canon_text(t: &Text) -> Result<Value, String> {
    let mut obj = Map::new();
    let content = match &t.content {
        TextContent::Text(s) => {
            let mut c = Map::new();
            c.insert("text".to_string(), Value::String(s.clone()));
            Value::Object(c)
        }
        TextContent::Translatable { key, args, .. } => {
            let mut parts = Vec::new();
            for arg in args {
                match arg {
                    TextArg::Component(c) => parts.push(canon_text(c)?),
                    TextArg::Primitive(_) => return Err("primitive argument".to_string()),
                }
            }
            let mut c = Map::new();
            c.insert("key".to_string(), Value::String(key.clone()));
            c.insert("args".to_string(), Value::Array(parts));
            Value::Object(c)
        }
        other => return Err(format!("unsupported content {other:?}")),
    };
    obj.insert("c".to_string(), content);
    let style = canon_style(&t.style)?;
    if !style.is_empty() {
        obj.insert("s".to_string(), Value::Object(style));
    }
    if !t.extra.is_empty() {
        let siblings = t.extra.iter().map(canon_text).collect::<Result<Vec<_>, _>>()?;
        obj.insert("x".to_string(), Value::Array(siblings));
    }
    Ok(Value::Object(obj))
}

fn action(action: &str, value: &str) -> Value {
    let mut m = Map::new();
    m.insert("action".to_string(), Value::String(action.to_string()));
    m.insert("value".to_string(), Value::String(value.to_string()));
    Value::Object(m)
}

fn canon_style(s: &Style) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    if let Some(color) = s.color.clone() {
        out.insert("color".to_string(), Value::String(color.serialize()));
    }
    if s.italic == Some(true) {
        out.insert("italic".to_string(), Value::Bool(true));
    }
    match &s.click_event {
        Some(ClickEvent::OpenUrl(url)) => {
            out.insert("click".to_string(), action("open_url", url));
        }
        Some(ClickEvent::SuggestCommand(cmd)) => {
            out.insert("click".to_string(), action("suggest_command", cmd));
        }
        Some(other) => return Err(format!("unsupported click {other:?}")),
        None => {}
    }
    match &s.hover_event {
        Some(HoverEvent::ShowText(text)) => {
            let mut h = Map::new();
            h.insert("action".to_string(), Value::String("show_text".to_string()));
            h.insert("value".to_string(), canon_text(text)?);
            out.insert("hover".to_string(), Value::Object(h));
        }
        Some(HoverEvent::ShowEntity { entity_type, uuid, name }) => {
            let mut h = Map::new();
            h.insert("action".to_string(), Value::String("show_entity".to_string()));
            h.insert("id".to_string(), Value::String(identifier_string(entity_type)));
            h.insert("uuid".to_string(), Value::String(uuid.hyphenated().to_string()));
            if let Some(name) = name {
                h.insert("name".to_string(), canon_text(name)?);
            }
            out.insert("hover".to_string(), Value::Object(h));
        }
        Some(HoverEvent::ShowItem(item)) => {
            let mut h = Map::new();
            h.insert("action".to_string(), Value::String("show_item".to_string()));
            let id = match item.get("id") {
                Some(mc_nbt::Tag::String(id)) => id.clone(),
                _ => return Err("show_item without id".to_string()),
            };
            h.insert("id".to_string(), Value::String(id));
            out.insert("hover".to_string(), Value::Object(h));
        }
        Some(other) => return Err(format!("unsupported hover {other:?}")),
        None => {}
    }
    if let Some(insertion) = &s.insertion {
        out.insert("insertion".to_string(), Value::String(insertion.clone()));
    }
    Ok(out)
}

/// JSON with sorted object keys and no whitespace, the oracle's `json` form.
fn write_json(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            out.push('{');
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_json(&m[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(x, out);
            }
            out.push(']');
        }
        Value::String(s) => {
            out.push('"');
            out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
            out.push('"');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The team styles of a case (`teams`: name → `{prefix, suffix, color}`, colour a legacy code or null).
fn team_styles(case: &Value) -> Result<HashMap<String, TeamNameStyle>, String> {
    let mut out = HashMap::new();
    let Some(teams) = case.get("teams").and_then(Value::as_object) else { return Ok(out) };
    for (name, style) in teams {
        let colour = match style.get("color").and_then(Value::as_str) {
            Some(code) => {
                let idx = code.chars().next().and_then(|c| c.to_digit(16)).ok_or("team colour")? as usize;
                let (colour_name, value) = mc_protocol::text::LEGACY_COLORS[idx];
                Some(mc_protocol::text::TextColor::Named(colour_name, value))
            }
            None => None,
        };
        out.insert(
            name.clone(),
            TeamNameStyle {
                prefix: Text::literal(str_of(style, "prefix")?),
                suffix: Text::literal(str_of(style, "suffix")?),
                color: colour,
            },
        );
    }
    Ok(out)
}

/// The team style of each player name at the death. The scoreboard keys membership by name (`Player.getTeam` reads the
/// team of `getScoreboardName()`; `Scoreboard.addPlayerToTeam`), so an entity with a team puts its name on that team, a
/// later entity with the same name and a team replaces it, and an entity with no team leaves the name where it is.
/// Every entity of a case is created before the death op, so this final membership is the one the death message uses.
fn team_by_name(case: &Value, styles: &HashMap<String, TeamNameStyle>) -> Result<HashMap<String, TeamNameStyle>, String> {
    let mut entities = vec![case.get("victim").ok_or("no victim")?];
    for op in case.get("ops").and_then(Value::as_array).into_iter().flatten() {
        for key in ["causing", "direct", "kill_credit"] {
            if let Some(v) = op.get(key).filter(|v| !v.is_null()) {
                entities.push(v);
            }
        }
    }
    let mut out = HashMap::new();
    for v in entities {
        if str_of(v, "kind")? != "player" {
            continue;
        }
        if let Some(team) = v.get("team").and_then(Value::as_str) {
            let style = styles.get(team).ok_or_else(|| format!("team {team} has no style"))?;
            out.insert(str_of(v, "name")?.to_string(), style.clone());
        }
    }
    Ok(out)
}

/// One case: the timeline's output lines (without the `case N` header).
fn run_case(case: &Value) -> Result<String, String> {
    let teams = team_by_name(case, &team_styles(case)?)?;
    let victim = entity(case.get("victim").ok_or("no victim")?, &teams)?;
    let ops = case.get("ops").and_then(Value::as_array).ok_or("no ops")?;
    let mut tracker = CombatTracker::default();
    let mut out = String::new();
    for op in ops {
        let t = op.get("t").and_then(Value::as_i64).ok_or("no t")? as i32;
        match str_of(op, "op")? {
            // LivingEntity.tick (LivingEntity): the victim is alive until its death op.
            "tick" => {
                if let Some(duration) = tracker.tick_recheck(t, true) {
                    out.push_str(&format!("end {duration}\n"));
                }
            }
            "hit" => {
                let source_type = str_of(op, "type")?;
                let ty = damage::damage_type(source_type).ok_or_else(|| format!("damage type {source_type}"))?;
                let source = DamageSource { ty, ..DamageSource::default() };
                let fall = op.get("fall").and_then(Value::as_f64).unwrap_or(0.0);
                let damage = op.get("damage").and_then(Value::as_f64).ok_or("no damage")? as f32;
                let causing = optional_entity(op, "causing", &teams)?;
                let direct = optional_entity(op, "direct", &teams)?;
                let causing_item = match op.get("causing").filter(|c| !c.is_null()) {
                    Some(c) => held_item(c)?,
                    None => None,
                };
                let causing_living = causing.is_some();
                let climb = op.get("climb").and_then(Value::as_str);
                let entry = CombatEntryOwned::record(
                    &source,
                    damage,
                    fall_location(climb),
                    fall as f32,
                    causing,
                    direct,
                    causing_item,
                    causing_living,
                );
                let edges = tracker.record_damage(t, true, entry);
                if let Some(duration) = edges.left_combat {
                    out.push_str(&format!("end {duration}\n"));
                }
                if edges.entered_combat {
                    out.push_str("enter\n");
                }
            }
            // ServerPlayer.die: getDeathMessage (ServerPlayer), then recheckStatus once dead.
            "death" => {
                let credit = optional_entity(op, "kill_credit", &teams)?;
                let message = tracker.death_message(&victim, credit.as_ref());
                let mut line = String::from("msg ");
                write_json(&canon_text(&message)?, &mut line);
                out.push_str(&line);
                out.push('\n');
                if let Some(duration) = tracker.recheck_status(t, false) {
                    out.push_str(&format!("end {duration}\n"));
                }
            }
            other => return Err(format!("unknown op {other}")),
        }
    }
    Ok(out)
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe deathmsg <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("cannot read {}: {error}", args[3]);
            std::process::exit(1);
        }
    };
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        out.push_str(&format!("case {index}\n"));
        let result = serde_json::from_str::<Value>(line)
            .map_err(|error| format!("json {error}"))
            .and_then(|case| run_case(&case));
        match result {
            Ok(lines) => out.push_str(&lines),
            Err(error) => out.push_str(&format!("error {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("cannot write {}: {error}", args[4]);
        std::process::exit(1);
    }
}
