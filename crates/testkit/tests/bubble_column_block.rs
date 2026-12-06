//! `BubbleColumnBlock` (`minecraft:bubble_column`) — the S06 entityInside
//! motion + `BucketPickup` port.
//!
//! Covers:
//!   - `entityInside` (`BubbleColumnBlock`): the `isPrecise`
//!     gate (`Entity.checkInsideBlocks`, `Entity`), then
//!     `Entity.handleOnAboveBubbleColumn` (`Entity`,
//!     `max(-0.9, y - 0.03)` / `min(1.8, y + 0.1)`) when the cell above
//!     has no collision shape and no fluid, else
//!     `Entity.handleOnInsideBubbleColumn` (the weaker
//!     `max(-0.3, y - 0.03)` / `min(0.7, y + 0.06)` + `resetFallDistance`
//!     ).
//!   - `pickupBlock` (`BubbleColumnBlock`): an empty bucket
//!     scoops the column into a water bucket and clears the cell (flags 11).

use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use beichen_player::entity::store::EntData;

const N: &str = "BubbleBot";
/// Item-test column — x=4 keeps the dropped item out of the bot's pickup
/// radius (the bot sits at 0.5, 201, 0.5).
const COL: BlockPos = BlockPos::new(4, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn place(srv: &mut TestServer, pos: BlockPos, block: &str) {
    let out = srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
    assert!(!out.contains("Failed"), "setblock {block}: {out}");
}

/// `floor` under `COL` (the bubble enabler) + a `drag` bubble column on it.
fn column(srv: &mut TestServer, floor: &str, drag: bool) {
    place(srv, BlockPos::new(COL.x, COL.y - 1, COL.z), floor);
    place(srv, COL, &format!("minecraft:bubble_column[drag={drag}]"));
    assert_eq!(
        state_at(srv, COL).block().name(),
        "minecraft:bubble_column",
        "column stands on {floor}"
    );
}

/// Drop one item entity at `pos` (feet) with zero velocity.
fn drop_item(srv: &mut TestServer, pos: Vec3) -> i32 {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server,
        level,
        pos,
        Vec3::new(0.0, 0.0, 0.0),
        stack,
    )
    .expect("spawn item")
}

fn vel_of(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").vel
}

/// Main-hand item name from the server inventory (buckets.rs pattern).
fn held(srv: &TestServer) -> Option<String> {
    srv.player(N)
        .inventory
        .main_hand()
        .0
        .as_ref()
        .map(|s| s.item.name().to_string())
}

#[test]
fn push_column_lifts_a_dropped_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    column(&mut srv, "minecraft:soul_sand", false);
    let eid = drop_item(&mut srv, Vec3::new(COL.x as f64 + 0.5, COL.y as f64 + 0.1, 0.5));

    srv.tick();

    let v = vel_of(&srv, eid);
    // `min(1.8, y + 0.1)` over the item's post-gravity y (~-0.04).
    assert!(v.y > 0.0, "push column lifts the item: vy={}", v.y);
    assert!(v.y <= 1.8, "push clamp 1.8: vy={}", v.y);
}

#[test]
fn drag_column_pulls_a_dropped_item_down() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    column(&mut srv, "minecraft:magma_block", true);
    let eid = drop_item(&mut srv, Vec3::new(COL.x as f64 + 0.5, COL.y as f64 + 0.1, 0.5));

    srv.tick();

    let v = vel_of(&srv, eid);
    // `max(-0.9, y - 0.03)`.
    assert!(v.y < 0.0, "drag column pulls the item: vy={}", v.y);
    assert!(v.y >= -0.9 - 1.0e-9, "drag clamp -0.9: vy={}", v.y);
}

#[test]
fn inside_column_resets_fall_distance_and_pushes_weakly() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    column(&mut srv, "minecraft:soul_sand", false);
    // A second column cell above makes `nothingAbove` false at COL
    // (`stateAbove.getFluidState().isEmpty()` — the column carries a water
    // source fluid state), forcing the `onInsideBubbleColumn` branch.
    place(
        &mut srv,
        BlockPos::new(COL.x, COL.y + 1, COL.z),
        "minecraft:bubble_column[drag=false]",
    );
    let eid = drop_item(&mut srv, Vec3::new(COL.x as f64 + 0.5, COL.y as f64 + 0.1, 0.5));
    srv.server.entity_of_mut(eid).expect("entity").fall_distance = 5.0;

    srv.tick();

    let e = srv.server.entity_of(eid).expect("entity");
    assert_eq!(e.fall_distance, 0.0, "resetFallDistance (`Entity`)");
    // `min(0.7, y + 0.06)` — the weak inside push.
    assert!(e.vel.y > 0.0, "inside push lifts the item: vy={}", e.vel.y);
    assert!(e.vel.y <= 0.7 + 1.0e-9, "inside clamp 0.7: vy={}", e.vel.y);
}

