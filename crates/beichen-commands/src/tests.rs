//! Unit tests for command parsing, wire-graph serialization, permissions, and component patches.

use crate::ast::*;
use crate::components::*;
use crate::coords::*;
use crate::executor::*;
use crate::parser::*;
use crate::teleport::*;
use crate::lang_msg;


// -----------------------------------------------------------------
// Argument grammar checks of the command parse parity harness, and the permission gate on the literal roots.
// -----------------------------------------------------------------

#[test]
fn int_range_bounds_follow_minmaxbounds() {
    assert!(int_range_arg("5", 0).is_ok());
    assert!(int_range_arg("1..5", 0).is_ok());
    assert!(int_range_arg("..5", 0).is_ok());
    assert!(int_range_arg("5..", 0).is_ok());
    assert_eq!(int_range_arg("1.5", 7).unwrap_err().key, "parsing.int.invalid");
    assert_eq!(int_range_arg("1...5", 0).unwrap_err().key, "parsing.int.invalid");
    assert_eq!(int_range_arg("..", 0).unwrap_err().key, "argument.range.empty");
    let swapped = int_range_arg("5..1", 3).unwrap_err();
    assert_eq!((swapped.key, swapped.cursor), ("argument.range.swapped", 3));
}

#[test]
fn uuid_swizzle_and_hex_arguments_follow_vanilla() {
    assert!(uuid_arg("00000000-0000-0000-0000-000000000001", 0).is_ok());
    assert_eq!(uuid_arg("1234", 16).unwrap_err().key, "argument.uuid.invalid");
    assert!(swizzle_arg("zyx", 0).is_ok());
    let repeated = swizzle_arg("xx", 14).unwrap_err();
    assert_eq!((repeated.key, repeated.cursor), ("arguments.swizzle.invalid", 16));
    assert!(hex_color_arg("ff0000", 0).is_ok());
    assert_eq!(hex_color_arg("#ff0000", 29).unwrap_err().cursor, 29);
}

#[test]
fn gated_roots_are_unknown_below_their_level() {
    let d = fresh();
    for line in ["clone 0 0 0 0 0 0 0 0 0", "gamerule keepInventory true", "say hi", "kick Steve"] {
        let (message, cursor) = d.parse_failure(line, 0);
        assert_eq!(message, lang_msg(UNKNOWN_COMMAND, &[]), "{line}");
        assert_eq!(cursor, 0, "{line}");
    }
    assert!(d.parse_as("clone 0 0 0 0 0 0 0 0 0", 2).is_some());
    assert!(d.parse_as("kick Steve", 2).is_none());
    assert!(d.parse_as("kick Steve", 3).is_some());
}

#[test]
fn empty_placeholder_fails_closed_without_indexing_node_zero() {
    let d = Dispatcher::default();
    assert!(d.parse("say hi").is_none());
    assert_eq!(d.parse_failure("say hi", u8::MAX), (lang_msg(UNKNOWN_COMMAND, &[]), 0));
}

#[test]
fn registry_ids_are_read_while_the_command_parses() {
    // `ResourceOrIdArgument.ReferenceResult.parse`: an unknown id is the parse error, at the id's end.
    let d = Dispatcher::new();
    let line = "execute if predicate minecraft:nonexistent_thing run say hi";
    let end = line.find(" run").unwrap();
    let (message, cursor) = d.parse_failure(line, u8::MAX);
    assert_eq!(message, lang_msg("argument.resource_or_id.no_such_element", &["minecraft:nonexistent_thing", "minecraft:predicate"]));
    assert_eq!(cursor, end);
    // A datapack predicate is in the registry once `reload_functions` has loaded it.
    let mut registries = ParseRegistries::vanilla();
    registries.predicates.insert("minecraft:thing".into());
    d.set_parse_registries(registries);
    assert!(d.parse_as("execute if predicate minecraft:thing run say hi", u8::MAX).is_some());
}

#[test]
fn item_stacks_and_static_resources_are_read_while_the_command_parses() {
    let d = Dispatcher::new();
    // `ItemParser.readItem` (ItemParser): an unknown id fails at the id's start.
    let (message, cursor) = d.parse_failure("give @s minecraft:nope", u8::MAX);
    assert_eq!(message, lang_msg("argument.item.id.invalid", &["minecraft:nope"]));
    assert_eq!(cursor, 8);
    // `readComponentType`: an unknown component fails at its name (cursor 24 in `stone[count=1]`).
    let (message, cursor) = d.parse_failure("give @s minecraft:stone[count=1]", u8::MAX);
    assert_eq!(message, lang_msg("arguments.item.component.unknown", &["minecraft:count"]));
    assert_eq!(cursor, 24);
    // A repeated component is read before its value (ItemParser).
    let (message, _) = d.parse_failure("give @s minecraft:stone[damage=5,damage=6]", u8::MAX);
    assert_eq!(message, lang_msg("arguments.item.component.repeated", &["minecraft:damage"]));
    // `expect('=')` reports at the cursor that stopped it (ItemParser): the `]` at 30.
    let (message, cursor) = d.parse_failure("give @s minecraft:stone[damage]", u8::MAX);
    assert_eq!(message, lang_msg("parsing.expected", &["="]));
    assert_eq!(cursor, 30);
    // A malformed value fails at its start (ItemParser), cursor 31 in `[damage=x]`.
    let (message, cursor) = d.parse_failure("give @s minecraft:stone[damage=x]", u8::MAX);
    assert!(message.contains("Malformed 'minecraft:damage' component"), "{message}");
    assert_eq!(cursor, 31);
    // A trailing comma before `]` is valid; a separator is still required after the brackets.
    assert!(d.parse_as("give @s minecraft:stone[damage=5,] 2", u8::MAX).is_some());
    let (message, cursor) = d.parse_failure("give @s minecraft:stone{a:1}", u8::MAX);
    assert_eq!(message, lang_msg("command.expected.separator", &[]));
    assert_eq!(cursor, 23);
    // `TagParser.parseAsArgument` ends the value where its grammar stops, so the separator after it is read there
    // (`{a:1}` spans 24..29 in `data merge block 0 64 0 {a:1}x`).
    assert!(d.parse_as("data merge block 0 64 0 {a:1}", u8::MAX).is_some());
    let (message, cursor) = d.parse_failure("data merge block 0 64 0 {a:1}x", u8::MAX);
    assert_eq!(message, lang_msg("command.expected.separator", &[]));
    assert_eq!(cursor, 29);
    // `TagParser.castToCompoundOrThrow`: a list is not a compound, reported at the value's end (26).
    let (message, cursor) = d.parse_failure("data merge block 0 64 0 []", u8::MAX);
    assert_eq!(message, lang_msg("argument.nbt.expected.compound", &[]));
    assert_eq!(cursor, 26);
    // `ResourceArgument.parse` for a static registry: an unknown id is `argument.resource.not_found` at its end.
    let line = "attribute @s minecraft:nonexistent_thing";
    let (message, cursor) = d.parse_failure(line, u8::MAX);
    assert_eq!(message, lang_msg("argument.resource.not_found", &["minecraft:nonexistent_thing", "minecraft:attribute"]));
    assert_eq!(cursor, line.len());
    // An identifier that reads no characters is looked up as `minecraft:` at the token's start (cursor 13).
    let (message, cursor) = d.parse_failure("attribute @s Bad", u8::MAX);
    assert_eq!(message, lang_msg("argument.resource.not_found", &["minecraft:", "minecraft:attribute"]));
    assert_eq!(cursor, 13);
}
use mc_protocol::item::{component_id, DataComponent, DataComponentPatch};

