//! The dragon's 24-node flight ring and its A* wrapper — the port of
//! `EnderDragon.findClosestNode`/`findPath`/`reconstructPath`
//! (`EnderDragon`) over the port's `Level`/`World`.
//!
//! The graph is a fixed 24-node ring built once from the End heightmap and
//! cached on the dragon (`EnderDragon.nodes`, `nodeAdjacency`); node
//! positions are `Option` here because a node's column can sit in a chunk
//! that is not resident in the port (vanilla force-loads the arena — the
//! port skips a node until its chunk is loaded and only caches the ring once
//! every node resolved).
//!
//! Constant speed/no-smoothing A* details are ported verbatim: `Node.g/h/f`,
//! the `BinaryHeap` open set (`mc_ai::pathfinder`), the adjacency bitmasks
//! and the `minimumNodeIndex` gate that skips the inner 12 nodes while no
//! crystals are alive.

use mc_ai::mth::floor_f32;
use mc_ai::pathfinder::{BinaryHeap, Node};
use mc_data::math::ChunkPos;
use mc_world::heightmap::HeightmapKind;

use beichen_player::entity::dragon::DragonData;
use beichen_state::level::LevelId;

/// `EnderDragon.nodeAdjacency` (`EnderDragon`) — one 24-bit
/// mask per node.
const NODE_ADJACENCY: [i32; 24] = [
    6146, 8197, 8202, 16404, 32808, 32848, 65696, 131392, 131712, 263424, 526848, 525313, 1581057,
    3166214, 2138120, 6373424, 4358208, 12910976, 9044480, 9706496, 15216640, 13688832, 11763712,
    8257536,
];

/// `Mth.cos(float)`.
#[inline]
fn mth_cos(v: f32) -> f32 {
    mc_rules::mth::cos(f64::from(v))
}

/// `Mth.sin(float)`.
#[inline]
fn mth_sin(v: f32) -> f32 {
    mc_rules::mth::sin(f64::from(v))
}

/// The `(x, z, yAdjustment)` triple of ring node `i`
/// (`EnderDragon`).
fn ring_node(i: i32) -> (i32, i32, i32) {
    let mut multiplier = i;
    let (radius, step, y_adjustment) = if i < 12 {
        (60.0f32, 0.2617994f32, 5)
    } else if i < 20 {
        multiplier -= 12;
        (40.0f32, 0.3926991f32, 15)
    } else {
        multiplier -= 20;
        (20.0f32, 0.7853982f32, 5)
    };
    let angle = 2.0f32 * (-std::f32::consts::PI + step * multiplier as f32);
    let x = floor_f32(radius * mth_cos(angle));
    let z = floor_f32(radius * mth_sin(angle));
    (x, z, y_adjustment)
}

/// `Level.getHeightmapPos(MOTION_BLOCKING_NO_LEAVES, pos).getY()` — `None`
/// while the column's chunk is not resident (the port's residency gate; the
/// vanilla fight keeps the arena loaded).
fn heightmap_no_leaves_y(server: &beichen_state::ServerState, level: LevelId, x: i32, z: i32) -> Option<i32> {
    let world = &server.level(level).world;
    let cp = ChunkPos::new(x >> 4, z >> 4);
    let lc = world.chunk(cp)?;
    let hm = HeightmapKind::MotionBlockingNoLeaves as usize;
    Some(lc.chunk.heightmaps[hm].first_available((x & 15) as usize, (z & 15) as usize))
}

/// Build the 24-node flight ring, falling back to `base_y + y_adjustment` for
/// any column whose chunk is not yet resident (where `base_y` is the center
/// podium heightmap clamped to at least 73). Returns `(nodes, all_resident)` so
/// callers can cache permanently only once all 24 columns resolve from loaded
/// chunks while still allowing pathing and perching in the meantime.
fn build_nodes(server: &beichen_state::ServerState, level: LevelId) -> ([Option<[i32; 3]>; 24], bool) {
    let fallback_y = heightmap_no_leaves_y(server, level, 0, 0).unwrap_or(73).max(73);
    let mut nodes = [None; 24];
    let mut all_resident = true;
    for (i, slot) in nodes.iter_mut().enumerate() {
        let (x, z, y_adjustment) = ring_node(i as i32);
        let y = match heightmap_no_leaves_y(server, level, x, z) {
            Some(h) => h,
            None => {
                all_resident = false;
                fallback_y
            }
        };
        *slot = Some([x, y.max(73) + y_adjustment, z]);
    }
    (nodes, all_resident)
}

