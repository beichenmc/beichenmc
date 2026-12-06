//! `/locate` through the server (`LocateCommand`): the success line has the shape
//! `The nearest <name> is at [x, y|~, z] (<d> blocks away)`, the distance is floored from the
//! found position (3D for biome, horizontal otherwise), and the three searches run: structure
//! starts (`ChunkGenerator.findNearestMapStructure`), 3D biome samples
//! (`ServerLevel.findClosestBiome3d`), and the POI store (`PoiManager.findClosestWithType`).
//!
//! The source is the console (`CommandSourceStack` at `Vec3.ZERO`), so the origin is (0, 0, 0)
//! and no client needs to join a generated world.

use beichen_testkit::{repo_profiles_dir, TestServer};
use mc_data::math::ChunkPos;

/// `The nearest <name> is at [<x>, <y>, <z>] (<d> blocks away)` split into its parts.
struct Found {
    name: String,
    x: i64,
    /// `None` for the horizontal forms (`~`).
    y: Option<i64>,
    z: i64,
    distance: i64,
}

fn parse_found(out: &str) -> Found {
    let rest = out.strip_prefix("The nearest ").unwrap_or_else(|| panic!("not a locate line: {out}"));
    let (name, rest) = rest.split_once(" is at [").unwrap_or_else(|| panic!("no coordinates: {out}"));
    let (coords, rest) = rest.split_once("] (").unwrap_or_else(|| panic!("no distance: {out}"));
    let distance = rest
        .strip_suffix(" blocks away)")
        .unwrap_or_else(|| panic!("no blocks suffix: {out}"))
        .parse()
        .expect("distance");
    let parts: Vec<&str> = coords.split(", ").collect();
    assert_eq!(parts.len(), 3, "{out}");
    Found {
        name: name.to_string(),
        x: parts[0].parse().expect("x"),
        y: if parts[1] == "~" { None } else { Some(parts[1].parse().expect("y")) },
        z: parts[2].parse().expect("z"),
        distance,
    }
}

#[test]
fn locate_reports_the_nearest_structure_biome_and_poi() {
    // Structure and biome search need the level's chunk generator, which only exists for
    // `[world] source = "generate"` profiles (server.rs `want_generator`); the production server
    // runs with one, so the test does too.
    let mut srv = TestServer::with_profile_empty_world("vanilla-generate", repo_profiles_dir()).expect("boot");

    // Origin: the console source stands at the world spawn (`MinecraftServer.createCommandSourceStack`,
    // `Vec3.atLowerCornerOf(getRespawnData().pos())`), so pin the spawn to (0, 0, 0) first.
    assert!(srv.cmd("setworldspawn 0 0 0").starts_with("Set the world spawn point to 0, 0, 0"));
    let (ox, oy, oz) = (0i64, 0i64, 0i64);

    // POI (`showLocateResult` without Y): a composter is the `minecraft:farmer` POI
    // (PoiTypes `composter`), three blocks east at y 201. The distance is horizontal.
    // The chunk holding (3, 201, 0) must be resident before `setblock`; generation runs on worker
    // threads in real time, so the wait gets a tick budget that covers it. Ticks are paced at 1 ms
    // (harness `tick_until`), so the budget is also the wall-clock bound: a full generated world
    // takes ~170 s on a busy host and longer on a starved 3-core slice, where 60 000 ticks
    // (60 s) timed out on all 5 stress runs. 600 000 ticks bounds it at ~10 minutes instead.
    let chunk = ChunkPos::new(0, 0);
    srv.server.overworld_mut().world.request_load(chunk);
    srv.server.overworld_mut().world.set_spawn_hold(vec![chunk]);
    srv.tick_until("composter chunk", 600_000, move |s| s.overworld().world.chunks.contains_key(&chunk));
    srv.server.overworld_mut().world.clear_spawn_hold();
    srv.cmd("setblock 3 201 0 minecraft:composter");
    srv.tick_n(2);
    let out = srv.cmd("locate poi minecraft:farmer");
    let found = parse_found(&out);
    assert_eq!(found.name, "minecraft:farmer", "{out}");
    assert_eq!((found.x, found.y, found.z), (3, None, 0), "{out}");
    assert_eq!(found.distance, 3, "{out}");

    // A POI tag: the farmer is in `#minecraft:acquirable_job_site`; the name shows the tag and the
    // found type in parentheses (`showLocateResult`, tag branch).
    let out = srv.cmd("locate poi #minecraft:acquirable_job_site");
    let found = parse_found(&out);
    assert_eq!(found.name, "#minecraft:acquirable_job_site (minecraft:farmer)", "{out}");
    assert_eq!(found.distance, 3, "{out}");

    // A POI type nothing in the world carries: `commands.locate.poi.not_found`.
    let out = srv.cmd("locate poi minecraft:nether_portal");
    assert!(out.contains("Could not find a point of interest of type \"minecraft:nether_portal\""), "{out}");

    // Biome (3D): `ServerLevel.findClosestBiome3d` returns the first sample of the spiral that is
    // in the candidate set; the distance is the 3D distance from the origin, floored.
    let out = srv.cmd("locate biome minecraft:plains");
    let found = parse_found(&out);
    assert_eq!(found.name, "minecraft:plains", "{out}");
    let y = found.y.expect("biome lines show Y");
    let d2 = (found.x - ox).pow(2) + (y - oy).pow(2) + (found.z - oz).pow(2);
    assert_eq!(found.distance, (d2 as f32).sqrt().floor() as i64, "{out}");

    // A biome tag: the name shows the tag and the found biome in parentheses.
    let out = srv.cmd("locate biome #minecraft:is_ocean");
    let found = parse_found(&out);
    assert!(found.name.starts_with("#minecraft:is_ocean ("), "{out}");
    assert!(found.name.ends_with(')'), "{out}");

    // Structure (`ChunkGenerator.findNearestMapStructure`, 100 chunks): the horizontal distance.
    // Found or not depends on the world seed; both outcomes are checked against their format.
    let out = srv.cmd("locate structure minecraft:village_plains");
    if out.starts_with("The nearest ") {
        let found = parse_found(&out);
        assert_eq!(found.name, "minecraft:village_plains", "{out}");
        assert_eq!(found.y, None, "{out}");
        let (dx, dz) = (found.x - ox, found.z - oz);
        assert_eq!(found.distance, ((dx * dx + dz * dz) as f32).sqrt().floor() as i64, "{out}");
    } else {
        assert!(
            out.contains("Could not find a structure of type \"minecraft:village_plains\" nearby"),
            "{out}"
        );
    }

    // Unknown ids: `argument.resource.not_found` for an element, `argument.resource_tag.not_found`
    // for a tag (ResourceOrTagArgument.parse).
    let out = srv.cmd("locate biome minecraft:nope");
    assert!(out.contains("Can't find element 'minecraft:nope' of type 'minecraft:worldgen/biome'"), "{out}");
    let out = srv.cmd("locate biome #minecraft:nope");
    assert!(out.contains("Can't find tag 'minecraft:nope' of type 'minecraft:worldgen/biome'"), "{out}");
}
