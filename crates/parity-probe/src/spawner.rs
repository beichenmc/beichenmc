//! `parity-probe spawner <resources> <cases.jsonl> <out.txt>` — the Rust side of the custom-spawner differential harness
//! (`tools/parity/java/dev/beichen/parity/VanillaSpawnerOracle.java`, `tools/parity/test_spawner_parity.py`).
//!
//! Each input line is one case with a `mode`:
//! - `phantom` and `patrol` run the server's own walks (`PhantomSpawner::walk`, `PatrolSpawner::walk`, the
//!   `CustomSpawnerLevel` decision code) for `ticks` ticks over an in-memory level with the case's light, darkness,
//!   difficulty, players, stone positions, village and chunk flags. The probe level answers the same reads the oracle's
//!   `World` answers. Entity creation is modelled, not run: the finalizer's level-random draws (`Mob.finalizeSpawn`,
//!   `Mob`: the follow-range triangle and the left-handed roll) are made in the same order, so the random
//!   fingerprint covers the walk and the finalizer.
//! - `reinforce` runs `zombie::on_hurt_reinforcements` (`Zombie.hurtServer`'s roll, `Zombie`) and
//! - `leader` runs `spawning::finalize_spawn` on a zombie (`Zombie.handleAttributes`, `Zombie`), both on a
//!   booted test server: the world is the oracle's (stone floor, open sky above y 201, platforms at y 201), the zombies'
//!   streams are seeded from the case, and the attributes, modifiers, targets and streams are printed as the oracle prints
//!   them.

use beichen_server::entity::living::MobVariant;
use beichen_server::entity::store::EntData;
use beichen_server::gameplay::mobs::{set_mob_target, zombie};
use beichen_server::gameplay::spawning::{
    difficulty_instance, finalize_spawn, CustomSpawnerLevel, DifficultyInstance, PatrolSpawner,
    PatrolSpawnerExt as _, PhantomSpawner, PhantomSpawnerExt as _, SpawnerPlayer,
};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_random::{GameRng, LegacyRandomSource};
use mc_rules::attributes::{AttributeInstance, SPAWN_REINFORCEMENTS_CHANCE};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt::Write;

/// `Difficulty.getId()` (`Difficulty`): peaceful 0, easy 1, normal 2, hard 3.
fn difficulty_id(name: &str) -> Result<i32, String> {
    Ok(match name {
        "peaceful" => 0,
        "easy" => 1,
        "normal" => 2,
        "hard" => 3,
        other => return Err(format!("difficulty {other}")),
    })
}

struct Probe {
    players: Vec<SpawnerPlayer>,
    sky: i32,
    block: i32,
    sky_darken: i32,
    difficulty: i32,
    village: bool,
    chunks_loaded: bool,
    solid: HashSet<(i32, i32, i32)>,
    rng: LegacyRandomSource,
    spawns: Vec<String>,
}

impl Probe {
    /// `Mob.finalizeSpawn` (`Mob`) draws from the level random: `triangle(0.0, …)` (two doubles,
    /// `RandomSource`), then `nextFloat() < 0.05`.
    fn finalize_draws(&mut self) {
        let _ = self.rng.next_double() - self.rng.next_double();
        let _ = self.rng.next_float();
    }
}