// -----------------------------------------------------------------
// Teleport tree parse regression tests (S1 bug 1: `/tp Bot1`
// answered "unknown command"; the single-target self→entity
// form is vanilla's `teleport <destination:Entity>`).
// -----------------------------------------------------------------

fn fresh() -> Dispatcher {
    // `Dispatcher::new` registers every builtin — the
    // `teleport`/`tp` tree included.
    Dispatcher::new()
}

/// Brigadier's reader after a trailing separator (`CommandDispatcher.parseNodes`, brigadier 1.3.11: the
/// separator is skipped when `canRead(2)`, or `canRead(1)` after a redirect). One space after a plain node
/// stays unread (`Incorrect argument`), two skip one, and a redirect with one space left reads it and
/// reaches the end (`Unknown or incomplete`). Oracle answers from `VanillaCommandParseOracle` on the pinned
/// 26.3 jar: `time query ` → Incorrect at 10, `execute if block 0 64 0 minecraft:stone ` → Unknown at 40,
/// `execute if block 0 64 0 minecraft:stone  ` → Incorrect at 40, and
/// `advancement grant @s from minecraft:adventure/adventuring_time  ` → Incorrect at 63.
#[test]
fn trailing_separator_error_follows_brigadier_redirect_rule() {
    let d = fresh();
    let cases = [
        ("time query ", "Incorrect argument for command", 10),
        ("time query", "Unknown or incomplete command. See below for error", 10),
        ("execute if block 0 64 0 minecraft:stone ", "Unknown or incomplete command. See below for error", 40),
        ("execute if block 0 64 0 minecraft:stone  ", "Incorrect argument for command", 40),
        ("advancement grant @s from minecraft:adventure/adventuring_time  ", "Incorrect argument for command", 63),
    ];
    for (line, message, cursor) in cases {
        assert_eq!(d.parse_failure(line, u8::MAX), (message.to_string(), cursor), "{line:?}");
    }
}

