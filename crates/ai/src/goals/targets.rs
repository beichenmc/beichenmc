//! `TargetGoal`, `HurtByTargetGoal`, `NearestAttackableTargetGoal`.
//! `target* Java`.

use crate::action::{AiAction, AlertRecipients};
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::EntityRef;

use super::{
    TargetGoalBase, can_attack_target, candidates_in_bounding_box, nearest_entity, nearest_player,
};

/// Which entity kind a target goal looks for. Vanilla uses `Class<T>`
/// (`Player.class`, `AbstractVillager.class`, ...); the port keys on protocol
/// type ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    Player,
    /// Entities whose `EntityRef::type_id` matches.
    TypeId(u16),
    /// The `Raider` family — `Raider.class`'s `isAssignableFrom` test
    /// (`NearestHealableRaiderTargetGoal`), i.e. the
    /// `#minecraft:raiders` entity-type tag.
    Raiders,
    /// Any living entity.
    Any,
}

impl TargetKind {
    /// `Class.isInstance` equivalent for a candidate snapshot.
    pub fn matches(self, e: &EntityRef) -> bool {
        match self {
            TargetKind::Player => e.is_player,
            TargetKind::TypeId(id) => e.type_id == id,
            TargetKind::Raiders => super::raider::is_raider_type(e.type_name),
            TargetKind::Any => true,
        }
    }

    fn is_player(self) -> bool {
        matches!(self, TargetKind::Player)
    }
}

/// `NearestAttackableTargetGoal` — `NearestAttackableTargetGoal`.
pub struct NearestAttackableTargetGoal {
    base: TargetGoalBase,
    target_kind: TargetKind,
    random_interval: i32,
    target: Option<EntityRef>,
    selector: Option<fn(&EntityRef) -> bool>,
    mob_selector: Option<crate::targeting::MobSelector>,
    /// `NeutralMob.isAngryAt` (`NeutralMob`) as the `selector` of a neutral mob's player
    /// goal: only the persistent anger target is a candidate (`PathMob::persistent_anger_target`).
    neutral_anger: bool,
    /// `EndermanLookForPlayerGoal`'s `isAngerInducing` (`Enderman`) as the candidate gate.
    stare_or_angry: bool,
    /// `EndermanLookForPlayerGoal.pendingTarget` (`Enderman`): the player the goal targets once its aggro
    /// countdown runs out. Set by `canUse`, cleared by `stop` and by taking it as the target.
    stare_pending: Option<EntityRef>,
    /// `EndermanLookForPlayerGoal.aggroTime` (`Enderman`): ticks until the pending player becomes the target.
    stare_aggro_time: i32,
    /// Purpur `mobs.zombie.aggressive-towards-villager-when-lagging`: when set,
    /// this goal skips acquisition while the server is lagging.
    skip_when_zombie_villager_lagging: bool,
}

impl NearestAttackableTargetGoal {
    /// `new NearestAttackableTargetGoal<>(mob, type, mustSee)` — random
    /// interval 10 (`NearestAttackableTargetGoal`).
    pub fn new(target_kind: TargetKind, must_see: bool) -> Self {
        Self::with_interval(target_kind, 10, must_see, false)
    }

    /// `NearestAttackableTargetGoal(mob, type, randomInterval, mustSee, mustReach, selector)`.
    pub fn with_interval(
        target_kind: TargetKind,
        random_interval: i32,
        must_see: bool,
        must_reach: bool,
    ) -> Self {
        Self {
            base: TargetGoalBase::new(must_see, must_reach),
            target_kind,
            random_interval: crate::goal::reduced_tick_delay(random_interval),
            target: None,
            selector: None,
            mob_selector: None,
            neutral_anger: false,
            stare_or_angry: false,
            stare_pending: None,
            stare_aggro_time: 0,
            skip_when_zombie_villager_lagging: false,
        }
    }

    /// Gate this target goal on `MobWorld::zombie_aggressive_towards_villager`.
    pub fn with_zombie_villager_lag_gate(mut self) -> Self {
        self.skip_when_zombie_villager_lagging = true;
        self
    }

    /// `NeutralMob.isAngryAt` as the selector (`Wolf`, `Bee`): the candidate
    /// must be the mob's persistent anger target.
    pub fn with_neutral_anger(mut self) -> Self {
        self.neutral_anger = true;
        self
    }