#[test]
fn empty_bucket_scoops_a_bubble_column() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    // A column at (2, 202, 0) on soul sand — the cell the bucket ray hits
    // first from the aim point (`bucket_picks_up_a_water_source` geometry).
    place(&mut srv, BlockPos::new(2, 200, 0), "minecraft:stone");
    place(&mut srv, BlockPos::new(2, 201, 0), "minecraft:soul_sand");
    place(&mut srv, BlockPos::new(2, 202, 0), "minecraft:bubble_column[drag=false]");
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("give {N} minecraft:bucket 1"));
    c.sync(&mut srv, 6);
    c.hold(&mut srv, "bucket");
    c.look_at(&mut srv, Vec3 { x: 2.5, y: 202.4, z: 0.5 });
    c.sync(&mut srv, 2);

    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 6);

    assert_ne!(
        state_at(&srv, BlockPos::new(2, 202, 0)).block().name(),
        "minecraft:bubble_column",
        "column scooped (BubbleColumnBlock)"
    );
    assert_eq!(held(&srv).as_deref(), Some("minecraft:water_bucket"), "filled bucket in hand");
}

/// `AbstractBoat.onAboveBubbleColumn` (`AbstractBoat`) arms `bubbleTime = 60`, and
/// `tickBubbleColumn` (`AbstractBoat`) counts it down while the boat stays above the
/// column; at zero the boat broadcasts entity event 72 for an up column (71 for a drag column,
/// `AbstractBoat`). The column reaches the boat through `BubbleColumnBlock.entityInside`
/// (`BubbleColumnBlock`), which runs for every tick the boat sits in it.
#[test]
fn a_boat_in_an_up_column_fires_its_lift_event_after_the_countdown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    column(&mut srv, "minecraft:soul_sand", false);
    let (x, y) = (coord(COL.x as f64 + 0.5), coord(COL.y as f64 + 0.1));
    let out = srv.cmd(&format!("summon minecraft:oak_boat {x} {y} 0.5 {{}}"));
    assert!(out.contains("Summoned"), "{out}");
    let boat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:oak_boat")
        .map(|e| e.eid)
        .expect("boat");
    let lift_events = |c: &FakeClient| {
        c.all::<wp::EntityEvent>()
            .iter()
            .filter(|e| e.entity_id == boat && e.event_id == 72)
            .count()
    };
    // `AbstractBoat.tickBubbleColumn` (`AbstractBoat`): the countdown is `bubbleTime`, armed to
    // 60 on the first tick in the column and decremented once per tick; it fires on the decrement that
    // reaches zero. Sample the server state every tick, so the firing tick is measured, not guessed from
    // client packets (which arrive later).
    let bubble_time = |srv: &TestServer| -> i32 {
        srv.server
            .overworld()
            .entities
            .iter()
            .find(|e| e.eid == boat)
            .and_then(|e| match &e.data {
                EntData::Boat(b) => Some(b.bubble_time),
                _ => None,
            })
            .expect("boat state")
    };
    let mut armed: Option<(u32, i32)> = None;
    let mut prev = 0;
    let mut fire: Option<u32> = None;
    for tick in 1..=200 {
        srv.tick();
        let t = bubble_time(&srv);
        if armed.is_none() {
            if t > 0 {
                armed = Some((tick, t));
            }
        } else if t == 0 || t != prev - 1 {
            // The decrement to zero fires (`AbstractBoat`); the column may re-arm to 60 on the same tick.
            assert_eq!(prev, 1, "the countdown fires on its last decrement");
            assert!(t == 0 || t == 60, "fires to 0 or re-arms to 60, got {t}");
            fire = Some(tick);
            break;
        }
        prev = t;
    }
    let (at, v0) = armed.expect("the boat armed its countdown in the column");
    let fire = fire.expect("the countdown fired within 200 ticks");
    // `onAboveBubbleColumn` arms `setBubbleTime(60)` (`AbstractBoat`); `tick()` then runs
    // `tickBubbleColumn` on the same tick (`AbstractBoat`), so the first sample is already 59.
    // The event is the 60th decrement: the arming tick plus 59 more (`fire - at`).
    assert_eq!(v0, 59, "armed to 60, decremented once on the arming tick (AbstractBoat)");
    assert_eq!(fire - at, 59, "the event is the 60th decrement of the countdown");
    c.sync(&mut srv, 2);
    assert_eq!(lift_events(&c), 1, "one entity event 72 for the countdown");
}

