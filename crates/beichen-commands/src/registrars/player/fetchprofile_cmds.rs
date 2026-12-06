//! `/fetchprofile name|id|entity` (`FetchProfileCommand`). The root requires gamemasters
//! (`FetchProfileCommand`).
//!
//! Vanilla resolves `name` and `id` through the profile service on a worker thread
//! (`ProfileResolver.fetchByName` / `fetchById`). This server has no external profile service, so a name or
//! id resolves through the players online now (their login profile, with its skin properties) and then the
//! usercache (name and UUID only, so no skin properties). A miss is `commands.fetchprofile.{name,id}.failure`.
//! `entity` takes a player, the `Avatar` case of `printForAvatar` (`FetchProfileCommand`); any
//! other entity is `commands.fetchprofile.no_profile`.
//!
//! The reply (`reportResolvedProfile`, `FetchProfileCommand`) carries four clickable entries:
//! copy the profile, give a player head, summon a mannequin, copy the head. The profile is the
//! `ResolvableProfile.CODEC` map (`ExtraCodecs.STORED_GAME_PROFILE`): `id` (an int array), `name`, and
//! `properties` when there are any. Vanilla prints the SNBT with its keys sorted (`StringTagVisitor`).
//! The head is the `PlayerSprite` object, whose plain text is its default fallback `[<name> head]`
//! (`PlayerSprite`); a sprite is not sent, only that text.

use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::ProfileProperty;
use mc_protocol::text::{ClickEvent, Text};
use uuid::Uuid;

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

const OP_GAMEMASTER: u8 = 2;

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("fetchprofile");
    d.require(root, OP_GAMEMASTER);

    let name = d.child(root, NodeKind::Literal("name".into()), OP_GAMEMASTER);
    let name_arg = d.child(
        name,
        NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Greedy },
        OP_GAMEMASTER,
    );
    d.on(name_arg, OP_GAMEMASTER, by_name);

    let id = d.child(root, NodeKind::Literal("id".into()), OP_GAMEMASTER);
    let id_arg = d.child(id, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::Uuid }, OP_GAMEMASTER);
    d.on(id_arg, OP_GAMEMASTER, by_id);

    let entity = d.child(root, NodeKind::Literal("entity".into()), OP_GAMEMASTER);
    let entity_arg = d.child(
        entity,
        NodeKind::Argument { name: "entity".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
        OP_GAMEMASTER,
    );
    d.on(entity_arg, OP_GAMEMASTER, by_entity);
}

/// A profile the server can name: its uuid and name, and the skin properties it holds (none for a usercache hit).
struct Resolved {
    uuid: Uuid,
    name: String,
    properties: Vec<ProfileProperty>,
}

/// `resolveName` (`FetchProfileCommand`), through the online players and then the usercache.
fn by_name(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = ctx.parsed.args[0].clone();
    let found = online(ctx, |p| p.identity.name.eq_ignore_ascii_case(&name)).or_else(|| {
        ctx.server
            .core().usercache
            .get_by_name(&name)
            .map(|(uuid, name)| Resolved { uuid, name, properties: Vec::new() })
    });
    match found {
        Some(profile) => {
            report(ctx, &profile, "commands.fetchprofile.name.success", Text::literal(name));
            Ok(())
        }
        None => Err(lang_msg("commands.fetchprofile.name.failure", &[&name])),
    }
}

/// `resolveId` (`FetchProfileCommand`).
fn by_id(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let uuid = Uuid::parse_str(&raw).map_err(|_| lang_msg("argument.uuid.invalid", &[]))?;
    let found = online(ctx, |p| p.identity.uuid == uuid).or_else(|| {
        ctx.server
            .core().usercache
            .get_by_uuid(uuid)
            .map(|(uuid, name)| Resolved { uuid, name, properties: Vec::new() })
    });
    match found {
        Some(profile) => {
            report(ctx, &profile, "commands.fetchprofile.id.success", Text::literal(uuid.to_string()));
            Ok(())
        }
        None => Err(lang_msg("commands.fetchprofile.id.failure", &[&uuid.to_string()])),
    }
}

/// `printForEntity` (`FetchProfileCommand`): a player's profile; any other entity has none.
fn by_entity(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let eid = crate::resolve_entity(ctx, &raw)?;
    let display = crate::entity_display_name(ctx.server, eid);
    let Some(p) = ctx.server.players().players.get(&eid) else {
        return Err(lang_msg("commands.fetchprofile.no_profile", &[&display.to_plain()]));
    };
    let profile = Resolved {
        uuid: p.identity.uuid,
        name: p.identity.name.clone(),
        properties: p.identity.properties.clone(),
    };
    report(ctx, &profile, "commands.fetchprofile.entity.success", display);
    Ok(())
}