impl CustomSpawnerLevel for Probe {
    fn players(&self) -> Vec<SpawnerPlayer> {
        self.players.clone()
    }
    fn random(&mut self) -> &mut LegacyRandomSource {
        &mut self.rng
    }
    fn sky_darken(&self) -> i32 {
        self.sky_darken
    }
    fn sea_level(&self) -> i32 {
        63
    }
    /// `BlockAndLightGetter.canSeeSky` (`BlockAndLightGetter`): sky light at least 15.
    fn can_see_sky(&self, _pos: BlockPos) -> bool {
        self.sky >= 15
    }
    fn difficulty_at(&self, _pos: BlockPos) -> DifficultyInstance {
        DifficultyInstance::new(self.difficulty, 0, 0, 0.0)
    }
    fn is_valid_empty_spawn_block(&self, pos: BlockPos, _type_id: u16) -> bool {
        !self.solid.contains(&(pos.x, pos.y, pos.z))
    }
    fn add_phantom(&mut self, pos: BlockPos) {
        self.finalize_draws();
        self.spawns.push(format!("minecraft:phantom {} {} {} 0", pos.x, pos.y, pos.z));
    }
    fn is_bright_outside(&self) -> bool {
        self.sky_darken < 4
    }
    fn is_close_to_village(&mut self, _pos: BlockPos, _sections: i32) -> bool {
        self.village
    }
    fn has_chunks_at(&self, _min_x: i32, _min_z: i32, _max_x: i32, _max_z: i32) -> bool {
        self.chunks_loaded
    }
    /// The plains of the oracle's overworld: `CAN_PILLAGER_PATROL_SPAWN` holds there.
    fn can_pillager_patrol_spawn(&self, _pos: BlockPos) -> bool {
        true
    }
    /// `getHeight(MOTION_BLOCKING_NO_LEAVES)` over the stone column: its top plus one, the minimum Y when empty.
    fn motion_blocking_no_leaves_y(&self, x: i32, z: i32) -> i32 {
        self.solid.iter().filter(|(sx, _, sz)| *sx == x && *sz == z).map(|(_, y, _)| y + 1).max().unwrap_or(-64)
    }
    fn block_light(&self, _pos: BlockPos) -> i32 {
        self.block
    }
    /// `Mob.checkMobSpawnRules`: the stone under the spot is a valid spawn block (air is not).
    fn is_valid_spawn_below(&self, pos: BlockPos, _type_id: u16) -> bool {
        self.solid.contains(&(pos.x, pos.y - 1, pos.z))
    }
    fn add_patrol_member(&mut self, pos: BlockPos, is_leader: bool) -> bool {
        self.finalize_draws();
        self.spawns.push(format!("minecraft:pillager {} {} {} {}", pos.x, pos.y, pos.z, is_leader as i32));
        true
    }
}

fn run_case(case: &Value) -> Result<String, String> {
    let int = |v: &Value, key: &str| v[key].as_i64().map(|n| n as i32).ok_or_else(|| format!("no {key}"));
    let mut players = Vec::new();
    for (index, p) in case["players"].as_array().ok_or("no players")?.iter().enumerate() {
        players.push(SpawnerPlayer {
            eid: index as i32,
            pos: BlockPos::new(int(p, "x")?, int(p, "y")?, int(p, "z")?),
            spectator: p["spectator"].as_bool().ok_or("spectator")?,
            time_since_rest: int(p, "time_since_rest")?,
        });
    }
    let mut solid = HashSet::new();
    for s in case["solid"].as_array().ok_or("no solid")? {
        let s = s.as_array().ok_or("solid cell")?;
        let c = |i: usize| s.get(i).and_then(Value::as_i64).map(|n| n as i32).ok_or("solid cell");
        solid.insert((c(0)?, c(1)?, c(2)?));
    }
    let seed = case["seed"].as_i64().ok_or("seed")?;
    let mut probe = Probe {
        players,
        sky: int(case, "sky")?,
        block: int(case, "block")?,
        sky_darken: int(case, "sky_darken")?,
        difficulty: difficulty_id(case["difficulty"].as_str().ok_or("difficulty")?)?,
        village: case["village"].as_bool().ok_or("village")?,
        chunks_loaded: case["chunks_loaded"].as_bool().ok_or("chunks_loaded")?,
        solid,
        rng: LegacyRandomSource::new(seed),
        spawns: Vec::new(),
    };
    let ticks = int(case, "ticks")?;
    let mut out = String::new();
    match case["mode"].as_str().ok_or("no mode")? {
        "phantom" => {
            let mut spawner = PhantomSpawner::new();
            for tick in 0..ticks {
                probe.spawns.clear();
                spawner.walk(&mut probe);
                write_tick(&mut out, tick, &mut probe);
            }
        }
        "patrol" => {
            let mut spawner = PatrolSpawner::new();
            for tick in 0..ticks {
                probe.spawns.clear();
                spawner.walk(&mut probe);
                write_tick(&mut out, tick, &mut probe);
            }
        }
        other => return Err(format!("unsupported mode {other}")),
    }
    Ok(out.trim_end().to_string())
}