/// `/tp <entity>` — vanilla `teleport <destination:Entity>`
/// (self teleport to the destination entity's transform,
/// `TeleportCommand`).
#[test]
fn tp_single_entity_parses() {
    let d = fresh();
    let parsed = d.parse("tp Bot1").expect("tp Bot1 must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 1);
    assert_eq!(parsed.args[0], "Bot1");
    // The terminal node is the `destination` argument
    // (executable, op 2).
    assert!(d.nodes[parsed.node].executable);
    assert!(matches!(
        &d.nodes[parsed.node].kind,
        NodeKind::Argument { name, .. } if name == "destination"
    ));
}

/// `/teleport <entity>` — the canonical spelling parses
/// identically (`TeleportCommand`).
#[test]
fn teleport_single_entity_parses() {
    let d = fresh();
    let parsed = d.parse("teleport Bot1").expect("teleport Bot1 must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 1);
    assert_eq!(parsed.args[0], "Bot1");
    assert!(d.nodes[parsed.node].executable);
}

/// `/tp <x> <y> <z>` — vanilla `teleport <location:Vec3>`
/// (self teleport to coordinates, `TeleportCommand`).
#[test]
fn tp_absolute_coords_parses() {
    let d = fresh();
    let parsed = d.parse("tp 100 64 200").expect("tp coords must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 3);
    assert_eq!(parsed.args[0], "100");
    assert!(d.nodes[parsed.node].executable);
}

/// `/tp ~ ~ ~` — relative coordinates are valid `vec3`
/// tokens (`WorldCoordinates.parseDouble`,
/// `WorldCoordinates`); S1 bug 2 was that
/// `~`-prefixed tokens hit "bad coord".
#[test]
fn tp_relative_coords_parses() {
    let d = fresh();
    let parsed = d.parse("tp ~ ~5 ~-2").expect("tp relative must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 3);
    assert_eq!(parsed.args[1], "~5");
    assert!(d.nodes[parsed.node].executable);
}

/// `/tp ^ ^ ^1` — local coordinates are valid for `vec3`
/// (`LocalCoordinates`, `Vec3Argument.parse` dispatches on
/// the first char, `Vec3Argument`).
#[test]
fn tp_local_coords_parses() {
    let d = fresh();
    let parsed = d.parse("tp ^ ^ ^1").expect("tp local must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 3);
    assert_eq!(parsed.args[2], "^1");
}

/// `/tp <targets> <x> <y> <z>` — vanilla
/// `teleport <targets:Entity> <location:Vec3>`.
#[test]
fn tp_targets_coords_parses() {
    let d = fresh();
    let parsed = d.parse("tp @a 100 64 200").expect("tp targets coords must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 4);
    assert_eq!(parsed.args[0], "@a");
    assert!(d.nodes[parsed.node].executable);
}

/// `/tp <targets> <x> <y> <z> <yRot> <xRot>` — vanilla
/// `teleport <targets> <location> <rotation:Rotation>`.
#[test]
fn tp_targets_coords_rotation_parses() {
    let d = fresh();
    let parsed = d
        .parse("tp Bot1 100 64 200 90 0")
        .expect("tp rotation must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 6);
    assert_eq!(parsed.args[4], "90");
    assert_eq!(parsed.args[5], "0");
    assert!(matches!(
        &d.nodes[parsed.node].kind,
        NodeKind::Argument { name, .. } if name == "rotation"
    ));
}

/// `/tp <targets> <x> <y> <z> facing <x> <y> <z>` —
/// vanilla `teleport <targets> <location> facing
/// <facingLocation:Vec3>` (`LookAt.LookAtPosition`).
#[test]
fn tp_facing_location_parses() {
    let d = fresh();
    let parsed = d
        .parse("tp Bot1 100 64 200 facing 0 64 0")
        .expect("tp facing location must parse");
    assert!(parsed.ok);
    // [Bot1, 100, 64, 200, 0, 64, 0] — literals
    // (`facing`) add no capture.
    assert_eq!(parsed.args.len(), 7);
    assert_eq!(parsed.args[4], "0");
}

/// `/tp <targets> <x> <y> <z> facing entity <entity>` —
/// vanilla `teleport <targets> <location> facing entity
/// <facingEntity:Entity>` (`LookAt.LookAtEntity`,
/// default FEET anchor).
#[test]
fn tp_facing_entity_parses() {
    let d = fresh();
    let parsed = d
        .parse("tp Bot1 100 64 200 facing entity Zombie")
        .expect("tp facing entity must parse");
    assert!(parsed.ok);
    // [Bot1, 100, 64, 200, Zombie] — the `facing`
    // and `entity` literals add no capture.
    assert_eq!(parsed.args.len(), 5);
    assert_eq!(parsed.args[4], "Zombie");
    assert!(matches!(
        &d.nodes[parsed.node].kind,
        NodeKind::Argument { name, .. } if name == "facingEntity"
    ));
}

/// `/tp <targets> <x> <y> <z> facing entity <entity> eyes` —
/// the optional `facingAnchor:EntityAnchor` child
/// (`EntityAnchorArgument.Anchor.EYES`).
#[test]
fn tp_facing_entity_anchor_parses() {
    let d = fresh();
    let parsed = d
        .parse("tp Bot1 100 64 200 facing entity Zombie eyes")
        .expect("tp facing anchor must parse");
    assert!(parsed.ok);
    // [Bot1, 100, 64, 200, Zombie, eyes].
    assert_eq!(parsed.args.len(), 6);
    assert_eq!(parsed.args[5], "eyes");
    assert!(matches!(
        &d.nodes[parsed.node].kind,
        NodeKind::Argument { name, .. } if name == "facingAnchor"
    ));
}

/// `/tp <targets> <destination:Entity>` — vanilla
/// `teleport <targets> <destination:Entity>`.
#[test]
fn tp_targets_destination_parses() {
    let d = fresh();
    let parsed = d
        .parse("tp @a Bot1")
        .expect("tp targets destination must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 2);
    assert!(matches!(
        &d.nodes[parsed.node].kind,
        NodeKind::Argument { name, .. } if name == "destination"
    ));
}

/// The `tp` literal is a redirect node onto `teleport`
/// in the WIRE packet (`TeleportCommand` —
/// `literal("tp").redirect(teleport)`), so a 26.2 client
/// sees the vanilla tree shape.
#[test]
fn tp_is_redirect_onto_teleport() {
    let d = fresh();
    let tp = d.root_of("tp").expect("tp root");
    let teleport = d.root_of("teleport").expect("teleport root");
    assert_eq!(d.nodes[tp].redirect, Some(teleport));
    assert!(!d.nodes[tp].executable);
    // The redirect target is the real tree root: vanilla's
    // `teleport` literal has the `location`, `destination`
    // and `targets` branches (`TeleportCommand`).
    let names: Vec<String> = d.nodes[teleport]
        .children
        .iter()
        .map(|&c| match &d.nodes[c].kind {
            NodeKind::Literal(n) => n.clone(),
            NodeKind::Argument { name, .. } => name.clone(),
        })
        .collect();
    assert!(names.contains(&"location".to_string()));
    assert!(names.contains(&"destination".to_string()));
    assert!(names.contains(&"targets".to_string()));
}

/// The `tp`/`teleport` wire node carries the redirect edge
/// after `wire_nodes` remapping (the client needs it to
// know `tp` dispatches to `teleport`).
#[test]
fn tp_wire_node_carries_redirect() {
    let d = fresh();
    let (nodes, _root) = d.wire_nodes(4, None);
    // Find the `tp` literal node in the wire list.
    let tp_idx = nodes.iter().position(|n| {
        matches!(&n.stub, mc_protocol::packets::play_clientbound_ui::CommandNodeStub::Literal { name } if name == "tp")
    }).expect("tp in wire nodes");
    assert!(nodes[tp_idx].redirect.is_some());
    // …and it points at the `teleport` literal.
    let dest = nodes[tp_idx].redirect.unwrap() as usize;
    assert!(matches!(&nodes[dest].stub,
        mc_protocol::packets::play_clientbound_ui::CommandNodeStub::Literal { name } if name == "teleport"));
}

// -----------------------------------------------------------------
// Coordinate parse regression tests (S1 bug 2: `/summon zombie
// ~ ~ ~` answered "bad coord" — absolute-only parsing).
// -----------------------------------------------------------------

/// `WorldCoordinates.parseDouble` — integer doubles are
/// center-corrected (+0.5) for x/z but NOT y
/// (`WorldCoordinates`, `vec3()` passes
/// `centerCorrect` true for x/z, false for y).
#[test]
fn world_coord_center_correction() {
    let c = parse_world_coord("10", true).unwrap();
    assert_eq!(c.resolve(0.0).unwrap(), 10.5);
    let c = parse_world_coord("10", false).unwrap();
    assert_eq!(c.resolve(0.0).unwrap(), 10.0);
    // A double with a fraction is NOT corrected.
    let c = parse_world_coord("10.25", true).unwrap();
    assert_eq!(c.resolve(0.0).unwrap(), 10.25);
}

/// `~` is relative to the base value
/// (`WorldCoordinate.get(double)`,
/// `WorldCoordinate`).
#[test]
fn world_coord_relative() {
    let c = parse_world_coord("~", true).unwrap();
    assert_eq!(c.resolve(42.0).unwrap(), 42.0);
    let c = parse_world_coord("~-3", false).unwrap();
    assert_eq!(c.resolve(42.0).unwrap(), 39.0);
}

/// `^` throws `ERROR_MIXED_TYPE` for world coordinates
/// (`WorldCoordinate.parseDouble`, `WorldCoordinate`).
#[test]
fn world_coord_rejects_local() {
    assert!(parse_world_coord("^1", true).is_err());
}

/// `^` is a valid local coordinate for `vec3` — the
/// `LocalCoordinates` path (`LocalCoordinates`).
#[test]
fn local_coord_parses() {
    let l = parse_local(&["^1", "^", "^"]).unwrap();
    assert_eq!(l.left, 1.0);
    assert_eq!(l.up, 0.0);
    let l = parse_local(&["^", "^", "^"]).unwrap();
    assert_eq!(l.left, 0.0);
}

/// `applyLocalCoordinatesToRotation` at identity rotation
/// (yRot=0, xRot=0): forwards = (0,0,1), up = (0,1,0),
/// left = (-1,0,0), so `^ ^ ^1` = (1, 0, 1)
/// (`Vec3`).
#[test]
fn apply_local_rotation_identity() {
    let (dx, dy, dz) = apply_local_rotation(0.0, 0.0, LocalCoord { left: 1.0, up: 0.0, forwards: 1.0 });
    assert!((dx - 1.0).abs() < 1e-6);
    assert!(dy.abs() < 1e-6);
    assert!((dz - 1.0).abs() < 1e-6);
}

/// 90° yaw (yRot=90): the forward axis rotates to
/// (-1, 0, 0) — MC yaw 90 faces west/-X
/// (`Vec3.applyLocalCoordinatesToRotation`,
/// `Vec3`; the direction convention
/// matches `FishingHook`).
#[test]
fn apply_local_rotation_yaw_90() {
    let (dx, _dy, dz) = apply_local_rotation(0.0, 90.0, LocalCoord { left: 0.0, up: 0.0, forwards: 1.0 });
    assert!((dx + 1.0).abs() < 1e-6);
    assert!(dz.abs() < 1e-6);
}

/// The `Vec3Argument.vec3()` read every Vec3 command shares: an integer
/// written without a decimal gets the x/z centre correction and y never
/// does (`WorldCoordinates.parseDouble`, `WorldCoordinates`);
/// a written decimal is used as-is (`WorldCoordinate`).
#[test]
fn vec3_integer_and_decimal_forms() {
    assert_eq!(
        resolve_vec3(&["2", "64", "2"], (0.0, 0.0, 0.0), (0.0, 0.0), true).unwrap(),
        (2.5, 64.0, 2.5),
        "/summon zombie 2 64 2 spawns centred on x/z, at y 64"
    );
    assert_eq!(
        resolve_vec3(&["2.0", "64.25", "-3.5"], (0.0, 0.0, 0.0), (0.0, 0.0), true).unwrap(),
        (2.0, 64.25, -3.5)
    );
    // `Vec3Argument.vec3(false)` — the `/particle` delta — takes every value raw.
    assert_eq!(
        resolve_vec3(&["2", "0", "-3"], (0.0, 0.0, 0.0), (0.0, 0.0), false).unwrap(),
        (2.0, 0.0, -3.0)
    );
}

/// `~` resolves against the base value (`WorldCoordinate.get`,
/// `WorldCoordinate`) and `^` is the local frame against the
/// base rotation (`LocalCoordinates.getPosition`, `LocalCoordinates`);
/// a mixed triple is `ERROR_MIXED_TYPE` (`Vec3Argument`).
#[test]
fn vec3_relative_and_local_forms() {
    let base = (10.0, 20.0, 30.0);
    assert_eq!(
        resolve_vec3(&["~", "~2", "~-3"], base, (0.0, 0.0), true).unwrap(),
        (10.0, 22.0, 27.0)
    );
    // At yaw 0 / pitch 0: left = +x, up = +y, forwards = +z. The local frame
    // runs through f32 trig (`Vec3.applyLocalCoordinatesToRotation`), so compare
    // with the same tolerance the neighbouring rotation tests use.
    let local = resolve_vec3(&["^1", "^2", "^3"], base, (0.0, 0.0), true).unwrap();
    let close = |a: (f64, f64, f64), b: (f64, f64, f64)| {
        (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6 && (a.2 - b.2).abs() < 1e-6
    };
    assert!(close(local, (11.0, 22.0, 33.0)), "local ^1 ^2 ^3 = left/up/forwards: {local:?}");
    assert!(resolve_vec3(&["^1", "~", "~"], base, (0.0, 0.0), true).is_err());
    assert!(resolve_vec3(&["1", "^", "^"], base, (0.0, 0.0), true).is_err());
}

// -----------------------------------------------------------------
// Suggestion regression tests (S1 bug 4: `gamemode c<TAB>`
// did not complete to `creative`).
// -----------------------------------------------------------------

/// `gamemode c` completes to `creative` — the
/// `minecraft:gamemode` argument's own parser suggests the
/// four `GameType` names (`GameModeArgument.listSuggestions`,
/// `GameModeArgument`).
#[test]
fn gamemode_suggestion_completes_c() {
    let d = fresh();
    let (nodes, _root) = d.wire_nodes(4, None);
    let gm_id = mc_data::registry::protocol_id("minecraft:command_argument_type", "minecraft:gamemode")
        .expect("minecraft:gamemode argument id");
    let gm = nodes.iter().find(|n| {
        matches!(&n.stub,
            mc_protocol::packets::play_clientbound_ui::CommandNodeStub::Argument { name, properties, .. }
            if name == "gamemode" && matches!(properties,
                mc_protocol::packets::play_clientbound_ui::CommandArgument::Raw { id, .. } if *id == gm_id
        ))
    });
    assert!(gm.is_some(), "gamemode argument must be parser id {gm_id}");
}

/// Follow a literal/argument name path from the wire tree root.
fn wire_node<'a>(
    nodes: &'a [mc_protocol::packets::play_clientbound_ui::CommandNode],
    root: i32,
    path: &[&str],
) -> &'a mc_protocol::packets::play_clientbound_ui::CommandNode {
    use mc_protocol::packets::play_clientbound_ui::CommandNodeStub;
    let mut at = root as usize;
    for step in path {
        at = nodes[at]
            .children
            .iter()
            .copied()
            .find(|&c| match &nodes[c as usize].stub {
                CommandNodeStub::Literal { name } => name.as_str() == *step,
                CommandNodeStub::Argument { name, .. } => name.as_str() == *step,
                CommandNodeStub::Root => false,
            })
            .unwrap_or_else(|| panic!("wire path {path:?} has no node {step}")) as usize;
    }
    &nodes[at]
}

fn wire_argument<'a>(
    nodes: &'a [mc_protocol::packets::play_clientbound_ui::CommandNode],
    root: i32,
    path: &[&str],
) -> &'a mc_protocol::packets::play_clientbound_ui::CommandArgument {
    use mc_protocol::packets::play_clientbound_ui::{CommandArgument, CommandNodeStub};
    match &wire_node(nodes, root, path).stub {
        CommandNodeStub::Argument { properties, .. } => properties,
        _ => panic!("wire path {path:?} is not an argument"),
    }
}

/// Registration-time vector, context, loot and slot argument properties:
/// `vec3` centers (except `/particle delta`), `vec2` centers, compute sources
/// carry their `context_key_set`, and loot sources / slots / predicates /
/// modifiers carry theirs. These are the exact `Raw` properties on the wire.
#[test]
fn command_argument_wire_properties_follow_registration_contexts() {
    use mc_protocol::packets::play_clientbound_ui::CommandArgument;
    fn raw(id: i32, bytes: &[u8]) -> CommandArgument {
        CommandArgument::Raw { id, bytes: bytes.to_vec() }
    }

    let d = fresh();
    let (nodes, root) = d.wire_nodes(4, None);

    // `minecraft:vec3` (61): centered unless the registration is uncentered.
    assert_eq!(
        wire_argument(&nodes, root, &["summon", "entity", "pos"]),
        &CommandArgument::Vec3
    );
    assert_eq!(
        wire_argument(&nodes, root, &["particle", "name", "pos"]),
        &CommandArgument::Vec3
    );
    assert_eq!(
        wire_argument(&nodes, root, &["particle", "name", "pos", "delta"]),
        &raw(61, &[0])
    );
    // `minecraft:vec2` (60): center-corrected.
    assert_eq!(
        wire_argument(&nodes, root, &["worldborder", "center", "pos"]),
        &raw(60, &[1])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["spreadplayers", "center"]),
        &raw(60, &[1])
    );

    // `/compute`: float/integer providers carry the source's context key set
    // (default 6, block 7, entity 8).
    assert_eq!(
        wire_argument(&nodes, root, &["compute", "default", "float", "provider"]),
        &raw(7, &[6])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["compute", "default", "integer", "provider"]),
        &raw(8, &[6])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["compute", "block", "computePos", "float", "provider"]),
        &raw(7, &[7])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["compute", "block", "computePos", "integer", "provider"]),
        &raw(8, &[7])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["compute", "entity", "computeTarget", "float", "provider"]),
        &raw(7, &[8])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["compute", "entity", "computeTarget", "integer", "provider"]),
        &raw(8, &[8])
    );

    // `/data modify … compute`: the same three context key sets per source.
    assert_eq!(
        wire_argument(
            &nodes,
            root,
            &["data", "modify", "entity", "target", "targetPath", "set", "compute", "default", "float", "provider"]
        ),
        &raw(7, &[6])
    );
    assert_eq!(
        wire_argument(
            &nodes,
            root,
            &["data", "modify", "block", "target", "targetPath", "set", "compute", "block", "computePos", "integer", "provider"]
        ),
        &raw(8, &[7])
    );
    assert_eq!(
        wire_argument(
            &nodes,
            root,
            &["data", "modify", "storage", "target", "targetPath", "set", "compute", "entity", "computeTarget", "float", "provider"]
        ),
        &raw(7, &[8])
    );

    // `/loot`: fishing uses `minecraft:fishing` (11), loot uses `minecraft:chest` (2).
    assert_eq!(
        wire_argument(&nodes, root, &["loot", "give", "players", "fish", "loot_table"]),
        &raw(32, &[11])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["loot", "give", "players", "loot", "loot_table"]),
        &raw(32, &[2])
    );

    // `slot_source` (50) carries `minecraft:command_slot_source` (5);
    // `loot_modifier` (30) `minecraft:command_modifier` (4);
    // `loot_predicate` (31) `minecraft:command_predicate` (3).
    assert_eq!(
        wire_argument(&nodes, root, &["item", "modify", "block", "target", "slots"]),
        &raw(50, &[5])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["item", "modify", "block", "target", "slots", "modifier"]),
        &raw(30, &[4])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["execute", "if", "predicate", "predicate"]),
        &raw(31, &[3])
    );
    assert_eq!(
        wire_argument(&nodes, root, &["execute", "if", "items", "entity", "source", "slots"]),
        &raw(50, &[5])
    );
}

