//! `SpellcasterIllager` (evoker + illusioner) spell goals.
//!
//! Vanilla anchors (26.1.2): `SpellcasterIllager`
//! (`IllagerSpell`), (`SpellcasterCastingSpellGoal`),
//! (`SpellcasterUseSpellGoal`); `Evoker` (fangs, summon, wololo);
//! `Illusioner` (blindness, mirror).
//!
//! The four `SpellcasterUseSpellGoal` subclasses are one struct here: the
//! only differences are the cast-time constants, the extra `canUse` gates and
//! `performSpellCasting`, all of which the [`Spell`] discriminant selects.

use mc_data::math::BlockPos;

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::mth;

/// `SpellcasterIllager.IllagerSpell` ids (`SpellcasterIllager`).
pub const SPELL_NONE: u8 = 0;
pub const SPELL_SUMMON_VEX: u8 = 1;
pub const SPELL_FANGS: u8 = 2;
pub const SPELL_WOLOLO: u8 = 3;
pub const SPELL_DISAPPEAR: u8 = 4;
pub const SPELL_BLINDNESS: u8 = 5;

/// `SpellcasterIllager.SpellcasterCastingSpellGoal` — `SpellcasterIllager`.
///
/// Registered at priority 1 for both spellcasters (`Evoker`,
/// `Illusioner`).
pub struct SpellcasterCastingSpellGoal;

impl SpellcasterCastingSpellGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for SpellcasterCastingSpellGoal {
    /// `canUse`: `getSpellCastingTime() > 0`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.spell_casting_tick_count > 0
    }

    /// `start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    /// `stop`: `setIsCastingSpell(NONE)`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.current_spell = SPELL_NONE;
        ctx.actions.push(AiAction::SetSpellCasting { spell: SPELL_NONE });
    }

    /// `tick`: look at the target (or, for the evoker, the
    /// wololo target) with the mob's head rotation limits.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let max_y = ctx.mob.max_head_y_rot;
        let max_x = ctx.mob.max_head_x_rot;
        if let Some(target) = ctx.mob.target.clone() {
            ctx.controls.look_control.set_look_at_target(&target, max_y, max_x);
        } else if let Some(id) = ctx.mob.wololo_target_id {
            if let Some(sheep) = ctx.world.entity_ref(id) {
                ctx.controls.look_control.set_look_at_target(&sheep, max_y, max_x);
            }
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// The `SpellcasterUseSpellGoal` variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spell {
    /// `Evoker.EvokerSummonSpellGoal` (`Evoker`).
    SummonVex,
    /// `Evoker.EvokerAttackSpellGoal` (`Evoker`).
    Fangs,
    /// `Evoker.EvokerWololoSpellGoal` (`Evoker`).
    Wololo,
    /// `Illusioner.IllusionerMirrorSpellGoal` (`Illusioner`).
    Disappear,
    /// `Illusioner.IllusionerBlindnessSpellGoal` (`Illusioner`).
    Blindness,
}

impl Spell {
    /// `getSpell()` per subclass.
    fn id(self) -> u8 {
        match self {
            Spell::SummonVex => SPELL_SUMMON_VEX,
            Spell::Fangs => SPELL_FANGS,
            Spell::Wololo => SPELL_WOLOLO,
            Spell::Disappear => SPELL_DISAPPEAR,
            Spell::Blindness => SPELL_BLINDNESS,
        }
    }

    /// `getCastWarmupTime()` — 40 for wololo (`Evoker`), the
    /// default 20 elsewhere.
    fn cast_warmup_time(self) -> i32 {
        match self {
            Spell::Wololo => 40,
            _ => 20,
        }
    }

    /// `getCastingTime()`.
    fn casting_time(self) -> i32 {
        match self {
            Spell::SummonVex => 100,
            Spell::Fangs => 40,
            Spell::Wololo => 60,
            Spell::Disappear | Spell::Blindness => 20,
        }
    }

    /// `getCastingInterval()`.
    fn casting_interval(self) -> i32 {
        match self {
            Spell::SummonVex => 340,
            Spell::Fangs => 100,
            Spell::Wololo => 140,
            Spell::Disappear => 340,
            Spell::Blindness => 180,
        }
    }
}

