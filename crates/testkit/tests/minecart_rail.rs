//! `OldMinecartBehavior` rail physics parity — step-by-step position
//! traces captured from the 26.2 vanilla oracle (`.vanilla`, `tick step 1`
//! + `data get entity … Pos`) and replayed against the port.
//!
//! The port models the default `OldMinecartBehavior`: `AbstractMinecart.
//! useExperimentalMovement` (`AbstractMinecart`) reads
//! `level.enabledFeatures().contains(FeatureFlags.MINECART_IMPROVEMENTS)`,
//! and the enabled set defaults to `FeatureFlags.DEFAULT_FLAGS =
//! VANILLA_SET = FeatureFlagSet.of(VANILLA)`
//! (`FeatureFlags`) — `MINECART_IMPROVEMENTS` is opt-in through
//! the `minecart_improvements` datapack (`Main`), so a stock
//! 26.2 world runs `new OldMinecartBehavior(this)` (`AbstractMinecart:
//! 104-108`). The port has no feature-flag plumbing
//! (`WorldData.enabledFeatures`), so it hard-codes the old behaviour.
//!
//! Traces: `tools/bots/minecart_trace.js` writes the JSON used here (see
//! the doc comment on each test for the exact fixture).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "RailT";

/// Tolerance for a per-tick position: vanilla prints `double` with 17
/// significant digits, so anything beyond 1e-9 is a real logic divergence,
/// not a print/rounding artefact.
const EPS: f64 = 1e-9;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    (srv, c)
}

fn carts(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(e.data, EntData::Minecart(_)))
        .map(|e| e.eid)
        .collect()
}

fn feet(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("cart").feet_pos()
}

/// Assert `got` matches the vanilla trace `want` (pos triples, feet space)
/// tick by tick, reporting the first diverging tick with both values.
fn assert_trace(label: &str, want: &[[f64; 3]], got: &[Vec3]) {
    assert_eq!(
        want.len(),
        got.len(),
        "{label}: tick count mismatch (vanilla {} vs port {})",
        want.len(),
        got.len()
    );
    for (i, (w, g)) in want.iter().zip(got).enumerate() {
        let d = [(g.x - w[0]).abs(), (g.y - w[1]).abs(), (g.z - w[2]).abs()];
        assert!(
            d[0] < EPS && d[1] < EPS && d[2] < EPS,
            "{label}: tick {} diverges — vanilla [{}, {}, {}] vs port [{}, {}, {}] (Δ {:?})",
            i + 1,
            w[0],
            w[1],
            w[2],
            g.x,
            g.y,
            g.z,
            d
        );
    }
}

