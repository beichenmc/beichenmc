//! `/attribute` — vanilla `AttributeCommand` (26.2).
//!
//! `attribute <target> <attribute> get [scale]`, `base get|set|reset`, `modifier add|remove`,
//! `modifier value get`. The target is a single entity that must be living (`getLivingEntity`,
//! ) and whose type declares the attribute (`getAttributeInstance` /
//! `getEntityWithAttribute`). Players and mobs both keep an `AttributeMap`, so one code
//! path serves both.
//!
//! The `get` forms return `(int)(result * scale)` in vanilla, which only `execute store` consumes.
//! This port does not wire command return values, so `scale` is validated like vanilla and does not
//! change the output.

use mc_rules::attributes::{self, AttributeDef, AttributeMap, AttributeModifier, ModifierOp};

use beichen_player::entity::store::EntData;
use crate::host::CommandHost;

use crate::{
    double_at, entity_display_name, java_double, lang_msg, resolve_entity, ArgumentKind, CommandCtx, Dispatcher,
    NodeKind,
};

/// `Commands.LEVEL_GAMEMASTERS` (AttributeCommand).
const OP: u8 = 2;

/// Register `/attribute` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("attribute");
    d.require(root, OP);
    let target = d.child(
        root,
        NodeKind::Argument { name: "target".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
        OP,
    );
    let attribute = d.child(
        target,
        NodeKind::Argument { name: "attribute".into(), arg: ArgumentKind::Resource { registry: "minecraft:attribute" } },
        OP,
    );

    // get [scale] (AttributeCommand).
    let get = d.child(attribute, NodeKind::Literal("get".into()), OP);
    d.on(get, OP, |ctx| get_value(ctx, 1.0));
    let get_scale = d.child(get, NodeKind::Argument { name: "scale".into(), arg: ArgumentKind::Double }, OP);
    d.on(get_scale, OP, |ctx| {
        let scale = double_at(ctx, 2, f64::MIN, f64::MAX)?;
        get_value(ctx, scale)
    });

    // base set|get|reset (AttributeCommand).
    let base = d.child(attribute, NodeKind::Literal("base".into()), OP);
    let base_set = d.child(base, NodeKind::Literal("set".into()), OP);
    let base_set_value =
        d.child(base_set, NodeKind::Argument { name: "value".into(), arg: ArgumentKind::Double }, OP);
    d.on(base_set_value, OP, set_base);
    let base_get = d.child(base, NodeKind::Literal("get".into()), OP);
    d.on(base_get, OP, |ctx| get_base(ctx, 1.0));
    let base_get_scale = d.child(base_get, NodeKind::Argument { name: "scale".into(), arg: ArgumentKind::Double }, OP);
    d.on(base_get_scale, OP, |ctx| {
        let scale = double_at(ctx, 2, f64::MIN, f64::MAX)?;
        get_base(ctx, scale)
    });
    let base_reset = d.child(base, NodeKind::Literal("reset".into()), OP);
    d.on(base_reset, OP, reset_base);

    // modifier add|remove|value get (AttributeCommand).
    let modifier = d.child(attribute, NodeKind::Literal("modifier".into()), OP);
    let add = d.child(modifier, NodeKind::Literal("add".into()), OP);
    let add_id = d.child(add, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, OP);
    let add_value = d.child(add_id, NodeKind::Argument { name: "value".into(), arg: ArgumentKind::Double }, OP);
    for word in ["add_value", "add_multiplied_base", "add_multiplied_total"] {
        let op = d.child(add_value, NodeKind::Literal(word.into()), OP);
        d.on(op, OP, move |ctx| modifier_add(ctx, word));
    }
    let remove = d.child(modifier, NodeKind::Literal("remove".into()), OP);
    let remove_id = d.child(remove, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, OP);
    // `AttributeCommand`: the target's modifier ids on the parsed attribute.
    d.ask_server(remove_id);
    d.suggests(remove_id, crate::suggest::Values::AttributeModifiers);
    d.on(remove_id, OP, modifier_remove);
    let value = d.child(modifier, NodeKind::Literal("value".into()), OP);
    let value_get = d.child(value, NodeKind::Literal("get".into()), OP);
    let value_id =
        d.child(value_get, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, OP);
    d.ask_server(value_id);
    d.suggests(value_id, crate::suggest::Values::AttributeModifiers);
    d.on(value_id, OP, |ctx| modifier_value(ctx, 1.0));
    let value_scale = d.child(value_id, NodeKind::Argument { name: "scale".into(), arg: ArgumentKind::Double }, OP);
    d.on(value_scale, OP, |ctx| {
        let scale = double_at(ctx, 3, f64::MIN, f64::MAX)?;
        modifier_value(ctx, scale)
    });
}