/// `SpellcasterIllager.SpellcasterUseSpellGoal` — `SpellcasterIllager`.
pub struct SpellcasterUseSpellGoal {
    spell: Spell,
    attack_warmup_delay: i32,
    next_attack_tick_count: i32,
    /// `IllusionerBlindnessSpellGoal.lastTargetId` (`Illusioner`).
    last_target_id: i32,
    /// `Evoker.wololoTarget` (`Evoker`) as a live entity id.
    wololo_target: Option<i32>,
}

impl SpellcasterUseSpellGoal {
    pub fn new(spell: Spell) -> Self {
        Self {
            spell,
            attack_warmup_delay: 0,
            next_attack_tick_count: 0,
            last_target_id: 0,
            wololo_target: None,
        }
    }

    /// `SpellcasterUseSpellGoal.canUse`.
    fn base_can_use(&self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(target) = ctx.mob.target.clone() else { return false };
        if !target.is_alive {
            return false;
        }
        ctx.mob.spell_casting_tick_count <= 0 && ctx.mob.tick_count >= self.next_attack_tick_count
    }

    /// `SpellcasterUseSpellGoal.canContinueToUse`.
    fn base_can_continue_to_use(&self, ctx: &mut GoalCtx<'_>) -> bool {
        let alive = ctx.mob.target.as_ref().map(|t| t.is_alive).unwrap_or(false);
        alive && self.attack_warmup_delay > 0
    }

    /// `SpellcasterUseSpellGoal.start`.
    fn base_start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.attack_warmup_delay = adjusted_tick_delay(self.spell.cast_warmup_time());
        ctx.mob.spell_casting_tick_count = self.spell.casting_time();
        self.next_attack_tick_count = ctx.mob.tick_count + self.spell.casting_interval();
        ctx.mob.current_spell = self.spell.id();
        ctx.actions.push(AiAction::SetSpellCasting { spell: self.spell.id() });
    }

    /// `SpellcasterUseSpellGoal.tick`.
    fn base_tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.attack_warmup_delay -= 1;
        if self.attack_warmup_delay == 0 {
            self.perform_spell_casting(ctx);
            // `playSound(getCastingSoundEvent(), 1.0F, 1.0F)`: the voiceline is
            // the type's cast sound — `EVOKER_CAST_SPELL` / `ILLUSIONER_CAST_SPELL`.
            let name = match mc_data::entity::EntityType(ctx.mob.type_id).name() {
                "minecraft:illusioner" => "minecraft:entity.illusioner.cast_spell",
                _ => "minecraft:entity.evoker.cast_spell",
            };
            ctx.actions.push(AiAction::MobSound { name, volume: 1.0, pitch: 1.0 });
        }
    }

    /// The `performSpellCasting` overrides.
    fn perform_spell_casting(&mut self, ctx: &mut GoalCtx<'_>) {
        match self.spell {
            Spell::Fangs => cast_fangs(ctx),
            Spell::SummonVex => cast_summon_vex(ctx),
            Spell::Wololo => {
                if let Some(id) = self.wololo_target {
                    ctx.actions.push(AiAction::WololoSheep { target: id });
                }
            }
            Spell::Disappear => {
                // `Illusioner.this.addEffect(new MobEffectInstance(INVISIBILITY, 1200))`
                // (`Illusioner`).
                ctx.actions.push(AiAction::AddEffect {
                    target: None,
                    effect: "minecraft:invisibility",
                    duration: 1200,
                    amplifier: 0,
                });
            }
            Spell::Blindness => {
                let target = ctx.mob.target.map(|t| t.id);
                if let Some(id) = target {
                    // `target.addEffect(new MobEffectInstance(BLINDNESS, 400))`
                    // (`Illusioner`).
                    ctx.actions.push(AiAction::AddEffect {
                        target: Some(id),
                        effect: "minecraft:blindness",
                        duration: 400,
                        amplifier: 0,
                    });
                }
            }
        }
    }

    /// `EvokerSummonSpellGoal.canUse`'s vex-count gate (`Evoker`):
    /// `random.nextInt(8) + 1 > vexes` inside 16 blocks.
    fn summon_vex_gate(ctx: &mut GoalCtx<'_>) -> bool {
        let vex_id = mc_data::entity::EntityType::from_name("minecraft:vex")
            .map(|t| t.0)
            .unwrap_or(u16::MAX);
        let vexes = ctx
            .world
            .entities_in_box(ctx.mob.pos, 16.0, 16.0, 16.0)
            .into_iter()
            .filter(|e| e.id != ctx.mob.eid && e.type_id == vex_id)
            .count() as i32;
        ctx.random.next_int(8) + 1 > vexes
    }
}