    /// `EndermanLookForPlayerGoal`'s `isAngerInducing` gate (`Enderman`): a player who stares at the
    /// mob or is `isAngryAt`, unless it rides the mob. Replaces a `with_mob_selector` for the stare check.
    pub fn with_stare_or_angry(mut self) -> Self {
        self.stare_or_angry = true;
        self
    }

    pub fn with_selector(mut self, selector: fn(&EntityRef) -> bool) -> Self {
        self.selector = Some(selector);
        self
    }

    /// The selector form that also sees the targeter (the mob), for gates
    /// like `Slime`'s Y-distance filter.
    pub fn with_mob_selector(mut self, selector: crate::targeting::MobSelector) -> Self {
        self.mob_selector = Some(selector);
        self
    }

    /// `Llama.LlamaAttackWolfGoal` / `PolarBear.PolarBearAttackPlayersGoal`
    /// `getFollowDistance()`: the subclass multiplies the base range
    /// (`Llama`: `* 0.25`; `PolarBear`: `* 0.5`).
    pub fn with_follow_distance_scale(mut self, scale: f64) -> Self {
        self.base = self.base.with_follow_distance_scale(scale);
        self
    }

    /// `NearestAttackableTargetGoal.getTargetConditions` — `NearestAttackableTargetGoal`.
    fn conditions(&self, ctx: &GoalCtx<'_>) -> TargetingConditions {
        TargetingConditions {
            selector: self.selector,
            mob_selector: self.mob_selector,
            ..TargetingConditions::for_combat().range(self.base.follow_distance_scaled(ctx))
        }
    }

    /// `NearestAttackableTargetGoal.findTarget` — `NearestAttackableTargetGoal`; the entity search box is
    /// `getTargetSearchArea` (`inflate(followDistance)` on all three axes).
    fn find_target(&mut self, ctx: &mut GoalCtx<'_>) {
        let follow_distance = self.base.follow_distance_scaled(ctx);
        let conditions = self.conditions(ctx);
        let kind = self.target_kind;
        // `NearestAttackableTargetGoal.findTarget` (`NearestAttackableTargetGoal`) measures from the eye:
        // `getNearestEntity`/`getNearestPlayer(..., mob.getX(), mob.getEyeY(), mob.getZ())`. The Enderman's stare
        // goal overrides canUse and calls `getNearestPlayer(conditions, enderman)` (`Enderman`), which
        // measures from the feet (`ServerEntityGetter`).
        let origin = if self.stare_or_angry { ctx.mob.pos } else { ctx.eye_y_vec() };
        let neutral = self.neutral_anger;
        let angry_at = ctx.mob.persistent_anger_target;
        // `NeutralMob.isAngryAt` (`NeutralMob`): the persistent target, or any player while
        // `isAngryAtAllPlayers` holds (`persistent_anger_all`).
        let angry_all = ctx.mob.persistent_anger_all;
        let angry_filter = move |e: &EntityRef| !neutral || Some(e.id) == angry_at || (angry_all && e.is_player);
        if self.stare_or_angry {
            // `EndermanLookForPlayerGoal.isAngerInducing` (`Enderman`): a player who stares at the
            // mob, is its target, or is `isAngryAt` (the persistent target, or any player while angry at all).
            self.stare_pending = nearest_player(ctx, &conditions, origin, |e| kind.matches(e) && self.is_anger_inducing(ctx, e));
            return;
        }
        self.target = if kind.is_player() {
            nearest_player(ctx, &conditions, origin, |e| kind.matches(e) && angry_filter(e))
        } else {
            let candidates = candidates_in_bounding_box(ctx, follow_distance)
                .into_iter()
                .filter(|e| kind.matches(e) && angry_filter(e));
            nearest_entity(ctx, &conditions, origin, candidates, |_| true)
        };
    }

    /// `NearestAttackableTargetGoal.setTarget` — `NearestAttackableTargetGoal`.
    pub fn set_target(&mut self, target: Option<EntityRef>) {
        self.target = target;
    }

