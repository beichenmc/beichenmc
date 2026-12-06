//! `BlockPattern` / `BlockPatternBuilder` — port of
//! `BlockPattern` and
//! `BlockPatternBuilder` (26.2).
//!
//! One matcher serves every multi-block pattern in the port: the three golem
//! patterns (`CarvedPumpkinBlock.trySpawnGolem`, `CarvedPumpkinBlock:
//! 65-107`) and the wither pattern (`WitherSkullBlock.checkSpawn`,
//! `WitherSkullBlock`).
//!
//! The pattern is matched against a level: every cell is read exactly once
//! per `matches` call and the resulting states are cached in
//! [`BlockPatternMatch`], like vanilla's `BlockInWorld` cache — callers rely
//! on the cached states after the match blocks are cleared
//! (`CarvedPumpkinBlock.replaceCopperBlockWithChest` reads the copper block
//! state from the match). `BlockInWorld`'s `loadChunks` flag is always
//! `false` at every vanilla call site, so it is omitted; a missing chunk
//! reads as air through `World::block_state`.

use std::sync::Arc;

use beichen_world::blocks::dir;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use beichen_state::level::LevelId;

/// A cell predicate — `Predicate<BlockInWorld>` in vanilla. Every call site
/// only inspects `BlockInWorld.getState()`, so the position is not passed.
pub type CellPredicate = Arc<dyn Fn(BlockState) -> bool + Send + Sync>;

/// `BlockPattern` (`BlockPattern`): the `[depth][height][width]`
/// predicate cube plus its dimensions.
pub struct BlockPattern {
    /// `pattern[forwards][down][right]`.
    cells: Vec<Vec<Vec<CellPredicate>>>,
    depth: i32,
    height: i32,
    width: i32,
}

/// `BlockPattern.BlockPatternMatch` (`BlockPattern`): the
/// matched anchor (`frontTopLeft`), the forwards/up orientation and the
/// cached `BlockInWorld` states of every cell.
pub struct BlockPatternMatch {
    anchor: BlockPos,
    forwards: u8,
    up: u8,
    width: i32,
    height: i32,
    depth: i32,
    /// `cache` states, indexed `[forwards][down][right]`.
    states: Vec<BlockState>,
}

impl BlockPatternMatch {
    /// `BlockPatternMatch.getBlock(right, down, forwards)` — the cell's
    /// position and the state read while matching.
    pub fn get_block(&self, right: i32, down: i32, forwards: i32) -> (BlockPos, BlockState) {
        let pos = translate_and_rotate(self.anchor, self.forwards, self.up, right, down, forwards);
        let idx = ((forwards * self.height + down) * self.width + right) as usize;
        (pos, self.states[idx])
    }

    /// `BlockPatternMatch.getForwards()` — the pattern's forward axis
    /// (`WitherSkullBlock`: the wither's yaw depends on it).
    pub fn forwards(&self) -> u8 {
        self.forwards
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    pub fn depth(&self) -> i32 {
        self.depth
    }
}

impl BlockPattern {
    /// `BlockPattern` constructor.
    fn new(cells: Vec<Vec<Vec<CellPredicate>>>) -> Self {
        let depth = cells.len() as i32;
        let height = if depth > 0 { cells[0].len() as i32 } else { 0 };
        let width = if height > 0 { cells[0][0].len() as i32 } else { 0 };
        Self { cells, depth, height, width }
    }

    /// `BlockPattern.matches(origin, forwards, up, cache)`
    /// (`BlockPattern`): test every cell in pattern order and
    /// return the match carrying the read states, or `None` on the first
    /// mismatch.
    pub fn matches(
        &self,
        server: &beichen_state::ServerState,
        level: LevelId,
        origin: BlockPos,
        forwards: u8,
        up: u8,
    ) -> Option<BlockPatternMatch> {
        let world = &server.level(level).world;
        let mut states = vec![BlockState::AIR; (self.width * self.height * self.depth) as usize];
        for right in 0..self.width {
            for down in 0..self.height {
                for fwd in 0..self.depth {
                    let pos = translate_and_rotate(origin, forwards, up, right, down, fwd);
                    let state = world.block_state(pos);
                    if !(self.cells[fwd as usize][down as usize][right as usize])(state) {
                        return None;
                    }
                    states[((fwd * self.height + down) * self.width + right) as usize] = state;
                }
            }
        }
        Some(BlockPatternMatch {
            anchor: origin,
            forwards,
            up,
            width: self.width,
            height: self.height,
            depth: self.depth,
            states,
        })
    }

