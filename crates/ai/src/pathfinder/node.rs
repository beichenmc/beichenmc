//! `Node`, `Target`, `BinaryHeap`, `Path`.
//! Vanilla `{Node,Target,BinaryHeap,Path}`.

use mc_data::math::{BlockPos, Vec3};

use super::PathType;

/// `Node`.
#[derive(Clone, Debug)]
pub struct Node {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    hash: i32,
    pub heap_idx: i32,
    pub g: f32,
    pub h: f32,
    pub f: f32,
    pub came_from: Option<usize>,
    pub closed: bool,
    pub walked_distance: f32,
    pub cost_malus: f32,
    pub path_type: PathType,
}

impl Node {
    pub fn new(x: i32, y: i32, z: i32) -> Self {
        Self {
            x,
            y,
            z,
            hash: create_hash(x, y, z),
            heap_idx: -1,
            g: 0.0,
            h: 0.0,
            f: 0.0,
            came_from: None,
            closed: false,
            walked_distance: 0.0,
            cost_malus: 0.0,
            path_type: PathType::Blocked,
        }
    }

    pub fn hash_key(&self) -> i32 {
        self.hash
    }

    /// `Node.createHash` — `Node`.
    pub fn create_hash(x: i32, y: i32, z: i32) -> i32 {
        create_hash(x, y, z)
    }

    /// `Node.distanceTo` — `Node`.
    pub fn distance_to(&self, to: &Node) -> f32 {
        let xd = (to.x - self.x) as f32;
        let yd = (to.y - self.y) as f32;
        let zd = (to.z - self.z) as f32;
        crate::mth::sqrt(xd * xd + yd * yd + zd * zd)
    }

    pub fn distance_to_pos(&self, pos: BlockPos) -> f32 {
        let xd = (pos.x - self.x) as f32;
        let yd = (pos.y - self.y) as f32;
        let zd = (pos.z - self.z) as f32;
        crate::mth::sqrt(xd * xd + yd * yd + zd * zd)
    }

    /// `Node.distanceManhattan` — `Node`.
    pub fn distance_manhattan(&self, to: &Node) -> f32 {
        ((to.x - self.x).abs() + (to.y - self.y).abs() + (to.z - self.z).abs()) as f32
    }

    pub fn distance_manhattan_pos(&self, pos: BlockPos) -> f32 {
        ((pos.x - self.x).abs() + (pos.y - self.y).abs() + (pos.z - self.z).abs()) as f32
    }

    pub fn as_block_pos(&self) -> BlockPos {
        BlockPos::new(self.x, self.y, self.z)
    }

    pub fn in_open_set(&self) -> bool {
        self.heap_idx >= 0
    }

    /// `Path.getEntityPosAtNode` — `Path`.
    pub fn entity_pos(&self, bb_width: f32) -> Vec3 {
        let off = (bb_width as f64 + 1.0).floor() as i32 as f64 * 0.5;
        Vec3::new(self.x as f64 + off, self.y as f64, self.z as f64 + off)
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.x == other.x && self.y == other.y && self.z == other.z
    }
}

impl Eq for Node {}

/// `Node.createHash` — `Node`.
pub fn create_hash(x: i32, y: i32, z: i32) -> i32 {
    (y & 0xFF)
        | (x & 32767) << 8
        | (z & 32767) << 24
        | if x < 0 { i32::MIN } else { 0 }
        | if z < 0 { 32768 } else { 0 }
}

/// `Target`.
#[derive(Clone, Debug)]
pub struct Target {
    pub node: Node,
    pub best_heuristic: f32,
    pub best_node: Option<usize>,
    pub reached: bool,
    /// Original `BlockPos` this target was built from (`PathFinder.findPath` map).
    pub origin: BlockPos,
}

impl Target {
    pub fn from_node(node: Node, origin: BlockPos) -> Self {
        Self {
            node,
            best_heuristic: f32::MAX,
            best_node: None,
            reached: false,
            origin,
        }
    }

    /// `Target.updateBest` — `Target`.
    pub fn update_best(&mut self, heuristic: f32, node_idx: usize) {
        if heuristic < self.best_heuristic {
            self.best_heuristic = heuristic;
            self.best_node = Some(node_idx);
        }
    }
}

/// `BinaryHeap`.
pub struct BinaryHeap {
    heap: Vec<usize>,
}

impl BinaryHeap {
    pub fn new() -> Self {
        Self {
            heap: Vec::with_capacity(128),
        }
    }