/// The `gamemode` target argument is a players-only
/// `minecraft:entity` (registry id 6 with the players-only
// flag) — vanilla `GameModeCommand`.
#[test]
fn gamemode_target_is_players_only_entity() {
    let d = fresh();
    let gm_mode = d
        .root_of("gamemode")
        .and_then(|r| d.nodes[r].children.iter().copied().next())
        .expect("gamemode mode child");
    let target = d.nodes[gm_mode]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "target"))
        .expect("gamemode target child");
    assert!(matches!(
        &d.nodes[target].kind,
        NodeKind::Argument { arg: ArgumentKind::Entity { single: false, players_only: true }, .. }
    ));
}

/// The summon entity argument carries the
/// `minecraft:summonable_entities` suggestion id on the
/// wire (`SuggestionProviders.SUMMONABLE_ENTITIES`,
/// `SuggestionProviders`) so the client
/// completes `summon z<TAB>` → `minecraft:zombie`.
#[test]
fn summon_entity_carries_summonable_suggestion() {
    let d = fresh();
    let (nodes, _root) = d.wire_nodes(4, None);
    let what = nodes.iter().find(|n| {
        matches!(&n.stub,
            mc_protocol::packets::play_clientbound_ui::CommandNodeStub::Argument { name, .. } if name == "entity")
    }).expect("summon entity arg in wire nodes");
    assert!(matches!(
        &what.stub,
        mc_protocol::packets::play_clientbound_ui::CommandNodeStub::Argument { suggestion: Some(s), .. }
        if s.to_string() == "minecraft:summonable_entities"
    ));
}