/// One tick's block, as the oracle's `report`: the count, the spawns, then the random fingerprint (which advances the
/// level random, as `nextInt` does on the oracle side).
fn write_tick(out: &mut String, tick: i32, probe: &mut Probe) {
    let _ = writeln!(out, "tick {tick} {}", probe.spawns.len());
    for spawn in &probe.spawns {
        let _ = writeln!(out, "{spawn}");
    }
    let _ = writeln!(out, "rng {}", probe.rng.next_int_bound(1_000_000_007));
}

/// The player's name in the zombie test server.
const PLAYER: &str = "SpawnerBot";
/// The platform layer of the reinforcement world (`VanillaZombieCases`): stone at y 201 on the stone floor.
const PLATFORM_Y: i32 = 201;

/// The zombie test world: stone at y 162..=200 inside |x|, |z| <= 47 (the floor), air above it, the time at midnight
/// (`time set 18000`, sky darkening 11), spawning on and HARD, and one connected player.
fn boot_zombie_world() -> Result<(TestServer, FakeClient), String> {
    let mut srv = TestServer::new().map_err(|e| format!("boot: {e:#}"))?;
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 8);
    srv.cmd("forceload add -48 -48 48 48");
    for y in 162..=200 {
        srv.cmd(&format!("fill -47 {y} -47 47 {y} 47 minecraft:stone"));
    }
    for y in 201..=215 {
        srv.cmd(&format!("fill -47 {y} -47 47 {y} 47 minecraft:air"));
    }
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 18000");
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("difficulty hard");
    let mut c = FakeClient::connect(&mut srv, PLAYER);
    c.sync(&mut srv, 3);
    srv.tick_until("the client is loaded", 90, |s| {
        s.players.players.values().any(|p| p.identity.name == PLAYER && p.has_client_loaded())
    });
    srv.tp(PLAYER, 0.5, 202.0, 0.5);
    c.sync(&mut srv, 4);
    srv.tick_n(40);
    Ok((srv, c))
}

/// Clears the previous case's platforms and the zombies, then sets the case's difficulty, player and platforms.
fn reset_zombie_world(srv: &mut TestServer, case: &Value) -> Result<i32, String> {
    srv.cmd(&format!("fill -47 {PLATFORM_Y} -47 47 {PLATFORM_Y} 47 minecraft:air"));
    for s in case["solid"].as_array().ok_or("no solid")? {
        let s = s.as_array().ok_or("solid cell")?;
        let c = |i: usize| s.get(i).and_then(Value::as_i64).ok_or("solid cell");
        srv.cmd(&format!("setblock {} {} {} minecraft:stone", c(0)?, c(1)?, c(2)?));
    }
    // The platform rectangles `[x1, z1, x2, z2]` at y 201 (`VanillaZombieCases.inRects`).
    for r in case["rects"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let v = |i: usize| r.get(i).and_then(Value::as_i64).ok_or("rect");
        srv.cmd(&format!("fill {} {PLATFORM_Y} {} {} {PLATFORM_Y} {} minecraft:stone", v(0)?, v(1)?, v(2)?, v(3)?));
    }
    let difficulty = case["difficulty"].as_str().ok_or("difficulty")?;
    srv.cmd(&format!("difficulty {difficulty}"));
    srv.cmd("kill @e[type=minecraft:zombie]");
    let p = &case["players"][0];
    let spectator = p["spectator"].as_bool().ok_or("spectator")?;
    srv.cmd(&format!("gamemode {} {PLAYER}", if spectator { "spectator" } else { "survival" }));
    // Away from the case's spots until the zombie is summoned (a player in the summon's box refuses it).
    srv.tp(PLAYER, 0.5, 240.0, 0.5);
    Ok(srv.eid(PLAYER))
}

/// Moves the player to the case's position, once the zombie is in the world.
fn place_player(srv: &mut TestServer, case: &Value) -> Result<(), String> {
    let p = &case["players"][0];
    let f = |v: &Value| v.as_f64().ok_or("coordinate");
    srv.tp(PLAYER, f(&p["x"])? + 0.5, f(&p["y"])?, f(&p["z"])? + 0.5);
    Ok(())
}

