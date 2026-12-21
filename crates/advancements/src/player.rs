//! `PlayerAdvancements` (`server/PlayerAdvancements`, 26.2): one player's progress over
//! the vanilla tree — award and revoke, the dirty set that becomes `ClientboundUpdateAdvancements`,
//! the selected tab, and the save file.
//!
//! The tree is passed to every method (it is the shared, immutable vanilla tree); nodes are
//! addressed by their arena index. Rewards, chat announcements, the advancement event and the
//! packet encoding are the server's job: this type reports what changed.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use rustc_hash::FxHashMap;
use serde_json::{Map, Value};

use crate::model::ParseError;
use crate::progress::AdvancementProgress;
use crate::tree::AdvancementTree;
use crate::triggers::{TriggerInstance, TriggerKind};
use crate::visibility::{Rule, evaluate_visibility_with_stack};

/// `AdvancementsRenameFix`'s schema (`DataFixers`): a progress file below this still
/// carries the pre-rename stonecutter recipe advancement ids.
const KEY_ADVANCEMENT_RENAMES: i32 = 4769;

/// `StonecutterRecipeRenameFix.ADVANCEMENT_RENAMES` (`StonecutterRecipeRenameFix`), the
/// map `AdvancementsRenameFix` applies to every key of the save (`DataFixers`).
const ADVANCEMENT_RENAMES: [(&str, &str); 11] = [
    ("minecraft:recipes/building_blocks/chiseled_stone_bricks_stone_from_stonecutting", "minecraft:recipes/building_blocks/chiseled_stone_bricks_from_stone_stonecutting"),
    ("minecraft:recipes/building_blocks/end_stone_brick_slab_from_end_stone_brick_stonecutting", "minecraft:recipes/building_blocks/end_stone_brick_slab_from_end_stone_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/end_stone_brick_stairs_from_end_stone_brick_stonecutting", "minecraft:recipes/building_blocks/end_stone_brick_stairs_from_end_stone_bricks_stonecutting"),
    ("minecraft:recipes/decorations/end_stone_brick_wall_from_end_stone_brick_stonecutting", "minecraft:recipes/decorations/end_stone_brick_wall_from_end_stone_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/mossy_stone_brick_slab_from_mossy_stone_brick_stonecutting", "minecraft:recipes/building_blocks/mossy_stone_brick_slab_from_mossy_stone_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/mossy_stone_brick_stairs_from_mossy_stone_brick_stonecutting", "minecraft:recipes/building_blocks/mossy_stone_brick_stairs_from_mossy_stone_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/mossy_stone_brick_wall_from_mossy_stone_brick_stonecutting", "minecraft:recipes/decorations/mossy_stone_brick_wall_from_mossy_stone_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/prismarine_brick_slab_from_prismarine_stonecutting", "minecraft:recipes/building_blocks/prismarine_brick_slab_from_prismarine_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/prismarine_brick_stairs_from_prismarine_stonecutting", "minecraft:recipes/building_blocks/prismarine_brick_stairs_from_prismarine_bricks_stonecutting"),
    ("minecraft:recipes/building_blocks/quartz_slab_from_stonecutting", "minecraft:recipes/building_blocks/quartz_slab_from_quartz_block_stonecutting"),
    ("minecraft:recipes/decorations/stone_brick_walls_from_stone_stonecutting", "minecraft:recipes/decorations/stone_brick_wall_from_stone_stonecutting"),
];

/// `createRenamer(ADVANCEMENT_RENAMES)` (`DataFixers`): an id not in the map is returned
/// unchanged (`ImmutableMap.getOrDefault`).
fn rename_advancement_id(id: &str) -> &str {
    ADVANCEMENT_RENAMES
        .iter()
        .find(|entry| entry.0 == id)
        .map(|entry| entry.1)
        .unwrap_or(id)
}