    /// `BlockPattern.find(level, origin)` (`BlockPattern`): walk
    /// the `dist³` cube from `origin` (`dist = max(width, height, depth)`,
    /// positive octant — `BlockPos.betweenClosed(origin, origin.offset(dist-1,
    /// …))` keeps x fastest), then every legal `(forwards, up)` pair in
    /// `Direction.values()` order.
    pub fn find(
        &self,
        server: &beichen_state::ServerState,
        level: LevelId,
        origin: BlockPos,
    ) -> Option<BlockPatternMatch> {
        let dist = self.width.max(self.height).max(self.depth);
        for z in 0..dist {
            for y in 0..dist {
                for x in 0..dist {
                    let test = BlockPos::new(origin.x + x, origin.y + y, origin.z + z);
                    for forwards in dir::ALL {
                        for up in dir::ALL {
                            if up == forwards || up == dir::opposite(forwards) {
                                continue;
                            }
                            if let Some(m) = self.matches(server, level, test, forwards, up) {
                                return Some(m);
                            }
                        }
                    }
                }
            }
        }
        None
    }
}

/// `BlockPattern.translateAndRotate(origin, forwards, up, right, down,
/// forwards)` (`BlockPattern`).
fn translate_and_rotate(
    origin: BlockPos,
    forwards: u8,
    up: u8,
    right: i32,
    down: i32,
    fwd: i32,
) -> BlockPos {
    debug_assert!(forwards != up && forwards != dir::opposite(up));
    let (fx, fy, fz) = dir::step(forwards);
    let (ux, uy, uz) = dir::step(up);
    // `Vec3i.cross(up)` — `rightVector = forwardsVector.cross(upVector)`.
    let (rx, ry, rz) = (fy * uz - fz * uy, fz * ux - fx * uz, fx * uy - fy * ux);
    BlockPos::new(
        origin.x + ux * -down + rx * right + fx * fwd,
        origin.y + uy * -down + ry * right + fy * fwd,
        origin.z + uz * -down + rz * right + fz * fwd,
    )
}

/// `BlockPatternBuilder` (`BlockPatternBuilder`): aisle strings
/// (`[aisle][row][col]`, one `aisle` call per depth layer) plus the
/// per-character predicate table.
pub struct BlockPatternBuilder {
    pattern: Vec<Vec<&'static str>>,
    lookup: Vec<(char, CellPredicate)>,
    height: i32,
    width: i32,
}

impl BlockPatternBuilder {
    /// `BlockPatternBuilder.start()`. `' '` is always-true
    /// .
    pub fn start() -> Self {
        Self {
            pattern: Vec::new(),
            lookup: vec![(' ', Arc::new(|_| true))],
            height: 0,
            width: 0,
        }
    }

    /// `BlockPatternBuilder.aisle(String...)`.
    pub fn aisle(mut self, aisle: &[&'static str]) -> Self {
        assert!(!aisle.is_empty() && !aisle[0].is_empty(), "Empty pattern for aisle");
        if self.pattern.is_empty() {
            self.height = aisle.len() as i32;
            self.width = aisle[0].len() as i32;
        }
        assert_eq!(
            aisle.len() as i32, self.height,
            "Expected aisle with height of {}, but was given one with a height of {}",
            self.height, aisle.len()
        );
        for row in aisle {
            assert_eq!(
                row.len() as i32, self.width,
                "Not all rows in the given aisle are the correct width (expected {}, found {})",
                self.width, row.len()
            );
        }
        self.pattern.push(aisle.to_vec());
        self
    }

    /// `BlockPatternBuilder.where(char, predicate)`.
    pub fn where_char(mut self, c: char, predicate: CellPredicate) -> Self {
        match self.lookup.iter_mut().find(|(k, _)| *k == c) {
            Some((_, slot)) => *slot = predicate,
            None => self.lookup.push((c, predicate)),
        }
        self
    }

    /// `BlockPatternBuilder.build()` — every character used by an
    /// aisle must have a predicate.
    pub fn build(self) -> BlockPattern {
        let mut cells: Vec<Vec<Vec<CellPredicate>>> = Vec::with_capacity(self.pattern.len());
        for aisle in &self.pattern {
            let mut rows: Vec<Vec<CellPredicate>> = Vec::with_capacity(self.height as usize);
            for row in aisle {
                let mut cols: Vec<CellPredicate> = Vec::with_capacity(self.width as usize);
                for c in row.chars() {
                    let Some((_, pred)) = self.lookup.iter().find(|(k, _)| *k == c) else {
                        panic!("Predicates for character(s) {c} are missing");
                    };
                    cols.push(Arc::clone(pred));
                }
                rows.push(cols);
            }
            cells.push(rows);
        }
        BlockPattern::new(cells)
    }
}
