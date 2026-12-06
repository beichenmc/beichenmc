//! `Wolf.WolfAvoidEntityGoal` (`Wolf`): a llama scares an UNTAMED wolf away when
//! `llama.getStrength() >= wolf.random.nextInt(5)`. A strength-5 llama always wins the roll, a
//! strength-1 llama only when the draw is 0 or 1, and a tamed wolf never flees.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};

const N: &str = "WolfLlama";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, z: f64, nbt: &str) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    let cmd = if nbt.is_empty() {
        // `{}` skips `finalizeSpawn`: a plain llama rolls strength and variant
        // (`Llama.finalizeSpawn`), which decide whether it drives the wolf away.
        format!("summon {kind} {x} 201.0 {z} {{}}")
    } else {
        format!("summon {kind} {x} 201.0 {z} {{{nbt}}}")
    };
    let out = srv.cmd(&cmd);
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .expect("summoned mob missing")
}

fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    let w = [(u >> 96) as u32, (u >> 64) as u32, (u >> 32) as u32, u as u32];
    format!("[I;{},{},{},{}]", w[0] as i32, w[1] as i32, w[2] as i32, w[3] as i32)
}

/// `(x, z)` of the mob at `eid`.
fn pos(srv: &TestServer, eid: i32) -> Option<(f64, f64)> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| {
        match &e.data {
            EntData::Mob(m) => Some((m.ai.state.pos.x, m.ai.state.pos.z)),
            _ => None,
        }
    })
}

/// A strength-5 llama always beats `nextInt(5)`, so an untamed wolf keeps its distance: it starts
/// 6 blocks away and ends up further after the goal runs.
#[test]
fn a_strength_five_llama_drives_an_untamed_wolf_away() {
    let (mut srv, _c) = boot();
    let wolf = summon(&mut srv, "minecraft:wolf", 1.5, 0.5, "");
    // A strength-5 llama 6 blocks away: inside the 24-block avoid range.
    let llama = summon(&mut srv, "minecraft:llama", 7.5, 0.5, "Strength:5");
    srv.tick_n(2);
    // Fixture: the summoned llama really is strength 5 (`Llama.setStrength`, NBT `Strength`).
    let strength = srv.server.overworld().entities.iter().find(|e| e.eid == llama).and_then(|e| {
        match &e.data {
            EntData::Mob(m) => match &m.variant {
                MobVariant::Llama { strength, .. } => Some(*strength),
                _ => None,
            },
            _ => None,
        }
    });
    assert_eq!(strength, Some(5), "fixture: the llama is strength 5");
    let before = pos(&srv, wolf).expect("wolf");
    let llama_pos = pos(&srv, llama).expect("llama");
    let start_dist = ((before.0 - llama_pos.0).powi(2) + (before.1 - llama_pos.1).powi(2)).sqrt();
    srv.tick_n(200);
    let after = pos(&srv, wolf).expect("wolf");
    let end_dist = ((after.0 - llama_pos.0).powi(2) + (after.1 - llama_pos.1).powi(2)).sqrt();
    assert!(
        end_dist > start_dist + 1.0,
        "the wolf fled the strength-5 llama ({start_dist:.1} -> {end_dist:.1} blocks)"
    );
}

/// Whether `Wolf.WolfAvoidEntityGoal` — the priority-3 goal `Wolf.registerGoals` installs
/// (`Wolf`) — is running on the wolf at `eid`.
fn avoid_goal_running(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.ai.goals.available.iter().any(|g| g.running && g.priority == 3)),
            _ => None,
        })
        .unwrap_or(false)
}

/// A tame wolf never runs the goal: `!this.wolf.isTame()` (`Wolf`).
///
/// The window has to be read as "the goal never started", not as "the wolf stayed put": the wolf
/// also runs `WaterAvoidingRandomStrollGoal` (priority 8, `Wolf`), whose
/// `nextInt(randomTickDelay(120)) == 0` roll (`RandomStrollGoal`) plus
/// `nextFloat() >= 0.001` (`WaterAvoidingRandomStrollGoal`) sends it up to 10 blocks in
/// any direction. A probe on the pinned stream took it 3.0 → 8.8 and → 12.8 blocks with the
/// avoid goal never running, so a block bound measured the stroll, not the flee. The probe also
/// measured the paces the two goals actually move it at: stroll 0.198 blocks/tick, flee 0.446.
#[test]
fn a_tamed_wolf_does_not_flee_a_llama() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let wolf = summon(&mut srv, "minecraft:wolf", 1.5, 0.5, &format!("Tame:1b,Owner:{owner}"));
    // A strength-5 llama — the one that always beats `nextInt(5)` — three blocks away, so an
    // untamed wolf here would flee every time (the sibling test above).
    let _llama = summon(&mut srv, "minecraft:llama", 4.5, 0.5, "Strength:5");
    srv.tick_n(2);
    let mut ran = false;
    for _ in 0..200 {
        srv.tick();
        ran |= avoid_goal_running(&srv, wolf);
    }
    assert!(!ran, "a tamed wolf never runs `Wolf.WolfAvoidEntityGoal` (`Wolf`)");
    let tamed = srv.server.overworld().entities.iter().find(|e| e.eid == wolf).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Wolf { tame: true, .. }))
    });
    assert!(tamed, "fixture: the wolf is tamed");
}