/// The `teleport` tree's `location` argument is a
/// `minecraft:vec3` (parser id 10) — S1 bug 2's "bad
/// coord" came from the tree accepting only absolute
/// doubles.
#[test]
fn teleport_location_is_vec3() {
    let d = fresh();
    let teleport = d.root_of("teleport").unwrap();
    let location = d.nodes[teleport]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "location"))
        .expect("teleport location child");
    assert!(matches!(
        &d.nodes[location].kind,
        NodeKind::Argument { arg: ArgumentKind::Vec3, .. }
    ));
}

/// The `kill` argument is a multi-entity
/// `minecraft:entity` (not players-only) — vanilla
/// `KillCommand`.
#[test]
fn kill_targets_is_multi_entity() {
    let d = fresh();
    let kill = d.root_of("kill").unwrap();
    let targets = d.nodes[kill]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "targets"))
        .expect("kill targets child");
    assert!(matches!(
        &d.nodes[targets].kind,
        NodeKind::Argument { arg: ArgumentKind::Entity { single: false, players_only: false }, .. }
    ));
}

/// The `effect give` argument chain: Entity targets →
/// ResourceOrTag(mob_effect) → IntegerRange seconds →
/// IntegerRange amplifier → Bool hideParticles
/// (`EffectCommands`).
#[test]
fn effect_give_chain_kinds() {
    let d = fresh();
    let effect = d.root_of("effect").unwrap();
    let give = d.nodes[effect]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Literal(n) if n == "give"))
        .expect("effect give child");
    let targets = d.nodes[give]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "targets"))
        .expect("effect targets child");
    assert!(matches!(&d.nodes[targets].kind,
        NodeKind::Argument { arg: ArgumentKind::Entity { single: false, players_only: false }, .. }));
    let eff = d.nodes[targets]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "effect"))
        .expect("effect effect child");
    assert!(matches!(&d.nodes[eff].kind,
        NodeKind::Argument { arg: ArgumentKind::ResourceOrTag { registry: "minecraft:mob_effect" }, .. }));
    let seconds = d.nodes[eff]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "seconds"))
        .expect("effect seconds child");
    assert!(matches!(&d.nodes[seconds].kind,
        NodeKind::Argument { arg: ArgumentKind::IntegerRange { min: Some(1), max: Some(1000000) }, .. }));
    let amp = d.nodes[seconds]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "amplifier"))
        .expect("effect amplifier child");
    assert!(matches!(&d.nodes[amp].kind,
        NodeKind::Argument { arg: ArgumentKind::IntegerRange { min: Some(0), max: Some(255) }, .. }));
    let hide = d.nodes[amp]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "hideParticles"))
        .expect("effect hideParticles child");
    assert!(matches!(&d.nodes[hide].kind,
        NodeKind::Argument { arg: ArgumentKind::Bool, .. }));

    // `effect clear` takes the same `ResourceOrTag(mob_effect)` set
    // (`EffectCommands.clear`): Entity targets → ResourceOrTag(mob_effect).
    let clear = d.nodes[effect]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Literal(n) if n == "clear"))
        .expect("effect clear child");
    let clear_targets = d.nodes[clear]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "targets"))
        .expect("effect clear targets child");
    let clear_eff = d.nodes[clear_targets]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "effect"))
        .expect("effect clear effect child");
    assert!(matches!(&d.nodes[clear_eff].kind,
        NodeKind::Argument { arg: ArgumentKind::ResourceOrTag { registry: "minecraft:mob_effect" }, .. }));
}

/// The `give` argument chain: Entity(players-only) targets
/// → ItemStack → IntegerRange(1..) count
/// (`GiveCommand`).
#[test]
fn give_chain_kinds() {
    let d = fresh();
    let give = d.root_of("give").unwrap();
    let targets = d.nodes[give]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "targets"))
        .expect("give targets child");
    assert!(matches!(&d.nodes[targets].kind,
        NodeKind::Argument { arg: ArgumentKind::Entity { single: false, players_only: true }, .. }));
    let item = d.nodes[targets]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "item"))
        .expect("give item child");
    assert!(matches!(&d.nodes[item].kind,
        NodeKind::Argument { arg: ArgumentKind::Item, .. }));
    let count = d.nodes[item]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "count"))
        .expect("give count child");
    assert!(matches!(&d.nodes[count].kind,
        NodeKind::Argument { arg: ArgumentKind::IntegerRange { min: Some(1), max: None }, .. }));
}

