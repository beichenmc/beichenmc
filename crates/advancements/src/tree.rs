//! The advancement tree: `net.minecraft.advancements.AdvancementTree` (26.2) plus the
//! layout pass `ServerAdvancementManager.apply` runs on every root.
//!
//! Nodes live in one arena, addressed by index; `index` maps the id to it. `roots` are the
//! advancements without a parent (the six tab roots in vanilla).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};

use crate::layout;
use crate::model::{Advancement, ParseError};
use crate::triggers::{Conditions, TriggerInstance};

/// One advancement in the tree (`AdvancementNode` + its `AdvancementHolder`).
#[derive(Debug)]
pub struct AdvancementNode {
    /// Namespaced id (`minecraft:story/root`).
    pub id: String,
    pub advancement: Advancement,
    pub parent: Option<usize>,
    /// Children in id order.
    pub children: Vec<usize>,
    /// Each criterion's typed trigger (`Criterion`), parsed once at build time, in name order.
    /// `PlayerAdvancements` listens by position in this list, so the order must not change.
    pub triggers: Vec<(String, TriggerInstance)>,
}

impl AdvancementNode {
    /// The criterion `name` of this advancement, if it has one.
    pub fn trigger(&self, name: &str) -> Option<&TriggerInstance> {
        self.triggers.binary_search_by(|(n, _)| n.as_str().cmp(name)).ok().map(|i| &self.triggers[i].1)
    }
}

#[derive(Debug)]
pub struct AdvancementTree {
    nodes: Vec<AdvancementNode>,
    index: Arc<HashMap<String, usize>>,
    roots: Vec<usize>,
    recipe_listeners: HashMap<String, Vec<(usize, usize)>>,
}

static VANILLA: LazyLock<Result<AdvancementTree, ParseError>> = LazyLock::new(|| {
    let entries = vanilla_entries()?;
    AdvancementTree::build(entries)
});

/// Every vanilla advancement, parsed (`ServerAdvancementManager.apply` input).
pub fn vanilla_entries() -> Result<Vec<(String, Advancement)>, ParseError> {
    crate::ADVANCEMENTS
        .iter()
        .map(|(id, json)| {
            let v: serde_json::Value =
                serde_json::from_str(json).map_err(|e| ParseError(format!("{id}: {e}")))?;
            let adv = Advancement::from_json(&v).map_err(|e| ParseError(format!("{id}: {e}")))?;
            Ok(((*id).to_owned(), adv))
        })
        .collect()
}

impl AdvancementTree {
    /// The vanilla 26.2 tree, built once per process. `Err` only if shipped data is malformed.
    pub fn vanilla() -> Result<&'static AdvancementTree, &'static ParseError> {
        VANILLA.as_ref()
    }

    /// `AdvancementTree.addAll` + the root layout of `ServerAdvancementManager.apply`.
    /// Entries are inserted parents-first; an entry whose parent never appears is an error
    /// (vanilla logs `Couldn't load advancements` and drops the rest).
    pub fn build(entries: Vec<(String, Advancement)>) -> Result<Self, ParseError> {
        Self::build_inner(entries, true).map(|(tree, _)| tree)
    }

    /// Lenient variant for datapack reloads (`ServerAdvancementManager.apply`):
    /// skips advancements whose triggers fail to parse or whose parent never
    /// resolves, returning `(tree, warnings)` rather than aborting the entire
    /// advancement tree.
    pub fn build_lenient(entries: Vec<(String, Advancement)>) -> (Self, Vec<String>) {
        Self::build_inner(entries, false).expect("lenient advancement build never returns Err")
    }

