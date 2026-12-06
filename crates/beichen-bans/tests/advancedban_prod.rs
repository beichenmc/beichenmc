//! Integration tests verifying `beichen-bans` against a realistic AdvancedBan
//! production `advancedban_db` (`Punishments` & `PunishmentHistory`), including:
//! - Existing bans/mutes/IP-bans with 32-char undashed UUIDs & nullable fields
//! - Historical expired rows (`end <= start` and `end < now`) auto-pruned cleanly
//! - Mute command bypass stripping (`/minecraft:msg`, `/essentials:me`, `/p msg`)
//! - Automatic `WarnActions` escalation (3rd warn -> Kick, 4th warn -> 30m TempBan!)
//! - Escalating `#TimeLayout` (`30m` -> `2h` -> `1d` -> ...)
//! - `ExemptPlayers`, `change-reason`, `unban`, `unmute`, `history`, `banlist`

use std::net::IpAddr;

use beichen_bans::{
    now_millis, BanCheckResult, BanService, BansConfig, PunishmentType,
};
use rusqlite::Connection;
use uuid::Uuid;

fn seed_prod_advancedban_db(path: &std::path::Path) -> (Uuid, Uuid) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE Punishments (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            uuid TEXT DEFAULT NULL,
            reason TEXT DEFAULT 'none',
            operator TEXT DEFAULT NULL,
            punishmentType TEXT NOT NULL,
            start INTEGER DEFAULT NULL,
            end INTEGER DEFAULT NULL,
            calculation TEXT DEFAULT NULL
        );
        CREATE TABLE PunishmentHistory (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            uuid TEXT DEFAULT NULL,
            reason TEXT DEFAULT 'none',
            operator TEXT DEFAULT NULL,
            punishmentType TEXT NOT NULL,
            start INTEGER DEFAULT NULL,
            end INTEGER DEFAULT NULL,
            calculation TEXT DEFAULT NULL
        );",
    )
    .unwrap();

    let banned_uuid = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
    let muted_uuid = Uuid::parse_str("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
    let now = now_millis();

    // 1. Existing active permanent BAN (32-char undashed hex UUID!)
    conn.execute(
        "INSERT INTO Punishments (name, uuid, reason, operator, punishmentType, start, end, calculation)
         VALUES ('Cheater1', ?1, 'KillAura in UHC', 'AdminMod', 'BAN', ?2, -1, NULL)",
        rusqlite::params![banned_uuid.simple().to_string(), now - 60_000],
    )
    .unwrap();

    // 2. Existing active TEMP_MUTE
    conn.execute(
        "INSERT INTO Punishments (name, uuid, reason, operator, punishmentType, start, end, calculation)
         VALUES ('ToxicGuy', ?1, 'Spam', 'Helper1', 'TEMP_MUTE', ?2, ?3, NULL)",
        rusqlite::params![muted_uuid.simple().to_string(), now - 10_000, now + 600_000],
    )
    .unwrap();

    // 3. Existing IP_BAN (IP stored in `uuid` column!)
    conn.execute(
        "INSERT INTO Punishments (name, uuid, reason, operator, punishmentType, start, end, calculation)
         VALUES ('AltFarm', '198.51.100.77', 'Ban evasion', 'Console', 'IP_BAN', ?1, -1, NULL)",
        rusqlite::params![now - 5000],
    )
    .unwrap();

    // 4. Historical broken/expired TEMP_BAN where `end < start` (seen in real prod AdvancedBan!)
    conn.execute(
        "INSERT INTO Punishments (name, uuid, reason, operator, punishmentType, start, end, calculation)
         VALUES ('ExpiredUser', '99999999999999999999999999999999', 'Old ban', 'Mod', 'TEMP_BAN', ?1, ?2, NULL)",
        rusqlite::params![now - 10_000, now - 20_000],
    )
    .unwrap();

    (banned_uuid, muted_uuid)
}

