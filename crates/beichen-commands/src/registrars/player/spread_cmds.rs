//! `/spreadplayers` — vanilla `SpreadPlayersCommand` (26.2).
//!
//! Vanilla draws its randomness from `RandomSource.createThreadLocalInstance()`, which is a
//! `SingleThreadedRandomSource` (SpreadPlayersCommand, SingleThreadedRandomSource) seeded
//! from `ThreadLocalRandom` — the same LCG as `LegacyRandomSource`, with a fresh seed per command. The port keeps
//! both: the LCG from `mc_random::SingleThreadedRandomSource` and a fresh `rand::random` seed per command, so the
//! positions are exact for any seed and the spread itself is replayable from a fixed seed (`mod tests`).

use std::collections::{HashMap, HashSet};

use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::text::Text;
use mc_random::SingleThreadedRandomSource;

use crate::selectors::EntitySelector;
use crate::{float_at, fixed, int_min_at, java_float, lang_msg, player_cmds, resolve_entities, teleport_mob, vec2_at, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use crate::world_cmds::chunk_load_failure;
use crate::host::ChunkLoadFailed;
use beichen_state::level::LevelId;

/// `Commands.LEVEL_GAMEMASTERS` (SpreadPlayersCommand).
const OP: u8 = 2;

/// `SpreadPlayersCommand.MAX_ITERATION_COUNT` (SpreadPlayersCommand).
const MAX_ITERATION_COUNT: usize = 10000;
/// `Float.MAX_VALUE` as the double the command starts `minDistance` with (SpreadPlayersCommand).
const FLOAT_MAX: f64 = 3.4028234663852886E38;
/// `Double.MAX_VALUE`, the initial `closest` (SpreadPlayersCommand).
const DOUBLE_MAX: f64 = 1.7976931348623157E308;

/// The block reads the spread makes on the level: `Position.getSpawnY` (air) and `Position.isSafe` (liquid,
/// fire). Implemented by the live level and by the unit-test worlds. Every read goes through `&mut self`
/// because vanilla's reads are `ServerLevel.getBlockState` — a blocking chunk load for a cold chunk
/// (`Level.getBlockState`, `Level`; a chunk section outside the world height reads air only after
/// the chunk exists): the live implementation loads the column's chunk before answering
/// (`SpreadPlayersCommand` never checks a chunk first).
pub(crate) trait SpreadWorld {
    /// `BlockState.isAir()`.
    fn is_air(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed>;
    /// `state.liquid() || state.is(BlockTags.FIRE)` (SpreadPlayersCommand).
    fn is_liquid_or_fire(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed>;
    /// `LevelHeightAccessor.getMinY()`.
    fn min_y(&self) -> i32;
}

/// Cap on cold (unloaded) chunks `/spreadplayers` may synchronously load in a
/// single command call (`MH-064`): prevents void/ocean retries from blocking
/// the tick thread for tens of seconds across thousands of generated chunks.
const MAX_SYNCHRONOUS_COLD_LOADS: usize = 256;

/// The live level a spread reads blocks from (`source.getLevel()`). Vanilla's probe chunks load synchronously:
/// a spread over cold terrain generates the columns it probes on the command's tick
/// (`Level.getBlockState` → `getChunk(x, z, FULL, true)`). The port blocks on the same load
/// (`world::initial_spawn::load_chunk_for_command`) the first time each chunk is read.
struct LevelWorld<'a> {
    server: &'a mut dyn crate::host::CommandHost,
    level: LevelId,
    /// The chunks this probe already made resident: one blocking pass each, then reads.
    primed: HashSet<ChunkPos>,
    /// Number of cold chunks loaded synchronously in this command invocation.
    cold_loads: usize,
}

impl LevelWorld<'_> {
    /// `level.getBlockState(pos)` (Level): a cold chunk is generated before the read. A chunk that does
    /// not finish loading fails the read and is not recorded as primed, so the probe never reads air from it.
    fn prime(&mut self, pos: BlockPos) -> Result<(), ChunkLoadFailed> {
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        if self.primed.contains(&cp) {
            return Ok(());
        }
        let already_loaded = self.server.level(self.level).world.chunk(cp).is_some();
        if !already_loaded {
            if self.cold_loads >= MAX_SYNCHRONOUS_COLD_LOADS {
                return Err(ChunkLoadFailed { pos: cp, budget: std::time::Duration::ZERO });
            }
            self.cold_loads += 1;
            self.server.load_chunk_for_command(self.level, cp)?;
        }
        self.primed.insert(cp);
        Ok(())
    }
}

impl SpreadWorld for LevelWorld<'_> {
    fn is_air(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed> {
        self.prime(pos)?;
        Ok(self.server.level(self.level).world.block_state(pos).is_air())
    }
    fn is_liquid_or_fire(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed> {
        self.prime(pos)?;
        let state = self.server.level(self.level).world.block_state(pos);
        Ok(state.physics().liquid || state.is_in_tag("minecraft:fire"))
    }
    fn min_y(&self) -> i32 {
        self.server.level(self.level).spec.min_y
    }
}

/// The spread's rectangle: `minX = center.x - maxRange` and so on (SpreadPlayersCommand).
#[derive(Clone, Copy)]
struct Bounds {
    min_x: f64,
    min_z: f64,
    max_x: f64,
    max_z: f64,
}

/// `Mth.nextDouble` (Mth): `min >= max ? min : random.nextDouble() * (max - min) + min`.
fn next_double(random: &mut SingleThreadedRandomSource, min: f64, max: f64) -> f64 {
    if min >= max {
        min
    } else {
        random.next_double() * (max - min) + min
    }
}

/// `SpreadPlayersCommand.Position` (SpreadPlayersCommand).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Position {
    x: f64,
    z: f64,
}

impl Position {
    /// `Position.dist` (SpreadPlayersCommand).
    fn dist(self, target: Position) -> f64 {
        let dx = self.x - target.x;
        let dz = self.z - target.z;
        (dx * dx + dz * dz).sqrt()
    }

    /// `Position.getLength` (SpreadPlayersCommand).
    fn length(self) -> f64 {
        (self.x * self.x + self.z * self.z).sqrt()
    }

    /// `Position.normalize` (SpreadPlayersCommand).
    fn normalize(&mut self) {
        let dist = self.length();
        self.x /= dist;
        self.z /= dist;
    }

    /// `Position.moveAway` (SpreadPlayersCommand).
    fn move_away(&mut self, pos: Position) {
        self.x -= pos.x;
        self.z -= pos.z;
    }

    /// `Position.clamp` (SpreadPlayersCommand): pull back inside the rectangle, reporting a change.
    fn clamp(&mut self, b: Bounds) -> bool {
        let mut changed = false;
        if self.x < b.min_x {
            self.x = b.min_x;
            changed = true;
        } else if self.x > b.max_x {
            self.x = b.max_x;
            changed = true;
        }
        if self.z < b.min_z {
            self.z = b.min_z;
            changed = true;
        } else if self.z > b.max_z {
            self.z = b.max_z;
            changed = true;
        }
        changed
    }

    /// `Position.getSpawnY` (SpreadPlayersCommand): the standing height above the first solid block
    /// that has two air blocks above it, scanning down from `maxHeight + 1`.
    fn spawn_y(self, world: &mut dyn SpreadWorld, max_height: i32) -> Result<i32, ChunkLoadFailed> {
        // `new BlockPos.MutableBlockPos(x, maxHeight + 1, z)` floors the doubles (`Mth.floor`).
        let (x, z) = (self.x.floor() as i32, self.z.floor() as i32);
        let mut y = max_height + 1;
        let mut air2_above = world.is_air(BlockPos::new(x, y, z))?;
        y -= 1;
        let mut air1_above = world.is_air(BlockPos::new(x, y, z))?;
        while y > world.min_y() {
            y -= 1;
            let current_is_air = world.is_air(BlockPos::new(x, y, z))?;
            if !current_is_air && air1_above && air2_above {
                return Ok(y + 1);
            }
            air2_above = air1_above;
            air1_above = current_is_air;
        }
        Ok(max_height + 1)
    }

    /// `Position.isSafe` (SpreadPlayersCommand): the ground under the spawn height is neither liquid
    /// nor fire, and the spawn height is below `maxHeight`.
    fn is_safe(self, world: &mut dyn SpreadWorld, max_height: i32) -> Result<bool, ChunkLoadFailed> {
        let y = self.spawn_y(world, max_height)? - 1;
        let pos = BlockPos::new(self.x.floor() as i32, y, self.z.floor() as i32);
        Ok(y < max_height && !world.is_liquid_or_fire(pos)?)
    }

    /// `Position.randomize` (SpreadPlayersCommand): x is drawn before z.
    fn randomize(&mut self, random: &mut SingleThreadedRandomSource, b: Bounds) {
        self.x = next_double(random, b.min_x, b.max_x);
        self.z = next_double(random, b.min_z, b.max_z);
    }
}

/// `SpreadPlayersCommand.createInitialPositions` (SpreadPlayersCommand).
fn initial_positions(random: &mut SingleThreadedRandomSource, count: usize, b: Bounds) -> Vec<Position> {
    (0..count)
        .map(|_| {
            let mut p = Position::default();
            p.randomize(random, b);
            p
        })
        .collect()
}

/// How a spread gave up: the iteration cap, or a probe chunk that did not finish loading.
#[derive(Debug)]
enum SpreadError {
    /// `commands.spreadplayers.failed.*`, with the closest distance reached.
    Iterations(f64),
    Chunk(ChunkLoadFailed),
}

impl From<ChunkLoadFailed> for SpreadError {
    fn from(e: ChunkLoadFailed) -> Self {
        Self::Chunk(e)
    }
}

/// `SpreadPlayersCommand.spreadPositions` (SpreadPlayersCommand). `Ok` once no two positions are
/// closer than `spread` and every position is safe; `Err(Iterations(minDistance))` at the iteration cap, and
/// `Err(Chunk(_))` as soon as a probe's chunk does not load.
fn spread_positions(
    world: &mut dyn SpreadWorld,
    random: &mut SingleThreadedRandomSource,
    spread: f64,
    b: Bounds,
    max_height: i32,
    positions: &mut [Position],
) -> Result<(), SpreadError> {
    let mut has_collisions = true;
    let mut min_distance = FLOAT_MAX;
    let mut iteration = 0;
    while iteration < MAX_ITERATION_COUNT && has_collisions {
        has_collisions = false;
        min_distance = FLOAT_MAX;

        for i in 0..positions.len() {
            let mut neighbour_count = 0;
            let mut average = Position::default();
            for j in 0..positions.len() {
                if i != j {
                    let dist = positions[i].dist(positions[j]);
                    min_distance = dist.min(min_distance);
                    if dist < spread {
                        neighbour_count += 1;
                        average.x += positions[j].x - positions[i].x;
                        average.z += positions[j].z - positions[i].z;
                    }
                }
            }

            if neighbour_count > 0 {
                average.x /= neighbour_count as f64;
                average.z /= neighbour_count as f64;
                let length = average.length();
                if length > 0.0 {
                    average.normalize();
                    positions[i].move_away(average);
                } else {
                    positions[i].randomize(random, b);
                }
                has_collisions = true;
            }

            if positions[i].clamp(b) {
                has_collisions = true;
            }
        }

        if !has_collisions {
            for p in positions.iter_mut() {
                if !p.is_safe(world, max_height)? {
                    p.randomize(random, b);
                    has_collisions = true;
                }
            }
        }
        iteration += 1;
    }

    if min_distance == FLOAT_MAX {
        min_distance = 0.0;
    }
    if iteration >= MAX_ITERATION_COUNT {
        return Err(SpreadError::Iterations(min_distance));
    }
    Ok(())
}

/// Who a target is for the spread: a player (with its team name, if any) or a non-player entity.
/// `getTeam()` is only consulted for players; every non-player and team-less player shares the `null` team.
struct Target {
    eid: i32,
    player: bool,
    team: Option<String>,
    y_rot: f32,
    x_rot: f32,
}

/// The target record for an entity id, or `None` when the id names no entity.
fn target_of(ctx: &CommandCtx, eid: i32) -> Option<Target> {
    if let Some(p) = ctx.server.players().players.get(&eid) {
        let team = ctx.server.players().scoreboard.team_of(&p.identity.name).map(|(name, _)| name.to_string());
        return Some(Target { eid, player: true, team, y_rot: p.y_rot, x_rot: p.x_rot });
    }
    let e = ctx.server.entity_of(eid)?;
    Some(Target { eid, player: false, team: None, y_rot: e.y_rot, x_rot: e.x_rot })
}

/// `SpreadPlayersCommand.getNumberOfTeams` (SpreadPlayersCommand): distinct team keys, `null` included.
fn number_of_teams(targets: &[Target]) -> usize {
    targets.iter().map(|t| t.team.as_deref()).collect::<HashSet<_>>().len()
}

/// `SpreadPlayersCommand.setPlayerPositions` (SpreadPlayersCommand), the index of the position each
/// target is put on: with `respectTeams` the first target of each team key takes the next position and the rest
/// of that key share it.
fn position_indices(targets: &[Target], respect_teams: bool) -> Vec<usize> {
    if !respect_teams {
        return (0..targets.len()).collect();
    }
    let mut next = 0;
    let mut by_team: HashMap<Option<&str>, usize> = HashMap::new();
    targets
        .iter()
        .map(|t| {
            *by_team.entry(t.team.as_deref()).or_insert_with(|| {
                let index = next;
                next += 1;
                index
            })
        })
        .collect()
}

/// Lower-level bounds from the command's center and range, in double arithmetic (`center.x` is a float).
fn bounds_of(center: (f32, f32), max_range: f32) -> Bounds {
    let (cx, cz, r) = (center.0 as f64, center.1 as f64, max_range as f64);
    Bounds { min_x: cx - r, min_z: cz - r, max_x: cx + r, max_z: cz + r }
}

/// The parsed `spreadplayers` arguments (SpreadPlayersCommand).
struct Request {
    center: (f32, f32),
    spread: f32,
    max_range: f32,
    max_height: i32,
    respect_teams: bool,
}

/// `SpreadPlayersCommand.spreadPlayers` (SpreadPlayersCommand).
fn spread_players(ctx: &mut CommandCtx, req: Request, targets: Vec<Target>) -> Result<(), String> {
    let lvl = ctx.source_level();
    let min_y = ctx.server.level(lvl).spec.min_y;
    if req.max_height < min_y {
        return Err(lang_msg("commands.spreadplayers.failed.invalid.height", &[&req.max_height.to_string(), &min_y.to_string()]));
    }

    let bounds = bounds_of(req.center, req.max_range);
    let count = if req.respect_teams { number_of_teams(&targets) } else { targets.len() };
    let positions = {
        let mut random = SingleThreadedRandomSource::new(rand::random::<i64>());
        let mut world = LevelWorld { server: ctx.server, level: lvl, primed: HashSet::new(), cold_loads: 0 };
        let mut positions = initial_positions(&mut random, count, bounds);
        match spread_positions(&mut world, &mut random, req.spread as f64, bounds, req.max_height, &mut positions) {
            Ok(()) => {}
            Err(SpreadError::Iterations(min_distance)) => {
                let (x, z) = (java_float(req.center.0), java_float(req.center.1));
                let (count, recommended) = (count.to_string(), fixed(min_distance, 2));
                let key = if req.respect_teams {
                    "commands.spreadplayers.failed.teams"
                } else {
                    "commands.spreadplayers.failed.entities"
                };
                return Err(lang_msg(key, &[&count, &x, &z, &recommended]));
            }
            Err(SpreadError::Chunk(e)) => return Err(chunk_load_failure(e)),
        }
        positions
    };

    // `setPlayerPositions`: every target's standing height is read before the first teleport, so a probe chunk that
    // does not load leaves every target where it was. Then each target is teleported and measures its closest neighbour.
    let assignment = position_indices(&targets, req.respect_teams);
    let heights = {
        let mut world = LevelWorld { server: ctx.server, level: lvl, primed: HashSet::new(), cold_loads: 0 };
        assignment
            .iter()
            .map(|&index| positions[index].spawn_y(&mut world, req.max_height).map(f64::from))
            .collect::<Result<Vec<f64>, ChunkLoadFailed>>()
            .map_err(chunk_load_failure)?
    };
    let mut avg_distance = 0.0;
    for ((target, &index), y) in targets.iter().zip(&assignment).zip(heights) {
        let position = positions[index];
        let (x, z) = (position.x.floor() + 0.5, position.z.floor() + 0.5);
        if target.player {
            ctx.server.teleport_player(
                target.eid,
                lvl,
                mc_data::math::Vec3 { x, y, z },
                target.y_rot,
                target.x_rot,
            );
        } else {
            teleport_mob(ctx, target.eid, lvl, x, y, z, Some((target.y_rot, target.x_rot)))?;
        }
        let mut closest = DOUBLE_MAX;
        for (j, other) in positions.iter().enumerate() {
            if j != index {
                closest = position.dist(*other).min(closest);
            }
        }
        avg_distance += closest;
    }
    let average = if targets.len() < 2 { 0.0 } else { avg_distance / targets.len() as f64 };

    let key = if req.respect_teams { "commands.spreadplayers.success.teams" } else { "commands.spreadplayers.success.entities" };
    let message = Text::translatable_with(
        key,
        vec![
            Text::literal(count.to_string()),
            Text::literal(java_float(req.center.0)),
            Text::literal(java_float(req.center.1)),
            Text::literal(fixed(average, 2)),
        ],
    );
    ctx.result = Some((true, count as i32));
    player_cmds::send_success(ctx, message);
    Ok(())
}

/// The `targets` argument for `spreadplayers`: `EntityArgument.entities()` (EntityArgument) — a selector
/// of any entity, or a player name — then `EntityArgument.getEntities`, which fails when nothing matches.
fn spread_cmd(ctx: &mut CommandCtx, under: bool) -> Result<(), String> {
    // Brigadier parse order: the center, the spread distance and range, then `under <maxHeight>`.
    let (cx, cz) = vec2_at(ctx, 0)?;
    let spread = float_at(ctx, 2, 0.0)?;
    let max_range = float_at(ctx, 3, 1.0)?;
    let (max_height, teams_at) = if under {
        (int_min_at(ctx, 4, i32::MIN)?, 5)
    } else {
        // `getLevel().getMaxY() + 1` (`SpreadPlayersCommand`) with
        // `getMaxY = minY + height - 1` (`LevelHeightAccessor`), i.e.
        // the exclusive content ceiling the port already stores as `max_y`.
        (ctx.server.level(ctx.source_level()).spec.max_y, 4)
    };
    let respect_teams = ctx.parsed.args[teams_at] == "true";
    let raw = ctx.parsed.args[teams_at + 1].clone();

    let ids = if EntitySelector::is_selector(&raw) {
        resolve_entities(ctx, &raw)?
    } else {
        ctx.server.find_player(&raw).into_iter().collect()
    };
    let targets: Vec<Target> = ids.into_iter().filter_map(|eid| target_of(ctx, eid)).collect();
    if targets.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    let req = Request {
        // `Vec2Argument.getVec2` keeps the center as floats (Vec2Argument).
        center: (cx as f32, cz as f32),
        spread,
        max_range,
        max_height,
        respect_teams,
    };
    spread_players(ctx, req, targets)
}

/// Register `/spreadplayers` (SpreadPlayersCommand).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("spreadplayers");
    d.require(root, OP);
    let center = d.child(root, NodeKind::Argument { name: "center".into(), arg: ArgumentKind::Vec2 }, OP);
    let spread = d.child(center, NodeKind::Argument { name: "spreadDistance".into(), arg: ArgumentKind::FloatMin { min: 0.0 } }, OP);
    let range = d.child(spread, NodeKind::Argument { name: "maxRange".into(), arg: ArgumentKind::FloatMin { min: 1.0 } }, OP);

    // spreadplayers <center> <spreadDistance> <maxRange> <respectTeams> <targets> — args 4 and 5.
    let teams = d.child(range, NodeKind::Argument { name: "respectTeams".into(), arg: ArgumentKind::Bool }, OP);
    let targets = d.child(teams, NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } }, OP);
    d.on(targets, OP, |ctx| spread_cmd(ctx, false));

    // spreadplayers <center> <spreadDistance> <maxRange> under <maxHeight> <respectTeams> <targets> — args 4..7.
    let under = d.child(range, NodeKind::Literal("under".into()), OP);
    let max_height = d.child(under, NodeKind::Argument { name: "maxHeight".into(), arg: ArgumentKind::Integer }, OP);
    let teams = d.child(max_height, NodeKind::Argument { name: "respectTeams".into(), arg: ArgumentKind::Bool }, OP);
    let targets = d.child(teams, NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } }, OP);
    d.on(targets, OP, |ctx| spread_cmd(ctx, true));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Solid ground at y=63 (liquid over the `liquid_x` columns), air from y=64, the overworld floor at -64.
    struct Flat {
        liquid_x: Option<(i32, i32)>,
    }

    impl SpreadWorld for Flat {
        fn is_air(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed> {
            Ok(pos.y >= 64)
        }
        fn is_liquid_or_fire(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed> {
            Ok(pos.y == 63 && self.liquid_x.is_some_and(|(lo, hi)| (lo..hi).contains(&pos.x)))
        }
        fn min_y(&self) -> i32 {
            -64
        }
    }

    /// No solid block anywhere: `getSpawnY` falls through to `maxHeight + 1`.
    struct Void;

    impl SpreadWorld for Void {
        fn is_air(&mut self, _: BlockPos) -> Result<bool, ChunkLoadFailed> {
            Ok(true)
        }
        fn is_liquid_or_fire(&mut self, _: BlockPos) -> Result<bool, ChunkLoadFailed> {
            Ok(false)
        }
        fn min_y(&self) -> i32 {
            -64
        }
    }

    fn bounds(center: (f64, f64), range: f64) -> Bounds {
        Bounds { min_x: center.0 - range, min_z: center.1 - range, max_x: center.0 + range, max_z: center.1 + range }
    }

    fn assert_positions(got: &[Position], want: &[(f64, f64)]) {
        assert_eq!(got.len(), want.len());
        for (p, (x, z)) in got.iter().zip(want) {
            assert!((p.x - x).abs() < 1e-9 && (p.z - z).abs() < 1e-9, "{p:?} != ({x}, {z})");
        }
    }

    /// Values from an independent Python transcription of `SpreadPlayersCommand` over the
    /// `SingleThreadedRandomSource` LCG (seed 42, 4 entities, centre (0,0), range 50, spread 10):
    /// three iterations, closest pair 10.0078 blocks.
    #[test]
    fn spread_follows_the_vanilla_draw_order() {
        let mut random = SingleThreadedRandomSource::new(42);
        let b = bounds((0.0, 0.0), 50.0);
        let mut positions = initial_positions(&mut random, 4, b);
        spread_positions(&mut Flat { liquid_x: None }, &mut random, 10.0, b, 320, &mut positions).expect("spreads");
        assert_positions(
            &positions,
            &[
                (22.75636800328681, 18.322347175984547),
                (-21.127564013611323, -22.247861355575566),
                (16.55489517945736, 40.33722646721782),
                (-11.122199111992138, -22.469482692840533),
            ],
        );
    }

    /// Same reference model with liquid over the western columns and an off-centre rectangle (seed 99, 5 entities,
    /// centre (3,-4), range 30, spread 12): thirteen iterations, every re-draw for an unsafe ground column included.
    #[test]
    fn spread_redraws_liquid_ground_like_the_reference() {
        let mut random = SingleThreadedRandomSource::new(99);
        let b = bounds((3.0, -4.0), 30.0);
        let mut world = Flat { liquid_x: Some((-50, 5)) };
        let mut positions = initial_positions(&mut random, 5, b);
        spread_positions(&mut world, &mut random, 12.0, b, 320, &mut positions).expect("spreads");
        assert_positions(
            &positions,
            &[
                (15.456625019916395, -11.373926194497539),
                (18.27805048571586, 16.41384720781692),
                (21.318243549849036, -22.941380063377004),
                (29.815610466822086, 21.481495745360576),
                (9.47739020900849, 0.123053227430581),
            ],
        );
        assert!(positions.iter().all(|p| !world.is_liquid_or_fire(BlockPos::new(p.x.floor() as i32, 63, p.z.floor() as i32)).unwrap()));
    }

    #[test]
    fn spawn_y_is_the_first_solid_block_with_two_air_blocks_above() {
        let p = Position { x: 0.5, z: 0.5 };
        assert_eq!(p.spawn_y(&mut Flat { liquid_x: None }, 320).unwrap(), 64);
        assert_eq!(p.spawn_y(&mut Void, 320).unwrap(), 321);
    }

    #[test]
    fn is_safe_rejects_liquid_ground_and_heights_at_the_limit() {
        let mut world = Flat { liquid_x: Some((0, 10)) };
        assert!(!Position { x: 5.2, z: 1.0 }.is_safe(&mut world, 320).unwrap());
        assert!(Position { x: 12.2, z: 1.0 }.is_safe(&mut world, 320).unwrap());
        // The ground block must sit below maxHeight (`pos.getY() < maxHeight`).
        assert!(!Position { x: 12.2, z: 1.0 }.is_safe(&mut Flat { liquid_x: None }, 63).unwrap());
    }

    #[test]
    fn spread_gives_up_after_the_iteration_cap() {
        let mut random = SingleThreadedRandomSource::new(1);
        let b = bounds((0.0, 0.0), 5.0);
        let mut positions = initial_positions(&mut random, 12, b);
        let err = spread_positions(&mut Flat { liquid_x: None }, &mut random, 1000.0, b, 320, &mut positions);
        assert!(matches!(err, Err(SpreadError::Iterations(d)) if d.is_finite() && d >= 0.0));
    }

    /// A world whose every read fails: the probe's chunk did not finish loading.
    struct Unloaded;

    impl SpreadWorld for Unloaded {
        fn is_air(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed> {
            Err(unloaded(pos))
        }
        fn is_liquid_or_fire(&mut self, pos: BlockPos) -> Result<bool, ChunkLoadFailed> {
            Err(unloaded(pos))
        }
        fn min_y(&self) -> i32 {
            -64
        }
    }

    fn unloaded(pos: BlockPos) -> ChunkLoadFailed {
        ChunkLoadFailed { pos: ChunkPos::new(pos.x >> 4, pos.z >> 4), budget: std::time::Duration::from_secs(1) }
    }

    /// A probe whose chunk does not load fails the spread: the command never reads air from it. One position at
    /// spread 0 has no neighbour to move away from, so its first pass reaches the safety probe.
    #[test]
    fn a_probe_chunk_that_does_not_load_fails_the_spread() {
        let mut random = SingleThreadedRandomSource::new(7);
        let b = bounds((0.0, 0.0), 5.0);
        let mut positions = initial_positions(&mut random, 1, b);
        let err = spread_positions(&mut Unloaded, &mut random, 0.0, b, 320, &mut positions);
        assert!(matches!(err, Err(SpreadError::Chunk(_))), "{err:?}");
    }

    /// `spawn_y` reads the column the spread probes, so its chunk failing is the same failure.
    #[test]
    fn spawn_y_reports_the_chunk_that_did_not_load() {
        let p = Position { x: 0.5, z: 0.5 };
        assert!(matches!(p.spawn_y(&mut Unloaded, 320), Err(e) if e.pos == ChunkPos::new(0, 0)));
    }

    /// `setPlayerPositions`: one position per team key, `null` shared by mobs and team-less players.
    #[test]
    fn respect_teams_shares_one_position_per_team_key() {
        let target = |team: Option<&str>| Target { eid: 0, player: team.is_some(), team: team.map(String::from), y_rot: 0.0, x_rot: 0.0 };
        let targets = [target(None), target(Some("red")), target(Some("red")), target(None)];
        assert_eq!(number_of_teams(&targets), 2);
        assert_eq!(position_indices(&targets, true), vec![0, 1, 1, 0]);
        assert_eq!(position_indices(&targets, false), vec![0, 1, 2, 3]);
    }

    /// `String.format("%.2f")` of an infinite average: two entities on one position each add `Double.MAX_VALUE`.
    #[test]
    fn average_distance_prints_java_infinity() {
        assert_eq!(fixed(f64::INFINITY, 2), "Infinity");
        assert_eq!(fixed(f64::NEG_INFINITY, 2), "-Infinity");
        assert_eq!(fixed(f64::NAN, 2), "NaN");
    }
}

