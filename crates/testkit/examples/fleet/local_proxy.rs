//! Only for the private, offline loopback benchmark fixtures.
use beichen_proxy::config::{AuthMode, ForwardingMode, ProxyConfig};

pub fn config(backend: std::net::SocketAddr, client_threshold: i32) -> ProxyConfig {
    assert!(backend.ip().is_loopback());
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        online_mode: false,
        ..Default::default()
    };
    cfg.auth.mode = AuthMode::Disabled;
    cfg.bans.enabled = false;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.antibot.max_connections_per_ip = 1_000;
    cfg.antibot.max_global_connections = 1_000;
    cfg.antibot.connections_per_ip_per_minute = 0;
    cfg.luckperms.enabled = false;
    cfg.luckperms.database = "none".into();
    cfg.telemetry.tcp_info_enabled = false;
    cfg.telemetry.metrics_bind = None;
    cfg.limbo.enabled = false;
    cfg.limbo.reconnect_on_initial_offline = false;
    // The backend negotiates its own threshold during login.
    cfg.advanced.compression_threshold = client_threshold;
    cfg.advanced.login_ratelimit = 0;
    cfg.advanced.failover_on_unexpected_server_disconnect = false;
    cfg.packet_limiter.packets_per_second = -1;
    cfg.packet_limiter.bytes_per_second = -1;
    cfg.packet_limiter.decompressed_bytes_per_second = -1;
    cfg.servers
        .backends
        .insert("main".into(), backend.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 778);
    cfg
}
