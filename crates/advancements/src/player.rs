//! `PlayerAdvancements` (`server/PlayerAdvancements`, 26.2): one player's progress over
//! the vanilla tree — award and revoke, the dirty set that becomes `ClientboundUpdateAdvancements`,
//! the selected tab, and the save file.
//!
//! The tree is passed to every method (it is the shared, immutable vanilla tree); nodes are
//! addressed by their arena index. Rewards, chat announcements, the advancement event and the
//! packet encoding are the server's job: this type reports what changed.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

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

#[derive(Debug)]
pub struct PlayerAdvancements {
    /// Started progress indexed densely by `AdvancementTree` node index (`PlayerAdvancements.progress`).
    progress: Vec<Option<AdvancementProgress>>,
    /// Dense visibility bit-vector indexed by `AdvancementTree` node index (`PlayerAdvancements.visible`).
    visible: Vec<bool>,
    /// Dense indices whose progress must be sent (`progressChanged`), deduplicated by `progress_changed_mask`.
    progress_changed: Vec<usize>,
    /// Deduplication mask for `progress_changed`, indexed by node index.
    progress_changed_mask: Vec<bool>,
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
    /// `activeTriggers`: per trigger kind, the open criteria as `(tree index, criterion ordinal)`,
    /// the ordinal being the position in `AdvancementNode::triggers`. A criterion is listed while its
    /// advancement and the criterion are both not done.
    listeners: [BTreeSet<(usize, usize)>; TriggerKind::COUNT],
}

impl PlayerAdvancements {
    /// `new PlayerAdvancements(...)` with no save file: nothing started, the first flush is a
    /// reset, and every open criterion of the tree is listened for (`registerListeners(manager)`).
    pub fn new(tree: &AdvancementTree) -> Self {
        let len = tree.len();
        let mut pa = PlayerAdvancements {
            progress: vec![None; len],
            visible: vec![false; len],
            progress_changed: Vec::new(),
            progress_changed_mask: vec![false; len],
            id_index: tree.id_index(),
            verdicts_buf: Vec::new(),
            vis_stack_buf: Vec::new(),
            roots_to_update: BTreeSet::new(),
            is_first_packet: true,
            last_selected_tab: None,
            listeners: std::array::from_fn(|_| BTreeSet::new()),
        };
        for idx in 0..len {
            pa.sync_listeners(tree, idx);
        }
        pa
    }

    #[inline]
    fn mark_progress_changed(&mut self, idx: usize) {
        if !self.progress_changed_mask[idx] {
            self.progress_changed_mask[idx] = true;
            self.progress_changed.push(idx);
        }
    }

    /// `PlayerAdvancements.registerListeners` / `unregisterListeners` for one advancement: list
    /// the criteria that are open (advancement not done, criterion not done, kind dispatched).
    fn sync_listeners(&mut self, tree: &AdvancementTree, idx: usize) {
        let n = tree.node(idx);
        let progress = self.progress[idx].as_ref();
        let adv_done = progress.is_some_and(|p| p.is_done(&n.advancement.requirements));
        for (ord, (name, inst)) in n.triggers.iter().enumerate() {
            let open = !adv_done
                && inst.kind.is_listened()
                && !progress.is_some_and(|p| p.is_criterion_done(name));
            let set = &mut self.listeners[inst.kind.index()];
            if open {
                set.insert((idx, ord));
            } else {
                set.remove(&(idx, ord));
            }
        }
    }

    /// Open criteria of `kind` for this player (the O(1) fast path before any predicate runs).
    pub fn listener_count(&self, kind: TriggerKind) -> usize {
        self.listeners[kind.index()].len()
    }