/// Vanilla 26.2 oracle trace: a cart on a straight north-south rail
/// (`fill 4 201 -8 4 201 8 minecraft:rail`) summoned at
/// `(4.5, 201.1, 4.5)` with `Motion:[0,0,-0.4]`, one `tick step 1` per row
/// (feet `Pos` read back with `data get`).
///
/// The shape is the `OldMinecartBehavior.moveAlongTrack` chain: rail snap
/// to `y = 201.0625` (`getPos`'s `yt + 0.0625`), the
/// `0.4 × 0.96` natural slowdown (`getSlowdownFactor`), the
/// `Vec3.horizontalDistance()` renormalisation onto the rail axis
///  and `Entity.move`'s `getBlockSpeedFactor` ×1 on rails
/// (`AbstractMinecart`).
const FLAT: [[f64; 3]; 40] = [
    [4.5, 201.0625, 4.1],
    [4.5, 201.0625, 3.7159999999999997],
    [4.5, 201.0625, 3.3473599999999997],
    [4.5, 201.0625, 2.9934655999999995],
    [4.5, 201.0625, 2.6537269759999997],
    [4.5, 201.0625, 2.32757789696],
    [4.5, 201.0625, 2.0144747810816],
    [4.5, 201.0625, 1.7138957898383362],
    [4.5, 201.0625, 1.425339958244803],
    [4.5, 201.0625, 1.148326359915011],
    [4.5, 201.0625, 0.8823933055184108],
    [4.5, 201.0625, 0.6270975732976745],
    [4.5, 201.0625, 0.3820136703657676],
    [4.5, 201.0625, 0.14673312355113705],
    [4.5, 201.0625, -0.0791362013909083],
    [4.5, 201.0625, -0.2959707533352718],
    [4.5, 201.0625, -0.5041319232018607],
    [4.5, 201.0625, -0.7039666462737861],
    [4.5, 201.0625, -0.8958079804228345],
    [4.5, 201.0625, -1.079975661205921],
    [4.5, 201.0625, -1.256776634757684],
    [4.5, 201.0625, -1.4265055693673765],
    [4.5, 201.0625, -1.5894453465926812],
    [4.5, 201.0625, -1.7458675327289739],
    [4.5, 201.0625, -1.8960328314198147],
    [4.5, 201.0625, -2.040191518163022],
    [4.5, 201.0625, -2.1785838574365006],
    [4.5, 201.0625, -2.3114405031390404],
    [4.5, 201.0625, -2.4389828830134785],
    [4.5, 201.0625, -2.5614235676929393],
    [4.5, 201.0625, -2.6789666249852213],
    [4.5, 201.0625, -2.791807959985812],
    [4.5, 201.0625, -2.9001356415863793],
    [4.5, 201.0625, -3.004130215922924],
    [4.5, 201.0625, -3.1039650072860065],
    [4.5, 201.0625, -3.199806406994566],
    [4.5, 201.0625, -3.2918141507147833],
    [4.5, 201.0625, -3.3801415846861915],
    [4.5, 201.0625, -3.4649359212987436],
    [4.5, 201.0625, -3.546338484446794],
];


/// Vanilla 26.2 trace: the same cart rolled down a one-block slope onto flat
/// track — `(4.5, 201.1, 1.5)` on the `ascending_south` rail below the
/// `rail` at `(4, 202, 2)` (the staircase fixture of `vehicles.rs`), no
/// initial motion.
///
/// Pins the slope half of `moveAlongTrack`: the `ASCENDING_SOUTH` slide
/// `-0.0078125` on Z, the `y++` rail-height offset, the
/// `exit0.getY()` descent adjustments and the
/// `(oldPos.y - newPos.y) * 0.05` speed transfer off the ramp
/// .
const SLOPE: [[f64; 3]; 60] = [
    [4.5, 201.5546875, 1.4921875],
    [4.5, 201.538984375, 1.476484375],
    [4.5, 201.51531171875, 1.4528117187500007],
    [4.5, 201.4835898359375, 1.4210898359375013],
    [4.5, 201.4437382342969, 1.3812382342968759],
    [4.5, 201.39567561663983, 1.3331756166398452],
    [4.5, 201.33931987280624, 1.2768198728062432],
    [4.5, 201.2745880715343, 1.2120880715343056],
    [4.5, 201.20139645224964, 1.138896452249649],
    [4.5, 201.11966041677215, 1.0571604167721451],
    [4.5, 201.0625, 0.9667945209398668],
    [4.5, 201.0625, 0.8771852401022723],
    [4.5, 201.0625, 0.7911603304981815],
    [4.5, 201.0625, 0.7085764172782543],
    [4.5, 201.0625, 0.6292958605871242],
    [4.5, 201.0625, 0.5531865261636393],
    [4.5, 201.0625, 0.4801215651170938],
    [4.5, 201.0625, 0.40997920251241016],
    [4.5, 201.0625, 0.34264253441191383],
    [4.5, 201.0625, 0.2779993330354374],
    [4.5, 201.0625, 0.21594185971402],
    [4.5, 201.0625, 0.1563666853254593],
    [4.5, 201.0625, 0.09917451791244103],
    [4.5, 201.0625, 0.044270037195943496],
    [4.5, 201.0625, -0.008438264291894135],
    [4.5, 201.0625, -0.059038233720218214],
    [4.5, 201.0625, -0.10761420437140937],
    [4.5, 201.0625, -0.15424713619655284],
    [4.5, 201.0625, -0.1990147507486906],
    [4.5, 201.0625, -0.24199166071874284],
    [4.5, 201.0625, -0.2832494942899931],
    [4.5, 201.0625, -0.32285701451839316],
    [4.5, 201.0625, -0.3608802339376573],
    [4.5, 201.0625, -0.39738252458015094],
    [4.5, 201.0625, -0.43242472359694484],
    [4.5, 201.0625, -0.46606523465306693],
    [4.5, 201.0625, -0.4983601252669441],
    [4.5, 201.0625, -0.5293632202562661],
    [4.5, 201.0625, -0.5591261914460154],
    [4.5, 201.0625, -0.5876986437881746],
    [4.5, 201.0625, -0.6151281980366475],
    [4.5, 201.0625, -0.6414605701151815],
    [4.5, 201.0625, -0.6667396473105741],
    [4.5, 201.0625, -0.691007561418151],
    [4.5, 201.0625, -0.7143047589614249],
    [4.5, 201.0625, -0.7366700686029677],
    [4.5, 201.0625, -0.7581407658588488],
    [4.5, 201.0625, -0.7787526352244948],
    [4.5, 201.0625, -0.7985400298155149],
    [4.5, 201.0625, -0.8175359286228941],
    [4.5, 201.0625, -0.8357719914779782],
    [4.5, 201.0625, -0.8532786118188589],
    [4.5, 201.0625, -0.8700849673461044],
    [4.5, 201.0625, -0.8862190686522601],
    [4.5, 201.0625, -0.9017078059061695],
    [4.5, 201.0625, -0.9165769936699226],
    [4.5, 201.0625, -0.9308514139231255],
    [4.5, 201.0625, -0.9445548573662004],
    [4.5, 201.0625, -0.9577101630715522],
    [4.5, 201.0625, -0.97033925654869],
];