/// `EnderDragon.findClosestNode()` (`EnderDragon`): resolve the
/// ring (cached) and pick the nearest node to the dragon's feet position.
pub fn find_closest_node(server: &mut beichen_state::ServerState, eid: i32) -> i32 {
    let Some((level, feet)) = dragon_level_feet(server, eid) else {
        return 0;
    };
    find_closest_node_at(server, eid, level, feet.x, feet.y, feet.z)
}

/// `EnderDragon.findClosestNode(tX, tY, tZ)` (`EnderDragon`).
pub fn find_closest_node_at(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: LevelId,
    t_x: f64,
    t_y: f64,
    t_z: f64,
) -> i32 {
    let start_index = if alive_crystals_no_dragon(server, eid) == 0 { 12 } else { 0 };
    // Resolve the ring once all 24 ring columns are resident; while some outer
    // columns are unloaded, use the fallback height without latching `built`.
    let resolved = with_nodes(server, eid, |nodes, built| {
        if *built {
            return Some(nodes.clone());
        }
        None
    })
    .flatten();
    let nodes = match resolved {
        Some(n) => n,
        None => {
            let (n, all_resident) = build_nodes(server, level);
            with_nodes(server, eid, |slot, built| {
                *slot = n;
                *built = all_resident;
            });
            n
        }
    };
    let cx = floor_f64_i32(t_x);
    let cy = floor_f64_i32(t_y);
    let cz = floor_f64_i32(t_z);
    let mut closest_dist = f32::MAX;
    let mut closest_index = start_index;
    for (i, node) in nodes.iter().enumerate().skip(start_index as usize) {
        let Some(n) = node else { continue };
        let dx = (n[0] - cx) as f32;
        let dy = (n[1] - cy) as f32;
        let dz = (n[2] - cz) as f32;
        let dist = dx * dx + dy * dy + dz * dz;
        if dist < closest_dist {
            closest_dist = dist;
            closest_index = i as i32;
        }
    }
    closest_index
}

/// `Mth.floor(double)`.
#[inline]
fn floor_f64_i32(v: f64) -> i32 {
    v.floor() as i32
}