    /// `SimpleCriterionTrigger.trigger`: the open criteria of `kind` whose trigger accepts the
    /// event. The caller awards them (`award`), as vanilla does for `matchedConditions`.
    pub fn matching<'t>(
        &self,
        tree: &'t AdvancementTree,
        kind: TriggerKind,
        mut accepts: impl FnMut(&TriggerInstance) -> bool,
    ) -> Vec<(usize, &'t str)> {
        let mut out = Vec::new();
        for &(idx, ord) in &self.listeners[kind.index()] {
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
        let open = &self.listeners[TriggerKind::RecipeUnlocked.index()];
        let mut out = Vec::new();
        for &(idx, ord) in tree.recipe_listeners(recipe) {
            if open.contains(&(idx, ord)) {
                let (name, inst) = &tree.node(idx).triggers[ord];
                if accepts(inst) {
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
            pa.progress[idx] = Some(progress);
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
        for (idx, slot) in self.progress.iter().enumerate() {
            let Some(p) = slot else { continue };
            if !p.has_progress() {
                continue;
            }
            let n = tree.node(idx);
            let done = p.is_done(&n.advancement.requirements);
            o.insert(n.id.clone(), p.to_json(done));
        }
        Value::Object(o)
    }

    /// Progress already started for `id` (`getOrStartProgress` without starting).
    pub fn progress(&self, id: &str) -> Option<&AdvancementProgress> {
        let &idx = self.id_index.get(id)?;
        self.progress.get(idx).and_then(Option::as_ref)
    }

    /// `isDone` of the advancement at `idx` (not started counts as not done).
    #[inline]
    pub fn is_done(&self, tree: &AdvancementTree, idx: usize) -> bool {
        let n = tree.node(idx);
        self.progress[idx]
            .as_ref()
            .is_some_and(|p| p.is_done(&n.advancement.requirements))
    }

    /// Whether the client currently knows the advancement at `id`.
    pub fn is_visible(&self, id: &str) -> bool {
        self.id_index
            .get(id)
            .and_then(|&idx| self.visible.get(idx).copied())
            .unwrap_or(false)
    }

    /// `getOrStartProgress`: the progress of `idx`, created (with all criteria) on first use.
    #[inline]
    pub fn get_or_start(&mut self, tree: &AdvancementTree, idx: usize) -> &mut AdvancementProgress {
        let n = tree.node(idx);
        self.progress[idx].get_or_insert_with(|| {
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
                .sort_unstable_by(|&a, &b| tree.node(a).id.cmp(&tree.node(b).id));
        }
        let mut progress = Vec::new();
        for idx in self.progress_changed.drain(..) {
            self.progress_changed_mask[idx] = false;
            if self.visible[idx]
                && let Some(p) = &self.progress[idx]
            {
                progress.push((tree.node(idx).id.clone(), p.clone()));
            }
        }
        self.is_first_packet = false;
        if progress.is_empty() && added.is_empty() && removed.is_empty() {
            return None;
        }
        added.sort_by(|&a, &b| tree.node(a).id.cmp(&tree.node(b).id));
        Some(AdvancementUpdate { reset: first, added, removed, progress, show_advancements })
    }

    /// `updateTreeVisibility(root)`: starts progress for every node of the tab (vanilla's
    /// `getOrStartProgress` inside the evaluator), then diffs the visible set.
    fn update_tree_visibility(
        &mut self,
        tree: &AdvancementTree,
        root: usize,
        added: &mut Vec<usize>,
        removed: &mut Vec<String>,
    ) {
        self.verdicts_buf.clear();
        {
            let progress = &mut self.progress;
            let verdicts = &mut self.verdicts_buf;
            let mut is_done = |idx: usize| {
                let n = tree.node(idx);
                let p = progress[idx].get_or_insert_with(|| {
                    let mut p = AdvancementProgress::new();
                    p.update(&n.advancement.requirements);
                    p
                });
                p.is_done(&n.advancement.requirements)
            };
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
                if !self.visible[idx] {
                    self.visible[idx] = true;
                    added.push(idx);
                    // The node's progress was started during evaluation, so vanilla's
                    // `progress.containsKey` is always true here.
                    self.mark_progress_changed(idx);
                }
            } else if self.visible[idx] {
                self.visible[idx] = false;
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