/// Result of [`PlayerAdvancements::award`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwardOutcome {
    /// The criterion was not done and is now (`PlayerAdvancements.award` returns `true`).
    pub granted: bool,
    /// The advancement went from not done to done with this grant: rewards, the chat
    /// announcement and the advancement event fire on this edge only.
    pub completed: bool,
}

/// The delta `ClientboundUpdateAdvancementsPacket` carries (`PlayerAdvancements.flushDirty`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdvancementUpdate {
    /// `isFirstPacket`: the client must drop its previous set.
    pub reset: bool,
    /// Tree indices that became visible, in id order.
    pub added: Vec<usize>,
    /// Ids that became hidden, in id order.
    pub removed: Vec<String>,
    /// `(id, progress)` for visible advancements whose progress changed, in id order.
    pub progress: Vec<(String, AdvancementProgress)>,
    /// `showAdvancements` flag of the packet.
    pub show_advancements: bool,
}

#[derive(Debug, Clone)]
struct BitSet {
    words: Box<[u64]>,
}

impl BitSet {
    fn new(bits: usize) -> Self {
        Self {
            words: vec![0u64; bits.div_ceil(64)].into_boxed_slice(),
        }
    }

    #[inline]
    fn get(&self, bit: usize) -> bool {
        let word = bit >> 6;
        self.words
            .get(word)
            .is_some_and(|&w| (w & (1u64 << (bit & 63))) != 0)
    }

    #[inline]
    fn set(&mut self, bit: usize, value: bool) {
        let word = bit >> 6;
        let mask = 1u64 << (bit & 63);
        if value {
            self.words[word] |= mask;
        } else {
            self.words[word] &= !mask;
        }
    }
}

#[derive(Debug)]
pub struct PlayerAdvancements {
    /// Sparse progress map keyed by `AdvancementTree` node index (`PlayerAdvancements.progress`).
    /// Untouched advancements occupy zero bytes.
    progress: FxHashMap<u32, AdvancementProgress>,
    /// Compact bitset of completed advancements, indexed by tree node index.
    done_advs: BitSet,
    /// Compact bitset of completed criteria across the tree (`tree.criterion_bit(idx, ord)`).
    done_criteria: BitSet,
    /// Compact bitset of client-visible advancements (`PlayerAdvancements.visible`).
    visible: BitSet,
    /// Dense indices whose progress must be sent (`progressChanged`), deduplicated by `progress_changed_mask`.
    progress_changed: Vec<u32>,
    /// Compact deduplication bitset for `progress_changed`, indexed by node index.
    progress_changed_mask: BitSet,
    /// O(1) per-trigger-kind open listener counts, derived from `tree.default_listener_counts()`
    /// and updated incrementally on criterion grant/revoke.
    open_counts: [u32; TriggerKind::COUNT],
    /// Shared id → node index map from `AdvancementTree` for string-keyed queries (`progress`, `is_visible`).
    id_index: Arc<HashMap<String, usize>>,
    /// Reusable scratch buffer for `update_tree_visibility` verdicts (zero per-call allocation).
    verdicts_buf: Vec<(usize, bool)>,
    /// Reusable scratch stack for `evaluate_visibility_with_stack`.
    vis_stack_buf: Vec<Rule>,
    /// Roots whose visibility must be re-evaluated (`rootsToUpdate`, tree indices).
    roots_to_update: BTreeSet<usize>,
    /// `isFirstPacket`: the next flush is a reset.
    is_first_packet: bool,
    /// `lastSelectedTab`: a root id the client has open.
    last_selected_tab: Option<String>,
}