/// `EnderDragon.findPath(startIndex, endIndex, finalNode)`
/// (`EnderDragon`) — `None` when the search cannot improve on
/// the start node (vanilla returns `null`).
pub fn find_path(
    server: &mut beichen_state::ServerState,
    eid: i32,
    start_index: i32,
    end_index: i32,
    final_node: Option<[i32; 3]>,
) -> Option<Vec<[i32; 3]>> {
    let level = server.entity_level(eid);
    let resolved = with_nodes(server, eid, |nodes, built| {
        if *built {
            Some(nodes.clone())
        } else {
            None
        }
    })
    .flatten();
    let ring = match resolved {
        Some(n) => n,
        None => {
            let (n, all_resident) = build_nodes(server, level);
            with_nodes(server, eid, |slot, built| {
                *slot = n;
                *built = all_resident;
            });
            n
        }
    };
    // Scratch `Node` table over the ring (`EnderDragon` resets
    // closed/f/g/h/cameFrom/heapIdx on every node).
    let mut nodes: Vec<Node> = Vec::with_capacity(24);
    for n in ring.iter() {
        let Some([x, y, z]) = *n else {
            // Unresolved column: a `Node` that is never reachable — park it
            // off the graph by a hash-unique position.
            nodes.push(Node::new(i32::MIN, i32::MIN, i32::MIN));
            continue;
        };
        nodes.push(Node::new(x, y, z));
    }
    let start = start_index as usize;
    let end = end_index as usize;
    if start >= nodes.len() || end >= nodes.len() {
        return None;
    }
    // Port-only guard: an unresolved column cannot take part in a path
    // (vanilla's arena is force-loaded, so every node always exists).
    if ring[start].is_none() || ring[end].is_none() {
        return None;
    }
    let mut heap = BinaryHeap::new();
    nodes[start].g = 0.0;
    nodes[start].h = nodes[start].distance_to(&nodes[end]);
    nodes[start].f = nodes[start].h;
    heap.clear();
    heap.insert(&mut nodes, start);
    let mut closest = start;
    let minimum_node_index = if alive_crystals_no_dragon(server, eid) == 0 { 12 } else { 0 };

    while !heap.is_empty() {
        let open_idx = heap.pop(&mut nodes);
        if nodes[open_idx] == nodes[end] {
            let mut path = reconstruct_path(&nodes, open_idx);
            if let Some(fin) = final_node {
                path.push(fin);
            }
            return Some(path);
        }
        if nodes[open_idx].distance_to(&nodes[end])
            < nodes[closest].distance_to(&nodes[end])
        {
            closest = open_idx;
        }
        nodes[open_idx].closed = true;
        let x_index = open_idx;
        for i in (minimum_node_index as usize)..24 {
            if (NODE_ADJACENCY[x_index] & (1 << i)) <= 0 {
                continue;
            }
            if nodes[i].x == i32::MIN && nodes[i].y == i32::MIN && nodes[i].z == i32::MIN {
                continue; // unresolved column (port-only)
            }
            if nodes[i].closed {
                continue;
            }
            let tentative = nodes[open_idx].g + nodes[open_idx].distance_to(&nodes[i]);
            if !nodes[i].in_open_set() || tentative < nodes[i].g {
                nodes[i].set_came_from(Some(open_idx));
                nodes[i].g = tentative;
                nodes[i].h = nodes[i].distance_to(&nodes[end]);
                if nodes[i].in_open_set() {
                    let cost = nodes[i].g + nodes[i].h;
                    heap.change_cost(&mut nodes, i, cost);
                } else {
                    nodes[i].f = nodes[i].g + nodes[i].h;
                    heap.insert(&mut nodes, i);
                }
            }
        }
    }

    if closest == start {
        return None;
    }
    let mut path = reconstruct_path(&nodes, closest);
    if let Some(fin) = final_node {
        path.push(fin);
    }
    Some(path)
}

/// `EnderDragon.reconstructPath(from, to)` (`EnderDragon`).
fn reconstruct_path(nodes: &[Node], to: usize) -> Vec<[i32; 3]> {
    let mut path = vec![[nodes[to].x, nodes[to].y, nodes[to].z]];
    let mut node = to;
    while let Some(prev) = nodes[node].came_from() {
        node = prev;
        path.insert(0, [nodes[node].x, nodes[node].y, nodes[node].z]);
    }
    path
}

/// `(level, feet)` of the dragon.
fn dragon_level_feet(server: &beichen_state::ServerState, eid: i32) -> Option<(LevelId, mc_data::math::Vec3)> {
    let e = server.entity_of(eid)?;
    Some((e.level, e.feet_pos()))
}

/// `dragon.getDragonFight() == null ? 0 : dragonFight.aliveCrystals()`.
fn alive_crystals_no_dragon(server: &beichen_state::ServerState, eid: i32) -> i32 {
    crate::mobs::dragon::dragon_alive_crystals(server, eid)
}

/// Read/write the cached ring on the dragon's phase state.
fn with_nodes<R>(
    server: &mut beichen_state::ServerState,
    eid: i32,
    f: impl FnOnce(&mut [Option<[i32; 3]>; 24], &mut bool) -> R,
) -> Option<R> {
    let level = server.entity_level(eid);
    let e = server.level_mut(level).entities.get_mut(eid)?;
    let beichen_player::entity::store::EntData::Dragon(d) = &mut e.data else {
        return None;
    };
    let DragonData { phase_state, .. } = &mut **d;
    Some(f(&mut phase_state.nodes, &mut phase_state.nodes_built))
}
