//! Tree layout: a port of `net.minecraft.advancements.TreeNodePosition` (26.2), the
//! Buchheim–Walker tidy-tree pass that gives every visible advancement its `(x, y)` on the
//! GUI grid (`DisplayInfo.setLocation`). Run once per root by `ServerAdvancementManager.apply`
//! (`ServerAdvancementManager`).
//!
//! Vanilla keeps the children of an `AdvancementNode` in a `ReferenceOpenHashSet`, so its
//! child order (and therefore the layout) depends on object identity hashes. We lay out the
//! children in advancement-id order instead: the same tree always yields the same grid.
//!
//! The Java object graph (parent / previousSibling / ancestor / thread links) is an index
//! arena here: `Pos` values refer to each other by `usize`.

use crate::tree::AdvancementNode;

#[derive(Debug)]
struct Pos {
    /// Index of the advancement node this position belongs to.
    node: usize,
    parent: Option<usize>,
    prev_sibling: Option<usize>,
    child_index: i32,
    children: Vec<usize>,
    ancestor: usize,
    thread: Option<usize>,
    /// Grid column (`TreeNodePosition.x`, an `int`).
    x: i32,
    y: f32,
    mod_: f32,
    change: f32,
    shift: f32,
}

struct Layout<'a> {
    nodes: &'a [AdvancementNode],
    pos: Vec<Pos>,
}