fn bits64(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

fn bits32(v: f32) -> String {
    format!("{:08x}", v.to_bits())
}

/// `AttributeInstance` permanent modifiers sorted by id: `<label> mod <id> <amount bits> <operation>`.
fn attr_mods(out: &mut String, label: &str, inst: &AttributeInstance) {
    let mut mods: Vec<_> = inst.permanent_modifiers().collect();
    mods.sort_by(|a, b| a.id.cmp(&b.id));
    for m in mods {
        let _ = writeln!(out, "{label} mod {} {} {:?}", m.id, bits64(m.amount), m.operation);
    }
}

fn attr<'a>(mob: &'a beichen_server::entity::living::MobData, name: &str) -> Result<&'a AttributeInstance, String> {
    // Unmodified mob attributes still resolve through the supplier.
    mob.living.attributes.get(name).ok_or_else(|| format!("no {name}"))
}

/// One reinforcement case: `Zombie.hurtServer` on HARD, with the caller targeting the player.
fn reinforce_case(srv: &mut TestServer, case: &Value) -> Result<String, String> {
    reset_zombie_world(srv, case)?;
    let at = case["caller"].as_array().ok_or("caller")?;
    let f = |i: usize| at.get(i).and_then(Value::as_f64).ok_or("caller");
    let caller = srv.summon_plain("minecraft:zombie", f(0)?, f(1)?, f(2)?);
    place_player(srv, case)?;
    let caller_seed = case["caller_seed"].as_u64().ok_or("caller_seed")?;
    let seed = case["seed"].as_i64().ok_or("seed")?;
    let chance = case["chance"].as_f64().ok_or("chance")?;
    *srv.server.entity_random(caller).ok_or("caller stream")? = GameRng::from_seed(caller_seed);
    if let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(caller).map(|e| &mut e.data) {
        mob.living.attributes.ensure(&SPAWN_REINFORCEMENTS_CHANCE).set_base_value(chance);
    }
    // The target: a zombie far above the spots (`summon` without finalize draws nothing), as the oracle's `target`.
    let target = srv.summon_plain("minecraft:zombie", 0.5, 300.0, 0.5);
    set_mob_target(&mut srv.server, caller, Some(target));
    srv.server.level_mut(LevelId::OVERWORLD).world_ticks.random = LegacyRandomSource::new(seed);
    if srv.server.level(LevelId::OVERWORLD).world.sky_darken() != 11 {
        return Err("the test world is not at sky darkening 11".into());
    }
    let before = srv.eids_of("minecraft:zombie");

    // `Zombie.hurtServer` needs `isSpawningMonsters` (`Zombie`); spawn_mobs is off during the setup ticks so
    // no natural zombie takes a spot, and it is on for the hit only.
    // `LivingEntity.hurtServer` plays the hurt sound before `Zombie.hurtServer`'s roll, and its pitch draws two floats
    // from the zombie's stream (`LivingEntity`). The probe runs only the roll, so it takes those draws itself.
    {
        let r = srv.server.entity_random(caller).ok_or("caller stream")?;
        let _ = r.next_f32() - r.next_f32();
    }
    srv.cmd("gamerule spawn_mobs true");
    zombie::on_hurt_reinforcements(&mut srv.server, caller, None);

    let added: Vec<i32> = srv.eids_of("minecraft:zombie").into_iter().filter(|e| !before.contains(e)).collect();
    let mut out = String::new();
    let caller_rng = srv.server.entity_random(caller).ok_or("caller stream")?.next_int(1_000_000_007);
    let level_rng = srv.server.level_mut(LevelId::OVERWORLD).world_ticks.random.next_int_bound(1_000_000_007);
    let _ = writeln!(out, "caller_rng {caller_rng}");
    let _ = writeln!(out, "level_rng {level_rng}");
    let EntData::Mob(mob) = &srv.server.entity_of(caller).ok_or("caller")?.data else { return Err("caller".into()) };
    let caller_target = mob.ai.state.target.map(|t| t.id);
    let _ = writeln!(out, "caller_target {}", if caller_target == Some(target) { "target" } else { "none" });
    let chance_inst = attr(mob, "minecraft:spawn_reinforcements")?;
    let _ = writeln!(out, "caller_chance base {}", bits64(chance_inst.base_value()));
    attr_mods(&mut out, "caller", chance_inst);
    let _ = writeln!(out, "spawned {}", added.len());
    for eid in added {
        let e = srv.server.entity_of(eid).ok_or("callee")?;
        let feet = e.feet_pos();
        let block = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
        let EntData::Mob(callee) = &e.data else { return Err("callee".into()) };
        let callee_target = callee.ai.state.target.map(|t| t.id);
        let charge = attr(callee, "minecraft:spawn_reinforcements")?
            .permanent_modifiers()
            .find(|m| m.id == "minecraft:reinforcement_callee_charge")
            .map(|m| bits64(m.amount));
        let _ = writeln!(
            out,
            "callee {} {} {} {} {} {} {} target {} charge {}",
            callee.type_name(),
            block.x,
            block.y,
            block.z,
            bits64(feet.x),
            bits64(feet.y),
            bits64(feet.z),
            if callee_target == Some(target) { "target" } else { "none" },
            charge.unwrap_or_else(|| "none".into()),
        );
    }
    Ok(out.trim_end().to_string())
}