    pub fn clear(&mut self) {
        self.heap.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    pub fn size(&self) -> usize {
        self.heap.len()
    }

    /// `BinaryHeap.insert` — `BinaryHeap`.
    pub fn insert(&mut self, nodes: &mut [Node], idx: usize) {
        if nodes[idx].heap_idx >= 0 {
            panic!("OW KNOWS!");
        }
        let pos = self.heap.len();
        self.heap.push(idx);
        nodes[idx].heap_idx = pos as i32;
        self.up_heap(nodes, pos);
    }

    /// `BinaryHeap.pop` — `BinaryHeap`.
    pub fn pop(&mut self, nodes: &mut [Node]) -> usize {
        let popped = self.heap[0];
        let last = self.heap.pop().unwrap();
        if !self.heap.is_empty() {
            self.heap[0] = last;
            nodes[last].heap_idx = 0;
            self.down_heap(nodes, 0);
        }
        nodes[popped].heap_idx = -1;
        popped
    }

    /// `BinaryHeap.changeCost` — `BinaryHeap`.
    pub fn change_cost(&mut self, nodes: &mut [Node], idx: usize, new_cost: f32) {
        let old = nodes[idx].f;
        nodes[idx].f = new_cost;
        let heap_idx = nodes[idx].heap_idx as usize;
        if new_cost < old {
            self.up_heap(nodes, heap_idx);
        } else {
            self.down_heap(nodes, heap_idx);
        }
    }

    fn up_heap(&mut self, nodes: &mut [Node], mut idx: usize) {
        let node = self.heap[idx];
        let cost = nodes[node].f;
        while idx > 0 {
            let parent_idx = (idx - 1) >> 1;
            let parent = self.heap[parent_idx];
            if !(cost < nodes[parent].f) {
                break;
            }
            self.heap[idx] = parent;
            nodes[parent].heap_idx = idx as i32;
            idx = parent_idx;
        }
        self.heap[idx] = node;
        nodes[node].heap_idx = idx as i32;
    }

    fn down_heap(&mut self, nodes: &mut [Node], mut idx: usize) {
        let node = self.heap[idx];
        let cost = nodes[node].f;
        loop {
            let left_idx = 1 + (idx << 1);
            let right_idx = left_idx + 1;
            if left_idx >= self.heap.len() {
                break;
            }
            let left = self.heap[left_idx];
            let left_cost = nodes[left].f;
            let (right_node, right_cost) = if right_idx >= self.heap.len() {
                (None, f32::INFINITY)
            } else {
                let r = self.heap[right_idx];
                (Some(r), nodes[r].f)
            };
            if left_cost < right_cost {
                if !(left_cost < cost) {
                    break;
                }
                self.heap[idx] = left;
                nodes[left].heap_idx = idx as i32;
                idx = left_idx;
            } else {
                if !(right_cost < cost) {
                    break;
                }
                let r = right_node.unwrap();
                self.heap[idx] = r;
                nodes[r].heap_idx = idx as i32;
                idx = right_idx;
            }
        }
        self.heap[idx] = node;
        nodes[node].heap_idx = idx as i32;
    }
}

impl Default for BinaryHeap {
    fn default() -> Self {
        Self::new()
    }
}

/// `Path`.
#[derive(Clone, Debug)]
pub struct Path {
    pub nodes: Vec<Node>,
    pub next_node_index: usize,
    pub target: BlockPos,
    pub dist_to_target: f32,
    pub reached: bool,
}

impl Path {
    pub fn new(nodes: Vec<Node>, target: BlockPos, reached: bool) -> Self {
        let dist = if nodes.is_empty() {
            f32::MAX
        } else {
            nodes[nodes.len() - 1].distance_manhattan_pos(target)
        };
        Self {
            nodes,
            next_node_index: 0,
            target,
            dist_to_target: dist,
            reached,
        }
    }

    pub fn advance(&mut self) {
        self.next_node_index += 1;
    }

    pub fn is_done(&self) -> bool {
        self.next_node_index >= self.nodes.len()
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// `Path.getNextNodeIndex()` — `Path`.
    pub fn next_node_index(&self) -> usize {
        self.next_node_index
    }

    /// `Path.getNodePos(int)` — `Path`.
    pub fn node_pos(&self, index: usize) -> BlockPos {
        self.nodes[index].as_block_pos()
    }

    /// `Path.getNextNode()` — `Path`.
    pub fn next_node(&self) -> &Node {
        &self.nodes[self.next_node_index]
    }

    /// `Path.getNextEntityPos(Entity)` — `Path`.
    pub fn next_entity_pos(&self, mob: &crate::world::PathMob) -> Vec3 {
        self.nodes[self.next_node_index].entity_pos(mob.bb_width)
    }

    /// `Path.truncateNodes(int)` — `Path`.
    pub fn truncate_nodes(&mut self, index: usize) {
        if self.nodes.len() > index {
            self.nodes.truncate(index);
        }
    }

    /// `Path.replaceNode(int, Node)` — `Path`.
    pub fn replace_node(&mut self, index: usize, node: Node) {
        self.nodes[index] = node;
    }

    pub fn get_node(&self, i: usize) -> &Node {
        &self.nodes[i]
    }

    pub fn end_node(&self) -> Option<&Node> {
        self.nodes.last()
    }

    pub fn next_node_pos(&self) -> BlockPos {
        self.nodes[self.next_node_index].as_block_pos()
    }

    pub fn can_reach(&self) -> bool {
        self.reached
    }

    pub fn same_as(&self, other: Option<&Path>) -> bool {
        match other {
            Some(p) => self.nodes == p.nodes,
            None => false,
        }
    }

    pub fn node_coords(&self) -> Vec<(i32, i32, i32)> {
        self.nodes.iter().map(|n| (n.x, n.y, n.z)).collect()
    }
}