/// The `difficulty` tree: four literal children and an
/// executable root that queries (`DifficultyCommand`).
#[test]
fn difficulty_tree_is_literals() {
    let d = fresh();
    let difficulty = d.root_of("difficulty").unwrap();
    // Root is executable (query).
    assert!(d.nodes[difficulty].executable);
    let mut names: Vec<String> = d.nodes[difficulty]
        .children
        .iter()
        .map(|&c| match &d.nodes[c].kind {
            NodeKind::Literal(n) => n.clone(),
            _ => panic!("difficulty child must be a literal"),
        })
        .collect();
    names.sort();
    assert_eq!(names, vec!["easy".to_string(), "hard".to_string(), "normal".to_string(), "peaceful".to_string()]);
}

/// The summon tree: entity (Resource + summonable
/// suggestion) → pos (Vec3) → nbt (NbtCompound); NO
/// `motion` child (vanilla `SummonCommand`).
#[test]
fn summon_tree_shape() {
    let d = fresh();
    let summon = d.root_of("summon").unwrap();
    let what = d.nodes[summon]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "entity"))
        .expect("summon entity child");
    assert!(matches!(&d.nodes[what].kind,
        NodeKind::Argument { arg: ArgumentKind::Resource { registry: "minecraft:entity_type" }, .. }));
    let pos = d.nodes[what]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "pos"))
        .expect("summon pos child");
    assert!(matches!(&d.nodes[pos].kind, NodeKind::Argument { arg: ArgumentKind::Vec3, .. }));
    // No `motion` argument (non-vanilla extension removed).
    assert!(!d.nodes[what].children.iter().any(|&c|
        matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "motion")));
    // The nbt child is an NbtCompound.
    let nbt = d.nodes[pos]
        .children
        .iter()
        .copied()
        .find(|&c| matches!(&d.nodes[c].kind, NodeKind::Argument { name, .. } if name == "nbt"))
        .expect("summon nbt child");
    assert!(matches!(&d.nodes[nbt].kind, NodeKind::Argument { arg: ArgumentKind::NbtCompound, .. }));
}

/// `/summon zombie` parses with the entity arg alone
/// (S1 bug 3: nothing happened — the tree required more).
#[test]
fn summon_entity_only_parses() {
    let d = fresh();
    let parsed = d.parse("summon zombie").expect("summon zombie must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 1);
    assert_eq!(parsed.args[0], "zombie");
    assert!(d.nodes[parsed.node].executable);
}

/// `/summon zombie ~ ~ ~` parses (S1 bug 2 — the `~`
/// tokens used to hit "bad coord").
#[test]
fn summon_relative_coords_parse() {
    let d = fresh();
    let parsed = d.parse("summon zombie ~ ~ ~").expect("summon relative must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 4);
}

/// `/summon zombie 0 64 0 {Tags:["x"]}` parses with the
/// SNBT nbt tail.
#[test]
fn summon_nbt_parses() {
    let d = fresh();
    let parsed = d
        .parse("summon zombie 0 64 0 {Tags:[\"x\"]}")
        .expect("summon nbt must parse");
    assert!(parsed.ok);
    assert!(parsed.args.len() >= 4);
    assert!(parsed.args.last().unwrap().starts_with('{'));
}

/// A mode-registered root whose only argument is `ArgumentKind::Greedy`
/// (the retired compiled `helpop <message>` arm) captures the rest of
/// the line as ONE argument — vanilla
/// `StringArgumentType.greedyString()` consumes the remaining input
/// verbatim (`HelpCommand`,
/// `StringArgumentSerializer` kind 2). The mode dispatcher must
/// receive every remaining word, not only the first.
#[test]
fn mode_root_greedy_arg_captures_the_rest_of_the_line() {
    let mut d = fresh();
    let helpop = d.literal("helpop");
    let message = d.child(
        helpop,
        NodeKind::Argument { name: "message".into(), arg: ArgumentKind::Greedy },
        0,
    );
    d.mark_executable(helpop);
    d.mark_executable(message);

    // Multi-word message: one capture holding the whole tail.
    let parsed = d.parse("helpop uno dos tres cuatro").expect("helpop must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args, vec!["uno dos tres cuatro".to_string()]);
    assert!(matches!(&d.nodes[parsed.node].kind,
        NodeKind::Argument { name, .. } if name == "message"));

    // A single word still lands in the greedy node.
    let parsed = d.parse("helpop hola").expect("helpop hola must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args, vec!["hola".to_string()]);

    // Bare root parses on the root node itself (the usage reply).
    let parsed = d.parse("helpop").expect("bare helpop must parse");
    assert!(parsed.ok);
    assert!(parsed.args.is_empty());
}

/// `/execute in <dim> run <cmd>` still parses — the
/// `execute` interception (`ExecuteCommand`).
#[test]
fn execute_in_run_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute in minecraft:the_nether run say hi")
        .expect("execute in run must parse");
    assert!(parsed.ok);
    // The modifier captures (`dimension`) and
    // the inner command's captures (`message`
    // captures "hi") are both in `args`; the
    // `run` node redirects to the root, so the
    // path re-enters the root before the inner
    // command's nodes.
    assert_eq!(parsed.args.len(), 2);
    assert_eq!(parsed.args[0], "minecraft:the_nether");
    assert_eq!(parsed.args[1], "hi");
    // path: execute → in → dimension → run →
    // say → message (the `run` redirect to the
    // root does not add a path entry).
    assert_eq!(parsed.path.len(), 6);
    assert_eq!(parsed.path[2].1, "minecraft:the_nether");
}

/// `/execute as @a run say hi` — the `as` modifier
/// chain (`ExecuteCommand`).
#[test]
fn execute_as_run_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute as @a run say hi")
        .expect("execute as run must parse");
    assert!(parsed.ok);
    // The `as` capture (`@a`) and the inner
    // command's capture (`message` captures
    // "hi") are both in `args`.
    assert_eq!(parsed.args.len(), 2);
    assert_eq!(parsed.args[0], "@a");
    assert_eq!(parsed.args[1], "hi");
    // execute → as → targets → run → say → message
    assert_eq!(parsed.path.len(), 6);
    assert_eq!(parsed.path[2].1, "@a");
}

/// `/execute at @s positioned ~ ~ ~ run tp ...` —
/// chained modifiers (`ExecuteCommand`).
#[test]
fn execute_chained_modifiers_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute at @s positioned ~ ~ ~ run say hi")
        .expect("execute chained must parse");
    assert!(parsed.ok);
    // The modifier captures (`@s` and the Vec3
    // triple) and the inner command's capture
    // (`message` captures "hi") are all in
    // `args`.
    assert_eq!(parsed.args.len(), 5);
    assert_eq!(parsed.args[0], "@s");
    assert_eq!(parsed.args[1], "~");
    assert_eq!(parsed.args[2], "~");
    assert_eq!(parsed.args[3], "~");
    assert_eq!(parsed.args[4], "hi");
    // execute → at → targets → positioned → pos → run →
    // say → message
    assert_eq!(parsed.path.len(), 8);
    assert_eq!(parsed.path[2].1, "@s");
    // The path joins the Vec3 capture into one entry.
    assert_eq!(parsed.path[4].1, "~ ~ ~");
}

/// `/execute if entity @a run say hi` — the `if`
/// condition chain (`ExecuteCommand`).
#[test]
fn execute_if_entity_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute if entity @a run say hi")
        .expect("execute if entity must parse");
    assert!(parsed.ok);
    // The condition's `@a` and the inner
    // command's capture are both in `args`.
    assert_eq!(parsed.args.len(), 2);
    assert_eq!(parsed.args[0], "@a");
    assert_eq!(parsed.args[1], "hi");
    // execute → if → entity → entities → run → say → message
    assert_eq!(parsed.path.len(), 7);
    assert_eq!(parsed.path[3].1, "@a");
}