/// Vanilla 26.2 trace: a cart with no rail under it, summoned at
/// `(4.5, 201.1, 0.5)` with `Motion:[0.05,0,0]`, over a stone floor at
/// `y = 195`. Exercises `comeOffTrack`
/// (`AbstractMinecart`): gravity `0.04`, the `maxSpeed`
/// clamp, the grounded `x0.5` and the airborne `x0.95`.
const OFF_RAIL: [[f64; 3]; 40] = [
    [4.55, 201.06, 0.5],
    [4.597499999403953, 200.98200000047683, 0.5],
    [4.642624998271465, 200.86790000185965, 0.5],
    [4.685493746657669, 200.71950500453352, 0.5],
    [4.726219057113528, 200.53852975884269, 0.5],
    [4.76490810156111, 200.3266032775938, 0.5],
    [4.801662693325103, 200.0852731229337, 0.5],
    [4.836579555062749, 199.8160094788835, 0.5],
    [4.869750573297271, 199.5202090202457, 0.5],
    [4.901263040224637, 199.19919858806597, 0.5],
    [4.931199883429977, 198.854238681322, 0.5],
    [4.959639884118174, 198.48652677402745, 0.5],
    [4.9866578844329315, 198.0972004664811, 0.5],
    [5.0123249844098705, 197.6873404789532, 0.5],
    [5.036708729081988, 197.2579734956876, 0.5],
    [5.059873286229822, 196.81007486670373, 0.5],
    [5.081879615244121, 196.34457117450845, 0.5],
    [5.102785627545369, 196.0, 0.5],
    [5.113238633695993, 196.0, 0.5],
    [5.118465136771306, 196.0, 0.5],
    [5.121078388308962, 196.0, 0.5],
    [5.12238501407779, 196.0, 0.5],
    [5.123038326962204, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
    [5.123364983404411, 196.0, 0.5],
];

/// Vanilla 26.2 trace: a cart at `(4.5, 201.1, 0.5)` with
/// `Motion:[0,0,0.3]` on a lit `powered_rail` (redstone block below) — the
/// `0.06` directional boost arm of `moveAlongTrack`.
const POWERED_ACCEL: [[f64; 3]; 10] = [
    [4.5, 201.0625, 0.8],
    [4.5, 201.0625, 1.1480000000000001],
    [4.5, 201.0625, 1.5420800000000001],
    [4.5, 201.0625, 1.9203968],
    [4.5, 201.0625, 2.283580928],
    [4.5, 201.0625, 2.6322376908800003],
    [4.5, 201.0625, 2.9669481832448],
    [4.5, 201.0625, 3.288270255915008],
    [4.5, 201.0625, 3.596739445678408],
    [4.5, 201.0625, 3.8928698678512714],
];

/// Vanilla 26.2 trace: a resting cart on a lit `powered_rail` with a
/// redstone conductor north of it — the `speedLength <= 0.01` arm kicks
/// `dz = 0.02` away from the conductor.
const POWERED_KICK: [[f64; 3]; 12] = [
    [4.5, 201.0625, 0.5],
    [4.5, 201.0625, 0.48],
    [4.5, 201.0625, 0.4008],
    [4.5, 201.0625, 0.264768],
    [4.5, 201.0625, 0.07417728000000001],
    [4.5, 201.0625, -0.16878981119999997],
    [4.5, 201.0625, -0.4620382187519999],
    [4.5, 201.0625, -0.7435566900019199],
    [4.5, 201.0625, -1.013814422401843],
    [4.5, 201.0625, -1.2732618455057694],
    [4.5, 201.0625, -1.5223313716855387],
    [4.5, 201.0625, -1.761438116818117],
];

/// Vanilla 26.2 trace: `Motion:[0,0,0.3]` on an unpowered `powered_rail` —
/// `haltTrack` halves the speed until it drops under `0.03` and stops
/// .
const HALT: [[f64; 3]; 20] = [
    [4.5, 201.0625, 0.65],
    [4.5, 201.0625, 0.722],
    [4.5, 201.0625, 0.75656],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
    [4.5, 201.0625, 0.7731488],
];


/// Vanilla 26.2 trace: `Motion:[0,0,-1.0]` on a straight rail — the entry
/// `Vec3` is renormalised onto the rail axis, then each `Entity.move` clamps
/// the scaled delta to `getMaxSpeed` (`OldMinecartBehavior`,
/// `getMaxSpeed` = `0.4` on land). Pins the speed cap.
const CAP: [[f64; 3]; 10] = [
    [4.5, 201.0625, 4.1],
    [4.5, 201.0625, 3.6999999999999997],
    [4.5, 201.0625, 3.3],
    [4.5, 201.0625, 2.9],
    [4.5, 201.0625, 2.5],
    [4.5, 201.0625, 2.1],
    [4.5, 201.0625, 1.7000000000000002],
    [4.5, 201.0625, 1.3000000000000003],
    [4.5, 201.0625, 0.9000000000000002],
    [4.5, 201.0625, 0.5000000000000002],
];

/// Vanilla 26.2 trace: a `chest_minecart` (`c1`) rolling into a stationary
/// `NoAI` cow (`k1`). The cow is pushable, so it is a collider
/// (`canVehicleCollide`) and the chest cart stops against its box; the mob
/// itself never moves (the cart is not rideable, so `pushAndPickupEntities`
/// takes the `else` arm which only pushes other minecarts).
const HIT_COW_CART: [[f64; 3]; 20] = [
    [4.5, 201.0625, 4.1],
    [4.5, 201.0625, 3.701999998092651],
    [4.5, 201.0625, 3.3059899942970272],
    [4.5, 201.0625, 2.9119600386320585],
    [4.5, 201.0625, 2.5199002308665337],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
    [4.5, 201.0625, 2.439999997615814],
];

/// Straight rail: the port must reproduce the vanilla per-tick feet
/// positions exactly (`moveAlongTrack`'s snap + slowdown chain).
#[test]
fn flat_rail_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 4.5 {Motion:[0.0d,0.0d,-0.4d]}");
    let cart = carts(&srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("cart spawned");
    let got: Vec<Vec3> = (0..FLAT.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("flat", &FLAT, &got);
}

/// Slope: a cart rolled off a one-block descent matches vanilla's per-tick
/// feet positions (rail snap + slope slide + speed transfer).
#[test]
fn slope_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    for (x, y, z, b) in [
        (4, 200, 2, "minecraft:stone"),
        (4, 200, 1, "minecraft:stone"),
        (4, 200, 0, "minecraft:stone"),
        (4, 200, -1, "minecraft:stone"),
        (4, 200, -2, "minecraft:stone"),
        (4, 200, -3, "minecraft:stone"),
        (4, 201, 2, "minecraft:stone"),
        (4, 202, 2, "minecraft:rail"),
        (4, 201, 1, "minecraft:rail"),
        (4, 201, 0, "minecraft:rail"),
        (4, 201, -1, "minecraft:rail"),
        (4, 201, -2, "minecraft:rail"),
        (4, 201, -3, "minecraft:rail"),
    ] {
        srv.cmd(&format!("setblock {x} {y} {z} {b}"));
    }
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 1.5 {}");
    let cart = carts(&srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("cart spawned");
    let got: Vec<Vec3> = (0..SLOPE.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("slope", &SLOPE, &got);
}

/// Off-rail: a cart with no rails under it falls and drags like vanilla
/// (`comeOffTrack`).
#[test]
fn off_rail_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    // Clear the platform lid: the oracle fixture drops the cart onto a
    // floor at y=195 from y=201.
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    for y in 196..=200 {
        srv.cmd(&format!("fill -15 {y} -15 15 {y} 15 minecraft:air"));
    }
    srv.cmd("fill -15 195 -15 15 195 15 minecraft:stone");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 0.5 {Motion:[0.05d,0.0d,0.0d]}");
    let cart = carts(&srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("cart spawned");
    let got: Vec<Vec3> = (0..OFF_RAIL.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("off_rail", &OFF_RAIL, &got);
}

/// Lit powered rail with speed: the `0.06` boost.
#[test]
fn powered_rail_accel_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 200 -8 4 200 8 minecraft:stone");
    srv.cmd("setblock 4 200 0 minecraft:redstone_block");
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.cmd("setblock 4 201 0 minecraft:powered_rail[shape=north_south,powered=true]");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 0.5 {Motion:[0.0d,0.0d,0.3d]}");
    let cart = carts(&srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("cart spawned");
    let got: Vec<Vec3> = (0..POWERED_ACCEL.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("powered_accel", &POWERED_ACCEL, &got);
}

/// Lit powered rail at rest with a conductor beside it: the `0.02` kick.
#[test]
fn powered_rail_kick_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 200 -8 4 200 8 minecraft:stone");
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.cmd("setblock 4 201 1 minecraft:stone");
    srv.cmd("setblock 4 200 0 minecraft:redstone_block");
    srv.cmd("setblock 4 201 0 minecraft:powered_rail[shape=north_south,powered=true]");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 0.5 {}");
    let cart = carts(&srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("cart spawned");
    let got: Vec<Vec3> = (0..POWERED_KICK.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("powered_kick", &POWERED_KICK, &got);
}

/// Unpowered powered rail: `haltTrack` bleeds the speed to a stop.
#[test]
fn powered_rail_halt_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 200 -8 4 200 8 minecraft:stone");
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.cmd("setblock 4 201 0 minecraft:powered_rail[shape=north_south,powered=false]");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 0.5 {Motion:[0.0d,0.0d,0.3d]}");
    let cart = carts(&srv)
        .into_iter()
        .find(|e| !before.contains(e))
        .expect("cart spawned");
    let got: Vec<Vec3> = (0..HALT.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("halt", &HALT, &got);
}

/// Speed cap: `Motion:[0,0,-1]` is clamped to `getMaxSpeed` every move.
#[test]
fn speed_cap_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 200 -8 4 200 8 minecraft:stone");
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 4.5 {Motion:[0.0d,0.0d,-1.0d]}");
    let cart = carts(&srv).into_iter().find(|e| !before.contains(e)).expect("cart");
    let got: Vec<Vec3> = (0..CAP.len()).map(|_| { srv.tick_n(1); feet(&srv, cart) }).collect();
    assert_trace("cap", &CAP, &got);
}

/// A non-rideable cart pushing into a mob: the mob is a collider, so the
/// cart stops; the cow never moves.
#[test]
fn cart_versus_cow_trace_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 200 -8 4 200 8 minecraft:stone");
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    let before = carts(&srv);
    srv.cmd("summon minecraft:cow 4.5 201.0 1.5 {NoAI:1b,Silent:1b}");
    let _cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("cow");
    srv.cmd("summon minecraft:chest_minecart 4.5 201.1 4.5 {Motion:[0.0d,0.0d,-0.4d]}");
    let cart = carts(&srv).into_iter().find(|e| !before.contains(e)).expect("cart");
    let got: Vec<Vec3> = (0..HIT_COW_CART.len())
        .map(|_| {
            srv.tick_n(1);
            feet(&srv, cart)
        })
        .collect();
    assert_trace("hit_cow", &HIT_COW_CART, &got);
}

/// Cart-vs-cart separation: `AbstractMinecart.push(Entity)` with
/// an `AbstractMinecart` other takes `pushOtherMinecart` instead
/// of a symmetric shove. Two details are load-bearing:
///
///  - `OldMinecartBehavior` pushes from the OTHER side
///    (`entity.push(this.minecart)`), so `pushOtherMinecart` runs on
///    the pushed cart: its `facing` gate reads that cart's
///    `yRot`, and only the moving cart's yaw lines up with the approach.
///    Running it the other way round drops the push entirely.
///  - the direction is the **position delta** (old behaviour) and
///    `Mth.cos`/`Mth.sin` (`Mth`) are 65536-entry table lookups,
///    not libm calls; the gate is a hard `0.800000011920929`.
///
/// Vanilla 26.2 oracle trace (`tools/bots/minecart_push_trace.js`, one
/// `tick step 1` per row, `Pos` via `data get`): `k1` rests at z = 0.5 and
/// `k2` rolls north into it. Columns `[k1 z, k2 z]`. On row 2 the pushed cart
/// stops dead at `k1`'s box edge (`0.01 - 0.49 = -0.48`, reading
/// `-0.48000001907348633`) while `k1` is shoved clear.
///
/// Only the collision rows are pinned: the ticks after it are read from the
/// server between `tick step`s, and a `Motion` sample can land on either side
/// of the step, so a longer trace would encode sampling noise rather than
/// behaviour. The separation invariant below covers that range.
const CART_PUSH: [[f64; 2]; 2] = [
    [0.5, -0.51447478108160039],
    [0.5, -0.48000001907348633],
];

#[test]
fn cart_versus_cart_push_matches_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 200 -8 4 200 8 minecraft:stone");
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);

    let before = carts(&srv);
    srv.cmd("summon minecraft:minecart 4.5 201.1 0.5 {Tags:[\"k1\"]}");
    srv.cmd("summon minecraft:minecart 4.5 201.1 -3.0 {Tags:[\"k2\"],Motion:[0.0d,0.0d,0.4d]}");
    let spawned: Vec<i32> = carts(&srv).into_iter().filter(|e| !before.contains(e)).collect();
    assert_eq!(spawned.len(), 2, "two carts summoned");
    let (k1, k2) = (spawned[0], spawned[1]);

    // Align on vanilla row 0: k1 resting at 0.5 with k2 one tick short of
    // contact. The approach is deterministic, so that exact state occurs.
    let row0 = CART_PUSH[0];
    let mut aligned = false;
    for _ in 0..40 {
        if (feet(&srv, k1).z - row0[0]).abs() < 1e-12
            && (feet(&srv, k2).z - row0[1]).abs() < 1e-12
        {
            aligned = true;
            break;
        }
        let before_k2 = feet(&srv, k2).z;
        srv.tick_n(1);
        assert!(
            feet(&srv, k2).z >= before_k2,
            "k2 only ever closes on k1 before the collision (was {before_k2}, now {})",
            feet(&srv, k2).z
        );
    }
    assert!(aligned, "the port reaches vanilla's pre-push row exactly");

    for (i, want) in CART_PUSH.iter().enumerate() {
        let got = [feet(&srv, k1).z, feet(&srv, k2).z];
        for (j, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert!(
                (g - w).abs() < 1e-9,
                "row {} cart {}: vanilla z {w}, port z {g} (got {:?}, want {:?})",
                i + 1, j + 1, got, want
            );
        }
        srv.tick_n(1);
    }
    // The push must separate them, not merely register: k1 is shoved clear and
    // keeps moving north while k2 stays behind it.
    for _ in 0..4 {
        srv.tick_n(1);
        assert!(feet(&srv, k2).z < feet(&srv, k1).z, "the pair separates instead of merging");
    }
    assert!(feet(&srv, k1).z > 1.0, "the resting cart is shoved clear of k2");
}

/// Vanilla 26.4 `VanillaMoveOracle`, driverless cart, seven vehicle ticks.
/// The player's push slows the approaching cart, then speeds it up as it leaves.
#[test]
fn a_rolling_cart_exchanges_an_impulse_with_a_player() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -8 200 0 8 200 0 minecraft:stone");
    srv.cmd("fill -8 201 0 8 201 0 minecraft:rail");
    srv.tick_n(2);
    // The player stands on the rail 0.7 blocks ahead of the cart.
    srv.tp(N, 1.2, 201.0, 0.5);
    srv.cmd("summon minecraft:minecart 0.5 201.0 0.5 {Motion:[0.4,0.0,0.0]}");
    let cart = carts(&srv).into_iter().next().expect("cart");
    let expected = [
        0.3566138717166566, 0.3542461518686882, 0.3721254881481727, 0.40148370355902185,
        0.385424355416661, 0.37000738119999455, 0.35520708595199474,
    ];
    for (tick, speed) in expected.into_iter().enumerate() {
        srv.tick_n(1);
        let e = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.eid == cart)
            .expect("cart alive");
        assert!((e.vel.x - speed).abs() < EPS, "tick {tick}: expected {speed}, got {}", e.vel.x);
    }
}