impl Layout<'_> {
    /// `TreeNodePosition(node, parent, previousSibling, childIndex, depth)` constructor: builds
    /// the positions of the displayed descendants recursively.
    fn new_pos(
        &mut self,
        node: usize,
        parent: Option<usize>,
        prev_sibling: Option<usize>,
        child_index: i32,
        depth: i32,
    ) -> usize {
        let idx = self.pos.len();
        self.pos.push(Pos {
            node,
            parent,
            prev_sibling,
            child_index,
            children: Vec::new(),
            ancestor: idx,
            thread: None,
            x: depth,
            y: -1.0,
            mod_: 0.0,
            change: 0.0,
            shift: 0.0,
        });
        let mut previous = None;
        for child in self.nodes[node].children.clone() {
            previous = self.add_child(idx, child, previous);
        }
        idx
    }

    /// `TreeNodePosition.addChild`: a hidden node (no display) is skipped and its displayed
    /// children are attached to the nearest displayed ancestor.
    fn add_child(&mut self, parent: usize, node: usize, previous: Option<usize>) -> Option<usize> {
        if self.nodes[node].advancement.display.is_some() {
            let depth = self.pos[parent].x + 1;
            let child_index = self.pos[parent].children.len() as i32 + 1;
            let c = self.new_pos(node, Some(parent), previous, child_index, depth);
            self.pos[parent].children.push(c);
            Some(c)
        } else {
            let mut previous = previous;
            for grandchild in self.nodes[node].children.clone() {
                previous = self.add_child(parent, grandchild, previous);
            }
            previous
        }
    }

    fn first_walk(&mut self, i: usize) {
        if self.pos[i].children.is_empty() {
            self.pos[i].y = match self.pos[i].prev_sibling {
                Some(p) => self.pos[p].y + 1.0,
                None => 0.0,
            };
            return;
        }
        let mut default_ancestor: Option<usize> = None;
        for k in 0..self.pos[i].children.len() {
            let child = self.pos[i].children[k];
            self.first_walk(child);
            let da = default_ancestor.unwrap_or(child);
            default_ancestor = Some(self.apportion(child, da));
        }
        self.execute_shifts(i);
        let ch = &self.pos[i].children;
        let midpoint = (self.pos[ch[0]].y + self.pos[ch[ch.len() - 1]].y) / 2.0;
        match self.pos[i].prev_sibling {
            Some(p) => {
                self.pos[i].y = self.pos[p].y + 1.0;
                self.pos[i].mod_ = self.pos[i].y - midpoint;
            }
            None => self.pos[i].y = midpoint,
        }
    }

    fn second_walk(&mut self, i: usize, mod_sum: f32, depth: i32, mut min: f32) -> f32 {
        self.pos[i].y += mod_sum;
        self.pos[i].x = depth;
        if self.pos[i].y < min {
            min = self.pos[i].y;
        }
        let m = self.pos[i].mod_;
        for k in 0..self.pos[i].children.len() {
            let child = self.pos[i].children[k];
            min = self.second_walk(child, mod_sum + m, depth + 1, min);
        }
        min
    }

    fn third_walk(&mut self, i: usize, offset: f32) {
        self.pos[i].y += offset;
        for k in 0..self.pos[i].children.len() {
            let child = self.pos[i].children[k];
            self.third_walk(child, offset);
        }
    }

    fn execute_shifts(&mut self, i: usize) {
        let mut shift = 0.0f32;
        let mut change = 0.0f32;
        for k in (0..self.pos[i].children.len()).rev() {
            let c = self.pos[i].children[k];
            self.pos[c].y += shift;
            self.pos[c].mod_ += shift;
            change += self.pos[c].change;
            shift += self.pos[c].shift + change;
        }
    }

    fn prev_or_thread(&self, i: usize) -> Option<usize> {
        self.pos[i].thread.or_else(|| self.pos[i].children.first().copied())
    }

    fn next_or_thread(&self, i: usize) -> Option<usize> {
        self.pos[i].thread.or_else(|| self.pos[i].children.last().copied())
    }

    fn apportion(&mut self, i: usize, default_ancestor: usize) -> usize {
        let Some(prev) = self.pos[i].prev_sibling else { return default_ancestor };
        let parent = self.pos[i].parent.expect("a sibling always has a parent");

        let mut vir = i;
        let mut vor = i;
        let mut vil = prev;
        let mut vol = self.pos[parent].children[0];
        let mut sir = self.pos[i].mod_;
        let mut sor = self.pos[i].mod_;
        let mut sil = self.pos[vil].mod_;
        let mut sol = self.pos[vol].mod_;
        let mut default_ancestor = default_ancestor;

        while let (Some(nil), Some(pir)) = (self.next_or_thread(vil), self.prev_or_thread(vir)) {
            vil = nil;
            vir = pir;
            vol = self.prev_or_thread(vol).expect("left contour stays populated");
            vor = self.next_or_thread(vor).expect("right contour stays populated");
            self.pos[vor].ancestor = i;
            let shift = self.pos[vil].y + sil - (self.pos[vir].y + sir) + 1.0;
            if shift > 0.0 {
                let anc = self.get_ancestor(vil, i, default_ancestor);
                self.move_subtree(anc, i, shift);
                sir += shift;
                sor += shift;
            }
            sil += self.pos[vil].mod_;
            sir += self.pos[vir].mod_;
            sol += self.pos[vol].mod_;
            sor += self.pos[vor].mod_;
        }

        if self.next_or_thread(vil).is_some() && self.next_or_thread(vor).is_none() {
            let thread = self.next_or_thread(vil);
            self.pos[vor].thread = thread;
            self.pos[vor].mod_ += sil - sor;
        } else {
            if self.prev_or_thread(vir).is_some() && self.prev_or_thread(vol).is_none() {
                let thread = self.prev_or_thread(vir);
                self.pos[vol].thread = thread;
                self.pos[vol].mod_ += sir - sol;
            }
            default_ancestor = i;
        }
        default_ancestor
    }

    /// `TreeNodePosition.moveSubtree` on `left` (the ancestor) for the subtree `right`.
    fn move_subtree(&mut self, left: usize, right: usize, shift: f32) {
        let subtrees = (self.pos[right].child_index - self.pos[left].child_index) as f32;
        if subtrees != 0.0 {
            self.pos[right].change -= shift / subtrees;
            self.pos[left].change += shift / subtrees;
        }
        self.pos[right].shift += shift;
        self.pos[right].y += shift;
        self.pos[right].mod_ += shift;
    }

    /// `TreeNodePosition.getAncestor(other, defaultAncestor)`.
    fn get_ancestor(&self, v: usize, other: usize, default_ancestor: usize) -> usize {
        let a = self.pos[v].ancestor;
        let parent = self.pos[other].parent.expect("a sibling always has a parent");
        if self.pos[parent].children.contains(&a) { a } else { default_ancestor }
    }

    fn finalize(&self, i: usize, out: &mut Vec<(usize, f32, f32)>) {
        out.push((self.pos[i].node, self.pos[i].x as f32, self.pos[i].y));
        for &c in &self.pos[i].children {
            self.finalize(c, out);
        }
    }
}