    /// `EndermanLookForPlayerGoal.isAngerInducing` (`Enderman`) for one player: it stares at the mob, or it is
    /// the persistent anger target (or the mob is angry at every player) — but never while it rides the mob
    /// (`hasIndirectPassenger`, direct passengers here).
    fn is_anger_inducing(&self, ctx: &GoalCtx<'_>, e: &EntityRef) -> bool {
        (ctx.world.is_being_stared_by(e.id, ctx.mob.pos, ctx.mob.eye_y())
            || Some(e.id) == ctx.mob.persistent_anger_target
            || (ctx.mob.persistent_anger_all && e.is_player))
            && !ctx.mob.passenger_ids.contains(&e.id)
    }
}

impl Goal for NearestAttackableTargetGoal {
    /// `NearestAttackableTargetGoal.canUse` — `NearestAttackableTargetGoal`. `EndermanLookForPlayerGoal`
    /// overrides canUse (`Enderman`), so its search draws no `nextInt(randomInterval)`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.skip_when_zombie_villager_lagging
            && !ctx.world.zombie_aggressive_towards_villager()
        {
            return false;
        }
        if !self.stare_or_angry && self.random_interval > 0 && ctx.random.next_int(self.random_interval) != 0 {
            return false;
        }
        self.find_target(ctx);
        if self.stare_or_angry {
            return self.stare_pending.is_some();
        }
        self.target.is_some()
    }

    /// `NearestAttackableTargetGoal.start` — `NearestAttackableTargetGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if self.stare_or_angry {
            // `EndermanLookForPlayerGoal.start` (`Enderman`): the aggro countdown, then `setBeingStaredAt`.
            self.stare_aggro_time = self.adjusted_tick_delay(5);
            ctx.actions.push(AiAction::EndermanSetBeingStaredAt);
            return;
        }
        let target = self.target.clone();
        ctx.set_target(target.as_ref());
        self.base.start();
    }

    /// `TargetGoal.canContinueToUse` — `TargetGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.stare_or_angry {
            if let Some(pending) = self.stare_pending.clone() {
                // `EndermanLookForPlayerGoal.canContinueToUse`'s pending arm (`Enderman`).
                let live = ctx.live(&pending);
                if !self.is_anger_inducing(ctx, &live) {
                    return false;
                }
                ctx.mob.look_at(&live, 10.0, 10.0);
                return true;
            }
            // `Enderman`: a target riding the enderman ends the goal
            // (`hasIndirectPassenger`, direct passengers here).
            if let Some(target) = self.target.clone() {
                if ctx.mob.passenger_ids.contains(&target.id) {
                    return false;
                }
                // `continueAggroTargetConditions` = `forCombat().ignoreLineOfSight()`
                // (`Enderman`): seen-by-anyone, attackable, no ally — no range, no sight.
                // Vanilla reads the live entity (`TargetingConditions.test`), so a target that went
                // creative or died since the snapshot ends the goal.
                let target = ctx.live(&target);
                if target.can_be_seen_by_anyone && !target.is_allied && can_attack_target(ctx, &target) {
                    return true;
                }
            }
        }
        self.base.can_continue_to_use(ctx)
    }

    /// `TargetGoal.stop` — `TargetGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.stare_pending = None;
        self.base.stop(ctx);
    }

    /// `EndermanLookForPlayerGoal.tick` (`Enderman`): while `Mob.getTarget()` is null the goal drops its own
    /// target; the pending arm then counts `aggroTime` down.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if !self.stare_or_angry {
            return;
        }
        if ctx.target().is_none() {
            self.target = None;
        }
        if self.stare_pending.is_none() {
            return;
        }
        self.stare_aggro_time -= 1;
        if self.stare_aggro_time <= 0 {
            // `this.target = this.pendingTarget` (`Enderman`) — the live entity, not the
            // canUse-time snapshot.
            self.target = self.stare_pending.take().map(|p| ctx.live(&p));
            let target = self.target.clone();
            ctx.set_target(target.as_ref());
            self.base.start();
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

/// Which `wantsToAttack` override the owner-hurt goals consult: `TamableAnimal`'s (always true,
/// `TamableAnimal`) or `Wolf`'s (`Wolf`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerTargetRule {
    Tamable,
    Wolf,
}

