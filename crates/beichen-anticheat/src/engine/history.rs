//! Bounded per-connection movement evidence. The tick path stores numbers only;
//! operators pay for formatting only when inspecting a player.

use std::collections::VecDeque;

use super::{CheckKind, ClientMove, ClientVersionProfile, MovementVerifier, PlayerContext, Vec3};

const HISTORY_LEN: usize = 40;

#[derive(Clone, Copy, Debug)]
pub struct MovementSample {
    pub tick: u64,
    pub client_tick: u64,
    pub timestamp_us: u64,
    pub version: ClientVersionProfile,
    pub yaw: f32,
    pub keys: Option<u8>,
    pub sprinting: bool,
    pub sneaking: bool,
    pub using_item: bool,
    pub speed_level: u8,
    pub slowness_level: u8,
    pub jump_boost_level: u8,
    pub rtt_ticks: u32,
    pub velocity: Vec3,
    pub actual: Vec3,
    pub predicted: Option<Vec3>,
    pub impulse: Option<Vec3>,
    pub was_grounded: bool,
    pub claimed_ground: bool,
    pub supported: bool,
    pub collision: (bool, bool),
    pub finding: Option<CheckKind>,
}

#[derive(Clone, Debug, Default)]
struct Corroboration {
    last_tick: u64,
    hits: u8,
}

impl Corroboration {
    // Count independent server ticks, not packets flushed together after a stall.
    // A brief gap allows alternating horizontal and vertical residuals, but an
    // isolated miss long after a burst must start from low confidence again.
    fn observe(&mut self, tick: u64) -> f64 {
        if self.hits == 0 || tick.saturating_sub(self.last_tick) > 3 {
            self.hits = 1;
        } else if tick != self.last_tick {
            self.hits = (self.hits + 1).min(3);
        }
        self.last_tick = tick;
        f64::from(self.hits) / 3.0
    }
}

#[derive(Clone, Debug)]
pub(super) struct MotionHistory {
    pub(super) samples: VecDeque<MovementSample>,
    pub(super) client_tick: u64,
    fly: Corroboration,
    speed: Corroboration,
    spider: Corroboration,
    credited_tick: Option<u64>,
}

impl MotionHistory {
    pub(super) fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(HISTORY_LEN),
            client_tick: 0,
            fly: Corroboration::default(),
            speed: Corroboration::default(),
            spider: Corroboration::default(),
            credited_tick: None,
        }
    }

    pub(super) fn reset_confidence(&mut self) {
        self.fly.hits = 0;
        self.speed.hits = 0;
        self.spider.hits = 0;
    }

    /// Separate confidence by axis, but never charge two predictions for the same tick.
    pub(super) fn observe(&mut self, check: CheckKind, tick: u64) -> (f64, bool) {
        let axis = match check {
            CheckKind::Fly => &mut self.fly,
            CheckKind::Speed => &mut self.speed,
            CheckKind::Spider => &mut self.spider,
            _ => unreachable!("only motion predictions need corroboration"),
        };
        (axis.observe(tick), self.credited_tick.replace(tick) != Some(tick))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record(
        &mut self,
        client: &ClientMove,
        ctx: &PlayerContext,
        version: ClientVersionProfile,
        timestamp_us: u64,
        before: (Vec3, Vec3, bool),
        movement: &MovementVerifier,
        finding: Option<CheckKind>,
    ) {
        if self.samples.len() == HISTORY_LEN {
            self.samples.pop_front();
        }
        self.samples.push_back(MovementSample {
            tick: client.tick,
            client_tick: self.client_tick,
            timestamp_us,
            version,
            yaw: client.y_rot,
            keys: ctx.declared_input.filter(|_| version.has_native_player_input()).map(|d| d.bitmask()),
            sprinting: client.sprinting,
            sneaking: client.sneaking,
            using_item: ctx.using_item,
            speed_level: ctx.speed_level,
            slowness_level: ctx.slowness_level,
            jump_boost_level: ctx.jump_boost_level,
            rtt_ticks: ctx.rtt_ticks,
            velocity: before.1,
            actual: crate::v_sub(client.pos, before.0),
            predicted: movement.last_prediction(),
            impulse: movement.matched_impulse(),
            was_grounded: before.2,
            claimed_ground: client.on_ground,
            supported: movement.on_ground,
            collision: movement.prediction_collision(),
            finding,
        });
    }
}