/// The target and attribute of a `<target> <attribute> …` command (`args[0]`, `args[1]`).
struct Target {
    eid: i32,
    /// `target.getName()`.
    name: String,
    def: &'static AttributeDef,
    /// `getAttributeDescription`: `Attribute.getDescriptionId()` translated.
    desc: String,
}

/// Resolves the target, then the attribute (vanilla evaluates `EntityArgument.getEntity` before
/// `ResourceArgument.getAttribute`, both at execution time).
fn target(ctx: &mut CommandCtx) -> Result<Target, String> {
    let raw_target = ctx.parsed.args[0].clone();
    let eid = resolve_entity(ctx, &raw_target)?;
    // `ResourceArgument.getAttribute` (`ResourceArgument`): an unknown id is a parse error, the cursor after the id.
    let id = crate::resource_at(ctx, 1, "minecraft:attribute", |id| attributes::by_name(id).is_some())?;
    let def = attributes::by_name(&id)
        .ok_or_else(|| crate::lang_msg("argument.resource.not_found", &[&id, "minecraft:attribute"]))?;
    Ok(Target { eid, name: entity_display_name(ctx.server, eid).to_plain(), def, desc: describe(def) })
}

/// `Attribute.getDescriptionId()` (`attribute.name.<path>`, Attributes), translated.
fn describe(def: &AttributeDef) -> String {
    let path = def.name.strip_prefix("minecraft:").unwrap_or(def.name);
    let key = format!("attribute.name.{path}");
    match mc_data::lang::en_us(&key) {
        Some(text) => text.to_string(),
        None => key,
    }
}

/// `Identifier.parse` (`IdentifierArgument.id()`): a bare path is `minecraft:<path>`. The namespace
/// allows `[a-z0-9_.-]`, the path also `/`; anything else is `argument.id.invalid`.
pub(crate) fn normalize_id(raw: &str) -> Result<String, String> {
    let (ns, path) = raw.split_once(':').unwrap_or(("minecraft", raw));
    let ns_ok = !ns.is_empty() && ns.bytes().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.'));
    let path_ok = !path.is_empty()
        && path.bytes().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'/'));
    if ns_ok && path_ok {
        Ok(format!("{ns}:{path}"))
    } else {
        Err(lang_msg("argument.id.invalid", &[]))
    }
}

/// `getLivingEntity` (AttributeCommand).
fn not_living(t: &Target) -> String {
    lang_msg("commands.attribute.failed.entity", &[&t.name])
}

/// `ERROR_NO_SUCH_ATTRIBUTE` (`commands.attribute.failed.no_attribute`: target, attribute).
fn no_attribute(t: &Target) -> String {
    lang_msg("commands.attribute.failed.no_attribute", &[&t.name, &t.desc])
}

/// `ERROR_NO_SUCH_MODIFIER` (`commands.attribute.failed.no_modifier`: attribute, target, modifier).
fn no_modifier(t: &Target, id: &str) -> String {
    lang_msg("commands.attribute.failed.no_modifier", &[&t.desc, &t.name, id])
}

/// The living entity's attribute map: a player's `attributes`, or a mob's `LivingEntity.attributes`.
/// `None` for non-living entities (item, orb, arrow …).
fn living_map(server: &dyn CommandHost, eid: i32) -> Option<&AttributeMap> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(&p.attributes);
    }
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => Some(&mob.living.attributes),
        _ => None,
    }
}

fn living_map_mut(server: &mut dyn CommandHost, eid: i32) -> Option<&mut AttributeMap> {
    if server.players().players.contains_key(&eid) {
        return server.players_mut().players.get_mut(&eid).map(|p| &mut p.attributes);
    }
    match server.entity_of_mut(eid).map(|e| &mut e.data) {
        Some(EntData::Mob(mob)) => Some(&mut mob.living.attributes),
        _ => None,
    }
}

/// `getEntityWithAttribute` (AttributeCommand): living, and the type declares the attribute.
fn with_attribute<'a>(server: &'a dyn CommandHost, t: &Target) -> Result<&'a AttributeMap, String> {
    let map = living_map(server, t.eid).ok_or_else(|| not_living(t))?;
    if map.get(t.def.name).is_none() {
        return Err(no_attribute(t));
    }
    Ok(map)
}

/// `getAttributeInstance` (AttributeCommand) for the mutating forms.
fn with_attribute_mut<'a>(server: &'a mut dyn CommandHost, t: &Target) -> Result<&'a mut AttributeMap, String> {
    let map = living_map_mut(server, t.eid).ok_or_else(|| not_living(t))?;
    if map.get(t.def.name).is_none() {
        return Err(no_attribute(t));
    }
    Ok(map)
}