impl PlayerAdvancements {
    /// `new PlayerAdvancements(...)` with no save file: nothing started, the first flush is a
    /// reset, and every open criterion of the tree is listened for via the tree's shared
    /// immutable listener tables (O(1) join allocation, ~1.1 KiB per player).
    pub fn new(tree: &AdvancementTree) -> Self {
        let len = tree.len();
        PlayerAdvancements {
            progress: FxHashMap::default(),
            done_advs: BitSet::new(len),
            done_criteria: BitSet::new(tree.total_criteria()),
            visible: BitSet::new(len),
            progress_changed: Vec::new(),
            progress_changed_mask: BitSet::new(len),
            open_counts: tree.default_listener_counts(),
            id_index: tree.id_index(),
            verdicts_buf: Vec::new(),
            vis_stack_buf: Vec::new(),
            roots_to_update: BTreeSet::new(),
            is_first_packet: true,
            last_selected_tab: None,
        }
    }

    #[inline]
    fn mark_progress_changed(&mut self, idx: usize) {
        if !self.progress_changed_mask.get(idx) {
            self.progress_changed_mask.set(idx, true);
            self.progress_changed.push(idx as u32);
        }
    }

    /// `PlayerAdvancements.registerListeners` / `unregisterListeners` for one advancement: sync
    /// the compact `done_advs` / `done_criteria` bitsets and `open_counts` against `progress[idx]`.
    fn sync_listeners(&mut self, tree: &AdvancementTree, idx: usize) {
        let n = tree.node(idx);
        let progress = self.progress.get(&(idx as u32));
        let old_adv_done = self.done_advs.get(idx);
        let new_adv_done = progress.is_some_and(|p| p.is_done(&n.advancement.requirements));
        if new_adv_done != old_adv_done {
            self.done_advs.set(idx, new_adv_done);
        }
        for (ord, (name, inst)) in n.triggers.iter().enumerate() {
            let bit = tree.criterion_bit(idx, ord);
            let old_crit_done = self.done_criteria.get(bit);
            let new_crit_done = progress.is_some_and(|p| p.is_criterion_done(name));
            if new_crit_done != old_crit_done {
                self.done_criteria.set(bit, new_crit_done);
            }
            if inst.kind.is_listened() {
                let was_open = !old_adv_done && !old_crit_done;
                let now_open = !new_adv_done && !new_crit_done;
                match (was_open, now_open) {
                    (true, false) => self.open_counts[inst.kind.index()] -= 1,
                    (false, true) => self.open_counts[inst.kind.index()] += 1,
                    _ => {}
                }
            }
        }
    }

    /// Open criteria of `kind` for this player (the O(1) fast path before any predicate runs).
    #[inline]
    pub fn listener_count(&self, kind: TriggerKind) -> usize {
        self.open_counts[kind.index()] as usize
    }