/// `TamableAnimal.wantsToAttack(target, owner)` for the rule in force. `Wolf.wantsToAttack`
/// (`Wolf`): never a creeper, ghast or armour stand; a wolf only when it is not tame
/// or belongs to someone else; otherwise never a tame tamable animal. The tamed-horse arm is not modelled (no
/// horse-tame state on `EntityRef`); the player arm reads `owner_can_harm` (`MobWorld::owner_can_harm`).
pub fn owner_target_wanted(rule: OwnerTargetRule, target: &EntityRef, owner: u128, owner_can_harm: bool) -> bool {
    if rule == OwnerTargetRule::Tamable {
        return true;
    }
    if matches!(target.type_name, "minecraft:creeper" | "minecraft:ghast" | "minecraft:armor_stand") {
        return false;
    }
    if target.type_name == "minecraft:wolf" {
        return match target.tame {
            Some((tame, tame_owner)) => !tame || tame_owner != Some(owner),
            None => true,
        };
    }
    // `Wolf.wantsToAttack` (`Wolf`): no player target the owner cannot harm (`canHarmPlayer`).
    if rule == OwnerTargetRule::Wolf && target.is_player && !owner_can_harm {
        return false;
    }
    !target.tame.is_some_and(|(tame, _)| tame)
}

/// `OwnerHurtByTargetGoal` (`OwnerHurtByTargetGoal`): a tame, not-sitting pet takes its
/// owner's last attacker as its target, when the owner took a retaliable hit within 100 ticks and
/// the attacker is one the pet wants to fight. Priority 1 for wolves (`Wolf`).
pub struct OwnerHurtByTargetGoal {
    base: TargetGoalBase,
    rule: OwnerTargetRule,
    timestamp: i32,
    pending: Option<(EntityRef, i32)>,
}

impl OwnerHurtByTargetGoal {
    /// `OwnerHurtByTargetGoal(tameAnimal)` — `super(tameAnimal, false)`: `mustSee` false.
    pub fn new(rule: OwnerTargetRule) -> Self {
        Self { base: TargetGoalBase::new(false, false), rule, timestamp: 0, pending: None }
    }
}

impl Goal for OwnerHurtByTargetGoal {
    /// `OwnerHurtByTargetGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.pending = None;
        let Some(t) = ctx.mob.species.tamable else { return false };
        if !t.tame || t.ordered_to_sit {
            return false;
        }
        let Some(owner_uuid) = t.owner else { return false };
        let Some(owner) = ctx.world.owner_view(owner_uuid) else { return false };
        if !owner.damage_retaliable {
            return false;
        }
        let Some((attacker_id, ts)) = owner.last_hurt_by_mob else { return false };
        let Some(attacker) = ctx.world.entity_ref(attacker_id) else { return false };
        if ts == self.timestamp {
            return false;
        }
        if !self.base.can_attack(ctx, Some(&attacker), &TargetingConditions::for_combat()) {
            return false;
        }
        if !owner_target_wanted(self.rule, &attacker, owner_uuid, ctx.world.owner_can_harm(owner_uuid, &attacker)) {
            return false;
        }
        self.pending = Some((attacker, ts));
        true
    }

    /// `OwnerHurtByTargetGoal.start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some((attacker, ts)) = self.pending.take() {
            ctx.set_target(Some(&attacker));
            self.timestamp = ts;
        }
        self.base.target_mob = ctx.mob.target.clone();
        self.base.start();
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.base.can_continue_to_use(ctx)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base.stop(ctx);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

/// `OwnerHurtTargetGoal` (`OwnerHurtTargetGoal`): a tame, not-sitting pet attacks what its
/// owner last hit, when it wants to. Priority 2 for wolves (`Wolf`).
pub struct OwnerHurtTargetGoal {
    base: TargetGoalBase,
    rule: OwnerTargetRule,
    timestamp: i32,
    pending: Option<(EntityRef, i32)>,
}

impl OwnerHurtTargetGoal {
    /// `OwnerHurtTargetGoal(tameAnimal)` — `super(tameAnimal, false)`: `mustSee` false.
    pub fn new(rule: OwnerTargetRule) -> Self {
        Self { base: TargetGoalBase::new(false, false), rule, timestamp: 0, pending: None }
    }
}

