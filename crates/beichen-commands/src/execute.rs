//! `/execute` modifier chain runtime, condition evaluator, and tree registration.

use crate::ast::*;
use crate::components::entity_eye_height;
use crate::teleport::{coord_base, parse_uuid, predicate_no_such, resolve_vec3};
use crate::{
    CommandCtx, Dispatcher, entity_cmds, fillbiome_cmds,
    item_cmds, item_predicate, item_slots, lang_msg, random_cmds,
    scoreboard_cmds, selectors, stopwatch_cmds, world_cmds,
};

impl Dispatcher {
    /// `/execute … run <command>` — replay the modifier chain
    /// recorded in `Parsed::path` (`ExecuteCommand`)
    /// against the source, then re-dispatch the `run` tail with
    /// the modified `CommandSourceStack`.
    ///
    /// The path is the flat node chain from `execute` to the
    /// terminal `run` node's greedy `command` child. Modifier
    /// literals (`as`/`at`/`in`/…) carry no capture, so the
    /// chain is recovered by matching node names in order; each
    /// modifier's argument is the capture on the node that
    /// follows it. `if`/`unless` conditions gate the `run`
    /// tail (`ExecuteCommand`).
    pub(crate) fn dispatch_execute(&self, ctx: &mut CommandCtx) -> Result<(), String> {
        // CH-07: keep the native recursion below the tick thread's stack (see
        // [`MAX_EXECUTE_DEPTH`]). Past the ceiling the segment does nothing, the same
        // silent stop the function-nesting cap uses (`functions::call_function`).
        let Some(_depth) = ExecuteDepthGuard::enter() else {
            return Ok(());
        };
        if !self.may_run(ctx, ctx.parsed.node) {
            // `Commands.finishParsing` (`Commands`).
            return Err(UNKNOWN_COMMAND.into());
        }
        // `Commands.executeCommandInContext` reads the gamerule once per execution
        // context (`Commands`).
        let fork_limit = beichen_world::gamerules::get_int(&ctx.server.core().gamerules, "max_command_forks").max(0) as usize;
        // Reconstruct the modifier chain from the path. The
        // path is [execute, <modifier nodes…>, run, <root
        // re-entry>, <inner command nodes…>]. Cloned: the
        // replay re-borrows `ctx` mutably while it walks
        // (the source swaps need `&mut CommandCtx`).
        let path = ctx.parsed.path.clone();
        // Locate the `run` literal: the node that
        // redirects to the root dispatcher.
        // A chain with no `run` tail ends on a condition, which is itself
        // the command (`execute if block …` alone, `ExecuteCommand`
        // `.executes(...)` on the condition node).
        let run_pos = path.iter().position(|(i, _)| {
            matches!(&self.nodes[*i].kind, NodeKind::Literal(n) if n == "run")
                && self.nodes[*i].redirect == Some(0)
        });
        let has_run = run_pos.is_some();
        let run_idx = run_pos.unwrap_or(path.len());
        // Parse-class failures belong to the whole command, not to a source (`BlockStateParser.readTag`,
        // `ERROR_UNKNOWN_TAG`; `slot.unknown`): vanilla raises them at parse time, before any stage runs. The port
        // validates `#tag` block predicates and slot specs only while evaluating a condition, so check them here,
        // ahead of the forked stages that swallow runtime errors.
        for (j, (n, _)) in path.iter().enumerate() {
            if !matches!(&self.nodes[*n].kind, NodeKind::Literal(l) if l == "if" || l == "unless") {
                continue;
            }
            let kind = match path.get(j + 1).map(|(k, _)| &self.nodes[*k].kind) {
                Some(NodeKind::Literal(k)) => k.as_str(),
                _ => continue,
            };
            let arg = |at: usize| path.get(j + at).map(|(_, c)| c.as_str()).unwrap_or_default();
            match kind {
                "block" => {
                    crate::clone_cmds::parse_block_predicate(arg(3))?;
                }
                "items" | "slots" => {
                    item_slots::parse_spec(arg(4))?;
                }
                _ => {}
            }
        }
        // The command after `run` is reconstructed from
        // the path entries AFTER the root re-entry that
        // follows `run`: literal names contribute their
        // text, argument nodes contribute their captures.
        // The command after `run`, re-parsed in its own right. A chain with no `run` has none:
        // its last condition is the command (`ExecuteCommand`).
        let mut parsed = None;
        if has_run {
            let mut rest = String::new();
            for (i, cap) in path.iter().skip(run_idx + 1) {
                // Skip the root re-entry (the empty literal).
                if matches!(&self.nodes[*i].kind, NodeKind::Literal(n) if n.is_empty()) {
                    continue;
                }
                if !rest.is_empty() {
                    rest.push(' ');
                }
                let text = match &self.nodes[*i].kind {
                    NodeKind::Literal(n) => n.clone(),
                    NodeKind::Argument { .. } => cap.clone(),
                };
                rest.push_str(&text);
            }
            let src = self.source(ctx.op_level, ctx.perms());
            let mut tail = self.parse_source(&rest, &src).ok_or(UNKNOWN_COMMAND.to_string())?;
            if !tail.ok {
                return Err(UNKNOWN_COMMAND.to_string());
            }
            // The tail's spans index the rebuilt `rest`; the error context needs them in the
            // line as typed, where the tail's captures are the last ones of the whole parse.
            let outer = &ctx.parsed.spans;
            if let Some(skip) = outer.len().checked_sub(tail.spans.len()) {
                tail.spans.copy_from_slice(&outer[skip..]);
            }
            parsed = Some(tail);
        }
        // Walk the modifier chain (path[..run_idx]). A fork modifier
        // (`as`/`at`/`positioned as`/`rotated as`/`facing entity`) expands the
        // chain into one branch per matched entity
        // (`ExecuteCommand`): the rest of
        // the chain runs once per branch, every branch's output is queued in
        // fork order, a `store` sink is written by every branch
        // (`CommandResultCallback.onResult`), and the command's result is the
        // branch count when the chain forked (`ContextChain.executeAll` +
        // `runExecutable`, `brigadier/context/ContextChain`).
        // The chain starts from the incoming `CommandSourceStack` (a command block's or a command block
        // cart's, a function's, the executing player's when the dispatcher installed one, and for a nested
        // `execute … run execute …` segment the outer branch's: `CommandSourceStack` is carried through `run`),
        // not from the default source: `ExecuteCommand` builds every fork from `context.getSource()`.
        // Store sinks are per branch (`ExecSource::stores`); a nested chain starts with its outer branch's.
        let dispatch_exec = ctx.parsed.exec.clone();
        let mut start = ctx.parsed.exec.as_deref().cloned().unwrap_or_default();
        // `return run <command>`: the chain from here on is in return mode (`ModifierAdapter.apply` re-queues it
        // with `modifiers.setReturn()`, `ReturnCommand`); a nested chain inherits the mode and the
        // forked flag, which are mode bits of the one flat chain (`ChainModifiers`). The chain whose own `run`
        // is `return`'s and that inherited no mode owns the return frame.
        let own_return = run_pos.is_some_and(|p| self.return_run.is_some_and(|rr| path[p].0 == rr));
        let return_scope = own_return && !start.returning;
        let _scope_guard = return_scope.then(ReturnScope::enter);
        if own_return {
            start.returning = true;
            // A typed `return run …` always has its source: the return stage is reached.
            RETURN_REACHED.with(|r| r.set(true));
        }
        let start_returning = start.returning;
        let tail_return = self.return_run.is_some_and(|rr| parsed.as_ref().is_some_and(|p| p.path.iter().any(|(i, _)| *i == rr)));
        let mut forked = start.forked;
        let mut branches: Vec<ExecSource> = vec![start];
        let mut i = 0usize;
        while i < run_idx {
            // A per-branch stage leaves its last branch's source in `ctx.parsed.exec`; every stage plans from
            // the dispatch source again, so no single-shot planner reads a leftover branch.
            ctx.parsed.exec = dispatch_exec.clone();
            let node_i = path[i].0;
            let name = match &self.nodes[node_i].kind {
                NodeKind::Literal(n) => n.as_str(),
                _ => "",
            };
            match name {
                "as" | "at" => {
                    // as/at <targets:Entity> — `EntityArgument.entities()`
                    // (`ExecuteCommand`): the fork runs once per source, so the
                    // selector (`@s`, relative and local coordinates, `distance`) resolves against each
                    // branch's own source, and the branches are the sources' matches in order.
                    // `as` is `withEntity(entity)`; `at` is `withLevel(entity.level())`,
                    // `withPosition(entity.position())`, `withRotation(entity.getRotationVector())`
                    //  and leaves the executing entity alone.
                    forked = true;
                    let arg = path[i + 1].1.clone();
                    let Some(targets) = self.exec_fork_targets(ctx, &branches, &arg, fork_limit)? else {
                        return fork_limit_failure(fork_limit, forked);
                    };
                    let mut next = Vec::with_capacity(targets.len());
                    for (b, eid) in targets {
                        let mut e = branches[b].clone();
                        if name == "at" {
                            let Ok((p, r)) = self.exec_entity_transform(ctx, eid) else { continue };
                            e.level = Some(self.exec_entity_level(ctx, eid));
                            e.position = Some(p);
                            e.rotation = Some(r);
                        } else {
                            e.entity = Some(eid);
                        }
                        next.push(e);
                    }
                    branches = next;
                    forked = true;
                    i += 2;
                }
                "positioned" => {
                    // positioned <x> <y> <z> | positioned as <targets> | positioned over <heightmap>
                    // (`ExecuteCommand`).
                    let next = path[i + 1].0;
                    if matches!(&self.nodes[next].kind, NodeKind::Literal(n) if n == "as") {
                        // `ExecuteCommand`: `withPosition(entity.position())` per source, the
                        // executing entity unchanged; the selector resolves against each branch's source.
                        forked = true;
                        let arg = path[i + 2].1.clone();
                        let Some(targets) = self.exec_fork_targets(ctx, &branches, &arg, fork_limit)? else {
                            return fork_limit_failure(fork_limit, forked);
                        };
                        let mut new_branches = Vec::with_capacity(targets.len());
                        for (b, eid) in targets {
                            let mut e = branches[b].clone();
                            let Ok((p, _)) = self.exec_entity_transform(ctx, eid) else { continue };
                            e.position = Some(p);
                            new_branches.push(e);
                        }
                        branches = new_branches;
                        forked = true;
                        i += 3;
                    } else if matches!(&self.nodes[next].kind, NodeKind::Literal(n) if n == "over") {
                        // `positioned over <heightmap>` (`ExecuteCommand`): the source's x and z are kept
                        // as they are, and y is `level.getHeight(type, floor x, floor z)` of the column. The column's
                        // chunk must be loaded (`BlockPosArgument.ERROR_NOT_LOADED`, argument.pos.unloaded). The name is a
                        // `HeightmapTypeArgument` (lower-case, the kept types; any other is `argument.enum.invalid`).
                        let raw = path.get(i + 2).map(|(_, c)| c.to_lowercase()).unwrap_or_default();
                        let kind = match raw.as_str() {
                            "world_surface" => mc_world::HeightmapKind::WorldSurface,
                            "ocean_floor" => mc_world::HeightmapKind::OceanFloor,
                            "motion_blocking" => mc_world::HeightmapKind::MotionBlocking,
                            "motion_blocking_no_leaves" => mc_world::HeightmapKind::MotionBlockingNoLeaves,
                            _ => return Err(lang_msg("argument.enum.invalid", &[&raw])),
                        };
                        branches = self.retain_sources(ctx, std::mem::take(&mut branches), forked, |ctx, exec| {
                            let level = exec.level.unwrap_or_else(|| ctx.source_level());
                            let (x, _, z) = exec.position.unwrap_or_else(|| ctx.source_position());
                            let (bx, bz) = (x.floor() as i32, z.floor() as i32);
                            let column = ctx
                                .server
                                .level(level)
                                .world
                                .chunk(mc_data::math::ChunkPos::new(bx >> 4, bz >> 4))
                                .ok_or_else(|| lang_msg("argument.pos.unloaded", &[]))?;
                            let index = mc_world::HEIGHTMAP_KINDS
                                .iter()
                                .position(|k| *k == kind)
                                .expect("tracked heightmap kind");
                            let height = column.chunk.heightmaps[index].first_available((bx & 15) as usize, (bz & 15) as usize);
                            exec.position = Some((x, height as f64, z));
                            Ok(())
                        })?;
                        i += 3;
                    } else {
                        // Vec3 capture is one path entry
                        // (space-joined).
                        let coords = path[i + 1].1.clone();
                        let toks: Vec<&str> = coords.split_whitespace().collect();
                        branches = self.retain_sources(ctx, std::mem::take(&mut branches), forked, |ctx, exec| {
                            let (x, y, z) = self.exec_position(ctx, exec, &toks)?;
                            exec.position = Some((x, y, z));
                            // `withPosition(...).withAnchor(FEET)` (`ExecuteCommand`).
                            exec.anchor = Some("feet".to_string());
                            Ok(())
                        })?;
                        i += 2;
                    }
                }
                "rotated" => {
                    // rotated <yRot> <xRot> | rotated as <targets>
                    // (`ExecuteCommand`).
                    let next = path[i + 1].0;
                    if matches!(&self.nodes[next].kind, NodeKind::Literal(n) if n == "as") {
                        // `ExecuteCommand`: `withRotation(entity.getRotationVector())` per source,
                        // the executing entity unchanged.
                        forked = true;
                        let arg = path[i + 2].1.clone();
                        let Some(targets) = self.exec_fork_targets(ctx, &branches, &arg, fork_limit)? else {
                            return fork_limit_failure(fork_limit, forked);
                        };
                        let mut new_branches = Vec::with_capacity(targets.len());
                        for (b, eid) in targets {
                            let mut e = branches[b].clone();
                            let Ok((_, r)) = self.exec_entity_transform(ctx, eid) else { continue };
                            e.rotation = Some(r);
                            new_branches.push(e);
                        }
                        branches = new_branches;
                        forked = true;
                        i += 3;
                    } else {
                        let rot = path[i + 1].1.clone();
                        let toks: Vec<&str> = rot.split_whitespace().collect();
                        if toks.len() < 2 {
                            return Err(lang_msg("argument.rotation.incomplete", &[]));
                        }
                        let y_rot = toks[0].parse::<f32>().map_err(|_| lang_msg("parsing.float.invalid", &[toks[0]]))?;
                        let x_rot = toks[1].parse::<f32>().map_err(|_| lang_msg("parsing.float.invalid", &[toks[1]]))?;
                        for exec in &mut branches {
                            exec.rotation = Some((y_rot, x_rot));
                        }
                        i += 2;
                    }
                }
                "facing" => {
                    // facing <x> <y> <z> | facing entity <targets> [anchor]
                    // (`ExecuteCommand`) — rotates the
                    // source toward the point/entity.
                    let next = path[i + 1].0;
                    if matches!(&self.nodes[next].kind, NodeKind::Literal(n) if n == "entity") {
                        // The node is a `fork`: forked mode starts before its modifier runs (`BuildContexts`).
                        forked = true;
                        let arg = path[i + 2].1.clone();
                        let Some(targets) = self.exec_fork_targets(ctx, &branches, &arg, fork_limit)? else {
                            return fork_limit_failure(fork_limit, forked);
                        };
                        // The optional `anchor` argument follows the targets
                        // (`EntityAnchorArgument.anchor()`); it is present in
                        // the path only when typed.
                        let has_anchor = path.get(i + 3).map_or(false, |(n, _)| {
                            matches!(&self.nodes[*n].kind, NodeKind::Argument { name, .. } if name == "anchor")
                        });
                        let anchor = if has_anchor { path[i + 3].1.clone() } else { "feet".to_string() };
                        let mut new_branches = Vec::with_capacity(targets.len());
                        for (b, eid) in targets {
                            let mut e = branches[b].clone();
                            ctx.parsed.exec = Some(Box::new(e.clone()));
                            // A source that cannot face the entity is dropped (`BuildContexts`).
                            let Ok(rot) = self.exec_look_at_entity(ctx, eid, &anchor) else { continue };
                            e.rotation = Some(rot);
                            new_branches.push(e);
                        }
                        branches = new_branches;
                        forked = true;
                        i += if has_anchor { 4 } else { 3 };
                    } else {
                        let pos = path[i + 1].1.clone();
                        let toks: Vec<&str> = pos.split_whitespace().collect();
                        branches = self.retain_sources(ctx, std::mem::take(&mut branches), forked, |ctx, exec| {
                            let (x, y, z) = self.exec_position(ctx, exec, &toks)?;
                            exec.rotation = Some(self.exec_look_at_pos(ctx, x, y, z)?);
                            Ok(())
                        })?;
                        i += 2;
                    }
                }
                "in" => {
                    // in <dimension> — swap the level
                    // (`withLevel`, `ExecuteCommand`).
                    let dim = path[i + 1].1.clone();
                    let id: mc_protocol::Identifier = dim
                        .parse()
                        .map_err(|_| format!("Unknown dimension '{dim}'"))?;
                    let to = ctx
                        .server
                        .worlds().levels
                        .iter()
                        .find(|l| l.dimension == id)
                        .map(|l| l.id)
                        .ok_or_else(|| format!("Unknown dimension '{dim}'"))?;
                    for exec in &mut branches {
                        ctx.parsed.exec = Some(Box::new(exec.clone()));
                        let from = exec.level.unwrap_or_else(|| ctx.source_level());
                        // `CommandSourceStack.withLevel`: a different level scales the position held
                        // now by the teleportation scale, once; a later `at`/`positioned` is not scaled.
                        if to != from {
                            let scale = beichen_world::dimension::DimensionSpec::teleportation_scale(
                                ctx.server.level(from).spec,
                                ctx.server.level(to).spec,
                            );
                            let (x, y, z) = ctx.source_position();
                            exec.position = Some((x * scale, y, z * scale));
                        }
                        exec.level = Some(to);
                    }
                    i += 2;
                }
                "anchored" => {
                    // anchored <eyes|feet> (`withAnchor`).
                    for exec in &mut branches {
                        exec.anchor = Some(path[i + 1].1.clone());
                    }
                    i += 2;
                }
                "align" => {
                    // align <xyz|xy|xz|yz|x|y|z> — `withPosition(getPosition().align(axes))`
                    // (`ExecuteCommand`): the position held now is floored on the named axes, once.
                    let axes = path[i + 1].1.clone();
                    for exec in &mut branches {
                        ctx.parsed.exec = Some(Box::new(exec.clone()));
                        let (mut x, mut y, mut z) = ctx.source_position();
                        if axes.contains('x') {
                            x = x.floor();
                        }
                        if axes.contains('y') {
                            y = y.floor();
                        }
                        if axes.contains('z') {
                            z = z.floor();
                        }
                        exec.position = Some((x, y, z));
                    }
                    i += 2;
                }
                "summon" => {
                    // summon <entity> (`ExecuteCommand`, `spawnEntityAndRedirect`):
                    // `SummonCommand.createEntity(source, type, source.getPosition(), …)` creates the entity at the source
                    // position, then `withEntity` makes it the executor for the rest of the chain (`ExecuteCommand`
                    // registers the node). The position and rotation are the source's, unchanged.
                    let raw = path.get(i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                    branches = self.retain_sources(ctx, std::mem::take(&mut branches), forked, |ctx, exec| {
                        let (x, y, z) = exec.position.unwrap_or_else(|| ctx.source_position());
                        let level = exec.level.unwrap_or_else(|| ctx.source_level());
                        exec.entity = Some(entity_cmds::summon_for_execute(ctx.server, level, &raw, mc_data::math::Vec3::new(x, y, z))?);
                        Ok(())
                    })?;
                    i += 2;
                }
                "store" => {
                    // store result|success <sink> … (`ExecuteCommand`).
                    // The kind literal is path[i + 1]; the sink's own
                    // captures follow, up to `run_idx`.
                    let kind_lit = path.get(i + 1).map(|(n, _)| {
                        match &self.nodes[*n].kind {
                            NodeKind::Literal(n) => n.clone(),
                            _ => String::new(),
                        }
                    }).unwrap_or_default();
                    let kind = if kind_lit == "result" {
                        crate::exec_store::Kind::Result
                    } else {
                        crate::exec_store::Kind::Success
                    };
                    // Each sink captures literal names and argument text
                    // alike (`plan` reads the provider/verb literals).
                    let mut caps: Vec<(String, String)> = Vec::new();
                    let mut j = i + 2;
                    while j < run_idx {
                        let n = path[j].0;
                        let text = match &self.nodes[n].kind {
                            NodeKind::Literal(name) => name.clone(),
                            NodeKind::Argument { .. } => path[j].1.clone(),
                        };
                        caps.push((String::new(), text));
                        j += 1;
                    }
                    // Planned against each branch's own source: the sink's `@s` and relative targets resolve per
                    // source (`wrapStores`' redirect modifier, `ExecuteCommand`). A source whose sink
                    // cannot be planned is dropped silently once the chain has forked, and fails the command
                    // before that (`BuildContexts`: `handleError(e, forkedMode)`, `if (!forkedMode) return`).
                    let mut kept = Vec::with_capacity(branches.len());
                    for mut exec in std::mem::take(&mut branches) {
                        ctx.parsed.exec = Some(Box::new(exec.clone()));
                        match crate::exec_store::plan(ctx, &caps, kind) {
                            Ok(sink) => {
                                exec.stores.push(sink);
                                kept.push(exec);
                            }
                            Err(e) if !forked => return Err(e),
                            Err(_) => {}
                        }
                    }
                    branches = kept;
                    // Advance past the sink's OWN nodes — the provider literal and its
                    // arguments (`wrapStores`, `ExecuteCommand`): `score
                    // <targets> <objective>` and `bossbar <id> <value|max>`
                    //  take two arguments, the data providers
                    // `<target> <path> <type> <scale>` four. Everything after
                    // them still belongs to the chain: `execute store result score … if
                    // entity @e` is a tail-less condition (`addConditional`,
                    // ), not part of the sink, and the condition nodes used to
                    // be swallowed here (the condition never ran and the sink was never
                    // written).
                    let sink_nodes = match caps.first().map(|(_, c)| c.as_str()) {
                        Some("score") | Some("bossbar") => 3,
                        _ => 5,
                    };
                    i = (i + 2 + sink_nodes).min(run_idx);
                }
                "if" | "unless" => {
                    // if|unless <condition> [run <cmd>] — evaluate
                    // the condition; only run the tail when it
                    // holds (`if`) or fails (`unless`).
                    let want = name == "if";
                    // Vanilla registers five conditions with a NUMERIC predicate, so a tail-less
                    // `if|unless` reports their count instead of a bare 1
                    // (`createNumericConditionalHandler`, `ExecuteCommand`):
                    // `entity` (`getOptionalEntities(...).size()`), `data` (
                    // `checkMatchingData`), `items` (`countItems`), `slots` (
                    // `countSlots`) and `blocks` ( → `addIfBlocksConditional`, whose
                    // `checkIfRegions` / `checkUnlessRegions` report the matched cell
                    // count). Every other condition is `addConditional` or a fork-only
                    // modifier (`function`) and reports 1.
                    let numeric = matches!(
                        path.get(i + 1),
                        Some((n, _)) if matches!(&self.nodes[*n].kind, NodeKind::Literal(l)
                            if matches!(l.as_str(), "entity" | "data" | "items" | "slots" | "blocks"))
                    );
                    // A condition is the command only when no further `if|unless` follows it: `execute if A if B`
                    // forks on A and ends on B (`addConditional`'s `fork` + `executes`, `ExecuteCommand`).
                    let later_cond = path[i + 1..run_idx]
                        .iter()
                        .any(|(n, _)| matches!(&self.nodes[*n].kind, NodeKind::Literal(l) if l == "if" || l == "unless"));
                    if !has_run && !later_cond {
                        // The condition is the command (`ExecuteCommand`,
                        // `addConditional`/`createNumericConditionalHandler`): its handler runs once per
                        // branch. A failing fork is silent — `runExecutable` swallows the exception when
                        // the chain forked (`ContextChain`) — and the command's result is the
                        // sum of the handlers' returns: the condition's count for a numeric condition
                        // (`createNumericConditionalHandler`), 1 for a boolean one.
                        let mut total: i32 = 0;
                        let mut fail: Option<String> = None;
                        // In return mode the final command runs for the first source only (`BuildContexts`).
                        let ret_terminal = branches.iter().any(|b| b.returning);
                        if ret_terminal {
                            branches.truncate(1);
                        }
                        for exec in &branches {
                            ctx.parsed.exec = Some(Box::new(exec.clone()));
                            let mut ci = i;
                            let mut cond_count = 0;
                            let mut blocked = false;
                            let holds = match self.eval_execute_condition(ctx, exec, &path, &mut ci, run_idx, &mut cond_count, &mut blocked) {
                                Ok(holds) => holds,
                                Err(e) => {
                                    // The test threw: the callback still gets `onFailure`, then the error is
                                    // swallowed when forked and reported otherwise.
                                    for sink in &exec.stores {
                                        sink.apply(ctx, false, 0);
                                    }
                                    if forked {
                                        continue;
                                    }
                                    return Err(e);
                                }
                            };
                            if blocked {
                                // An empty function set queues nothing, so no handler runs and
                                // the `store` callback is never invoked (`scheduleFunctionConditions
                                // AndTest` returns before the per-source loop).
                                continue;
                            }
                            let pass = holds == want;
                            // The handler's return: the count on a numeric `if` pass,
                            // 1 on every other pass, 0 on a failure.
                            let value = if pass {
                                if numeric && want { cond_count } else { 1 }
                            } else {
                                0
                            };
                            if pass {
                                if numeric && want {
                                    ctx.output.push(lang_msg("commands.execute.conditional.pass_count", &[&cond_count.to_string()]));
                                } else {
                                    ctx.output.push(lang_msg("commands.execute.conditional.pass", &[]));
                                }
                                total = total.wrapping_add(value);
                            } else if !forked {
                                fail = Some(if numeric && !want {
                                    lang_msg("commands.execute.conditional.fail_count", &[&cond_count.to_string()])
                                } else {
                                    lang_msg("commands.execute.conditional.fail", &[])
                                });
                            }
                            // The handler is a command run through `ContextChain.runExecutable`, which reports
                            // `onCommandComplete` (the `store` callback chain) BEFORE it swallows a forked
                            // failure, so every branch writes its `(pass, value)`: a failure stores 0.
                            for sink in &exec.stores {
                                sink.apply(ctx, pass, value);
                            }
                        }
                        if let Some(e) = fail {
                            return Err(e);
                        }
                        if ret_terminal {
                            // The `executes` handler is the final command of the return frame: its own
                            // `(success, count)` is the frame's value (`BuildContexts`).
                            RETURN_STATE.with(|s| s.set(RETURN_RAN));
                            ctx.result = Some((total != 0, total));
                        } else {
                            ctx.result = Some((true, total));
                        }
                        return Ok(());
                    }
                    // Non-terminal: the condition node is a `fork`, so forked mode starts before its modifier runs
                    // (`BuildContexts`; `ExecuteCommand`): a source whose test throws
                    // is dropped silently, as is one that fails or queues nothing (`ExecuteCommand.expect`,
                    // ).
                    forked = true;
                    let mut kept = Vec::with_capacity(branches.len());
                    let mut advanced = i;
                    for exec in branches {
                        ctx.parsed.exec = Some(Box::new(exec.clone()));
                        let mut ci = i;
                        let mut cond_count = 0;
                        let mut blocked = false;
                        let Ok(holds) = self.eval_execute_condition(ctx, &exec, &path, &mut ci, run_idx, &mut cond_count, &mut blocked) else {
                            continue;
                        };
                        advanced = ci;
                        if blocked || holds != want {
                            continue;
                        }
                        kept.push(exec);
                    }
                    i = advanced;
                    branches = kept;
                }
                "on" => {
                    // `execute on <relation>` (`ExecuteCommand`,
                    // `createRelationOperations`) is declared in the tree, but the
                    // relation literals carry no capture in `Parsed::path`, so there
                    // is no entity to swap to yet. Residue recorded in
                    // docs/plan/v3-commands-a.md (row 7).
                    i += 1;
                }
                _ => {
                    // Unknown modifier literal — skip it (the
                    // tree only declares the vanilla set).
                    i += 1;
                }
            }
            if branches.is_empty() {
                // `ContextChain.executeAll` (`brigadier/context/ContextChain`):
                // no source passes the fork, so the command returns 0 without
                // running the tail. In return mode the frame falls through as a failure
                // (`BuildContexts`).
                if start_returning && return_scope {
                    ctx.result = Some((false, 0));
                }
                return Ok(());
            }
        }
        let Some(parsed) = parsed else {
            // A chain with no `run` tail ends on a condition, handled above.
            return Ok(());
        };
        // Dispatch the tail once per branch (`ContextChain.executeAll`,
        // `brigadier/context/ContextChain`): every branch runs the
        // inner command, its output is queued in fork order, a `store` sink is
        // written per branch, and the command's result is the branch count when
        // the chain forked (`runExecutable` returns 1 per fork) or the single
        // branch's result otherwise.
        // `run` redirects to the root, so `execute store … run execute … run X` is one flat chain: the nested
        // chain's final sources keep the outer callbacks (`withCallback(cb, CommandResultCallback::chain)`,
        // `ExecuteCommand`) and call them, outer first, with the final command's own result. The
        // nested `dispatch_execute` applies `exec.stores` itself, so the outer stage must not write them again.
        // The tail re-enters this function exactly when `dispatch` routes it back here (its path holds the
        // `execute` root), whether it is `execute …` itself or `return run execute …`.
        let tail_is_execute = self.execute_root.is_some_and(|exec| {
            parsed.path.iter().any(|(i, _)| *i == exec) && self.nodes[parsed.node].executable
        });
        // `BuildContexts`: in return mode (`return run <command>`) the FINAL command runs for the first
        // source only. The sources of the whole flat chain flow through every nested stage first, so a tail that
        // re-enters `execute` keeps them all and the nested chain stops after the first final command it runs.
        let ret_mode = branches.iter().any(|b| b.returning) || tail_return;
        let tail_scope = tail_return && !branches.iter().any(|b| b.returning);
        let _tail_scope_guard = tail_scope.then(ReturnScope::enter);
        let return_scope = return_scope || tail_scope;
        if ret_mode && !tail_is_execute {
            branches.truncate(1);
        }
        if tail_return && !tail_is_execute {
            // The chain reached its `return run` stage with sources left: the function ends here
            // (`ReturnCommand`). A tail that re-enters `execute` may still empty before the stage; the
            // nested chain sets the flag itself (`own_return`, or its own `tail_return`) when its sources survive.
            RETURN_REACHED.with(|r| r.set(true));
        }
        let mut total: i32 = 0;
        for exec in &branches {
            if ret_mode && RETURN_STATE.with(|s| s.get()) == RETURN_RAN {
                break;
            }
            let mut tail = parsed.clone();
            let mut tail_exec = exec.clone();
            tail_exec.forked = forked;
            tail_exec.returning = ret_mode;
            tail.exec = Some(Box::new(tail_exec));
            ctx.parsed = tail;
            ctx.result = None;
            ctx.reports_nothing = false;
            let before = ctx.output.len();
            let r = self.dispatch(ctx);
            if ret_mode && !tail_is_execute {
                RETURN_STATE.with(|s| s.set(RETURN_RAN));
            }
            // `CommandResultCallback.onResult` (`CommandResultCallback`): every
            // chained `store` sink writes the inner command's counts after it finishes —
            // success 0 on failure (`ExecuteCommand`).
            if !tail_is_execute && !exec.stores.is_empty() {
                let outcome = match &r {
                    Ok(()) => match ctx.result {
                        // The inner command's own `(success, result)` when it reported one (`/function`, `/return`,
                        // `/schedule`). A command that reported nothing (`reports_nothing`: a function with no return)
                        // invokes no callback, so no store is written; otherwise the output count.
                        Some((success, value)) => Some((success, value)),
                        None if ctx.reports_nothing => None,
                        None => Some((true, (ctx.output.len() - before).max(1) as i32)),
                    },
                    Err(_) => Some((false, 0)),
                };
                if let Some((success, value)) = outcome {
                    for sink in &exec.stores {
                        sink.apply(ctx, success, value);
                    }
                }
            }
            match r {
                Ok(()) => {
                    total = total.wrapping_add(if forked {
                        1
                    } else {
                        match ctx.result {
                            Some((_, value)) => value,
                            None if ctx.reports_nothing => 0,
                            None => (ctx.output.len() - before).max(1) as i32,
                        }
                    });
                }
                Err(_) if forked => {
                    // `runExecutable` swallows a forked branch's failure (`ContextChain`) after
                    // `onCommandComplete(false, 0)`, so a return frame's consumer sees the failure.
                    if ret_mode {
                        ctx.result = Some((false, 0));
                    }
                }
                Err(e) => return Err(e),
            }
        }
        if ret_mode {
            // `BuildContexts`: the return callback is chained onto the first final source, so the
            // frame's value is the final command's own `(success, result)`, which `ctx.result` already holds.
            // A frame that ran nothing falls through as a failure (`FallthroughTask`).
            if return_scope && RETURN_STATE.with(|s| s.get()) != RETURN_RAN {
                ctx.result = Some((false, 0));
            }
        } else if forked || branches.len() > 1 {
            ctx.result = Some((true, total));
        }
        Ok(())
    }

    /// `checkMatchingData(provider.access(c), path)` for
    /// `execute if|unless data` (`ExecuteCommand`).
    fn exec_data_count(
        &self,
        ctx: &mut CommandCtx,
        provider: &str,
        capture: &str,
        path_raw: &str,
    ) -> Result<usize, String> {
        crate::data_cmds::count_matching_pub(ctx, provider, capture, path_raw)
    }


    /// `EntityArgument.getOptionalEntities` for an `/execute` fork modifier
    /// (`ExecuteCommand`): every match of
    /// the selector, or the one entity a bare name/UUID addresses. An empty
    /// match is not an error — the fork simply produces no branches
    /// (`ContextChain.executeAll`, `brigadier/context/ContextChain`).
    fn resolve_exec_entities(&self, ctx: &CommandCtx, arg: &str) -> Result<Vec<i32>, String> {
        if selectors::EntitySelector::is_selector(arg) {
            let sel = selectors::EntitySelector::parse(arg)
                .map_err(|e| format!("Argument '{arg}' is not a valid selector: {e}"))?;
            Ok(sel.resolve(ctx)?.into_iter().map(|m| m.id).collect())
        } else if let Some(uuid) = parse_uuid(arg) {
            // `EntitySelectorParser.parseNameOrUUID`: the UUID
            // form `includesEntities`, so `/execute as <uuid>` runs as that
            // entity whatever its type — the same rule as every other entity
            // argument.
            Ok(ctx.server.find_entity_by_uuid(uuid).into_iter().collect())
        } else {
            // A bare name: only players are addressable.
            Ok(ctx.server.find_player(arg).into_iter().collect())
        }
    }

    /// Run `f` against each source of a redirect stage (`BuildContexts`): a source whose modifier throws
    /// is dropped silently once the chain has forked (`handleError(e, forkedMode)`), and fails the command before
    /// that. Each source is installed in `ctx.parsed.exec` while `f` runs.
    fn retain_sources(
        &self,
        ctx: &mut CommandCtx,
        branches: Vec<ExecSource>,
        forked: bool,
        mut f: impl FnMut(&mut CommandCtx, &mut ExecSource) -> Result<(), String>,
    ) -> Result<Vec<ExecSource>, String> {
        let mut kept = Vec::with_capacity(branches.len());
        for mut exec in branches {
            ctx.parsed.exec = Some(Box::new(exec.clone()));
            match f(ctx, &mut exec) {
                Ok(()) => kept.push(exec),
                Err(e) if !forked => return Err(e),
                Err(_) => {}
            }
        }
        Ok(kept)
    }

    /// The `(branch index, entity id)` pairs one entity-forking stage produces, in branch order. A fork's
    /// function runs once per source with that source as `c.getSource()` (`ContextChain.executeAll`,
    /// `brigadier/context/ContextChain`), so the selector is resolved against each branch's own
    /// source: `@s` is that branch's entity, `~`/`^` and `distance` start at its position. The branch
    /// source is installed in `ctx.parsed.exec` while it resolves. `None` when the stage reaches the fork
    /// limit: `BuildContexts` rejects `nextSources.size() + newSources.size() >= forkLimit` before it
    /// allocates (`tasks/BuildContexts`).
    fn exec_fork_targets(
        &self,
        ctx: &mut CommandCtx,
        branches: &[ExecSource],
        arg: &str,
        fork_limit: usize,
    ) -> Result<Option<Vec<(usize, i32)>>, String> {
        // A selector that does not parse is a command-syntax error at parse time in vanilla, not a per-source one.
        if selectors::EntitySelector::is_selector(arg) {
            if let Err(e) = selectors::EntitySelector::parse(arg) {
                return Err(format!("Argument '{arg}' is not a valid selector: {e}"));
            }
        }
        let mut out: Vec<(usize, i32)> = Vec::new();
        for (b, exec) in branches.iter().enumerate() {
            ctx.parsed.exec = Some(Box::new(exec.clone()));
            // Every stage that calls this is a `fork`: a source whose targets cannot be read is dropped silently
            // (`BuildContexts`, forked mode).
            let Ok(eids) = self.resolve_exec_entities(ctx, arg) else { continue };
            if out.len().checked_add(eids.len()).map_or(true, |total| total >= fork_limit) {
                return Ok(None);
            }
            out.extend(eids.into_iter().map(|eid| (b, eid)));
        }
        Ok(Some(out))
    }

    /// `entity.level()` for the `at` modifier's `withLevel` (`ExecuteCommand`).
    fn exec_entity_level(&self, ctx: &CommandCtx, eid: i32) -> beichen_state::level::LevelId {
        if ctx.server.players().players.contains_key(&eid) {
            ctx.server.player_level(eid)
        } else {
            ctx.server.entity_level(eid)
        }
    }

    /// An entity's (position, rotation) — the `at` modifier's
    /// source swap (`CommandSourceStack.withPosition` +
    /// `withRotation`).
    fn exec_entity_transform(
        &self,
        ctx: &CommandCtx,
        eid: i32,
    ) -> Result<((f64, f64, f64), (f32, f32)), String> {
        // `Entity.position()` is the feet; the store keeps a non-player's physics centre (`feet_pos`).
        if let Some(p) = ctx.server.players().players.get(&eid) {
            Ok(((p.pos.x, p.pos.y, p.pos.z), (p.y_rot, p.x_rot)))
        } else if let Some(ent) = ctx.server.entity_of(eid) {
            let feet = ent.feet_pos();
            Ok(((feet.x, feet.y, feet.z), (ent.y_rot, ent.x_rot)))
        } else {
            Err(format!("Entity {eid} is not loaded"))
        }
    }

    /// Resolve a 3-token coordinate triple against the current source of the chain (the `positioned`/`facing`
    /// modifiers and the conditions after them), through the shared [`resolve_vec3`]: `~` relatives, the
    /// x/z center correction for an unwritten decimal, and `^` local coordinates against the chain's
    /// rotation (`ExecuteCommand.register` uses `Vec3Argument.vec3()` for both,
    /// `ExecuteCommand`). The base is the chain's accumulated position: an earlier
    /// `positioned` in the same chain moves it (`ExecuteCommand`), and the executor's own feet
    /// otherwise.
    fn exec_position(
        &self,
        ctx: &CommandCtx,
        exec: &ExecSource,
        toks: &[&str],
    ) -> Result<(f64, f64, f64), String> {
        let base = exec.position.unwrap_or_else(|| ctx.source_position());
        let base = toks.first().map_or(base, |t| coord_base(ctx, base, t));
        resolve_vec3(toks, base, ctx.source_rotation(), true)
    }

    /// `Entity.lookAt` rotation toward an entity
    /// (`Entity`) — the `facing entity`
    /// modifier's rotation swap.
    fn exec_look_at_entity(
        &self,
        ctx: &CommandCtx,
        target: i32,
        anchor: &str,
    ) -> Result<(f32, f32), String> {
        let (tx, ty, tz) = self.exec_entity_point(ctx, target, anchor)?;
        let (sx, sy, sz) = self.exec_source_point(ctx);
        Ok(self.look_at(sx, sy, sz, tx, ty, tz))
    }

    /// `Entity.lookAt` rotation toward a point — the `facing
    /// <pos>` modifier's rotation swap
    /// (`ExecuteCommand`).
    fn exec_look_at_pos(
        &self,
        ctx: &CommandCtx,
        x: f64,
        y: f64,
        z: f64,
    ) -> Result<(f32, f32), String> {
        let (sx, sy, sz) = self.exec_source_point(ctx);
        Ok(self.look_at(sx, sy, sz, x, y, z))
    }

    /// The source's anchor-applied look-from point (`CommandSourceStack.getAnchor`/`EntityAnchor.apply(source)`,
    /// `EntityAnchorArgument`): the source position, raised by the executing entity's own eye height
    /// (`Entity.getEyeHeight`) under `anchored eyes`; a source with no entity has no eye height and stays put.
    fn exec_source_point(&self, ctx: &CommandCtx) -> (f64, f64, f64) {
        ctx.anchor_position()
    }

    /// The target entity's anchor point (feet or eyes) —
    /// `EntityAnchorArgument.Anchor.apply(entity)` (`EntityAnchorArgument`): its feet
    /// position, raised by its own `getEyeHeight()` for `eyes`.
    fn exec_entity_point(
        &self,
        ctx: &CommandCtx,
        eid: i32,
        anchor: &str,
    ) -> Result<(f64, f64, f64), String> {
        let (x, y, z) = self.exec_entity_transform(ctx, eid)?.0;
        match entity_eye_height(ctx.server, eid).filter(|_| anchor == "eyes") {
            Some(h) => Ok((x, y + h, z)),
            None => Ok((x, y, z)),
        }
    }

    /// `Entity.lookAt` math (`Entity`):
    /// `xRot = wrap(-(atan2(yd, sd) * 57.2957763671875))`,
    /// `yRot = wrap(atan2(zd, xd) * 57.2957763671875 - 90)`
    /// where `sd = sqrt(xd² + zd²)`.
    fn look_at(
        &self,
        sx: f64,
        sy: f64,
        sz: f64,
        tx: f64,
        ty: f64,
        tz: f64,
    ) -> (f32, f32) {
        let xd = tx - sx;
        let yd = ty - sy;
        let zd = tz - sz;
        let sd = (xd * xd + zd * zd).sqrt();
        let x_rot = crate::wrap_degrees((-(mc_rules::mth::atan2(yd, sd) * 57.2957763671875)) as f32);
        let y_rot = crate::wrap_degrees((mc_rules::mth::atan2(zd, xd) * 57.2957763671875 - 90.0) as f32);
        (y_rot, x_rot)
    }

    /// Evaluate an `execute if|unless <condition>` subtree
    /// (`ExecuteCommand`) against the accumulated
    /// `ExecSource`. Returns whether the condition holds;
    /// advances `i` past the condition's nodes (up to `run_idx`).
    ///
    /// Every condition the tree declares is evaluated against the runtime the server has: `entity`, `loaded`,
    /// `dimension`, `data`, `items`, `slots`, `blocks`, `score`, `predicate`, `biome`, `function` and `stopwatch`.
    /// Unknown kinds evaluate as `false`.
    /// `blocked` is set when the condition queues nothing (a function name with no functions): no source passes,
    /// so the chain stops for `if` and `unless` alike (`ExecuteCommand`).
    fn eval_execute_condition(
        &self,
        ctx: &mut CommandCtx,
        exec: &ExecSource,
        path: &[(usize, String)],
        i: &mut usize,
        run_idx: usize,
        count: &mut i32,
        blocked: &mut bool,
    ) -> Result<bool, String> {
        // The condition literal is path[*i]; its first child
        // (the condition kind) is path[*i + 1].
        let kind_node = path.get(*i + 1).ok_or("execute: empty condition")?.0;
        let kind = match &self.nodes[kind_node].kind {
            NodeKind::Literal(n) => n.as_str(),
            _ => "",
        };
        *i += 2; // skip `if|unless` + the condition kind
        match kind {
            // if entity <entities:Entity> — `EntityArgument.getOptionalEntities(...)`
            // resolved once: the condition holds when the set is non-empty and the
            // COUNT it reports when the chain ends here is the set's size
            // (`createNumericConditionalHandler`, `ExecuteCommand`).
            // A non-matching entity (or a bare name that is no online player) makes the
            // condition FALSE, not an error (`addConditional`'s predicate).
            "entity" => {
                let arg = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                *count = if selectors::EntitySelector::is_selector(&arg) {
                    let sel = selectors::EntitySelector::parse(&arg)
                        .map_err(|e| format!("Argument '{arg}' is not a valid selector: {e}"))?;
                    sel.resolve(ctx)?.len() as i32
                } else {
                    // A bare name: the condition holds
                    // when a player with that name is
                    // online (`EntityArgument` resolves
                    // a bare word to a player).
                    i32::from(ctx.server.find_player(&arg).is_some())
                };
                Ok(*count > 0)
            }
            // if loaded <pos:BlockPos> (`ExecuteCommand`, `isChunkLoaded`): the
            // chunk holding the position is resident at `FullChunkStatus.ENTITY_TICKING` with its entities loaded
            // (`level.areEntitiesLoaded`). A position in no loaded chunk is false, not an error:
            // `BlockPosArgument.getBlockPos` does not check the chunk.
            "loaded" => {
                let pos = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let toks: Vec<&str> = pos.split_whitespace().collect();
                let (x, _, z) = self.exec_position(ctx, exec, &toks)?;
                let level = exec.level.unwrap_or_else(|| ctx.source_level());
                let cp = mc_data::math::ChunkPos::new(x.floor() as i32 >> 4, z.floor() as i32 >> 4);
                let world = &ctx.server.level(level).world;
                Ok(world.is_ticking(cp) && world.is_entity_ticking(cp) && world.entities_loaded(cp))
            }
            // if dimension <dimension:Dimension>
            "dimension" => {
                let dim = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let id: mc_protocol::Identifier = dim
                    .parse()
                    .map_err(|_| format!("Unknown dimension '{dim}'"))?;
                let cur = ctx
                    .server
                    .level(exec.level.unwrap_or_else(|| ctx.source_level()))
                    .dimension
                    .clone();
                Ok(cur == id)
            }
            // if biome <pos> <biome> (`ExecuteCommand`): the biome at the loaded position (`getLoadedBlockPos`,
            // then `level.getBiome`) is a member of the ResourceOrTag set: one id, or a `#tag`. A non-numeric conditional.
            "biome" => {
                let level = exec.level.unwrap_or_else(|| ctx.source_level());
                let pos_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                let raw = path.get(*i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 2;
                let toks: Vec<&str> = pos_raw.split_whitespace().collect();
                let (x, y, z) = self.exec_position(ctx, exec, &toks)?;
                let pos = mc_data::math::BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
                let allowed = fillbiome_cmds::biome_filter(&raw)?;
                world_cmds::check_loaded_in(ctx, pos, level)?;
                let biome = ctx.server.level(level).world.biome_at(pos).ok_or_else(|| lang_msg("argument.pos.unloaded", &[]))?;
                Ok(allowed.contains(&biome))
            }
            // if function <name> (`ExecuteCommand`): the functions run for the source and the condition holds
            // when their value is nonzero (`ExecuteIfFunctionCustomModifier`). `unless` negates it through the
            // caller, so an `unless` holds on a zero value. No function queues nothing: the chain stops (`blocked`).
            "function" => {
                let raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                match self.execute_function_condition(ctx, exec, &raw)? {
                    Some(value) => Ok(value != 0),
                    None => {
                        *blocked = true;
                        Ok(false)
                    }
                }
            }
            // if stopwatch <id> <range> (`ExecuteCommand`, `checkStopwatch`): the stopwatch's elapsed
            // seconds lie in the float range (`MinMaxBounds.Doubles.matches`). The range is read first (an argument error,
            // as it is parsed before the command runs); an unknown id is `commands.stopwatch.does_not_exist`
            // (`StopwatchCommand.ERROR_DOES_NOT_EXIST`).
            "stopwatch" => {
                let id_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                let range_raw = path.get(*i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 2;
                let (lo, hi) = stopwatch_cmds::parse_float_range(&range_raw)?;
                let id: mc_protocol::Identifier = id_raw.parse().map_err(|_| lang_msg("argument.id.invalid", &[]))?;
                let stopwatch = ctx
                    .server
                    .core().stopwatches
                    .get(&id)
                    .copied()
                    .ok_or_else(|| lang_msg("commands.stopwatch.does_not_exist", &[&id.to_string()]))?;
                let elapsed = stopwatch.elapsed_seconds(stopwatch_cmds::current_time());
                Ok(lo.map_or(true, |l| l <= elapsed) && hi.map_or(true, |h| elapsed <= h))
            }
            // if predicate <predicate> (`ExecuteCommand`): a `ResourceOrIdArgument.lootPredicate` — an id
            // in the datapack `predicate` registry, or an inline SNBT condition. An unknown id is
            // `argument.resource_or_id.no_such_element`, and an inline value that is not a condition is
            // `argument.resource_or_id.failed_to_parse`. The test is `checkCustomPredicate`.
            "predicate" => {
                let raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let owned;
                let condition: &mc_loot::LootCondition = if raw.starts_with('{') {
                    let compound = mc_nbt::snbt::parse_compound(&raw)
                        .map_err(|e| lang_msg("argument.resource_or_id.failed_to_parse", &[&e.to_string()]))?;
                    let json = mc_nbt::json::nbt_to_json(&mc_nbt::Tag::Compound(compound));
                    owned = mc_loot::parse_condition(&json)
                        .map_err(|e| lang_msg("argument.resource_or_id.failed_to_parse", &[&e.to_string()]))?;
                    &owned
                } else {
                    let full = if raw.contains(':') { raw.clone() } else { format!("minecraft:{raw}") };
                    let no_such = || predicate_no_such(ctx, &raw, &full);
                    let id: mc_protocol::Identifier = full.parse().map_err(|_| no_such())?;
                    ctx.server.core().predicates.resolve(&id).ok_or_else(no_such)?
                };
                let (x, y, z) = exec.position.unwrap_or_else(|| ctx.source_position());
                let entity = exec.entity.or(ctx.player);
                Ok(selectors::command_predicate_holds(ctx.server, condition, [x, y, z], entity))
            }
            // if score <target> <targetObjective> <op> <source> <sourceObjective> | matches <range>
            // (`ExecuteCommand`, `checkScore`): the operands are read in vanilla's order (target,
            // objective, then the source pair), and a missing score on either side is false, for `matches` too.
            "score" => {
                let target_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                let target_obj = path.get(*i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                let form = match path.get(*i + 2).map(|(n, _)| &self.nodes[*n].kind) {
                    Some(NodeKind::Literal(f)) => f.clone(),
                    _ => String::new(),
                };
                *i += 3;
                let a = scoreboard_cmds::condition_score(ctx, &target_raw, &target_obj)?;
                if form == "matches" {
                    let range_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                    *i += 1;
                    let (lo, hi) = random_cmds::parse_int_range(&range_raw)?;
                    return Ok(matches!(a, Some(v) if lo.map_or(true, |l| v >= l) && hi.map_or(true, |h| v <= h)));
                }
                let source_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                let source_obj = path.get(*i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 2;
                let b = scoreboard_cmds::condition_score(ctx, &source_raw, &source_obj)?;
                Ok(match (a, b) {
                    (Some(x), Some(y)) => match form.as_str() {
                        "=" => x == y,
                        "<" => x < y,
                        "<=" => x <= y,
                        ">" => x > y,
                        ">=" => x >= y,
                        _ => false,
                    },
                    _ => false,
                })
            }
            // if blocks <start> <end> <destination> <all|masked>
            // (`ExecuteCommand`, `checkRegions`): the condition holds when every compared cell matches,
            // and the count reported is the matching cells (`createNumericConditionalHandler`).
            "blocks" => {
                let level = exec.level.unwrap_or_else(|| ctx.source_level());
                let mut positions = Vec::with_capacity(3);
                for _ in 0..3 {
                    let raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                    *i += 1;
                    let toks: Vec<&str> = raw.split_whitespace().collect();
                    let (x, y, z) = self.exec_position(ctx, exec, &toks)?;
                    let pos = mc_data::math::BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
                    // `BlockPosArgument.getLoadedBlockPos` (BlockPosArgument) for each corner.
                    world_cmds::check_loaded_in(ctx, pos, level)?;
                    positions.push(pos);
                }
                let masked = match path.get(*i).map(|(n, _)| &self.nodes[*n].kind) {
                    Some(NodeKind::Literal(mode)) => mode == "masked",
                    _ => false,
                };
                *i += 1;
                match world_cmds::if_blocks_count(ctx, level, positions[0], positions[1], positions[2], masked)? {
                    Some(n) => {
                        *count = n as i32;
                        Ok(true)
                    }
                    None => {
                        *count = 0;
                        Ok(false)
                    }
                }
            }
            // if data <entity|block|storage> <source> <path>
            // (`ExecuteCommand`): the count of matching tags
            // (`checkMatchingData` = `NbtPath.countMatching`), reported when the chain ends here
            // (`createNumericConditionalHandler`).
            "data" => {
                // Find the provider literal (`entity`/`block`/`storage`),
                // then its accessor capture(s), then the path.
                let mut provider = String::new();
                while *i < run_idx {
                    if let NodeKind::Literal(n) = &self.nodes[path[*i].0].kind {
                        if matches!(n.as_str(), "entity" | "block" | "storage") {
                            provider = n.clone();
                            *i += 1;
                            break;
                        }
                    }
                    *i += 1;
                }
                let capture = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let path_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let matched = self.exec_data_count(ctx, &provider, &capture, &path_raw)?;
                *count = matched as i32;
                Ok(matched > 0)
            }
            // if items entity <entities> <slots> <item_predicate>
            // if items block <pos> <slots> <item_predicate>
            // (`ExecuteCommand`): the count of matching items. The condition holds
            // when it is positive; the count is what a tail-less `if` reports.
            "items" => {
                let form = match path.get(*i).map(|(n, _)| &self.nodes[*n].kind) {
                    Some(NodeKind::Literal(form)) => form.clone(),
                    _ => String::new(),
                };
                *i += 1;
                let source = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                let slots = path.get(*i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                let predicate = path.get(*i + 2).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 3;
                let spec = item_slots::parse_spec(&slots)?;
                let predicate = item_predicate::parse(&predicate)?;
                *count = self.count_items(ctx, exec, &form, &source, &spec, &predicate)?;
                Ok(*count > 0)
            }
            // if slots entity <entities> <slots> | block <pos> <slots>
            // (`ExecuteCommand` → `countSlots`, `ExecuteCommand`): the number of slots the source selects.
            "slots" => {
                let form = match path.get(*i).map(|(n, _)| &self.nodes[*n].kind) {
                    Some(NodeKind::Literal(form)) => form.clone(),
                    _ => String::new(),
                };
                *i += 1;
                let source = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                let slots = path.get(*i + 1).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 2;
                let spec = item_slots::parse_spec(&slots)?;
                *count = self.count_slots(ctx, exec, &form, &source, &spec)?;
                Ok(*count > 0)
            }
            // if block <pos> <predicate> — `<predicate>` is one capture
            // (the raw `[#]name[props]{snbt}` text); test it against the
            // block state at `<pos>` (`ExecuteCommand` →
            // `BlockPredicateArgument.BlockPredicate.test`).
            "block" => {
                let pos_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let pred_raw = path.get(*i).map(|(_, c)| c.clone()).unwrap_or_default();
                *i += 1;
                let toks: Vec<&str> = pos_raw.split_whitespace().collect();
                let (x, y, z) = self.exec_position(ctx, exec, &toks)?;
                let pred = crate::clone_cmds::parse_block_predicate(&pred_raw)?;
                let level = exec.level.unwrap_or_else(|| ctx.source_level());
                let pos = mc_data::math::BlockPos::new(
                    x.floor() as i32,
                    y.floor() as i32,
                    z.floor() as i32,
                );
                // `BlockPosArgument.getLoadedBlockPos(c, "pos")` (`ExecuteCommand`): an unloaded or
                // out-of-world position throws `argument.pos.unloaded`/`outofworld` instead of reading as air.
                world_cmds::check_loaded_in(ctx, pos, level)?;
                Ok(pred.matches(ctx.server, level, pos))
            }
            // Kinds the tree does not declare (none today) evaluate as false.
            _ => {
                // Skip the remaining condition nodes (their
                // captures) up to `run_idx`.
                while *i < run_idx {
                    *i += 1;
                }
                Ok(false)
            }
        }
    }

    /// `ExecuteCommand.countItems` (`ExecuteCommand`): the summed count of the stacks
    /// the source's slots select and `predicate` accepts (`ItemAccessor.getSlots` then `SlotCollection.itemCopies`).
    fn count_items(
        &self,
        ctx: &mut CommandCtx,
        exec: &ExecSource,
        form: &str,
        source: &str,
        spec: &item_slots::SlotSpec,
        predicate: &item_predicate::ItemPredicate,
    ) -> Result<i32, String> {
        let col = self.execute_slots(&*ctx, exec, form, source, spec)?;
        // `SlotCollection.itemCopies` reads every selected slot, and a pending container rolls then.
        Ok(col.read_items(ctx).iter().filter(|s| predicate.test(s)).map(|s| s.count).sum())
    }

    /// `ExecuteCommand.countSlots` (`ExecuteCommand`): `SlotCollection.size()` of the slots the source selects.
    fn count_slots(
        &self,
        ctx: &mut CommandCtx,
        exec: &ExecSource,
        form: &str,
        source: &str,
        spec: &item_slots::SlotSpec,
    ) -> Result<i32, String> {
        let col = self.execute_slots(&*ctx, exec, form, source, spec)?;
        // `size()` reads stacks only for `Filtered`/`FlatMapped` (`SlotCollection`);
        // a plain slot range counts its slots without `getItem`, so `/execute if slots block <pot>` leaves a
        // pending table pending.
        if col.size_reads_items() {
            item_cmds::roll_container_loot_targets(ctx, &col.block_targets());
        }
        Ok(Self::col_size(&*ctx, &col) as i32)
    }

    /// `ItemAccessor.getSlots` for an execute source: an entity source concatenates each selected
    /// entity's slots (`EntityItemAccessor`); a block source is its container
    /// (`BlockItemAccessor`, `ERROR_SOURCE_NOT_A_CONTAINER` when not one).
    fn execute_slots(
        &self,
        ctx: &CommandCtx,
        exec: &ExecSource,
        form: &str,
        source: &str,
        spec: &item_slots::SlotSpec,
    ) -> Result<item_slots::Col, String> {
        let targets: Vec<item_slots::Target> = if form == "entity" {
            self.execute_entity_ids(ctx, exec, source)?.into_iter().map(item_slots::Target::Entity).collect()
        } else {
            let toks: Vec<&str> = source.split_whitespace().collect();
            let (x, y, z) = self.exec_position(ctx, exec, &toks)?;
            let pos = mc_data::math::BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
            let level = exec.level.unwrap_or_else(|| ctx.source_level());
            world_cmds::check_loaded(ctx, pos)?;
            vec![item_slots::Target::Block(level, pos)]
        };
        let parts = targets
            .into_iter()
            .map(|target| item_slots::build(ctx, spec, target, true))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(item_slots::Col::Concat(parts))
    }

    /// The entity ids an execute entity source selects (`EntityArgument.getOptionalEntities`, or a player name).
    fn execute_entity_ids(&self, ctx: &CommandCtx, exec: &ExecSource, selector: &str) -> Result<Vec<i32>, String> {
        let source = selectors::SelectorSource {
            level: exec.level.unwrap_or_else(|| ctx.source_level()),
            pos: exec.position.unwrap_or_else(|| ctx.source_position()),
            entity: exec.entity.or_else(|| ctx.source_entity()),
            selectors: ctx.may_use_selectors(),
        };
        if selectors::EntitySelector::is_selector(selector) {
            let sel = selectors::EntitySelector::parse(selector)
                .map_err(|e| format!("Argument '{selector}' is not a valid selector: {e}"))?;
            Ok(sel.resolve_from(&*ctx.server, &source)?.into_iter().map(|e| e.id).collect())
        } else {
            Ok(ctx.server.find_player(selector).into_iter().collect())
        }
    }

    /// `SlotCollection.size` (`SlotCollection`, `40-41`, `74-76`, `107-108`, `146-148`, `209-210`,
    /// `237-239`, `267-269`): the number of slots a collection holds.
    fn col_size(ctx: &CommandCtx, col: &item_slots::Col) -> usize {
        match col {
            item_slots::Col::Empty => 0,
            item_slots::Col::Slots(slots) => slots.len(),
            item_slots::Col::Concat(parts) => parts.iter().map(|p| Self::col_size(ctx, p)).sum(),
            // `FlatMapped.size` (`SlotCollection`): the component stacks of every parent stack.
            item_slots::Col::Filter(..) | item_slots::Col::Contents { .. } => col.item_copies(ctx).len(),
            item_slots::Col::Limit(inner, n) => Self::col_size(ctx, inner).min(*n),
        }
    }

    /// Resolve an op level for a node path (highest required op along the
    /// path — used by `parse` callers that want to pre-check).
    pub fn op_of(&self, node: usize) -> u8 {
        self.nodes[node].op
    }

    /// Register the vanilla `execute` tree
    /// (`ExecuteCommand`). All modifier nodes
    /// carry the `execute` op requirement (2) and redirect
    /// back to `execute`; the terminal `run` node redirects
    /// to the ROOT dispatcher. The tree is declared on the
    /// wire for tab-completion; `Dispatcher::dispatch`
    /// intercepts the `run` tail (`execute_run` field) and
    /// replays the modifier chain from `Parsed::path`.
    pub(crate) fn register_execute(&mut self, exec: usize) {
        // execute run <command> — `run` redirects to
        // the ROOT dispatcher (`ExecuteCommand`):
        // any command may follow, parsed from the root.
        // The wire packet carries ONLY the redirect edge
        // (no `command` child) — vanilla's `run` node is
        // `literal("run").redirect(root)`.
        let run = self.child(exec, NodeKind::Literal("run".into()), 2);
        self.nodes[run].redirect = Some(0);
        self.execute_root = Some(exec);

        // execute as <targets:Entity> — swaps the source
        // ENTITIES (`CommandSourceStack.withEntity`,
        // `ExecuteCommand`).
        let as_lit = self.child(exec, NodeKind::Literal("as".into()), 2);
        let as_targets = self.child(
            as_lit,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        self.nodes[as_targets].redirect = Some(exec);

        // execute at <targets:Entity> — swaps position AND
        // rotation (`withPosition` + `withRotation`,
        // `ExecuteCommand`).
        let at = self.child(exec, NodeKind::Literal("at".into()), 2);
        let at_targets = self.child(
            at,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        self.nodes[at_targets].redirect = Some(exec);

        // execute in <dimension:Dimension> — swaps the level
        // (`withLevel`, `ExecuteCommand`).
        let inl = self.child(exec, NodeKind::Literal("in".into()), 2);
        let in_dim = self.child(
            inl,
            NodeKind::Argument { name: "dimension".into(), arg: ArgumentKind::Dimension },
            2,
        );
        self.nodes[in_dim].redirect = Some(exec);

        // execute positioned <pos:Vec3> — swaps position only
        // (`withPosition`, `ExecuteCommand`);
        // `positioned as <targets>` swaps to each entity.
        let positioned = self.child(exec, NodeKind::Literal("positioned".into()), 2);
        let pos_arg = self.child(
            positioned,
            NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::Vec3 },
            2,
        );
        self.nodes[pos_arg].redirect = Some(exec);
        let positioned_as = self.child(positioned, NodeKind::Literal("as".into()), 2);
        let positioned_as_targets = self.child(
            positioned_as,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        self.nodes[positioned_as_targets].redirect = Some(exec);
        // `execute positioned over <heightmap:Heightmap>` —
        // the motion-blocking column scan
        // (`ExecuteCommand`).
        let positioned_over = self.child(positioned, NodeKind::Literal("over".into()), 2);
        let over_heightmap = self.child(
            positioned_over,
            NodeKind::Argument { name: "heightmap".into(), arg: ArgumentKind::Heightmap },
            2,
        );
        self.nodes[over_heightmap].redirect = Some(exec);

        // execute rotated <rot:Rotation> — swaps rotation only
        // (`withRotation`, `ExecuteCommand`);
        // `rotated as <targets>` swaps to each entity.
        let rotated = self.child(exec, NodeKind::Literal("rotated".into()), 2);
        let rot_arg = self.child(
            rotated,
            NodeKind::Argument { name: "rot".into(), arg: ArgumentKind::Rotation },
            2,
        );
        self.nodes[rot_arg].redirect = Some(exec);
        let rotated_as = self.child(rotated, NodeKind::Literal("as".into()), 2);
        let rotated_as_targets = self.child(
            rotated_as,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        self.nodes[rotated_as_targets].redirect = Some(exec);

        // execute facing <pos:Vec3> | entity <targets> [anchor]
        // — rotates toward the point/entity
        // (`withRotation` from `Entity.lookAt`,
        // `ExecuteCommand`).
        let facing = self.child(exec, NodeKind::Literal("facing".into()), 2);
        let facing_pos = self.child(
            facing,
            NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::Vec3 },
            2,
        );
        self.nodes[facing_pos].redirect = Some(exec);
        let facing_entity = self.child(facing, NodeKind::Literal("entity".into()), 2);
        let facing_targets = self.child(
            facing_entity,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        let facing_anchor = self.child(
            facing_targets,
            NodeKind::Argument { name: "anchor".into(), arg: ArgumentKind::EntityAnchor },
            2,
        );
        self.nodes[facing_anchor].redirect = Some(exec);

        // execute anchored <anchor:EntityAnchor> — swaps the
        // anchor (`withAnchor`, `ExecuteCommand`).
        let anchored = self.child(exec, NodeKind::Literal("anchored".into()), 2);
        let anchor_arg = self.child(
            anchored,
            NodeKind::Argument { name: "anchor".into(), arg: ArgumentKind::EntityAnchor },
            2,
        );
        self.nodes[anchor_arg].redirect = Some(exec);

        // execute align <axes:Swizzle> — floors the position to
        // the given axes (`withPosition`, `ExecuteCommand`).
        let align = self.child(exec, NodeKind::Literal("align".into()), 2);
        let align_axes = self.child(
            align,
            NodeKind::Argument { name: "axes".into(), arg: ArgumentKind::Swizzle },
            2,
        );
        self.nodes[align_axes].redirect = Some(exec);

        // execute on <context> — swaps to a related entity
        // (`ExecuteCommand`); the context
        // literals (`owner`/`leasher`/`target`/…) redirect
        // back to `execute`.
        let on = self.child(exec, NodeKind::Literal("on".into()), 2);
        for ctx_name in ["owner", "leasher", "target", "attacker", "vehicle", "controller", "origin", "passengers"] {
            let c = self.child(on, NodeKind::Literal(ctx_name.into()), 2);
            self.nodes[c].redirect = Some(exec);
        }

        // execute summon <entity:Resource> — sets the summoning
        // entity context (`ExecuteCommand`).
        let summon = self.child(exec, NodeKind::Literal("summon".into()), 2);
        let summon_entity = self.child(
            summon,
            NodeKind::Argument { name: "entity".into(), arg: ArgumentKind::Resource { registry: "minecraft:entity_type".into() } },
            2,
        );
        self.nodes[summon_entity].redirect = Some(exec);
        self.nodes[summon_entity].suggestion = Some("minecraft:summonable_entities".parse().unwrap());

        // execute if|unless <condition> — condition nodes are
        // executable themselves (they run the `run` tail only
        // when the condition holds; `ExecuteCommand`).
        // The full condition set (block/biome/loaded/dimension/
        // score/blocks/entity/predicate/function/items/
        // stopwatch/data) is declared for the wire packet and
        // tab-completion; `if`/`unless` evaluation re-dispatches
        // the `run` tail through `Dispatcher::dispatch`.
        for cond in ["if", "unless"] {
            let c = self.child(exec, NodeKind::Literal(cond.into()), 2);
            self.register_execute_conditions(exec, c);
        }

        // execute store <result|success> … — declares the
        // store targets for the wire packet; the value write
        // itself happens after the `run` tail succeeds
        // (`ExecuteCommand`). Declared shape only
        // (no behavioural port — the stored-value sinks
        // scoreboard/bossbar/entity/block/storage are not
        // wired in this server yet).
        let store = self.child(exec, NodeKind::Literal("store".into()), 2);
        for kind in ["result", "success"] {
            let k = self.child(store, NodeKind::Literal(kind.into()), 2);
            // store <kind> score <targets:ScoreHolder> <objective>
            let score = self.child(k, NodeKind::Literal("score".into()), 2);
            let score_targets = self.child(
                score,
                NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::ScoreHolder },
                2,
            );
            self.ask_server(score_targets);
            let score_obj = self.child(
                score_targets,
                NodeKind::Argument { name: "objective".into(), arg: ArgumentKind::Objective },
                2,
            );
            self.nodes[score_obj].redirect = Some(exec);
            // store <kind> bossbar <id> <value|max>
            let bossbar = self.child(k, NodeKind::Literal("bossbar".into()), 2);
            let boss_id = self.child(
                bossbar,
                NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation },
                2,
            );
            self.ask_server(boss_id);
            for vm in ["value", "max"] {
                let v = self.child(boss_id, NodeKind::Literal(vm.into()), 2);
                self.nodes[v].redirect = Some(exec);
            }
            // store <kind> entity <target> <path> <type> <scale>
            let entity = self.child(k, NodeKind::Literal("entity".into()), 2);
            let ent_target = self.child(
                entity,
                NodeKind::Argument { name: "target".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
                2,
            );
            let ent_path = self.child(
                ent_target,
                NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
                2,
            );
            self.register_store_type(exec, ent_path);
            // store <kind> block <targetPos> <path> <type> <scale>
            let block = self.child(k, NodeKind::Literal("block".into()), 2);
            let blk_pos = self.child(
                block,
                NodeKind::Argument { name: "target".into(), arg: ArgumentKind::BlockPos },
                2,
            );
            let blk_path = self.child(
                blk_pos,
                NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
                2,
            );
            self.register_store_type(exec, blk_path);
            // store <kind> storage <target> <path> <type> <scale>
            let storage = self.child(k, NodeKind::Literal("storage".into()), 2);
            let st_target = self.child(
                storage,
                NodeKind::Argument { name: "target".into(), arg: ArgumentKind::ResourceLocation },
                2,
            );
            self.ask_server(st_target);
            let st_path = self.child(
                st_target,
                NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
                2,
            );
            self.register_store_type(exec, st_path);
        }
    }

    /// `execute store … <int|float|short|long|double|byte> <scale>`
    /// (`ExecuteCommand`) — the numeric type
    /// literal and its `scale:Double` argument (declared as a
    /// `brigadier:double`; `ArgumentKind::Word` is the local
    /// stand-in — the scale is only read when the store sink is
    /// wired, which is not yet).
    fn register_store_type(&mut self, exec: usize, path_node: usize) {
        for ty in ["int", "float", "short", "long", "double", "byte"] {
            let t = self.child(path_node, NodeKind::Literal(ty.into()), 2);
            let scale = self.child(
                t,
                NodeKind::Argument { name: "scale".into(), arg: ArgumentKind::Double },
                2,
            );
            // The `scale` argument is the branch terminal
            // (`ExecuteCommand`).
            self.nodes[scale].redirect = Some(exec);
        }
    }

    /// Mark a condition branch terminal: executable
    /// (`hasCmd` on the wire — `execute if entity @a`
    /// alone is a valid command that reports success),
    /// redirecting back to `execute`, with a success
    /// handler. The handler only runs when the chain
    /// ENDS at the condition (no `run` tail); vanilla
    /// prints nothing and returns success 0
    /// (`ExecuteCommand`).
    fn exec_condition_terminal(&mut self, exec: usize, node: usize) {
        self.nodes[node].executable = true;
        self.nodes[node].op = 2;
        self.nodes[node].redirect = Some(exec);
        self.on(node, 2, |_| Ok(()));
    }

    /// `SuggestionProviders.ASK_SERVER` — the client
    /// asks the server for suggestions
    /// (`SuggestionProviders`), used by
    /// `minecraft:score_holder`, `minecraft:resource_location`
    /// and `minecraft:function` arguments.
    pub(crate) fn ask_server(&mut self, node: usize) {
        self.nodes[node].suggestion = Some("minecraft:ask_server".parse().unwrap());
    }

    /// `execute if|unless <condition>` subtrees
    /// (`ExecuteCommand`) — declared for the wire
    /// packet and tab-completion. `entity`/`loaded`/
    /// `dimension`/`score`/`blocks`/`predicate`/`function`/
    /// `items`/`stopwatch`/`data` conditions are executable
    /// when followed by `run`; the interception in
    /// `Dispatcher::dispatch` evaluates them against the
    /// modified source.
    fn register_execute_conditions(&mut self, exec: usize, cond: usize) {
        // if block <pos:BlockPos> <block:BlockPredicate>
        let block = self.child(cond, NodeKind::Literal("block".into()), 2);
        let blk_pos = self.child(
            block,
            NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let blk_arg = self.child(
            blk_pos,
            NodeKind::Argument { name: "block".into(), arg: ArgumentKind::BlockPredicate },
            2,
        );
        self.exec_condition_terminal(exec, blk_arg);
        // if biome <pos:BlockPos> <biome:Resource>
        let biome = self.child(cond, NodeKind::Literal("biome".into()), 2);
        let biome_pos = self.child(
            biome,
            NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let biome_arg = self.child(
            biome_pos,
            NodeKind::Argument { name: "biome".into(), arg: ArgumentKind::ResourceOrTag { registry: "minecraft:worldgen/biome" } },
            2,
        );
        self.exec_condition_terminal(exec, biome_arg);
        // if loaded <pos:BlockPos>
        let loaded = self.child(cond, NodeKind::Literal("loaded".into()), 2);
        let loaded_pos = self.child(
            loaded,
            NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        self.exec_condition_terminal(exec, loaded_pos);
        // if dimension <dimension:Dimension>
        let dimension = self.child(cond, NodeKind::Literal("dimension".into()), 2);
        let dim_arg = self.child(
            dimension,
            NodeKind::Argument { name: "dimension".into(), arg: ArgumentKind::Dimension },
            2,
        );
        self.exec_condition_terminal(exec, dim_arg);
        // if entity <entities:Entity>
        let entity = self.child(cond, NodeKind::Literal("entity".into()), 2);
        let ent_arg = self.child(
            entity,
            NodeKind::Argument { name: "entities".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        self.exec_condition_terminal(exec, ent_arg);
        // if predicate <predicate:Resource>
        let predicate = self.child(cond, NodeKind::Literal("predicate".into()), 2);
        let pred_arg = self.child(
            predicate,
            NodeKind::Argument { name: "predicate".into(), arg: ArgumentKind::LootPredicate },
            2,
        );
        self.exec_condition_terminal(exec, pred_arg);
        // if function <name:Function> — unlike the
        // other conditions, `execute if function <name>`
        // is NOT executable on its own: it requires a
        // `run` tail (`ExecuteCommand`),
        // so the `name` argument only redirects back
        // to `execute`.
        let function = self.child(cond, NodeKind::Literal("function".into()), 2);
        let fn_arg = self.child(
            function,
            NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Function },
            2,
        );
        self.ask_server(fn_arg);
        self.nodes[fn_arg].redirect = Some(exec);
        // if score <target:ScoreHolder> <targetObjective> <op> <source> <sourceObjective>
        let score = self.child(cond, NodeKind::Literal("score".into()), 2);
        let score_target = self.child(
            score,
            NodeKind::Argument { name: "target".into(), arg: ArgumentKind::ScoreHolderOne },
            2,
        );
        self.ask_server(score_target);
        let score_target_obj = self.child(
            score_target,
            NodeKind::Argument { name: "targetObjective".into(), arg: ArgumentKind::Objective },
            2,
        );
        for op in ["=", "<", "<=", ">", ">="] {
            let o = self.child(score_target_obj, NodeKind::Literal(op.into()), 2);
            let source = self.child(
                o,
                NodeKind::Argument { name: "source".into(), arg: ArgumentKind::ScoreHolderOne },
                2,
            );
            self.ask_server(source);
            let source_obj = self.child(
                source,
                NodeKind::Argument { name: "sourceObjective".into(), arg: ArgumentKind::Objective },
                2,
            );
            self.exec_condition_terminal(exec, source_obj);
        }
        // `if score <target> <obj> matches <range:IntRange>`
        // (`ExecuteCommand`) — the range is the
        // branch terminal.
        let matches = self.child(
            score_target_obj,
            NodeKind::Literal("matches".into()),
            2,
        );
        let matches_range = self.child(
            matches,
            NodeKind::Argument { name: "range".into(), arg: ArgumentKind::IntRange },
            2,
        );
        self.exec_condition_terminal(exec, matches_range);
        // if blocks <start> <end> <destination> <all|masked>
        let blocks = self.child(cond, NodeKind::Literal("blocks".into()), 2);
        let blocks_start = self.child(
            blocks,
            NodeKind::Argument { name: "start".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let blocks_end = self.child(
            blocks_start,
            NodeKind::Argument { name: "end".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let blocks_dest = self.child(
            blocks_end,
            NodeKind::Argument { name: "destination".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        for mode in ["all", "masked"] {
            let m = self.child(blocks_dest, NodeKind::Literal(mode.into()), 2);
            self.exec_condition_terminal(exec, m);
        }
        // if items entity <entities> <slots> <item_predicate>
        let items = self.child(cond, NodeKind::Literal("items".into()), 2);
        let items_entity = self.child(items, NodeKind::Literal("entity".into()), 2);
        let items_ent = self.child(
            items_entity,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        let items_slots = self.child(
            items_ent,
            NodeKind::Argument { name: "slots".into(), arg: ArgumentKind::SlotSource },
            2,
        );
        let items_pred = self.child(
            items_slots,
            NodeKind::Argument { name: "item_predicate".into(), arg: ArgumentKind::ItemPredicate },
            2,
        );
        self.exec_condition_terminal(exec, items_pred);
        // if items block <pos> <slots> <item_predicate>
        let items_block = self.child(items, NodeKind::Literal("block".into()), 2);
        let items_blk_pos = self.child(
            items_block,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let items_blk_slots = self.child(
            items_blk_pos,
            NodeKind::Argument { name: "slots".into(), arg: ArgumentKind::SlotSource },
            2,
        );
        let items_blk_pred = self.child(
            items_blk_slots,
            NodeKind::Argument { name: "item_predicate".into(), arg: ArgumentKind::ItemPredicate },
            2,
        );
        self.exec_condition_terminal(exec, items_blk_pred);
        // if slots entity <entities> <slots> | block <pos> <slots>
        // (`ExecuteCommand`, `SlotSourceArgument` slots; 26.3 tree order)
        let slots_cond = self.child(cond, NodeKind::Literal("slots".into()), 2);
        let slots_entity = self.child(slots_cond, NodeKind::Literal("entity".into()), 2);
        let slots_ent = self.child(
            slots_entity,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
            2,
        );
        let slots_ent_slots = self.child(
            slots_ent,
            NodeKind::Argument { name: "slots".into(), arg: ArgumentKind::SlotSource },
            2,
        );
        self.exec_condition_terminal(exec, slots_ent_slots);
        let slots_block = self.child(slots_cond, NodeKind::Literal("block".into()), 2);
        let slots_blk_pos = self.child(
            slots_block,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let slots_blk_slots = self.child(
            slots_blk_pos,
            NodeKind::Argument { name: "slots".into(), arg: ArgumentKind::SlotSource },
            2,
        );
        self.exec_condition_terminal(exec, slots_blk_slots);
        // if stopwatch <id:Resource> <range:FloatRange>
        let stopwatch = self.child(cond, NodeKind::Literal("stopwatch".into()), 2);
        let sw_id = self.child(
            stopwatch,
            NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation },
            2,
        );
        self.ask_server(sw_id);
        let sw_range = self.child(
            sw_id,
            NodeKind::Argument { name: "range".into(), arg: ArgumentKind::FloatRange },
            2,
        );
        self.exec_condition_terminal(exec, sw_range);
        // if data entity|block|storage <source> <path>
        let data = self.child(cond, NodeKind::Literal("data".into()), 2);
        let data_entity = self.child(data, NodeKind::Literal("entity".into()), 2);
        let data_ent_src = self.child(
            data_entity,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
            2,
        );
        let data_ent_path = self.child(
            data_ent_src,
            NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
            2,
        );
        self.exec_condition_terminal(exec, data_ent_path);
        let data_block = self.child(data, NodeKind::Literal("block".into()), 2);
        let data_blk_pos = self.child(
            data_block,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::BlockPos },
            2,
        );
        let data_blk_path = self.child(
            data_blk_pos,
            NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
            2,
        );
        self.exec_condition_terminal(exec, data_blk_path);
        let data_storage = self.child(data, NodeKind::Literal("storage".into()), 2);
        let data_st_src = self.child(
            data_storage,
            NodeKind::Argument { name: "source".into(), arg: ArgumentKind::ResourceLocation },
            2,
        );
        self.ask_server(data_st_src);
        let data_st_path = self.child(
            data_st_src,
            NodeKind::Argument { name: "path".into(), arg: ArgumentKind::NbtPath },
            2,
        );
        self.exec_condition_terminal(exec, data_st_path);
    }

}