impl Goal for SpellcasterUseSpellGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        match self.spell {
            // `EvokerSummonSpellGoal.canUse` (`Evoker`).
            Spell::SummonVex => self.base_can_use(ctx) && Self::summon_vex_gate(ctx),
            // `IllusionerMirrorSpellGoal.canUse` (`Illusioner`):
            // the extra `!hasEffect(INVISIBILITY)` gate.
            Spell::Disappear => self.base_can_use(ctx) && !ctx.mob.has_invisibility,
            // `IllusionerBlindnessSpellGoal.canUse` (`Illusioner`):
            // a new target + harder than NORMAL.
            Spell::Blindness => {
                if !self.base_can_use(ctx) {
                    return false;
                }
                let target_id = ctx.mob.target.map(|t| t.id).unwrap_or(0);
                target_id != self.last_target_id && ctx.mob.difficulty_effective > 2.0
            }
            // `EvokerWololoSpellGoal.canUse` (`Evoker`): no
            // combat target, not already casting, the interval, mob_griefing,
            // then a random blue sheep within `inflate(16, 4, 16)`.
            Spell::Wololo => {
                if ctx.mob.target.is_some() {
                    return false;
                }
                if ctx.mob.spell_casting_tick_count > 0 {
                    return false;
                }
                if ctx.mob.tick_count < self.next_attack_tick_count {
                    return false;
                }
                if !ctx.world.mob_griefing() {
                    return false;
                }
                let sheep_id = mc_data::entity::EntityType::from_name("minecraft:sheep")
                    .map(|t| t.0)
                    .unwrap_or(u16::MAX);
                let candidates: Vec<i32> = ctx
                    .world
                    .entities_in_box(ctx.mob.pos, 16.0, 4.0, 16.0)
                    .into_iter()
                    .filter(|e| {
                        e.id != ctx.mob.eid && e.type_id == sheep_id && e.is_alive && e.sheep_blue
                    })
                    .map(|e| e.id)
                    .collect();
                if candidates.is_empty() {
                    return false;
                }
                let pick = candidates[ctx.random.next_int(candidates.len() as i32) as usize];
                self.wololo_target = Some(pick);
                ctx.mob.wololo_target_id = Some(pick);
                true
            }
            Spell::Fangs => self.base_can_use(ctx),
        }
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        match self.spell {
            // `EvokerWololoSpellGoal.canContinueToUse` (`Evoker`).
            Spell::Wololo => {
                ctx.mob.wololo_target_id.is_some() && self.attack_warmup_delay > 0
            }
            _ => self.base_can_continue_to_use(ctx),
        }
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base_start(ctx);
        // `IllusionerBlindnessSpellGoal.start` (`Illusioner`).
        if self.spell == Spell::Blindness {
            self.last_target_id = ctx.mob.target.map(|t| t.id).unwrap_or(0);
        }
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        // `EvokerWololoSpellGoal.stop` (`Evoker`).
        if self.spell == Spell::Wololo {
            self.wololo_target = None;
            ctx.mob.wololo_target_id = None;
        }
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base_tick(ctx);
    }

    /// Every subclass overrides `requiresUpdateEveryTick`? No — the vanilla
    /// goal only ticks warmup every tick via the selector; the flag set is
    /// empty (no `setFlags` in `SpellcasterUseSpellGoal`).
    fn flags(&self) -> Flags {
        Flags::new(&[])
    }
}

/// `Goal.adjustedTickDelay` (`Goal`).
fn adjusted_tick_delay(ticks: i32) -> i32 {
    if ticks < 2 { ticks } else { ticks / 2 }
}