/// One leader case: `Zombie.finalizeSpawn` on a seeded zombie, then its attributes, health and door breaking.
fn leader_case(srv: &mut TestServer, case: &Value) -> Result<String, String> {
    reset_zombie_world(srv, case)?;
    let at = case["caller"].as_array().ok_or("caller")?;
    let f = |i: usize| at.get(i).and_then(Value::as_f64).ok_or("caller");
    let (x, y, z) = (f(0)?, f(1)?, f(2)?);
    let zombie_eid = srv.summon_plain("minecraft:zombie", x, y, z);
    place_player(srv, case)?;
    let caller_seed = case["caller_seed"].as_u64().ok_or("caller_seed")?;
    let seed = case["seed"].as_i64().ok_or("seed")?;
    *srv.server.entity_random(zombie_eid).ok_or("zombie stream")? = GameRng::from_seed(caller_seed);
    srv.server.level_mut(LevelId::OVERWORLD).world_ticks.random = LegacyRandomSource::new(seed);
    let block = BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
    let difficulty: DifficultyInstance = difficulty_instance(&srv.server, LevelId::OVERWORLD, block);
    finalize_spawn(&mut srv.server, zombie_eid, &difficulty, None);

    let mut out = String::new();
    let zombie_rng = srv.server.entity_random(zombie_eid).ok_or("zombie stream")?.next_int(1_000_000_007);
    let level_rng = srv.server.level_mut(LevelId::OVERWORLD).world_ticks.random.next_int_bound(1_000_000_007);
    let _ = writeln!(out, "zombie_rng {zombie_rng}");
    let _ = writeln!(out, "level_rng {level_rng}");
    let EntData::Mob(mob) = &srv.server.entity_of(zombie_eid).ok_or("zombie")?.data else {
        return Err("zombie".into());
    };
    for (label, name) in [
        ("reinforce", "minecraft:spawn_reinforcements"),
        ("knockback", "minecraft:knockback_resistance"),
        ("follow", "minecraft:follow_range"),
        ("max_health", "minecraft:max_health"),
    ] {
        let inst = attr(mob, name)?;
        let _ = writeln!(out, "{label} base {}", bits64(inst.base_value()));
        attr_mods(&mut out, label, inst);
    }
    let _ = writeln!(out, "health {}", bits32(mob.living.health));
    let break_doors = matches!(mob.variant, MobVariant::Zombie { can_break_doors: true, .. });
    let _ = writeln!(out, "break_doors {}", break_doors as i32);
    Ok(out.trim_end().to_string())
}

pub fn main(args: &[String]) {
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    // Booted on the first zombie case; the walks need no server.
    let mut zombie_world: Option<(TestServer, FakeClient)> = None;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<Value>(line) {
            Ok(case) => {
                let result = match case["mode"].as_str() {
                    Some(mode @ ("reinforce" | "leader")) => {
                        if zombie_world.is_none() {
                            match boot_zombie_world() {
                                Ok(world) => zombie_world = Some(world),
                                Err(error) => {
                                    out.push_str(&format!("error {error}\n"));
                                    continue;
                                }
                            }
                        }
                        let (srv, _) = zombie_world.as_mut().expect("booted above");
                        if mode == "reinforce" { reinforce_case(srv, &case) } else { leader_case(srv, &case) }
                    }
                    _ => run_case(&case),
                };
                match result {
                    Ok(block) => {
                        out.push_str(&block);
                        out.push('\n');
                    }
                    Err(error) => out.push_str(&format!("error {error}\n")),
                }
            }
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
