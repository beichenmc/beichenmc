//! `AdvancementVisibilityEvaluator` (`server/advancements/AdvancementVisibilityEvaluator`,
//! 26.2): decides which advancements of one tab the client should know about.
//!
//! Rules, per node (`evaluateVisibilityRule`): no display → hidden; done → shown; hidden flag →
//! hidden; otherwise no opinion. A node is visible if it or a descendant is done, or if one of
//! its nearest three ancestors (itself included) has a shown/hidden opinion, shown winning
//! (`evaluateVisiblityForUnfinishedNode`).

use crate::model::Advancement;
use crate::tree::AdvancementTree;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    Show,
    Hide,
    NoChange,
}

/// `VISIBILITY_DEPTH` (`AdvancementVisibilityEvaluator`): ancestors inspected.
const VISIBILITY_DEPTH: usize = 2;

fn rule(adv: &Advancement, is_done: bool) -> Rule {
    match &adv.display {
        None => Rule::Hide,
        Some(_) if is_done => Rule::Show,
        Some(d) if d.hidden => Rule::Hide,
        Some(_) => Rule::NoChange,
    }
}

/// `evaluateVisiblityForUnfinishedNode`: `ascendants.peek(i)` for `i` in `0..=2` (top first).
fn visible_when_unfinished(stack: &[Rule]) -> bool {
    for i in 0..=VISIBILITY_DEPTH {
        match stack[stack.len() - 1 - i] {
            Rule::Show => return true,
            Rule::Hide => return false,
            Rule::NoChange => {}
        }
    }
    false
}

fn evaluate(
    tree: &AdvancementTree,
    node: usize,
    stack: &mut Vec<Rule>,
    is_done: &mut dyn FnMut(usize) -> bool,
    output: &mut dyn FnMut(usize, bool),
) -> bool {
    let is_self_done = is_done(node);
    let n = tree.node(node);
    stack.push(rule(&n.advancement, is_self_done));
    let mut self_or_descendant_done = is_self_done;
    for &child in &n.children {
        self_or_descendant_done |= evaluate(tree, child, stack, is_done, output);
    }
    let visible = self_or_descendant_done || visible_when_unfinished(stack);
    stack.pop();
    output(node, visible);
    self_or_descendant_done
}

/// `AdvancementVisibilityEvaluator.evaluateVisibility(node, isDone, output)`: walks the whole
/// tab that holds `node`. `is_done` is asked once per node (pre-order); `output` gets every
/// node of the tab once, post-order, with its verdict.
pub fn evaluate_visibility(
    tree: &AdvancementTree,
    node: usize,
    is_done: &mut dyn FnMut(usize) -> bool,
    output: &mut dyn FnMut(usize, bool),
) {
    let mut stack = Vec::with_capacity(16);
    evaluate_visibility_with_stack(tree, node, &mut stack, is_done, output);
}

/// Same as [`evaluate_visibility`] but reuses a caller-owned `stack` buffer to
/// avoid per-call heap allocations on hot visibility flushes.
pub(crate) fn evaluate_visibility_with_stack(
    tree: &AdvancementTree,
    node: usize,
    stack: &mut Vec<Rule>,
    is_done: &mut dyn FnMut(usize) -> bool,
    output: &mut dyn FnMut(usize, bool),
) {
    let root = tree.root_of(node);
    stack.clear();
    // Three NO_CHANGE sentinels below the root so `peek(0..=2)` always exists.
    stack.resize(VISIBILITY_DEPTH + 1, Rule::NoChange);
    evaluate(tree, root, stack, is_done, output);
}