/// `TreeNodePosition.run(root)`: positions the displayed subtree under `root` and returns
/// `(node index, x, y)` for every displayed node in it. The caller stores them into the
/// display info (`DisplayInfo.setLocation`). `root` must have a display.
pub(crate) fn run(nodes: &[AdvancementNode], root: usize) -> Vec<(usize, f32, f32)> {
    assert!(nodes[root].advancement.display.is_some(), "can't position children of an invisible root");
    let mut l = Layout { nodes, pos: Vec::new() };
    let r = l.new_pos(root, None, None, 1, 0);
    l.first_walk(r);
    let min = l.second_walk(r, 0.0, 0, l.pos[r].y);
    if min < 0.0 {
        l.third_walk(r, -min);
    }
    let mut out = Vec::new();
    l.finalize(r, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::model::{Advancement, AdvancementRequirements, AdvancementRewards, AdvancementType, DisplayInfo, ItemTemplate};

    fn node(id: &str, displayed: bool, children: Vec<usize>) -> AdvancementNode {
        let display = displayed.then(|| DisplayInfo {
            title: mc_protocol::text::Text::literal(""),
            description: mc_protocol::text::Text::literal(""),
            icon: ItemTemplate { item: "minecraft:stone".into(), count: 1, components: None },
            frame: AdvancementType::Task,
            background: None,
            show_toast: true,
            announce_to_chat: true,
            hidden: false,
            x: 0.0,
            y: 0.0,
        });
        AdvancementNode {
            id: id.into(),
            advancement: Advancement {
                parent: None,
                display,
                rewards: AdvancementRewards::default(),
                criteria: BTreeMap::new(),
                requirements: AdvancementRequirements::default(),
                sends_telemetry_event: false,
            },
            parent: None,
            children,
            triggers: Vec::new(),
        }
    }

    fn sorted(mut v: Vec<(usize, f32, f32)>) -> Vec<(usize, f32, f32)> {
        v.sort_by_key(|(i, _, _)| *i);
        v
    }

    #[test]
    fn two_leaves_fan_out_like_tree_node_position() {
        // root -> [a, b]: a gets y 0, b y 1, the root sits at their midpoint (0.5).
        let nodes = vec![node("r", true, vec![1, 2]), node("a", true, vec![]), node("b", true, vec![])];
        assert_eq!(sorted(run(&nodes, 0)), vec![(0, 0.0, 0.5), (1, 1.0, 0.0), (2, 1.0, 1.0)]);
    }

    #[test]
    fn three_leaves_centre_the_root() {
        let nodes = vec![
            node("r", true, vec![1, 2, 3]),
            node("a", true, vec![]),
            node("b", true, vec![]),
            node("c", true, vec![]),
        ];
        assert_eq!(
            sorted(run(&nodes, 0)),
            vec![(0, 0.0, 1.0), (1, 1.0, 0.0), (2, 1.0, 1.0), (3, 1.0, 2.0)]
        );
    }

    #[test]
    fn hidden_node_is_transparent_for_columns() {
        // root -> hidden -> leaf: the leaf is one column right of the root, hidden node is not placed.
        let nodes = vec![node("r", true, vec![1]), node("h", false, vec![2]), node("l", true, vec![])];
        assert_eq!(sorted(run(&nodes, 0)), vec![(0, 0.0, 0.0), (2, 1.0, 0.0)]);
    }
}
