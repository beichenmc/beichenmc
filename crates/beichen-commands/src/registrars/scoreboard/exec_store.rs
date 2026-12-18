//! `execute store` — the result/success sinks of
//! `ExecuteCommand`.
//!
//! `store result|success` swaps the source's `CommandResultCallback`
//! (`CommandSourceStack.withCallback`) so the *inner* command's
//! `(success, result)` pair is written after it runs:
//!
//! - `score <targets> <objective>` — `storeValue(source, names, objective,
//!   storeResult)`: the value is `result` for `store result`,
//!   `success ? 1 : 0` for `store success`.
//! - `bossbar <id> value|max` —.
//! - `block|entity|storage <target> <path> <int|float|short|long|double|byte>
//!   <scale>` — `storeData`: `(int)(v * scale)` narrowed to the
//!   named numeric tag.
//!
//! The bossbar sink targets this server's `BossBar` store (`/bossbar`
//! itself is not registered yet — `BossBarCommands` is a separate port), so a
//! missing bar is `commands.bossbar.unknown`, exactly like
//! `BossBarCommands.getBossBar` (`BossBarCommands`).

use mc_nbt::Tag;

use crate::{lang_msg, selectors, CommandCtx};
use beichen_state::level::LevelId;

/// Which stored value feeds the sink (`storeResult` in
/// `wrapStores`, `ExecuteCommand`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// `store result` — the command's result count.
    Result,
    /// `store success` — 1 when the command succeeded, else 0.
    Success,
}

/// One `execute store …` destination resolved at parse time (the operands
/// are read from the modifier chain before the tail runs).
#[derive(Clone, Debug)]
pub enum StoreSink {
    Score { targets: Vec<String>, objective: String, kind: Kind },
    Bossbar { id: mc_protocol::Identifier, value: bool, kind: Kind },
    Data { target: DataTarget, path: mc_nbt::path::NbtPath, ty: NumType, scale: f64, kind: Kind },
}

/// The `DataCommands.TARGET_PROVIDERS` a store can address.
#[derive(Clone, Debug)]
pub enum DataTarget {
    Entity(i32),
    Block(mc_data::math::BlockPos),
    Storage(mc_protocol::Identifier),
}

/// `wrapStores`' six numeric literals (`ExecuteCommand`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NumType {
    Int,
    Float,
    Short,
    Long,
    Double,
    Byte,
}

impl NumType {
    pub fn parse(name: &str) -> Option<NumType> {
        Some(match name {
            "int" => NumType::Int,
            "float" => NumType::Float,
            "short" => NumType::Short,
            "long" => NumType::Long,
            "double" => NumType::Double,
            "byte" => NumType::Byte,
            _ => return None,
        })
    }

    /// The `IntFunction<Tag>` of one `storeData` closure (`ExecuteCommand`,
    /// `wrapStores`): `(int)(v * scale)` narrowed to the type (`IntTag.valueOf((int)(v * scale))`,
    /// `FloatTag.valueOf((float)(v * scale))`, …). A Java `double` narrows to `short` and `byte` through `int` (JLS
    /// 5.1.3), so the `int` saturation comes first and the 16- or 8-bit truncation after it.
    pub fn tag(self, value: i32, scale: f64) -> Tag {
        let scaled = value as f64 * scale;
        match self {
            NumType::Int => Tag::Int(scaled as i32),
            NumType::Float => Tag::Float(scaled as f32),
            NumType::Short => Tag::Short((scaled as i32) as i16),
            NumType::Long => Tag::Long(scaled as i64),
            NumType::Double => Tag::Double(scaled),
            NumType::Byte => Tag::Byte((scaled as i32) as i8),
        }
    }
}

impl StoreSink {
    /// `CommandResultCallback.onResult(success, result)` — write the stored
    /// value. Mirrors vanilla's swallow of `CommandSyntaxException` inside
    /// `storeData`: a failed write leaves the data alone.
    pub fn apply(&self, ctx: &mut CommandCtx, success: bool, result: i32) {
        match self {
            StoreSink::Score { targets, objective, kind } => {
                let value = match kind {
                    Kind::Result => result,
                    Kind::Success => i32::from(success),
                };
                for name in targets {
                    // `Scoreboard.getOrCreatePlayerScore(name, objective).set(value)`
                    // .
                    if ctx.server.players().scoreboard.objective(objective).is_none() {
                        continue;
                    }
                    beichen_state::scoreboard::edit_score(ctx.server.players_mut(), name, objective, |s| s.value = value);
                }
            }
            StoreSink::Bossbar { id, value, kind } => {
                let stored = match kind {
                    Kind::Result => result,
                    Kind::Success => i32::from(success),
                };
                if let Some(bar) = ctx.server.players_mut().custom_bossbars.get_mut(id) {
                    if *value {
                        // `CustomBossEvent.setValue`.
                        bar.set_value(stored);
                    } else {
                        // `CustomBossEvent.setMax`.
                        bar.set_max(stored);
                    }
                }
            }
            // `storeData` (`ExecuteCommand`): the value is written into the path of
            // the target's compound; a failed path write leaves the data unchanged and is not an error.
            StoreSink::Data { target, path, ty, scale, kind } => {
                let value = match kind {
                    Kind::Result => result,
                    Kind::Success => i32::from(success),
                };
                let tag = ty.tag(value, *scale);
                if let Ok(mut data) = crate::data_cmds::target_data_pub(ctx, target) {
                    let mut root = Tag::Compound(data.clone());
                    if path.set(&mut root, &tag).is_ok() {
                        if let Tag::Compound(c) = root {
                            data = c;
                            let _ = crate::data_cmds::set_target_data_pub(ctx, target, data);
                        }
                    }
                }
            }
        }
    }
}