/// `/execute rotated 90 0 run say hi` — the `rotated`
/// modifier (`ExecuteCommand`).
#[test]
fn execute_rotated_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute rotated 90 0 run say hi")
        .expect("execute rotated must parse");
    assert!(parsed.ok);
    // The Rotation captures (`90`, `0`) and
    // the inner command's capture are all in
    // `args`.
    assert_eq!(parsed.args.len(), 3);
    assert_eq!(parsed.args[0], "90");
    assert_eq!(parsed.args[1], "0");
    assert_eq!(parsed.args[2], "hi");
    // execute → rotated → rot → run → say → message
    assert_eq!(parsed.path.len(), 6);
    // The path joins the Rotation capture into one entry.
    assert_eq!(parsed.path[2].1, "90 0");
}

/// `/execute anchored eyes run say hi` — the `anchored`
/// modifier (`ExecuteCommand`).
#[test]
fn execute_anchored_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute anchored eyes run say hi")
        .expect("execute anchored must parse");
    assert!(parsed.ok);
    // The anchor capture (`eyes`) and the inner
    // command's capture are both in `args`.
    assert_eq!(parsed.args.len(), 2);
    assert_eq!(parsed.args[0], "eyes");
    assert_eq!(parsed.args[1], "hi");
    // execute → anchored → anchor → run → say → message
    assert_eq!(parsed.path.len(), 6);
    assert_eq!(parsed.path[2].1, "eyes");
}

/// `/execute align xz run say hi` — the `align`
/// modifier (`ExecuteCommand`).
#[test]
fn execute_align_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute align xz run say hi")
        .expect("execute align must parse");
    assert!(parsed.ok);
    // The axes capture (`xz`) and the inner
    // command's capture are both in `args`.
    assert_eq!(parsed.args.len(), 2);
    assert_eq!(parsed.args[0], "xz");
    assert_eq!(parsed.args[1], "hi");
    // execute → align → axes → run → say → message
    assert_eq!(parsed.path.len(), 6);
    assert_eq!(parsed.path[2].1, "xz");
}

/// `/execute facing entity @s eyes run say hi` — the
/// `facing entity` modifier (`ExecuteCommand`).
#[test]
fn execute_facing_entity_parses() {
    let d = fresh();
    let parsed = d
        .parse("execute facing entity @s eyes run say hi")
        .expect("execute facing entity must parse");
    assert!(parsed.ok);
    // The facing captures (`@s`, `eyes`) and
    // the inner command's capture are all in
    // `args`.
    assert_eq!(parsed.args.len(), 3);
    assert_eq!(parsed.args[0], "@s");
    assert_eq!(parsed.args[1], "eyes");
    assert_eq!(parsed.args[2], "hi");
    // execute → facing → entity → targets → anchor → run →
    // say → message
    assert_eq!(parsed.path.len(), 8);
    assert_eq!(parsed.path[3].1, "@s");
    assert_eq!(parsed.path[4].1, "eyes");
}

/// The execute tree declares the vanilla modifier
/// literals as root children (wire packet + tab
/// completion): run/if/unless/as/at/store/positioned/
/// rotated/facing/align/anchored/in/summon/on
/// (`ExecuteCommand`).
#[test]
fn execute_tree_declares_modifiers() {
    let d = fresh();
    let exec = d.root_of("execute").expect("execute root");
    let names: Vec<String> = d.nodes[exec]
        .children
        .iter()
        .map(|&c| match &d.nodes[c].kind {
            NodeKind::Literal(n) => n.clone(),
            NodeKind::Argument { name, .. } => name.clone(),
        })
        .collect();
    for want in [
        "run", "if", "unless", "as", "at", "store",
        "positioned", "rotated", "facing", "align",
        "anchored", "in", "summon", "on",
    ] {
        assert!(names.contains(&want.to_string()), "execute missing /{want}");
    }
}