#[tokio::test]
async fn advancedban_prod_schema_bans_mutes_ipbans_warns_and_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("advancedban_prod.db");
    let (banned_uuid, muted_uuid) = seed_prod_advancedban_db(&db_path);

    let cfg = BansConfig {
        enabled: true,
        database: format!("sqlite:{}", db_path.display()),
        auto_create_tables: Some(false),
        exempt_players: vec!["ProtectedAdmin".into()],
        ..Default::default()
    };
    let svc = BanService::new(cfg).unwrap();
    svc.initialize().await.unwrap();

    let clean_ip: IpAddr = "203.0.113.10".parse().unwrap();
    let banned_ip: IpAddr = "198.51.100.77".parse().unwrap();

    // 1. Existing permanent ban enforced at login!
    match svc.check_login_ban("Cheater1", banned_uuid, clean_ip).await {
        BanCheckResult::Banned(p) => {
            assert_eq!(p.punishment_type, PunishmentType::Ban);
            assert!(p.format_ban_screen(now_millis()).contains("KillAura in UHC"));
        }
        other => panic!("expected Banned, got {other:?}"),
    }

    // 2. Existing IP ban catches a brand-new alt account on the same IP!
    match svc.check_login_ban("BrandNewAlt", Uuid::new_v4(), banned_ip).await {
        BanCheckResult::Banned(p) => {
            assert_eq!(p.punishment_type, PunishmentType::IpBan);
            assert!(p.format_ban_screen(now_millis()).contains("Ban evasion"));
        }
        other => panic!("expected IP_BAN, got {other:?}"),
    }

    // 3. Expired `end < start` row is auto-pruned and allowed!
    let exp_uuid = Uuid::parse_str("99999999-9999-9999-9999-999999999999").unwrap();
    assert!(matches!(
        svc.check_login_ban("ExpiredUser", exp_uuid, clean_ip).await,
        BanCheckResult::Allowed
    ));

    // 4. Existing active mute enforced + namespace bypass stripping!
    let mute = svc.check_active_mute("ToxicGuy", muted_uuid).await.unwrap().unwrap();
    assert_eq!(mute.punishment_type, PunishmentType::TempMute);
    assert!(svc.is_command_blocked_when_muted("/msg Notch hi"));
    assert!(svc.is_command_blocked_when_muted("/minecraft:me hello"));
    assert!(svc.is_command_blocked_when_muted("/essentials:whisper Notch hi"));
    assert!(svc.is_command_blocked_when_muted("/p msg party hi"));
    assert!(!svc.is_command_blocked_when_muted("/glist"));
    assert!(!svc.is_command_blocked_when_muted("/server lobby"));

    // 5. Exempt player cannot be punished!
    assert!(svc
        .punish(
            "ProtectedAdmin",
            &Uuid::new_v4().to_string(),
            "Mod",
            PunishmentType::Ban,
            None,
            "test",
            None,
            false
        )
        .await
        .is_err());

    // 6. Warn escalation (`WarnActions`: 3rd warn -> KICK, 4th warn -> 30m TEMP_BAN!)
    let warn_uuid = Uuid::new_v4();
    let warn_u_str = warn_uuid.to_string();
    for i in 1..=2 {
        let out = svc
            .punish("WarnTarget", &warn_u_str, "Staff", PunishmentType::Warning, None, &format!("Rule {i}"), None, false)
            .await
            .unwrap();
        assert!(out.escalated.is_none());
    }
    let w3 = svc
        .punish("WarnTarget", &warn_u_str, "Staff", PunishmentType::Warning, None, "Rule 3", None, false)
        .await
        .unwrap();
    assert_eq!(w3.escalated.as_ref().unwrap().punishment.punishment_type, PunishmentType::Kick);

    let w4 = svc
        .punish("WarnTarget", &warn_u_str, "Staff", PunishmentType::Warning, None, "Rule 4", None, false)
        .await
        .unwrap();
    let esc4 = w4.escalated.as_ref().unwrap();
    assert_eq!(esc4.punishment.punishment_type, PunishmentType::TempBan);
    assert!(matches!(
        svc.check_login_ban("WarnTarget", warn_uuid, clean_ip).await,
        BanCheckResult::Banned(_)
    ));

    // 7. Escalating `#Default` time layout (`30m` -> `2h`) + `change-reason` + `unban`!
    let lay_uuid = Uuid::new_v4();
    let keys = vec!["layoutguy".into(), lay_uuid.simple().to_string()];
    let (d1, c1) = svc.resolve_duration(&keys, "#Default").await.unwrap();
    assert_eq!(d1, Some(30 * 60 * 1000));
    let b1 = svc
        .punish("LayoutGuy", &lay_uuid.to_string(), "Mod", PunishmentType::TempBan, d1, "First offense", c1, true)
        .await
        .unwrap();
    assert!(b1.broadcast_line.is_none()); // silent flag `-s`
    assert!(svc.change_reason(b1.punishment.id, "Updated reason").await.unwrap());
    let hist = svc.history("LayoutGuy", Some(lay_uuid), 10).await.unwrap();
    assert_eq!(hist[0].reason, "Updated reason");

    // 2nd layout offense escalates to 2h!
    let (d2, _) = svc.resolve_duration(&keys, "#Default").await.unwrap();
    assert_eq!(d2, Some(2 * 3600 * 1000));

    // Unban removes from active Punishments while keeping PunishmentHistory!
    assert_eq!(svc.unban("LayoutGuy", Some(lay_uuid)).await.unwrap(), 1);
    assert!(matches!(
        svc.check_login_ban("LayoutGuy", lay_uuid, clean_ip).await,
        BanCheckResult::Allowed
    ));
    assert_eq!(svc.history("LayoutGuy", Some(lay_uuid), 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn cidr_ip_ban_staff_notes_custom_templates_and_redis_pubsub_sync() {
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("bans_v2.db");

    // Mock Redis Pub/Sub broker that relays PUBLISHed payloads to SUBSCRIBErs!
    let redis_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redis_addr = redis_listener.local_addr().unwrap();
    let (pub_tx, _) = tokio::sync::broadcast::channel::<String>(16);
    let pub_tx_srv = pub_tx.clone();
    let redis_task = tokio::spawn(async move {
        while let Ok((stream, _)) = redis_listener.accept().await {
            let tx = pub_tx_srv.clone();
            let mut rx = pub_tx_srv.subscribe();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                let mut subscribed = false;
                loop {
                    line.clear();
                    tokio::select! {
                        res = reader.read_line(&mut line) => {
                            let Ok(n) = res else { break };
                            if n == 0 { break; }
                            let t = line.trim();
                            if t.eq_ignore_ascii_case("SUBSCRIBE") {
                                subscribed = true;
                            } else if t.starts_with('{') {
                                let _ = tx.send(t.to_owned());
                            }
                        }
                        msg = rx.recv(), if subscribed => {
                            if let Ok(payload) = msg {
                                let resp = format!(
                                    "*3\r\n$7\r\nmessage\r\n$17\r\nbeichen:bans:sync\r\n${}\r\n{payload}\r\n",
                                    payload.len()
                                );
                                if w.write_all(resp.as_bytes()).await.is_err() {
                                    break;
                                }
                                let _ = w.flush().await;
                            }
                        }
                    }
                }
            });
        }
    });

    let cfg = BansConfig {
        enabled: true,
        database: format!("sqlite:{}", db_path.display()),
        ban_screen_template: Some("CUSTOM BAN | {TYPE} | {REASON} | by {OPERATOR} | {DURATION} | #{ID}".into()),
        mute_notice_template: Some("CUSTOM MUTE: {REASON} ({DURATION})".into()),
        redis_url: Some(format!("redis://{redis_addr}")),
        ..Default::default()
    };
    let svc = Arc::new(BanService::new(cfg.clone()).unwrap());
    svc.initialize().await.unwrap();

    // 1. CIDR /24 IP ban blocks every IP inside the range, allows outside, and unbans cleanly!
    let cidr_out = svc
        .punish(
            "198.51.100.0/24",
            "198.51.100.0/24",
            "ModCIDR",
            PunishmentType::IpBan,
            None,
            "VPN range",
            None,
            false,
        )
        .await
        .unwrap();
    let inside_ip: IpAddr = "198.51.100.42".parse().unwrap();
    let outside_ip: IpAddr = "198.51.101.42".parse().unwrap();
    match svc.check_login_ban("AnyPlayer", Uuid::new_v4(), inside_ip).await {
        BanCheckResult::Banned(p) => {
            let screen = svc.format_ban_screen(&p, now_millis());
            assert!(screen.contains("CUSTOM BAN | IP_BAN | VPN range | by ModCIDR | Permanente"));
            assert!(screen.contains(&format!("#{}", cidr_out.punishment.id)));
        }
        other => panic!("expected CIDR IpBan, got {other:?}"),
    }
    assert!(matches!(
        svc.check_login_ban("AnyPlayer", Uuid::new_v4(), outside_ip).await,
        BanCheckResult::Allowed
    ));
    assert_eq!(svc.unban("198.51.100.0/24", None).await.unwrap(), 1);
    assert!(matches!(
        svc.check_login_ban("AnyPlayer", Uuid::new_v4(), inside_ip).await,
        BanCheckResult::Allowed
    ));

    // 2. Staff notes: stored, listed, deletable, NEVER block login or chat or appear in banlist!
    let note_u = Uuid::new_v4();
    let note = svc
        .add_note("SuspiciousGuy", &note_u.to_string(), "StaffOne", "Watch mining patterns")
        .await
        .unwrap();
    assert_eq!(note.punishment_type, PunishmentType::Note);
    assert!(matches!(
        svc.check_login_ban("SuspiciousGuy", note_u, outside_ip).await,
        BanCheckResult::Allowed
    ));
    assert!(svc.check_active_mute("SuspiciousGuy", note_u).await.unwrap().is_none());
    assert!(svc.banlist(20).await.unwrap().is_empty());
    let notes = svc.active_notes("SuspiciousGuy", Some(note_u)).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].reason, "Watch mining patterns");
    assert!(svc.delete_note_by_id(note.id).await.unwrap());
    assert!(svc.active_notes("SuspiciousGuy", Some(note_u)).await.unwrap().is_empty());

    // 3. Custom mute notice template + hot-reload!
    let mute_u = Uuid::new_v4();
    let mute_out = svc
        .punish(
            "LoudMouth",
            &mute_u.to_string(),
            "Mod1",
            PunishmentType::TempMute,
            Some(600_000),
            "Caps spam",
            None,
            true,
        )
        .await
        .unwrap();
    assert!(svc
        .format_mute_notice(&mute_out.punishment, now_millis())
        .starts_with("CUSTOM MUTE: Caps spam ("));
    let mut reloaded = cfg.clone();
    reloaded.mute_notice_template = Some("RELOADED MUTE: {REASON}".into());
    svc.reload_config(reloaded);
    assert_eq!(
        svc.format_mute_notice(&mute_out.punishment, now_millis()),
        "RELOADED MUTE: Caps spam"
    );

    // 4. Multi-proxy Redis Pub/Sub sync: remote proxy receives our event, self-echo is filtered!
    let svc2 = Arc::new(BanService::new(cfg).unwrap());
    let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
    let (got_tx, mut got_rx) = tokio::sync::mpsc::unbounded_channel::<beichen_bans::BanSyncEvent>();
    let svc2_sub = svc2.clone();
    let sub_task = tokio::spawn(async move {
        svc2_sub
            .run_redis_subscriber(sd_rx, move |ev| {
                let _ = got_tx.send(ev);
            })
            .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    svc.publish_sync_event(beichen_bans::BanSyncEvent {
        origin_proxy: svc.instance_id().to_owned(),
        target_name: "HackerX".into(),
        target_ip: Some("203.0.113.5".into()),
        kick_message: Some("Banned across proxies".into()),
        broadcast_line: Some("[北辰] HackerX banned".into()),
    })
    .await;

    let received = tokio::time::timeout(std::time::Duration::from_secs(3), got_rx.recv())
        .await
        .expect("timed out waiting for Redis sync event")
        .expect("channel closed");
    assert_eq!(received.target_name, "HackerX");
    assert_eq!(received.target_ip.as_deref(), Some("203.0.113.5"));
    assert_eq!(received.kick_message.as_deref(), Some("Banned across proxies"));

    let _ = sd_tx.send(true);
    let _ = sub_task.await;
    redis_task.abort();
}


#[tokio::test]
async fn security_regressions_ipban_isolation_unwarn_delnote_ipv4_mapped_and_100_warns() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("sec_regressions.db");
    let cfg = BansConfig {
        enabled: true,
        database: format!("sqlite:{}", db_path.display()),
        auto_create_tables: Some(true),
        ..Default::default()
    };
    let svc = BanService::new(cfg).unwrap();
    svc.initialize().await.unwrap();

    let attacker_ip: IpAddr = "198.51.100.99".parse().unwrap();
    let victim_ip: IpAddr = "203.0.113.10".parse().unwrap();
    let victim_uuid = Uuid::new_v4();

    // [BP-H5] TempIpBan recording a victim username MUST NOT lock out the victim from another IP!
    let ip_ban = svc
        .punish(
            "InnocentVictim",
            &attacker_ip.to_string(),
            "BeichenAuth",
            PunishmentType::TempIpBan,
            Some(600_000),
            "Brute-force",
            None,
            true,
        )
        .await
        .unwrap();
    assert!(matches!(
        svc.check_login_ban("InnocentVictim", victim_uuid, victim_ip).await,
        BanCheckResult::Allowed
    ));
    assert!(
        svc.check_account_banned("InnocentVictim", Some(victim_uuid))
            .await
            .is_none(),
        "TempIpBan must not mark victim account as account-banned for ban-evasion checks"
    );
    // Attacker IP (and IPv4-mapped IPv6 form [BP-H6]!) MUST still be blocked!
    assert!(matches!(
        svc.check_login_ban("AnyName", Uuid::new_v4(), attacker_ip).await,
        BanCheckResult::Banned(_)
    ));
    let mapped_attacker: IpAddr = "::ffff:198.51.100.99".parse().unwrap();
    assert!(matches!(
        svc.check_login_ban("AnyName", Uuid::new_v4(), mapped_attacker).await,
        BanCheckResult::Banned(_)
    ));

    // [BP-M5] /unwarn <id> and /delnote <id> MUST NOT delete bans or mutes!
    let real_ban = svc
        .punish(
            "RealCheater",
            &Uuid::new_v4().to_string(),
            "Admin",
            PunishmentType::Ban,
            None,
            "Hacks",
            None,
            false,
        )
        .await
        .unwrap();
    let warn = svc
        .punish(
            "WarnedUser",
            &Uuid::new_v4().to_string(),
            "Mod",
            PunishmentType::Warning,
            None,
            "Spam",
            None,
            false,
        )
        .await
        .unwrap();
    let note = svc
        .add_note("NotedUser", &Uuid::new_v4().to_string(), "Staff", "Watch closely")
        .await
        .unwrap();

    assert!(!svc.unwarn_by_id(real_ban.punishment.id).await.unwrap());
    assert!(!svc.delete_note_by_id(real_ban.punishment.id).await.unwrap());
    assert!(!svc.unwarn_by_id(ip_ban.punishment.id).await.unwrap());
    assert!(!svc.delete_note_by_id(warn.punishment.id).await.unwrap());
    assert!(!svc.unwarn_by_id(note.id).await.unwrap());
    assert!(svc.unwarn_by_id(warn.punishment.id).await.unwrap());
    assert!(svc.delete_note_by_id(note.id).await.unwrap());
    assert!(svc.check_account_banned("RealCheater", None).await.is_some());

    // [BP-M7] Full 39-char IPv6 ban persists without truncation!
    let full_v6: IpAddr = "2001:db8:1111:2222:3333:4444:5555:6666".parse().unwrap();
    let other_v6: IpAddr = "2001:db8:1111:2222:3333:4444:5555:6667".parse().unwrap();
    svc.punish(
        "[ip]",
        "2001:db8:1111:2222:3333:4444:5555:6666",
        "Admin",
        PunishmentType::IpBan,
        None,
        "IPv6 exact ban",
        None,
        true,
    )
    .await
    .unwrap();
    assert!(matches!(
        svc.check_login_ban("UserV6", Uuid::new_v4(), full_v6).await,
        BanCheckResult::Banned(_)
    ));
    assert!(matches!(
        svc.check_login_ban("UserV6Other", Uuid::new_v4(), other_v6).await,
        BanCheckResult::Allowed
    ));

    // [LOW-07] >105 active notes MUST NOT hide an older active BAN in find_active!
    let flood_uuid = Uuid::new_v4();
    let flood_u = flood_uuid.to_string();
    svc.punish(
        "FloodTarget",
        &flood_u,
        "Admin",
        PunishmentType::Ban,
        None,
        "Persistent ban",
        None,
        true,
    )
    .await
    .unwrap();
    for i in 0..110 {
        svc.add_note("FloodTarget", &flood_u, "Staff", &format!("Note #{i}"))
            .await
            .unwrap();
    }
    assert!(matches!(
        svc.check_login_ban("FloodTarget", flood_uuid, victim_ip).await,
        BanCheckResult::Banned(_)
    ));
}