/// `Evoker.EvokerAttackSpellGoal.performSpellCasting` (`Evoker`).
fn cast_fangs(ctx: &mut GoalCtx<'_>) {
    let Some(target) = ctx.mob.target.clone() else { return };
    let target = ctx.live(&target);
    let ex = ctx.mob.pos.x;
    let ey = ctx.mob.pos.y;
    let ez = ctx.mob.pos.z;
    let min_y = target.pos.y.min(ey);
    let max_y = target.pos.y.max(ey) + 1.0;
    let angle_towards_target =
        mth::atan2(target.pos.z - ez, target.pos.x - ex) as f32;
    let dist_sqr = ctx.mob.distance_to_sqr_ref(&target);
    let mut spots: Vec<(f64, f64, f32, i32)> = Vec::new();
    if dist_sqr < 9.0 {
        for i in 0..5 {
            let angle = angle_towards_target + i as f32 * std::f32::consts::PI * 0.4;
            spots.push((
                ex + f64::from(mc_rules::mth::cos(f64::from(angle))) * 1.5,
                ez + f64::from(mc_rules::mth::sin(f64::from(angle))) * 1.5,
                angle,
                0,
            ));
        }
        for i in 0..8 {
            let angle = angle_towards_target
                + i as f32 * std::f32::consts::PI * 2.0 / 8.0
                + 1.2566371;
            spots.push((
                ex + f64::from(mc_rules::mth::cos(f64::from(angle))) * 2.5,
                ez + f64::from(mc_rules::mth::sin(f64::from(angle))) * 2.5,
                angle,
                3,
            ));
        }
    } else {
        for i in 0..16 {
            let reach = 1.25 * (i as f64 + 1.0);
            let spell_speed = i;
            spots.push((
                ex + f64::from(mc_rules::mth::cos(f64::from(angle_towards_target))) * reach,
                ez + f64::from(mc_rules::mth::sin(f64::from(angle_towards_target))) * reach,
                angle_towards_target,
                spell_speed,
            ));
        }
    }
    for (x, z, angle, delay) in spots {
        create_spell_entity(ctx, x, z, min_y, max_y, angle, delay);
    }
}

/// `EvokerAttackSpellGoal.createSpellEntity` (`Evoker`).
fn create_spell_entity(
    ctx: &mut GoalCtx<'_>,
    x: f64,
    z: f64,
    min_y: f64,
    max_y: f64,
    angle: f32,
    delay_ticks: i32,
) {
    let mut pos = BlockPos::new(x.floor() as i32, max_y.floor() as i32, z.floor() as i32);
    let floor_min_y = min_y.floor() as i32 - 1;
    let mut success = false;
    let mut top_offset = 0.0f64;
    loop {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        if is_face_sturdy_up(&*ctx, below) {
            if !ctx.world.is_air(pos) {
                top_offset = ctx.world.block_state(pos).with_collision_shape_at(pos.x, pos.z, |shape| {
                    if shape.is_empty() {
                        0.0
                    } else {
                        shape.iter().map(|b| b.max_y).fold(f64::MIN, f64::max)
                    }
                });
            }
            success = true;
            break;
        }
        pos.y -= 1;
        if pos.y < floor_min_y {
            break;
        }
    }
    if success {
        ctx.actions.push(AiAction::SummonFangs {
            x,
            y: pos.y as f64 + top_offset,
            z,
            angle,
            delay: delay_ticks,
        });
    }
}

/// `BlockState.isFaceSturdy(level, pos, Direction.UP)` approximation: a
/// motion-blocking block whose collision shape reaches its top face.
fn is_face_sturdy_up(ctx: &GoalCtx<'_>, pos: BlockPos) -> bool {
    let state = ctx.world.block_state(pos);
    if state.is_air() || !state.physics().blocks_motion {
        return false;
    }
    ctx.world.block_state(pos).with_collision_shape_at(pos.x, pos.z, |shape| shape.iter().any(|b| b.max_y > 0.0))
}

/// `Evoker.EvokerSummonSpellGoal.performSpellCasting` (`Evoker`).
fn cast_summon_vex(ctx: &mut GoalCtx<'_>) {
    let base = ctx.mob.block_position();
    for _ in 0..3 {
        let pos = BlockPos::new(
            base.x - 2 + ctx.random.next_int(5),
            base.y + 1,
            base.z - 2 + ctx.random.next_int(5),
        );
        ctx.actions.push(AiAction::SummonVex {
            x: pos.x as f64,
            y: pos.y as f64,
            z: pos.z as f64,
        });
    }
}
