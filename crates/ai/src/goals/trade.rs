//! `TradeWithPlayerGoal`, `LookAtTradingPlayerGoal`, `InteractGoal`,
//! `UseItemGoal`.
//! `goal* Java`.
//!
//! The four goal classes vanilla registers for the wandering trader
//! (`WanderingTrader.registerGoals`, `WanderingTrader`). The
//! trading player lives in the open merchant menu on the server, which
//! [`crate::world::MobWorld::trading_player`] exposes.

use crate::action::{AiAction, Hand, HeldItem};
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::world::EntityRef;

use super::look::LookAtPlayerGoal;
use super::TargetKind;

/// `TradeWithPlayerGoal` — `TradeWithPlayerGoal`.
///
/// `stop` is `setTradingPlayer(null)`: the port tracks the trading player
/// through the open merchant menu, so the goal emits
/// [`AiAction::ClearTradingPlayer`] and the server closes that menu
/// (`MerchantMenu.stillValid` fails on the next tick in vanilla,
/// `AbstractVillager`).
pub struct TradeWithPlayerGoal;

impl TradeWithPlayerGoal {
    pub fn new() -> Self {
        Self
    }

    /// `TradeWithPlayerGoal.canUse` — `TradeWithPlayerGoal`.
    fn can_trade(ctx: &GoalCtx<'_>) -> Option<EntityRef> {
        if !ctx.mob.is_alive {
            return None;
        }
        if ctx.mob.in_water {
            return None;
        }
        if !ctx.mob.on_ground {
            return None;
        }
        // `wasHurtRecently()` (`TradeWithPlayerGoal`, 26.3; `LivingEntity`)
        // is `hurtTime > 0`. 26.2 read `hurtMarked`, which 26.3 no longer has.
        if ctx.mob.hurt_time > 0 {
            return None;
        }
        let trader = ctx.world.trading_player()?;
        let trader = ctx.world.entity_ref(trader)?;
        // `mobile.distanceToSqr(trader) > 16.0` — 4 blocks.
        if ctx.mob.distance_to_sqr_ref(&trader) > 16.0 {
            return None;
        }
        Some(trader)
    }
}

impl Default for TradeWithPlayerGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for TradeWithPlayerGoal {
    /// `TradeWithPlayerGoal.canUse` — `TradeWithPlayerGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::can_trade(ctx).is_some()
    }

    /// `TradeWithPlayerGoal.start` — `TradeWithPlayerGoal`: the mob
    /// stands still for the trade.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    /// `TradeWithPlayerGoal.stop` — `TradeWithPlayerGoal`:
    /// `this.mob.setTradingPlayer(null)`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::ClearTradingPlayer);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump, Flag::Move])
    }
}

/// `LookAtTradingPlayerGoal` — `LookAtTradingPlayerGoal`.
///
/// The class extends `LookAtPlayerGoal` and only overrides `canUse`
/// : with a trading player the look target is set directly and the
/// goal starts without the probability roll; `canContinueToUse`/`start`/
/// `stop`/`tick` are the base class's.
pub struct LookAtTradingPlayerGoal {
    inner: LookAtPlayerGoal,
}

impl LookAtTradingPlayerGoal {
    /// `LookAtTradingPlayerGoal(villager)` — `super(villager, Player.class, 8.0F)`.
    pub fn new() -> Self {
        Self {
            inner: LookAtPlayerGoal::new(8.0),
        }
    }
}

impl Default for LookAtTradingPlayerGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for LookAtTradingPlayerGoal {
    /// `LookAtTradingPlayerGoal.canUse` — `LookAtTradingPlayerGoal`:
    /// `if (villager.isTrading()) { lookAt = villager.getTradingPlayer(); return true; }`
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(trader) = ctx.world.trading_player() else {
            return false;
        };
        let Some(target) = ctx.world.entity_ref(trader) else {
            return false;
        };
        self.inner.force_look_at(target);
        true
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

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// `InteractGoal` — `InteractGoal`: a `LookAtPlayerGoal` that also
/// holds the MOVE flag (so a stroll cannot run underneath it).
pub struct InteractGoal {
    inner: LookAtPlayerGoal,
}

impl InteractGoal {
    /// `InteractGoal(mob, lookAtType, lookDistance, probability)`.
    pub fn with_probability(kind: TargetKind, look_distance: f32, probability: f32) -> Self {
        Self {
            inner: LookAtPlayerGoal::with_probability(kind, look_distance, probability, false),
        }
    }
}

impl Goal for InteractGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx)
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

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    /// `InteractGoal`'s `setFlags(EnumSet.of(LOOK, MOVE))`.
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look, Flag::Move])
    }
}

/// `UseItemGoal` — `UseItemGoal`.
///
/// The goal holds the `ItemStack` it puts in the main hand and the
/// `canUseSelector` predicate. Goals hold no `ItemStack` in this port, so the
/// stack is a [`HeldItem`] the server materialises
/// (`PotionContents.createItemStack(Items.POTION, Potions.INVISIBILITY)` and
/// `new ItemStack(Items.MILK_BUCKET)` — `WanderingTrader`).
pub struct UseItemGoal {
    item: HeldItem,
    /// `finishUsingSound` — played in `stop`.
    finish_using_sound: Option<&'static str>,
    /// `canUseSelector` over the mob body (`Predicate<? super T>`).
    can_use_selector: fn(&crate::world::PathMob) -> bool,
}

impl UseItemGoal {
    pub fn new(
        item: HeldItem,
        finish_using_sound: Option<&'static str>,
        can_use_selector: fn(&crate::world::PathMob) -> bool,
    ) -> Self {
        Self {
            item,
            finish_using_sound,
            can_use_selector,
        }
    }
}

impl Goal for UseItemGoal {
    /// `UseItemGoal.canUse` — `UseItemGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        (self.can_use_selector)(ctx.mob)
    }

    /// `UseItemGoal.canContinueToUse` — `UseItemGoal`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.is_using_item
    }

    /// `UseItemGoal.start` — `UseItemGoal`: `setItemSlot(MAINHAND,
    /// item.copy())` then `startUsingItem(MAIN_HAND)`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_main_hand(self.item);
        ctx.start_using_item(Hand::MainHand);
    }

    /// `UseItemGoal.stop` — `UseItemGoal`: empty the main hand, then
    /// `playSound(finishUsingSound, 1.0F, random.nextFloat() * 0.2F + 0.9F)`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_main_hand(HeldItem::Empty);
        if let Some(sound) = self.finish_using_sound {
            let pitch = ctx.random.next_float() * 0.2 + 0.9;
            ctx.actions.push(AiAction::MobSound {
                name: sound,
                volume: 1.0,
                pitch,
            });
        }
    }
}