    /// `SimpleCriterionTrigger.trigger`: the open criteria of `kind` whose trigger accepts the
    /// event. The caller awards them (`award`), as vanilla does for `matchedConditions`.
    pub fn matching<'t>(
        &self,
        tree: &'t AdvancementTree,
        kind: TriggerKind,
        mut accepts: impl FnMut(&TriggerInstance) -> bool,
    ) -> Vec<(usize, &'t str)> {
        if self.open_counts[kind.index()] == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &(idx, ord) in tree.default_listeners(kind) {
            let idx = idx as usize;
            let ord = ord as usize;
            if self.done_advs.get(idx) || self.done_criteria.get(tree.criterion_bit(idx, ord)) {
                continue;
            }
            let (name, inst) = &tree.node(idx).triggers[ord];
            if accepts(inst) {
                out.push((idx, name.as_str()));
            }
        }
        out
    }

    /// Like [`Self::matching`], but candidates that the recipe id rejects never
    /// reach the predicate callback. `SimpleCriterionTrigger.trigger` tests
    /// the recipe matcher before the player predicate
    /// (`SimpleCriterionTrigger`).
    pub fn matching_recipe<'t>(
        &self,
        tree: &'t AdvancementTree,
        recipe: &str,
        mut accepts: impl FnMut(&TriggerInstance) -> bool,
    ) -> Vec<(usize, &'t str)> {
        if self.open_counts[TriggerKind::RecipeUnlocked.index()] == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let tag_rows = tree.recipe_tag_listeners();
        for &(idx, ord) in tree.recipe_listeners(recipe) {
            if self.done_advs.get(idx) || self.done_criteria.get(tree.criterion_bit(idx, ord)) {
                continue;
            }
            let (name, inst) = &tree.node(idx).triggers[ord];
            if accepts(inst) {
                out.push((idx, name.as_str()));
            }
        }
        if !tag_rows.is_empty() {
            for &(idx, ord) in tag_rows {
                if self.done_advs.get(idx) || self.done_criteria.get(tree.criterion_bit(idx, ord)) {
                    continue;
                }
                let (name, inst) = &tree.node(idx).triggers[ord];
                if !out.iter().any(|&(i, n)| i == idx && n == name.as_str()) && accepts(inst) {
                    out.push((idx, name.as_str()));
                }
            }
        }
        out
    }

    /// `PlayerAdvancements.load` → `applyFrom`: `AdvancementsRenameFix` (4769) runs on the file's
    /// `DataVersion`, and any unknown ids are ignored (vanilla drops advancements it no longer has).
    /// Visibility is marked for every loaded advancement's tab.
    pub fn from_save(tree: &AdvancementTree, data: &Value) -> Result<Self, ParseError> {
        let o = data.as_object().ok_or_else(|| ParseError("advancement save must be an object".into()))?;
        let mut pa = Self::new(tree);
        // `DataFixTypes.ADVANCEMENTS.wrapCodec(..., 1343)` (`PlayerAdvancements`): a file
        // with no `DataVersion` is read as 1343, so the renames run. A current file (>= 4769) is
        // read exactly as stored, as before.
        let version = o.get("DataVersion").and_then(Value::as_i64).unwrap_or(1343) as i32;
        for (id, v) in o {
            if id == "DataVersion" {
                continue;
            }
            let id = if version < KEY_ADVANCEMENT_RENAMES {
                rename_advancement_id(id)
            } else {
                id.as_str()
            };
            let Some(idx) = tree.index_of(id) else { continue };
            let mut progress =
                AdvancementProgress::from_json(v).map_err(|e| ParseError(format!("{id}: {e}")))?;
            progress.update(&tree.node(idx).advancement.requirements);
            pa.progress.insert(idx as u32, progress);
            pa.mark_progress_changed(idx);
            pa.roots_to_update.insert(tree.root_of(idx));
            pa.sync_listeners(tree, idx);
        }
        Ok(pa)
    }

    /// `PlayerAdvancements.save` → `asData`: every progress with at least one obtained criterion,
    /// plus `DataVersion` (`DataFixTypes.wrapCodec`, which writes the current version).
    pub fn to_save(&self, tree: &AdvancementTree, data_version: i32) -> Value {
        let mut o = Map::new();
        o.insert("DataVersion".into(), Value::from(data_version));
        let mut keys: Vec<u32> = self.progress.keys().copied().collect();
        keys.sort_unstable();
        for idx in keys {
            let p = &self.progress[&idx];
            if !p.has_progress() {
                continue;
            }
            let n = tree.node(idx as usize);
            let done = p.is_done(&n.advancement.requirements);
            o.insert(n.id.clone(), p.to_json(done));
        }
        Value::Object(o)
    }

    /// Progress already started for `id` (`getOrStartProgress` without starting).
    pub fn progress(&self, id: &str) -> Option<&AdvancementProgress> {
        let &idx = self.id_index.get(id)?;
        self.progress.get(&(idx as u32))
    }

    /// `isDone` of the advancement at `idx` (not started counts as not done).
    #[inline]
    pub fn is_done(&self, tree: &AdvancementTree, idx: usize) -> bool {
        let _ = tree;
        self.done_advs.get(idx)
    }

    /// Whether the client currently knows the advancement at `id`.
    pub fn is_visible(&self, id: &str) -> bool {
        self.id_index
            .get(id)
            .is_some_and(|&idx| self.visible.get(idx))
    }

    /// `getOrStartProgress`: the progress of `idx`, created (with all criteria) on first use.
    #[inline]
    pub fn get_or_start(&mut self, tree: &AdvancementTree, idx: usize) -> &mut AdvancementProgress {
        let n = tree.node(idx);
        self.progress.entry(idx as u32).or_insert_with(|| {
            let mut p = AdvancementProgress::new();
            p.update(&n.advancement.requirements);
            p
        })
    }

    /// `PlayerAdvancements.award(holder, criterion)`: grant one criterion at `now_ms`.
    pub fn award(&mut self, tree: &AdvancementTree, idx: usize, criterion: &str, now_ms: i64) -> AwardOutcome {
        let was_done = self.is_done(tree, idx);
        let progress = self.get_or_start(tree, idx);
        let granted = progress.grant(criterion, now_ms);
        let is_done = progress.is_done(&tree.node(idx).advancement.requirements);
        let completed = !was_done && is_done;
        if granted {
            self.mark_progress_changed(idx);
            self.sync_listeners(tree, idx);
        }
        if completed {
            self.roots_to_update.insert(tree.root_of(idx));
        }
        AwardOutcome { granted, completed }
    }

    /// `PlayerAdvancements.revoke(advancement, criterion)`. `true` if a done criterion was cleared.
    pub fn revoke(&mut self, tree: &AdvancementTree, idx: usize, criterion: &str) -> bool {
        let was_done = self.is_done(tree, idx);
        let progress = self.get_or_start(tree, idx);
        let revoked = progress.revoke(criterion);
        let is_done = progress.is_done(&tree.node(idx).advancement.requirements);
        if revoked {
            self.mark_progress_changed(idx);
            self.sync_listeners(tree, idx);
        }
        if was_done && !is_done {
            self.roots_to_update.insert(tree.root_of(idx));
        }
        revoked
    }

    /// `PlayerAdvancements.flushDirty`: the update to send, if anything changed since the last
    /// call. Clears the dirty state either way (vanilla clears `isFirstPacket` on every call).
    pub fn flush_dirty(&mut self, tree: &AdvancementTree, show_advancements: bool) -> Option<AdvancementUpdate> {
        let first = self.is_first_packet;
        if !(first || !self.roots_to_update.is_empty() || !self.progress_changed.is_empty()) {
            return None;
        }
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let roots = std::mem::take(&mut self.roots_to_update);
        for root in roots {
            self.update_tree_visibility(tree, root, &mut added, &mut removed);
        }
        if self.progress_changed.len() > 1 {
            self.progress_changed
                .sort_unstable_by(|&a, &b| tree.node(a as usize).id.cmp(&tree.node(b as usize).id));
        }
        let mut progress = Vec::new();
        for idx_u32 in self.progress_changed.drain(..) {
            let idx = idx_u32 as usize;
            self.progress_changed_mask.set(idx, false);
            if self.visible.get(idx) {
                let n = tree.node(idx);
                let p = match self.progress.get(&idx_u32) {
                    Some(p) => p.clone(),
                    None => {
                        // Newly visible unstarted node: synthesize vanilla's empty
                        // criteria progress without retaining it permanently in `self.progress`.
                        let mut empty = AdvancementProgress::new();
                        empty.update(&n.advancement.requirements);
                        empty
                    }
                };
                progress.push((n.id.clone(), p));
            }
        }
        self.is_first_packet = false;
        if progress.is_empty() && added.is_empty() && removed.is_empty() {
            return None;
        }
        added.sort_by(|&a, &b| tree.node(a).id.cmp(&tree.node(b).id));
        Some(AdvancementUpdate { reset: first, added, removed, progress, show_advancements })
    }

    /// `updateTreeVisibility(root)`: evaluates visibility from `done_advs` without
    /// allocating empty `AdvancementProgress` entries for untouched nodes, then diffs `visible`.
    fn update_tree_visibility(
        &mut self,
        tree: &AdvancementTree,
        root: usize,
        added: &mut Vec<usize>,
        removed: &mut Vec<String>,
    ) {
        self.verdicts_buf.clear();
        {
            let done_advs = &self.done_advs;
            let verdicts = &mut self.verdicts_buf;
            let mut is_done = |idx: usize| done_advs.get(idx);
            let mut output = |idx: usize, visible: bool| verdicts.push((idx, visible));
            evaluate_visibility_with_stack(
                tree,
                root,
                &mut self.vis_stack_buf,
                &mut is_done,
                &mut output,
            );
        }
        for i in 0..self.verdicts_buf.len() {
            let (idx, should_be_visible) = self.verdicts_buf[i];
            if should_be_visible {
                if !self.visible.get(idx) {
                    self.visible.set(idx, true);
                    added.push(idx);
                    self.mark_progress_changed(idx);
                }
            } else if self.visible.get(idx) {
                self.visible.set(idx, false);
                removed.push(tree.node(idx).id.clone());
            }
        }
    }

    /// `setSelectedTab(holder)`: only a root with a display can be selected. Returns the new
    /// selection when it changed (vanilla then sends `ClientboundSelectAdvancementsTabPacket`).
    pub fn set_selected_tab(&mut self, tree: &AdvancementTree, idx: Option<usize>) -> Option<Option<String>> {
        let new = idx.and_then(|i| {
            let n = tree.node(i);
            (n.advancement.is_root() && n.advancement.display.is_some()).then(|| n.id.clone())
        });
        if new == self.last_selected_tab {
            return None;
        }
        self.last_selected_tab = new.clone();
        Some(new)
    }

    pub fn selected_tab(&self) -> Option<&str> {
        self.last_selected_tab.as_deref()
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::model::Advancement;

    #[test]
    fn tree_drops_raw_conditions_and_bitset_listeners_track_or_requirements() {
        let adv_json = serde_json::json!({
            "criteria": {
                "a": { "trigger": "minecraft:inventory_changed", "conditions": {} },
                "b": { "trigger": "minecraft:inventory_changed", "conditions": {} }
            },
            "requirements": [["a", "b"]]
        });
        let adv = Advancement::from_json(&adv_json).unwrap();
        let tree = AdvancementTree::build(vec![("minecraft:test/or".into(), adv)]).unwrap();
        assert!(
            tree.node(0).advancement.criteria.values().all(|c| c.conditions.is_none()),
            "raw Criterion.conditions JSON must be cleared after TriggerInstance::parse"
        );

        let mut pa = PlayerAdvancements::new(&tree);
        assert!(pa.progress.is_empty(), "fresh player must allocate zero progress entries");
        assert_eq!(pa.listener_count(TriggerKind::InventoryChanged), 2);
        assert_eq!(
            pa.matching(&tree, TriggerKind::InventoryChanged, |_| true),
            vec![(0, "a"), (0, "b")]
        );

        // Awarding one branch of an OR requirement completes the advancement and closes BOTH listeners.
        let out = pa.award(&tree, 0, "a", 1000);
        assert_eq!(out, AwardOutcome { granted: true, completed: true });
        assert!(pa.is_done(&tree, 0));
        assert_eq!(pa.listener_count(TriggerKind::InventoryChanged), 0);
        assert!(pa.matching(&tree, TriggerKind::InventoryChanged, |_| true).is_empty());

        // Revoking re-opens both listeners.
        assert!(pa.revoke(&tree, 0, "a"));
        assert!(!pa.is_done(&tree, 0));
        assert_eq!(pa.listener_count(TriggerKind::InventoryChanged), 2);
        assert_eq!(
            pa.matching(&tree, TriggerKind::InventoryChanged, |_| true),
            vec![(0, "a"), (0, "b")]
        );
    }
}