/// `/gamemode c` parses against the Gamemode argument
/// (S1 bug 4 — the parser accepts any string token, the
// client completes from the four GameType names).
#[test]
fn gamemode_mode_parses() {
    let d = fresh();
    let parsed = d.parse("gamemode creative").expect("gamemode creative must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 1);
    assert_eq!(parsed.args[0], "creative");
}

/// `/gamemode creative Bot1` — the players-only target
/// accepts a player name.
#[test]
fn gamemode_with_target_parses() {
    let d = fresh();
    let parsed = d
        .parse("gamemode creative Bot1")
        .expect("gamemode with target must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 2);
}

/// `/kill` with no argument parses (default @s).
#[test]
fn kill_no_args_parses() {
    let d = fresh();
    let parsed = d.parse("kill").expect("kill must parse");
    assert!(parsed.ok);
    assert!(parsed.args.is_empty());
    assert!(d.nodes[parsed.node].executable);
}

/// `/kill @e[type=zombie]` parses against the multi-entity
/// argument.
#[test]
fn kill_selector_parses() {
    let d = fresh();
    let parsed = d
        .parse("kill @e[type=zombie]")
        .expect("kill selector must parse");
    assert!(parsed.ok);
    assert_eq!(parsed.args.len(), 1);
}

/// `/difficulty` with no argument parses (query).
#[test]
fn difficulty_query_parses() {
    let d = fresh();
    let parsed = d.parse("difficulty").expect("difficulty query must parse");
    assert!(parsed.ok);
    assert!(parsed.args.is_empty());
}

/// `/difficulty hard` parses against the literal child.
#[test]
fn difficulty_literal_parses() {
    let d = fresh();
    let parsed = d.parse("difficulty hard").expect("difficulty hard must parse");
    assert!(parsed.ok);
    assert!(parsed.args.is_empty());
    assert!(d.nodes[parsed.node].executable);
}


fn sword() -> mc_data::item::Item {
    mc_data::item::Item::from_name("minecraft:diamond_sword").unwrap()
}

/// `/give` must mirror `PatchedDataComponentMap.set`/`remove`
/// (PatchedDataComponentMap): prototype-equal adds disappear,
/// removals of components the prototype does not declare are no-ops.
#[test]
fn prototype_defaults_match_vanilla_patch_semantics() {
    let mut patch = DataComponentPatch::default();
    // `lore` defaults to `[]` on every item -> `lore=[]` stores nothing.
    assert!(patch.set_named("lore", DataComponent::Lore(Vec::new())));
    // `enchantments` defaults to `{}` -> `enchantments={}` stores nothing.
    assert!(patch.set_named("enchantments", DataComponent::Enchantments(Vec::new())));
    // `damage` has no prototype default -> stored.
    assert!(patch.set_named("damage", DataComponent::Int(3)));
    // `custom_name` has no prototype default -> the removal is a no-op.
    assert!(patch.remove_named("custom_name"));
    apply_prototype_defaults(sword(), &mut patch);
    assert!(patch.get_named("lore").is_none(), "prototype-equal lore must be dropped");
    assert!(patch.get_named("enchantments").is_none());
    assert_eq!(patch.get_named("damage"), Some(&DataComponent::Int(3)));
    assert!(patch.removed().is_empty(), "removing an undeclared component is a no-op");

    // `lore` IS declared by the prototype, so `!lore` is recorded.
    assert!(patch.remove_named("lore"));
    apply_prototype_defaults(sword(), &mut patch);
    assert_eq!(patch.removed(), vec![component_id("lore").unwrap()]);
}

/// Vanilla spells removals as a bare `!component` (no `=value`);
/// `parse_component_patch` must accept that form and still reject an
/// unknown component name.
#[test]
fn parse_component_patch_accepts_bare_removals() {
    let patch = parse_component_patch("!lore").unwrap();
    assert_eq!(patch.removed(), vec![component_id("lore").unwrap()]);
    assert!(patch.added().is_empty());
    let patch = parse_component_patch("lore=[\"a\"],!enchantments").unwrap();
    assert_eq!(patch.removed(), vec![component_id("enchantments").unwrap()]);
    assert_eq!(patch.added().len(), 1);
    assert!(parse_component_patch("!nope").is_err());
}

#[test]
fn parse_component_patch_handles_quoted_commas_brackets_and_escapes() {
    let patch = parse_component_patch("custom_name=\"Hello, world\",max_stack_size=16").unwrap();
    assert!(patch.get_named("minecraft:custom_name").is_some());
    assert_eq!(
        patch.get_named("minecraft:max_stack_size"),
        Some(&mc_protocol::item::DataComponent::Int(16))
    );

    let patch = parse_component_patch("custom_name=\"[VIP] Sword\",!enchantments").unwrap();
    assert!(patch.get_named("minecraft:custom_name").is_some());
    assert_eq!(patch.removed(), vec![component_id("enchantments").unwrap()]);

    let patch = parse_component_patch("custom_name=\"say \\\"hi, there\\\"\",max_stack_size=8").unwrap();
    assert!(patch.get_named("minecraft:custom_name").is_some());
    assert_eq!(
        patch.get_named("minecraft:max_stack_size"),
        Some(&mc_protocol::item::DataComponent::Int(8))
    );

    assert!(parse_component_patch("").unwrap().is_empty());
    assert!(parse_component_patch("   ").unwrap().is_empty());
    assert!(parse_component_patch("max_stack_size=1,").is_err());
    assert!(parse_component_patch(",max_stack_size=1").is_err());
}

#[test]
fn snbt_stack_template_handles_removals_and_prototype_defaults() {
    let tag = mc_nbt::snbt::parse(
        "{id:\"minecraft:diamond_sword\",count:1,components:{\"!minecraft:attribute_modifiers\":{},max_stack_size:1}}",
    )
    .unwrap();
    let tpl = snbt_stack_template(tag.as_compound().unwrap()).unwrap();
    assert_eq!(tpl.patch.removed(), vec![component_id("attribute_modifiers").unwrap()]);
    // `max_stack_size=1` matches diamond_sword's prototype default and is pruned.
    assert!(tpl.patch.added().is_empty());

    let bad = mc_nbt::snbt::parse("{id:\"minecraft:stone\",components:{\"!minecraft:nope\":{}}}").unwrap();
    assert!(snbt_stack_template(bad.as_compound().unwrap()).is_err());
}

#[test]
fn viewdistance_requires_op_level_2_and_validates_min_2() {
    let d = fresh();
    for line in ["viewdistance", "viewdistance 8"] {
        let (msg, cursor) = d.parse_failure(line, 0);
        assert_eq!(msg, lang_msg(UNKNOWN_COMMAND, &[]), "{line}");
        assert_eq!(cursor, 0, "{line}");
        assert!(d.parse_as(line, 1).is_none(), "{line} must be hidden at op level 1");
        assert!(d.parse_as(line, 2).is_some_and(|p| p.ok), "{line} must parse at op level 2");
    }
    assert!(d.parse_as("viewdistance 1", 2).is_none(), "values below 2 must fail parse");
    assert!(d.parse_as("viewdistance 12", 2).is_some_and(|p| p.ok));
    // Values above the default max still parse so the handler can report the configured max.
    assert!(d.parse_as("viewdistance 20", 2).is_some_and(|p| p.ok));
}

#[test]
fn mobcap_requires_op_level_2_and_validates_categories_and_min_0() {
    let d = fresh();
    for line in ["mobcap", "mobcap monsters", "mobcap monsters 12", "mobcap animals 0"] {
        let (msg, cursor) = d.parse_failure(line, 0);
        assert_eq!(msg, lang_msg(UNKNOWN_COMMAND, &[]), "{line}");
        assert_eq!(cursor, 0, "{line}");
        assert!(d.parse_as(line, 1).is_none(), "{line} must be hidden at op level 1");
        assert!(d.parse_as(line, 2).is_some_and(|p| p.ok), "{line} must parse at op level 2");
    }
    assert!(d.parse_as("mobcap monsters -1", 2).is_none(), "negative limits must fail parse");
    assert!(d.parse_as("mobcap bogus 10", 2).is_none(), "unknown categories must fail parse");
}

#[test]
fn error_lines_render_red_without_affecting_plain_output() {
    use mc_protocol::text::TextColor;
    let red = TextColor::named("red");

    let exec_err = wrap_error("No entity was found\nSecond line".to_string());
    let lines = player_lines(&exec_err, "kill @e");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].style.color, red);
    assert_eq!(lines[0].to_plain(), "No entity was found");
    assert_eq!(lines[1].style.color, red);
    assert_eq!(lines[1].to_plain(), "Second line");
    assert_eq!(plain_reply(&exec_err), "No entity was found\nSecond line");

    let no_ctx = syntax_error("execute store", NO_CURSOR, "Unknown objective 'x'".to_string());
    assert!(no_ctx.starts_with(NO_CONTEXT_ERR));
    // Simulate server.rs stripping leading NO_CONTEXT_ERR before player_lines.
    let stripped = no_ctx.trim_start_matches(NO_CONTEXT_ERR);
    let nc_lines = player_lines(stripped, "execute store");
    assert_eq!(nc_lines.len(), 1);
    assert_eq!(nc_lines[0].style.color, red);
    assert_eq!(nc_lines[0].to_plain(), "Unknown objective 'x'");
    assert_eq!(plain_reply(&no_ctx), "Unknown objective 'x'");

    // Plain Ok(()) output stays unstyled.
    let ok_lines = player_lines("There are 1 of a max of 20 players online: Steve", "list");
    assert_eq!(ok_lines.len(), 1);
    assert_eq!(ok_lines[0].style.color, None);
}