/// A mutation reaches the client the way vanilla's `AttributeMap.onAttributeModified` does: a
/// player's syncable attributes are re-diffed and sent (`health::refresh_attributes`). Mobs have no
/// attribute packets in this port.
fn sync(server: &mut dyn CommandHost, eid: i32) {
    if server.players().players.contains_key(&eid) {
        server.refresh_attributes(eid);
    }
}

/// `getAttributeValue` (AttributeCommand): the value with every modifier applied.
fn get_value(ctx: &mut CommandCtx, scale: f64) -> Result<(), String> {
    let t = target(ctx)?;
    let value = with_attribute(ctx.server, &t)?.value_now(t.def.name);
    ctx.output.push(lang_msg(
        "commands.attribute.value.get.success",
        &[&t.desc, &t.name, &java_double(value)],
    ));
    ctx.result = Some((true, (value * scale) as i32));
    Ok(())
}

/// `getAttributeBase` (AttributeCommand).
fn get_base(ctx: &mut CommandCtx, scale: f64) -> Result<(), String> {
    let t = target(ctx)?;
    let value = with_attribute(ctx.server, &t)?.base_value(t.def.name);
    ctx.output.push(lang_msg(
        "commands.attribute.base_value.get.success",
        &[&t.desc, &t.name, &java_double(value)],
    ));
    ctx.result = Some((true, (value * scale) as i32));
    Ok(())
}

/// `getAttributeModifier` (AttributeCommand): the modifier's amount.
fn modifier_value(ctx: &mut CommandCtx, scale: f64) -> Result<(), String> {
    let id = normalize_id(&ctx.parsed.args[2])?;
    let t = target(ctx)?;
    let amount = {
        let map = with_attribute(ctx.server, &t)?;
        match map.get(t.def.name).and_then(|inst| inst.get_modifier(&id)) {
            Some(m) => m.amount,
            None => return Err(no_modifier(&t, &id)),
        }
    };
    ctx.output.push(lang_msg(
        "commands.attribute.modifier.value.get.success",
        &[&id, &t.desc, &t.name, &java_double(amount)],
    ));
    ctx.result = Some((true, (amount * scale) as i32));
    Ok(())
}

/// `setAttributeBase` (AttributeCommand): `getAttributeInstance(...).setBaseValue(value)`.
fn set_base(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let value = double_at(ctx, 2, f64::MIN, f64::MAX)?;
    let t = target(ctx)?;
    with_attribute_mut(ctx.server, &t)?.ensure(t.def).set_base_value(value);
    sync(ctx.server, t.eid);
    ctx.output.push(lang_msg(
        "commands.attribute.base_value.set.success",
        &[&t.desc, &t.name, &java_double(value)],
    ));
    Ok(())
}

/// `resetAttributeBase` (AttributeCommand): `AttributeMap.resetBaseValue`, which
/// restores the entity type's supplier base.
fn reset_base(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let t = target(ctx)?;
    let value = {
        let map = living_map_mut(ctx.server, t.eid).ok_or_else(|| not_living(&t))?;
        if !map.reset_base_value(t.def) {
            return Err(no_attribute(&t));
        }
        map.base_value(t.def.name)
    };
    sync(ctx.server, t.eid);
    ctx.output.push(lang_msg(
        "commands.attribute.base_value.reset.success",
        &[&t.desc, &t.name, &java_double(value)],
    ));
    Ok(())
}

/// `addModifier` (AttributeCommand): a permanent modifier; a duplicate id is refused.
fn modifier_add(ctx: &mut CommandCtx, op: &str) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let id = normalize_id(&ctx.parsed.args[2])?;
    let amount = double_at(ctx, 3, f64::MIN, f64::MAX)?;
    let Some(operation) = ModifierOp::from_name(op) else {
        return Err(lang_msg("argument.id.invalid", &[]));
    };
    let t = target(ctx)?;
    {
        let inst = with_attribute_mut(ctx.server, &t)?.ensure(t.def);
        if inst.has_modifier(&id) {
            return Err(lang_msg(
                "commands.attribute.failed.modifier_already_present",
                &[&id, &t.desc, &t.name],
            ));
        }
        inst.add_permanent_modifier(AttributeModifier { id: id.clone(), amount, operation });
    }
    sync(ctx.server, t.eid);
    ctx.output.push(lang_msg("commands.attribute.modifier.add.success", &[&id, &t.desc, &t.name]));
    Ok(())
}

/// `removeModifier` (AttributeCommand).
fn modifier_remove(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let id = normalize_id(&ctx.parsed.args[2])?;
    let t = target(ctx)?;
    let removed = with_attribute_mut(ctx.server, &t)?.ensure(t.def).remove_modifier(&id);
    if !removed {
        return Err(no_modifier(&t, &id));
    }
    sync(ctx.server, t.eid);
    ctx.output.push(lang_msg("commands.attribute.modifier.remove.success", &[&id, &t.desc, &t.name]));
    Ok(())
}