    fn build_inner(
        mut entries: Vec<(String, Advancement)>,
        strict: bool,
    ) -> Result<(Self, Vec<String>), ParseError> {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut nodes: Vec<AdvancementNode> = Vec::with_capacity(entries.len());
        let mut index: HashMap<String, usize> = HashMap::with_capacity(entries.len());
        let mut roots = Vec::new();
        let mut warnings = Vec::new();
        let mut pending = entries;
        while !pending.is_empty() {
            let before = pending.len();
            let mut rest = Vec::new();
            for (id, adv) in pending {
                let parent = match adv.parent.as_deref() {
                    None => None,
                    Some(p) => match index.get(p) {
                        Some(&pi) => Some(pi),
                        None => {
                            rest.push((id, adv));
                            continue;
                        }
                    },
                };
                if index.contains_key(&id) {
                    let msg = format!("duplicate advancement {id}");
                    if strict {
                        return Err(ParseError(msg));
                    }
                    warnings.push(msg);
                    continue;
                }
                let triggers_res: Result<Vec<(String, TriggerInstance)>, ParseError> = adv
                    .criteria
                    .iter()
                    .map(|(name, c)| {
                        TriggerInstance::parse(&c.trigger, c.conditions.as_ref())
                            .map(|t| (name.clone(), t))
                            .map_err(|e| ParseError(format!("{id} criterion {name}: {e}")))
                    })
                    .collect::<Result<BTreeMap<_, _>, _>>()
                    .map(|m| m.into_iter().collect());
                let triggers = match triggers_res {
                    Ok(t) => t,
                    Err(e) => {
                        if strict {
                            return Err(e);
                        }
                        warnings.push(e.0);
                        continue;
                    }
                };
                let i = nodes.len();
                index.insert(id.clone(), i);
                nodes.push(AdvancementNode { id, advancement: adv, parent, children: Vec::new(), triggers });
                match parent {
                    Some(pi) => nodes[pi].children.push(i),
                    None => roots.push(i),
                }
            }
            if rest.len() == before {
                let missing: Vec<String> = rest
                    .iter()
                    .map(|(id, a)| format!("{id} (parent {})", a.parent.as_deref().unwrap_or("?")))
                    .collect();
                let msg = format!("Couldn't load advancements: {}", missing.join(", "));
                if strict {
                    return Err(ParseError(msg));
                }
                warnings.push(msg);
                break;
            }
            pending = rest;
        }
        // Deterministic child order (see layout.rs): ids are already sorted for roots,
        // and children were pushed in insertion order of a sorted list per pass.
        for n in 0..nodes.len() {
            let mut ch = std::mem::take(&mut nodes[n].children);
            ch.sort_by(|&a, &b| nodes[a].id.cmp(&nodes[b].id));
            nodes[n].children = ch;
        }
        roots.sort_by(|&a, &b| nodes[a].id.cmp(&nodes[b].id));

        // `RecipeUnlockedTrigger.TriggerInstance.matches` only accepts one of its
        // declared recipe ids (`RecipeUnlockedTrigger`).
        // Rows are already in listener order: tree index, then criterion name.
        let mut recipe_listeners: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        for (idx, node) in nodes.iter().enumerate() {
            for (ord, (_, trigger)) in node.triggers.iter().enumerate() {
                if let Conditions::RecipeUnlocked { recipes, .. } = &trigger.conditions {
                    let row = (idx, ord);
                    for recipe in recipes {
                        if let Some(rows) = recipe_listeners.get_mut(recipe) {
                            if rows.last() != Some(&row) {
                                rows.push(row);
                            }
                        } else {
                            recipe_listeners.insert(recipe.clone(), vec![row]);
                        }
                    }
                }
            }
        }
        let mut tree = AdvancementTree { nodes, index: Arc::new(index), roots, recipe_listeners };
        tree.layout_roots();
        Ok((tree, warnings))
    }

    /// `ServerAdvancementManager.apply`: `TreeNodePosition.run(root)` for every root with a display.
    fn layout_roots(&mut self) {
        for r in self.roots.clone() {
            if self.nodes[r].advancement.display.is_none() {
                continue;
            }
            for (node, x, y) in layout::run(&self.nodes, r) {
                if let Some(d) = self.nodes[node].advancement.display.as_mut() {
                    d.x = x;
                    d.y = y;
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// `AdvancementTree.get(id)`.
    pub fn get(&self, id: &str) -> Option<&AdvancementNode> {
        self.index.get(id).map(|&i| &self.nodes[i])
    }

    /// Arena index of `id`.
    /// Shared id -> dense node-index map for `PlayerAdvancements` string lookups.
    pub(crate) fn id_index(&self) -> Arc<HashMap<String, usize>> {
        Arc::clone(&self.index)
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    pub fn node(&self, i: usize) -> &AdvancementNode {
        &self.nodes[i]
    }

    pub(crate) fn recipe_listeners(&self, recipe: &str) -> &[(usize, usize)] {
        self.recipe_listeners.get(recipe).map_or(&[], Vec::as_slice)
    }

    /// `AdvancementTree.roots()` (id order).
    pub fn roots(&self) -> &[usize] {
        &self.roots
    }

    /// `AdvancementNode.root()`: the root index of `i`'s tab.
    pub fn root_of(&self, mut i: usize) -> usize {
        while let Some(p) = self.nodes[i].parent {
            i = p;
        }
        i
    }

    /// Every node in id order (`AdvancementTree.nodes()` without the hash order).
    pub fn iter(&self) -> impl Iterator<Item = &AdvancementNode> {
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by(|&a, &b| self.nodes[a].id.cmp(&self.nodes[b].id));
        order.into_iter().map(move |i| &self.nodes[i])
    }
}