#[test]
fn summon_plain_minecart_stays_on_rail_and_above_stone() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(mc_data::math::BlockPos::new(2, 200, 0), 1);
    srv.cmd("fill 0 200 -2 6 200 4 minecraft:stone");
    srv.cmd("setblock 2 201 0 minecraft:rail");
    srv.cmd("setblock 2 201 2 minecraft:stone");
    srv.cmd("setblock 4 201 0 minecraft:rail");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);

    let on_rail = srv.summon_eid("minecraft:minecart", 2.5, 201.0, 0.5, "");
    let on_stone = srv.summon_eid("minecraft:minecart", 2.5, 202.0, 2.5, "");
    let tnt_on_rail = srv.summon_eid("minecraft:tnt_minecart", 4.5, 201.0, 0.5, "");
    srv.tick_n(6);

    let rail_y = feet(&srv, on_rail).y;
    let stone_y = feet(&srv, on_stone).y;
    let tnt_y = feet(&srv, tnt_on_rail).y;
    assert!(
        (rail_y - 201.0625).abs() < 1e-3,
        "plain summoned minecart on rail must sit at 201.0625, got {rail_y}"
    );
    assert!(
        (stone_y - 202.0).abs() < 1e-3,
        "plain summoned minecart above solid stone must sit at 202.0, got {stone_y}"
    );
    assert!(
        (tnt_y - 201.0625).abs() < 1e-3,
        "plain summoned tnt_minecart on rail must sit at 201.0625, got {tnt_y}"
    );
}