/// Parse one `store` modifier's operands from the chain
/// (`ExecuteCommand.wrapStores`).
pub fn plan(
    ctx: &mut CommandCtx,
    capture: &[(String, String)],
    kind: Kind,
) -> Result<StoreSink, String> {
    // `capture` is the text of each node after `store result|success`.
    let Some((what, rest)) = capture.split_first() else {
        return Err(lang_msg("command.unknown.command", &[]));
    };
    match what.1.as_str() {
        // `store <kind> score <targets> <objective>`.
        "score" => {
            let targets_raw = rest.first().map(|(_, c)| c.clone()).unwrap_or_default();
            let objective = rest.get(1).map(|(_, c)| c.clone()).unwrap_or_default();
            if ctx.server.players().scoreboard.objective(&objective).is_none() {
                return Err(format!("{}{}{}", crate::NO_CONTEXT_ERR, crate::ERROR_PREFIX, lang_msg("arguments.objective.notFound", &[&objective])));
            }
            Ok(StoreSink::Score { targets: score_holders(ctx, &targets_raw)?, objective, kind })
        }
        // `store <kind> bossbar <id> <value|max>`.
        "bossbar" => {
            let id: mc_protocol::Identifier = rest
                .first()
                .map(|(_, c)| c.clone())
                .unwrap_or_default()
                .parse()
                .map_err(|_| lang_msg("argument.id.invalid", &[]))?;
            let into_value = rest.get(1).map(|(_, c)| c.as_str()) == Some("value");
            if ctx.server.players().custom_bossbars.get(&id).is_none() {
                // `BossBarCommands.getBossBar` throws here, before the tail
                // runs; the port reports the same key.
                return Err(lang_msg("commands.bossbar.unknown", &[&id.to_string()]));
            }
            Ok(StoreSink::Bossbar { id, value: into_value, kind })
        }
        // `store <kind> block|entity|storage <target> <path> <type> <scale>`
        // .
        provider => {
            let target_raw = rest.first().map(|(_, c)| c.clone()).unwrap_or_default();
            let path_raw = rest.get(1).map(|(_, c)| c.clone()).unwrap_or_default();
            let type_raw = rest.get(2).map(|(_, c)| c.clone()).unwrap_or_default();
            let scale_raw = rest.get(3).map(|(_, c)| c.clone()).unwrap_or_default();
            let path = mc_nbt::path::NbtPath::of(&path_raw)
                .map_err(|e| crate::data_cmds::path_err_pub(e))?;
            let Some(ty) = NumType::parse(&type_raw) else {
                return Err(lang_msg("command.unknown.command", &[]));
            };
            let scale = scale_raw.parse::<f64>().unwrap_or(1.0);
            let target = match provider {
                "entity" => {
                    let eid = selectors::EntitySelector::is_selector(&target_raw)
                        .then(|| {
                            selectors::EntitySelector::parse(&target_raw)
                                .ok()
                                .and_then(|s| s.resolve(ctx).ok())
                                .and_then(|m| m.first().map(|e| e.id))
                        })
                        .flatten()
                        .or_else(|| ctx.server.find_player(&target_raw))
                        .or_else(|| target_raw.parse::<i32>().ok().filter(|e| ctx.server.entity_of(*e).is_some()))
                        .ok_or_else(|| lang_msg("argument.entity.notfound.player", &[]))?;
                    DataTarget::Entity(eid)
                }
                "block" => {
                    let toks: Vec<String> = target_raw.split_whitespace().map(String::from).collect();
                    if toks.len() < 3 {
                        return Err(lang_msg("argument.pos3d.incomplete", &[]));
                    }
                    DataTarget::Block(crate::world_cmds::parse_block_pos(ctx, &toks)?)
                }
                _ => {
                    let id: mc_protocol::Identifier = target_raw
                        .parse()
                        .map_err(|_| lang_msg("argument.id.invalid", &[]))?;
                    DataTarget::Storage(id)
                }
            };
            let _ = LevelId::OVERWORLD;
            Ok(StoreSink::Data { target, path, ty, scale, kind })
        }
    }
}

/// `ScoreHolderArgument.getNamesWithDefaultWildcard`.
fn score_holders(ctx: &mut CommandCtx, raw: &str) -> Result<Vec<String>, String> {
    if raw == "*" {
        let holders = ctx.server.players().scoreboard.tracked_holders();
        if holders.is_empty() {
            return Err(lang_msg("argument.scoreHolder.empty", &[]));
        }
        return Ok(holders);
    }
    if selectors::EntitySelector::is_selector(raw) {
        return crate::scoreboard_cmds::holder_keys(ctx, raw);
    }
    Ok(vec![raw.to_string()])
}