impl Goal for OwnerHurtTargetGoal {
    /// `OwnerHurtTargetGoal.canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.pending = None;
        let Some(t) = ctx.mob.species.tamable else { return false };
        if !t.tame || t.ordered_to_sit {
            return false;
        }
        let Some(owner_uuid) = t.owner else { return false };
        let Some(owner) = ctx.world.owner_view(owner_uuid) else { return false };
        let Some((victim_id, ts)) = owner.last_hurt_mob else { return false };
        if ts == self.timestamp {
            return false;
        }
        let Some(victim) = ctx.world.entity_ref(victim_id) else { return false };
        if !self.base.can_attack(ctx, Some(&victim), &TargetingConditions::for_combat()) {
            return false;
        }
        if !owner_target_wanted(self.rule, &victim, owner_uuid, ctx.world.owner_can_harm(owner_uuid, &victim)) {
            return false;
        }
        self.pending = Some((victim, ts));
        true
    }

    /// `OwnerHurtTargetGoal.start`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some((victim, ts)) = self.pending.take() {
            ctx.set_target(Some(&victim));
            self.timestamp = ts;
        }
        self.base.target_mob = ctx.mob.target.clone();
        self.base.start();
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.base.can_continue_to_use(ctx)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base.stop(ctx);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

/// `HurtByTargetGoal` — `HurtByTargetGoal`.
pub struct HurtByTargetGoal {
    base: TargetGoalBase,
    /// `LlamaHurtByTargetGoal`'s `canContinueToUse` override
    /// (`Llama`): stop as soon as the mob spits.
    stop_on_spit: bool,
    alert_same_type: bool,
    timestamp: i32,
    to_ignore_damage: Vec<u16>,
    /// `toIgnoreAlert` (`HurtByTargetGoal`): the one exact class, as a type id,
    /// that `alertOthers` skips. `None` for `setAlertOthers()` with no class.
    pub to_ignore_alert: Option<u16>,
    /// `alertOther` override filter (`PolarBear`, `Panda`);
    /// `Any` for the plain class.
    alert_recipients: AlertRecipients,
}

impl HurtByTargetGoal {
    /// `HurtByTargetGoal.HURT_BY_TARGETING` — `HurtByTargetGoal`.
    fn hurt_by_targeting() -> TargetingConditions {
        TargetingConditions::for_combat()
            .ignore_line_of_sight()
            .ignore_invisibility_testing()
    }

    /// `HurtByTargetGoal(mob, Class...)` — `super(mob, true)`.
    pub fn new(to_ignore_damage: Vec<u16>) -> Self {
        Self {
            base: TargetGoalBase::new(true, false),
            stop_on_spit: false,
            alert_same_type: false,
            timestamp: 0,
            to_ignore_damage,
            to_ignore_alert: None,
            alert_recipients: AlertRecipients::Any,
        }
    }

    /// `LlamaHurtByTargetGoal`'s constructor (`Llama`): the
    /// hurt-by chase ends the moment the llama's `didSpit` flag is set.
    pub fn with_stop_on_spit(mut self) -> Self {
        self.stop_on_spit = true;
        self
    }

    /// `HurtByTargetGoal.setAlertOthers(Class...)` — `HurtByTargetGoal`. Vanilla
    /// passes at most one class (`ZombifiedPiglin` for zombie and drowned), so the ignore is
    /// a single type id, or `None` for `setAlertOthers()`.
    pub fn set_alert_others(mut self, except_this_type: Option<u16>) -> Self {
        self.alert_same_type = true;
        self.to_ignore_alert = except_this_type;
        self
    }

    /// `alertOther` override of a subclass: `PolarBear` (adults only) and
    /// `Panda` (aggressive only). A plain `HurtByTargetGoal` keeps `Any`.
    pub fn with_alert_recipients(mut self, recipients: AlertRecipients) -> Self {
        self.alert_recipients = recipients;
        self
    }
}

