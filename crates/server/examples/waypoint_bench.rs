use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};
use std::sync::Arc;
use std::time::Instant;

use beichen_net::config::Config;
use beichen_net::{ClientInfo, ConnHandle, Handshake, NetEvent, NetShared, OutBatch, Profile};
use beichen_server::gameplay::waypoints;
use beichen_server::level::LevelId;
use beichen_server::Server;
use mc_data::math::Vec3;
use tokio::sync::mpsc;
use uuid::Uuid;

fn main() -> anyhow::Result<()> {
    let world_dir = std::env::temp_dir().join(format!("beichen-wp-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&world_dir);
    std::fs::create_dir_all(&world_dir)?;

    let mut config = Config::default();
    config.bind = "127.0.0.1".into();
    config.port = 0;
    config.world_dir = world_dir.clone();
    config.profile = "vanilla".into();
    config.profiles_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    config.max_players = 200;
    config.view_distance = 4;
    config.simulation_distance = 4;
    config.rcon.enabled = false;
    config.ops_file = world_dir.join("ops.toml");

    let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded();
    let net = NetShared::new(inbound_tx);
    *net.inbound_rx.lock() = Some(inbound_rx);
    let stopping = Arc::new(AtomicBool::new(false));
    let mut server = Server::new(config, net.clone(), stopping)?;

    let n_players = 100usize;
    let mut out_rxs = Vec::with_capacity(n_players);
    let mut names = Vec::with_capacity(n_players);

    for i in 0..n_players {
        let conn_id = (i + 1) as u64;
        let (tx, rx) = mpsc::unbounded_channel();
        out_rxs.push(rx);
        let handle = Arc::new(ConnHandle {
            id: conn_id,
            tx: tx.clone(),
            addr: "127.0.0.1:0".parse().unwrap(),
            compression: AtomicI32::new(-1),
            closed: AtomicBool::new(false),
            terminal: AtomicBool::new(false),
            recv_play: AtomicU64::new(0),
            uuid: Default::default(),
            name: Default::default(),
            out: OutBatch::new(tx),
            protocol: beichen_net::ClientProtocol::Java777,
            sink: false,
        });
        net.conns.lock().insert(conn_id, handle);

        let name = format!("WpBench{i:03}");
        let uuid = Uuid::from_u128(0xBEEF_0000 + i as u128 + 1);
        names.push(name.clone());
        let _ = net.inbound.send(NetEvent::Join(Box::new(beichen_net::JoinEvent {
            conn: conn_id,
            profile: Profile {
                uuid,
                name,
                properties: Vec::new(),
                address: "127.0.0.1:0".parse().unwrap(),
            },
            client_info: ClientInfo {
                locale: "en_us".into(),
                view_distance: 4,
                chat_visibility: 0,
                chat_colors: true,
                skin_parts: 0x7f,
                main_hand: 1,
                text_filtering: false,
                allows_listing: true,
                particle_status: 0,
            },
            brand: None,
            handshake: Handshake {
                host: "127.0.0.1".into(),
                port: 25565,
                protocol_version: 776,
            },
            channels: BTreeSet::new(),
            playerdata: None,
            stats: None,
            advancements: None,
            save_generation: 0,
            protocol: beichen_net::ClientProtocol::Java777,
        })));
    }

    server.pump_events();
    server.tick();

    let eids: Vec<i32> = names
        .iter()
        .map(|n| server.find_player(n).expect("player joined"))
        .collect();

    // Scatter across [-450, 450] x [-200, 200] (mix of Block, Chunk, and Azimuth connections)
    let mut rng_state: u64 = 0x1234_5678_9ABC_DEF0;
    let mut next_f64 = || -> f64 {
        rng_state = rng_state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((rng_state >> 32) as f64) / (u32::MAX as f64 + 1.0)
    };
    let mut positions = Vec::with_capacity(n_players);
    for &eid in &eids {
        let x = -450.0 + next_f64() * 900.0;
        let z = -200.0 + next_f64() * 400.0;
        let p = Vec3::new(x, 70.0, z);
        positions.push(p);
        server.teleport_player(eid, LevelId::OVERWORLD, p, 0.0, 0.0);
    }

    let drain_out = |rxs: &mut [mpsc::UnboundedReceiver<_>]| {
        for rx in rxs.iter_mut() {
            while rx.try_recv().is_ok() {}
        }
    };
    drain_out(&mut out_rxs);

    // Warmup locator_bar = true
    for _ in 0..50 {
        for &eid in &eids {
            waypoints::on_move(&mut server, eid);
        }
    }
    drain_out(&mut out_rxs);

    let ticks = 500u64;
    let t0 = Instant::now();
    for _ in 0..ticks {
        for &eid in &eids {
            waypoints::on_move(&mut server, eid);
        }
    }
    let dt_on = t0.elapsed();
    drain_out(&mut out_rxs);

    // Also measure dynamic moving workload (teleport every 10 ticks to break/remake connections)
    let t1 = Instant::now();
    let mut dyn_ns: u128 = 0;
    for t in 0..ticks {
        if t % 10 == 0 {
            for (idx, &eid) in eids.iter().enumerate() {
                positions[idx].x += 1.5;
                if positions[idx].x > 450.0 {
                    positions[idx].x = -450.0;
                }
                let p = positions[idx];
                // Move without timing teleport overhead, then time on_move
                server.teleport_player(eid, LevelId::OVERWORLD, p, 0.0, 0.0);
            }
            drain_out(&mut out_rxs);
        }
        let s = Instant::now();
        for &eid in &eids {
            waypoints::on_move(&mut server, eid);
        }
        dyn_ns += s.elapsed().as_nanos();
        drain_out(&mut out_rxs);
    }
    let _ = t1;

    // locator_bar = false
    let gr = server.run_command(None, "bench", "gamerule locator_bar false", 4);
    assert!(gr.contains("false"), "unexpected gamerule reply: {gr}");
    drain_out(&mut out_rxs);

    for _ in 0..50 {
        for &eid in &eids {
            waypoints::on_move(&mut server, eid);
        }
    }

    let t2 = Instant::now();
    for _ in 0..ticks {
        for &eid in &eids {
            waypoints::on_move(&mut server, eid);
        }
    }
    let dt_off = t2.elapsed();

    let calls = ticks * n_players as u64;
    println!(
        "locator_bar=true  steady:  {:.2} us/tick ({:.1} ns/call)",
        dt_on.as_secs_f64() * 1e6 / ticks as f64,
        dt_on.as_secs_f64() * 1e9 / calls as f64,
    );
    println!(
        "locator_bar=true  dynamic: {:.2} us/tick ({:.1} ns/call)",
        (dyn_ns as f64 / 1e3) / ticks as f64,
        (dyn_ns as f64) / calls as f64,
    );
    println!(
        "locator_bar=false:         {:.2} us/tick ({:.1} ns/call)",
        dt_off.as_secs_f64() * 1e6 / ticks as f64,
        dt_off.as_secs_f64() * 1e9 / calls as f64,
    );

    drop(server);
    let _ = std::fs::remove_dir_all(&world_dir);
    Ok(())
}