// ---------------------------------------------------------------------------------------------------------------
// Drowning (`LivingEntity.baseTick`, `LivingEntity` air-supply block): the eye-in-water scan drains air unless
// the eye block is a bubble column, `MobEffectUtil.hasWaterBreathing` (water breathing OR conduit power) holds, or
// `decreaseAirSupply` skips the tick for `OXYGEN_BONUS` (Respiration).
// ---------------------------------------------------------------------------------------------------------------

/// A 3-high water column over the bot at x=0,z=0 so its eye (y = 201 + 1.62) is in a water source, survival mode.
fn dive() -> (TestServer, FakeClient) {
    let (mut srv, mut c) = boot();
    for y in 201..=203 {
        place(&mut srv, BlockPos::new(0, y, 0), "minecraft:water");
    }
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut(N).air_supply = 300;
    (srv, c)
}

fn air(srv: &TestServer) -> i32 {
    srv.player(N).air_supply
}

/// Control: a bare head underwater loses one air per tick, so the other cases below are measured against a working
/// drain rather than a test that cannot fail.
#[test]
fn a_bare_head_underwater_loses_one_air_per_tick() {
    let (mut srv, _c) = dive();
    srv.tick_n(20);
    let a = air(&srv);
    assert!((278..=282).contains(&a), "air drained ~1/tick over 20 ticks: {a}");
}

/// `MobEffectUtil.hasWaterBreathing`: `CONDUIT_POWER` counts like `WATER_BREATHING`.
#[test]
fn conduit_power_keeps_the_air_full_underwater() {
    let (mut srv, _c) = dive();
    srv.cmd(&format!("effect give {N} minecraft:conduit_power 30 0 true"));
    srv.tick_n(20);
    assert_eq!(air(&srv), 300, "conduit power: no drain");
}

/// `LivingEntity.baseTick` excludes `Blocks.BUBBLE_COLUMN` at the eye block: the bubbles refill the air.
#[test]
fn a_bubble_column_at_the_eye_does_not_drain_the_air() {
    let (mut srv, _c) = dive();
    // A bubble column only survives over a bubble source (soul sand) with water above it, so build the whole
    // stack: `BubbleColumnBlock.canSurvive` / `updateShape` would turn a lone column cell back into water.
    place(&mut srv, BlockPos::new(0, 200, 0), "minecraft:soul_sand");
    for y in 201..=203 {
        place(&mut srv, BlockPos::new(0, y, 0), "minecraft:bubble_column[drag=false]");
    }
    srv.tick_n(20);
    assert_eq!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 202, 0)).block().name(),
        "minecraft:bubble_column",
        "the eye cell is still a bubble column"
    );
    assert_eq!(air(&srv), 300, "bubble column at the eye: no drain");
}

/// `LivingEntity.decreaseAirSupply`: `OXYGEN_BONUS` = Respiration level; each drain tick is skipped unless
/// `random.nextDouble() < 1 / (bonus + 1)`, so Respiration III drains ~1/4 as fast.
#[test]
fn respiration_slows_the_drain() {
    let (mut srv, _c) = dive();
    srv.cmd(&format!(
        "item replace entity {N} armor.head with minecraft:diamond_helmet[minecraft:enchantments={{\"minecraft:respiration\":3}}] 1"
    ));
    srv.tick_n(2);
    srv.player_mut(N).air_supply = 300;
    srv.tick_n(100);
    let drained = 300 - air(&srv);
    // Binomial(100, 1/4): mean 25, sd ~4.3. Bare head drains the full 100.
    assert!((8..=50).contains(&drained), "Respiration III drained {drained} of 100 ticks (expected ~25)");
}