impl Goal for HurtByTargetGoal {
    /// `HurtByTargetGoal.canUse` — `HurtByTargetGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let timestamp = ctx.mob.last_hurt_by_mob_timestamp;
        let Some(last_hurt_by_mob) = ctx.mob.last_hurt_by_mob.clone() else {
            return false;
        };
        if timestamp == self.timestamp {
            return false;
        }
        // `GameRules.UNIVERSAL_ANGER` (default false).
        if last_hurt_by_mob.is_player && ctx.world.universal_anger() {
            return false;
        }
        if self.to_ignore_damage.contains(&last_hurt_by_mob.type_id) {
            return false;
        }
        let conditions = Self::hurt_by_targeting();
        self.base
            .can_attack(ctx, Some(&last_hurt_by_mob), &conditions)
    }

    /// `HurtByTargetGoal.start` — `HurtByTargetGoal`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        let last_hurt_by_mob = ctx.mob.last_hurt_by_mob.clone();
        ctx.set_target(last_hurt_by_mob.as_ref());
        self.base.target_mob = ctx.mob.target.clone();
        self.timestamp = ctx.mob.last_hurt_by_mob_timestamp;
        self.base.unseen_memory_ticks = 300;
        if self.alert_same_type {
            self.alert_others(ctx);
        }
        self.base.start();
    }

    /// `LlamaHurtByTargetGoal.canContinueToUse` (`Llama`):
    /// `if (llama.didSpit) { llama.setDidSpit(false); return false; }`
    /// before the plain `TargetGoal` check.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.stop_on_spit && ctx.mob.did_spit {
            ctx.mob.did_spit = false;
            return false;
        }
        self.base.can_continue_to_use(ctx)
    }

    /// `TargetGoal.stop` — `TargetGoal`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base.stop(ctx);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

impl HurtByTargetGoal {
    /// `HurtByTargetGoal.alertOthers` — `HurtByTargetGoal`. The scan itself
    /// runs on the server (it needs the full entity list): mobs of the alerter's class
    /// family inside `AABB.unitCubeFromLowerCorner(pos).inflate(followRange, 10, followRange)`
    /// with no target, not allied with the attacker, and not the `toIgnoreAlert` class,
    /// are told to attack the same entity.
    fn alert_others(&self, ctx: &mut GoalCtx<'_>) {
        let Some(last_hurt_by_mob) = ctx.mob.last_hurt_by_mob.as_ref() else {
            return;
        };
        let target = last_hurt_by_mob.id;
        let radius = (TargetGoalBase::follow_distance(ctx), 10.0);
        ctx.actions.push(AiAction::AlertOthers {
            target,
            radius,
            ignore: self.to_ignore_alert,
            recipients: self.alert_recipients,
        });
    }
}

/// `PolarBear.PolarBearHurtByTargetGoal` (`PolarBear`): a `HurtByTargetGoal`
/// with no damage-ignore class and no `setAlertOthers`. A baby bear still alerts adult
/// bears on start, then stops at once, which clears its target.
pub struct PolarBearHurtByTargetGoal {
    inner: HurtByTargetGoal,
}

impl PolarBearHurtByTargetGoal {
    /// `PolarBearHurtByTargetGoal(PolarBear)` — `PolarBear`.
    pub fn new() -> Self {
        Self {
            inner: HurtByTargetGoal::new(Vec::new()).with_alert_recipients(AlertRecipients::Adults),
        }
    }
}

impl Goal for PolarBearHurtByTargetGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx)
    }

    /// `PolarBearHurtByTargetGoal.start` — `PolarBear`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
        if ctx.mob.is_baby {
            self.inner.alert_others(ctx);
            self.inner.stop(ctx);
        }
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Bee.BeeHurtByOtherGoal` (`Bee`): a `HurtByTargetGoal` with
/// `setAlertOthers()`, whose `alertOther` only wakes bees that see the attacker, and which
/// keeps running only while the bee is angry (`Bee`).
pub struct BeeHurtByOtherGoal {
    inner: HurtByTargetGoal,
}

impl BeeHurtByOtherGoal {
    /// `new Bee.BeeHurtByOtherGoal(bee).setAlertOthers()` — `Bee`.
    pub fn new() -> Self {
        Self {
            inner: HurtByTargetGoal::new(Vec::new())
                .set_alert_others(None)
                .with_alert_recipients(AlertRecipients::AlerterSeesAttacker),
        }
    }
}

impl Goal for BeeHurtByOtherGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }

    /// `Bee.isAngry() && super.canContinueToUse()` (`Bee`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.species.bee.is_some_and(|bee| bee.angry) && self.inner.can_continue_to_use(ctx)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `NearestHealableRaiderTargetGoal` —
/// `NearestHealableRaiderTargetGoal`.
///
/// `Witch.registerGoals`'s priority-2 goal: every 200 ticks (the
/// `reducedTickDelay(200)` cooldown set on `start`) a witch in an active raid
/// looks for a hurt raider to heal. `super(mob, targetType, 500, mustSee,
/// false, subselector)` — random interval 500, `mustReach` false, and the
/// `Witch`'s own selector `(target, level) -> hasActiveRaid() &&
/// !target.is(EntityTypes.WITCH)` (`Witch`) carried as the mob
/// selector.
pub struct NearestHealableRaiderTargetGoal {
    /// The `NearestAttackableTargetGoal` half: `randomInterval = 500`.
    inner: NearestAttackableTargetGoal,
}

impl NearestHealableRaiderTargetGoal {
    /// `NearestHealableRaiderTargetGoal.DEFAULT_COOLDOWN`.
    pub const DEFAULT_COOLDOWN: i32 = 200;

    /// `new NearestHealableRaiderTargetGoal<>(this, Raider.class, true,
    /// (target, level) -> this.hasActiveRaid() && !target.is(WITCH))`
    /// (`Witch`).
    ///
    /// The `Raider.class` target type is the `#minecraft:raiders` family
    /// (`TargetKind::Any` narrowed by the selector); the `hasActiveRaid()`
    /// half of the subselector is constant for one search, so `can_use`
    /// checks it before `findTarget` exactly as vanilla orders the calls
    /// (`NearestHealableRaiderTargetGoal`).
    ///
    /// `private int cooldown` lives on
    /// [`PathMob::witch_heal_cooldown`]: `Witch.aiStep`
    /// (`Witch`) decrements it and derives the player-attack
    /// flag from it every tick, before the goal selectors run, so the value
    /// has to be reachable outside the goal object.
    pub fn new() -> Self {
        let inner = NearestAttackableTargetGoal::with_interval(TargetKind::Raiders, 500, true, false)
            .with_selector(not_a_witch);
        Self { inner }
    }
}

impl Default for NearestHealableRaiderTargetGoal {
    fn default() -> Self {
        Self::new()
    }
}

/// The subselector's target half — `!target.is(EntityTypes.WITCH)`
/// (`Witch`). The `Raider.class` half is `TargetKind::Raiders`.
fn not_a_witch(target: &EntityRef) -> bool {
    target.type_name != "minecraft:witch"
}

impl Goal for NearestHealableRaiderTargetGoal {
    /// `NearestHealableRaiderTargetGoal.canUse`: the cooldown and
    /// the `getRandom().nextBoolean()` roll gate the search, then the raid
    /// check, then `findTarget()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.witch_heal_cooldown > 0 || !ctx.random.next_bool() {
            return false;
        }
        // `!((Raider)this.mob).hasActiveRaid()`.
        if !ctx.mob.raid_active {
            return false;
        }
        self.inner.can_use(ctx)
    }

    /// `NearestHealableRaiderTargetGoal.start`:
    /// `this.cooldown = reducedTickDelay(200)` (requiresUpdateEveryTick false →
    /// `reducedTickDelay` halves it to 100), then `super.start()`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.witch_heal_cooldown = crate::goal::reduced_tick_delay(Self::DEFAULT_COOLDOWN);
        self.inner.start(ctx);
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `NearestAttackableWitchTargetGoal` —
/// `NearestAttackableWitchTargetGoal`.
///
/// `Witch.registerGoals`'s priority-3 player goal
/// (`Witch`: `new NearestAttackableWitchTargetGoal<>(this,
/// Player.class, 10, true, false, null)`), gated by the `canAttack` flag the
/// witch's `aiStep` drives from the heal cooldown (`Witch`).
/// The flag rides [`PathMob::witch_can_attack_players`] for the same reason
/// the heal cooldown does.
pub struct NearestAttackableWitchTargetGoal {
    inner: NearestAttackableTargetGoal,
}

impl NearestAttackableWitchTargetGoal {
    /// `new NearestAttackableWitchTargetGoal<>(raider, targetType,
    /// randomInterval, mustSee, mustReach, subselector)`.
    pub fn new(target_kind: TargetKind, random_interval: i32, must_see: bool, must_reach: bool) -> Self {
        Self {
            inner: NearestAttackableTargetGoal::with_interval(
                target_kind,
                random_interval,
                must_see,
                must_reach,
            ),
        }
    }
}

impl Goal for NearestAttackableWitchTargetGoal {
    /// `NearestAttackableWitchTargetGoal.canUse`:
    /// `return this.canAttack && super.canUse();`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.witch_can_attack_players && self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}