/// The first online player matching `pred`, as the profile the server holds for it.
fn online(ctx: &CommandCtx, pred: impl Fn(&beichen_player::Player) -> bool) -> Option<Resolved> {
    ctx.server.players().players.values().find(|p| pred(p)).map(|p| Resolved {
        uuid: p.identity.uuid,
        name: p.identity.name.clone(),
        properties: p.identity.properties.clone(),
    })
}

/// `reportResolvedProfile` (`FetchProfileCommand`): `messageId` with the argument and the four
/// clickable entries, each in square brackets, separated by spaces (`ComponentUtils.formatList`).
fn report(ctx: &mut CommandCtx, profile: &Resolved, message_id: &str, argument: Text) {
    let snbt = mc_nbt::snbt::to_snbt(&Tag::Compound(profile_compound(profile)));
    let head_snbt = mc_nbt::snbt::to_snbt(&Tag::Compound(head_compound(profile)));
    let entries = [
        Text::translatable("commands.fetchprofile.copy_component")
            .click(ClickEvent::CopyToClipboard(snbt.clone())),
        Text::translatable("commands.fetchprofile.give_item")
            .click(ClickEvent::RunCommand(format!("give @s minecraft:player_head[profile={snbt}]"))),
        Text::translatable("commands.fetchprofile.summon_mannequin")
            .click(ClickEvent::RunCommand(format!("summon minecraft:mannequin ~ ~ ~ {{profile:{snbt}}}"))),
        Text::translatable_with(
            "commands.fetchprofile.copy_text",
            vec![Text::literal(format!("[{} head]", profile.name))],
        )
        .click(ClickEvent::CopyToClipboard(head_snbt)),
    ];
    let mut clickable = Vec::new();
    for (i, entry) in entries.into_iter().enumerate() {
        if i > 0 {
            clickable.push(Text::literal(" "));
        }
        clickable.push(Text::translatable_with("chat.square_brackets", vec![entry]));
    }
    let mut clickable_root = Text::literal("");
    clickable_root.extra = clickable;
    let clickable = clickable_root;
    player_cmds::send_feedback(ctx, Text::translatable_with(message_id, vec![argument, clickable]));
}

/// The `ResolvableProfile.CODEC` map of a resolved profile (`FetchProfileCommand`).
fn profile_compound(profile: &Resolved) -> Compound {
    let mut c = Compound::new();
    c.insert("id", Tag::IntArray(uuid_ints(profile.uuid)));
    c.insert("name", Tag::String(profile.name.clone()));
    if !profile.properties.is_empty() {
        // `PROPERTY_MAP` writes each `PROPERTY` (name, value, and the signature when there is one).
        let properties = profile
            .properties
            .iter()
            .map(|p| {
                let mut e = Compound::new();
                e.insert("name", Tag::String(p.name.clone()));
                e.insert("value", Tag::String(p.value.clone()));
                if let Some(signature) = &p.signature {
                    e.insert("signature", Tag::String(signature.clone()));
                }
                Tag::Compound(e)
            })
            .collect::<Vec<_>>();
        c.insert("properties", Tag::List(List::from(properties)));
    }
    c
}

/// The head component, `{object:"player",player:{…}}`: the `PlayerSprite` codec with its `hat` left at the
/// default (`true`, omitted) (`PlayerSprite`, `ObjectInfos`).
fn head_compound(profile: &Resolved) -> Compound {
    let mut c = Compound::new();
    c.insert("object", Tag::String("player".into()));
    c.insert("player", Tag::Compound(profile_compound(profile)));
    c
}

/// `UUIDUtil.uuidToIntArray`: the most significant 64 bits, then the least significant, each as two ints.
fn uuid_ints(uuid: Uuid) -> Vec<i32> {
    let v = uuid.as_u128();
    let (hi, lo) = ((v >> 64) as u64, v as u64);
    vec![(hi >> 32) as i32, hi as i32, (lo >> 32) as i32, lo as i32]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolved_profile_prints_as_the_sorted_codec_map() {
        let profile = Resolved {
            uuid: Uuid::from_u128(0x0000_0001_0000_0002_0000_0003_0000_0004),
            name: "Ada".into(),
            properties: Vec::new(),
        };
        // `id` then `name`, keys sorted as `StringTagVisitor` prints them, no `properties` when empty.
        assert_eq!(
            mc_nbt::snbt::to_snbt(&Tag::Compound(profile_compound(&profile))),
            "{id:[I;1,2,3,4],name:\"Ada\"}"
        );
    }
}
