//! Exhaustive integration tests verifying `beichen-auth` against exact production database schemas:
//! 1. AuthMeReloaded (`authme`) + FastLogin (`premium`) combined DB (`authme_db`)
//! 2. LimboAuth / VeloAuth (`AUTH`) with nullable columns & hash migration
//! 3. nLogin (`nlogin`)
//! 4. FastLogin Mojang `nameChangeCheck`, fail-closed 429, `secondAttemptCracked`, `switchMode`, Floodgate
//! 5. Zero-loss schema migration (`AuthMe+FastLogin -> LimboAuth`)

use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use beichen_auth::hash::format_authme_sha256;
use beichen_auth::totp;
use beichen_auth::{
    migrate_database, offline_uuid, AuthCmdResult, AuthConfig, AuthMode, AuthSchema, BeichenAuth,
    FloodgatePolicy, LoginDecision, PasswordLoginOutcome,
};
use rusqlite::Connection;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

fn test_http() -> reqwest::Client {
    reqwest::Client::builder().build().unwrap()
}

/// Seed an exact replica of a production AuthMe + FastLogin `authme_db` (`authme` + `premium` tables).
fn seed_prod_authme_fastlogin_db(path: &std::path::Path) -> (Uuid, Uuid) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE authme (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            username TEXT NOT NULL UNIQUE,
            realname TEXT NOT NULL,
            password TEXT NOT NULL,
            ip TEXT DEFAULT NULL,
            lastlogin INTEGER DEFAULT NULL,
            x REAL NOT NULL DEFAULT 0,
            y REAL NOT NULL DEFAULT 0,
            z REAL NOT NULL DEFAULT 0,
            world TEXT NOT NULL DEFAULT 'world',
            regdate INTEGER NOT NULL DEFAULT 0,
            regip TEXT DEFAULT NULL,
            yaw REAL DEFAULT NULL,
            pitch REAL DEFAULT NULL,
            email TEXT DEFAULT NULL,
            isLogged INTEGER NOT NULL DEFAULT 0,
            hasSession INTEGER NOT NULL DEFAULT 0,
            totp TEXT DEFAULT NULL
        );
        CREATE TABLE premium (
            UserID INTEGER PRIMARY KEY AUTOINCREMENT,
            UUID TEXT DEFAULT NULL,
            Name TEXT NOT NULL UNIQUE,
            Premium INTEGER NOT NULL,
            LastIp TEXT NOT NULL,
            LastLogin TEXT DEFAULT CURRENT_TIMESTAMP,
            Floodgate INTEGER DEFAULT NULL
        );",
    )
    .unwrap();

    let notch_uuid = Uuid::parse_str("069a79f4-44e9-4726-a5be-fca90e38aaf5").unwrap();
    let prem_only_uuid = Uuid::parse_str("61699b2e-d327-4a01-9f1e-0ea8c3f06bc6").unwrap();

    // 1. Existing cracked player with AuthMe $SHA$ hash, NULL email/totp/lastlogin
    let cracked_hash = format_authme_sha256("CrackedPass99!", "a1b2c3d4e5f60718");
    conn.execute(
        "INSERT INTO authme (username, realname, password, ip, lastlogin, regdate, regip, isLogged, hasSession, totp)
         VALUES ('crackedhero', 'CrackedHero', ?1, '198.51.100.10', NULL, 1700000000000, '198.51.100.10', 0, 0, NULL)",
        [&cracked_hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO premium (UUID, Name, Premium, LastIp, Floodgate) VALUES (NULL, 'CrackedHero', 0, '198.51.100.10', NULL)",
        [],
    )
    .unwrap();

    // 2. Existing FastLogin premium player (32-char UN-DASHED hex UUID + random AuthMe hash!)
    let rand_hash = format_authme_sha256("random_fastlogin_pw_xyz", "1122334455667788");
    conn.execute(
        "INSERT INTO authme (username, realname, password, ip, lastlogin, regdate, regip, isLogged, hasSession)
         VALUES ('notch', 'Notch', ?1, '203.0.113.5', 1700000000000, 1700000000000, '203.0.113.5', 0, 0)",
        [&rand_hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO premium (UUID, Name, Premium, LastIp, Floodgate) VALUES (?1, 'Notch', 1, '203.0.113.5', 0)",
        [notch_uuid.simple().to_string()],
    )
    .unwrap();

    // 3. FastLogin-only premium row (exists in `premium`, missing in `authme` — common in prod!)
    conn.execute(
        "INSERT INTO premium (UUID, Name, Premium, LastIp, Floodgate) VALUES (?1, 'Dinnerbone', 1, '203.0.113.9', NULL)",
        [prem_only_uuid.simple().to_string()],
    )
    .unwrap();

    // 4. Existing cracked player with TOTP enabled in `authme.totp`
    let totp_hash = format_authme_sha256("TwoFactorPass!", "deadbeefcafebabe");
    conn.execute(
        "INSERT INTO authme (username, realname, password, ip, regdate, regip, totp)
         VALUES ('secureplayer', 'SecurePlayer', ?1, '198.51.100.20', 1700000000000, '198.51.100.20', 'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ')",
        [&totp_hash],
    )
    .unwrap();

    (notch_uuid, prem_only_uuid)
}

#[tokio::test]
async fn authme_fastlogin_prod_schema_autodetect_policies_and_totp() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("authme_prod.db");
    let (notch_uuid, dinnerbone_uuid) = seed_prod_authme_fastlogin_db(&db_path);

    let cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", db_path.display()),
        schema: AuthSchema::Auto,
        auto_create_tables: Some(false),
        auto_detect_mojang_premium: false, // disable live HTTP in offline unit test
        name_change_check: false,
        max_reg_per_ip: 2,
        ..Default::default()
    };

    let auth = BeichenAuth::new(cfg, test_http()).unwrap();
    let detected = auth.initialize().await.unwrap();
    assert_eq!(detected, AuthSchema::AuthmeFastlogin);

    let ip1: IpAddr = "198.51.100.10".parse().unwrap();
    let ip2: IpAddr = "198.51.100.99".parse().unwrap();

    // 1. Existing FastLogin premium user (both Notch and FastLogin-only Dinnerbone) -> RequireOnlineMode!
    match auth.decide_login("Notch", ip1, false, false, 0).await {
        LoginDecision::RequireOnlineMode { auto_login, known_account, .. } => {
            assert!(auto_login);
            let acc = known_account.unwrap();
            assert_eq!(acc.premium_uuid, Some(notch_uuid));
            assert_eq!(acc.uuid, notch_uuid);
        }
        other => panic!("expected RequireOnlineMode for Notch, got {other:?}"),
    }
    match auth.decide_login("Dinnerbone", ip1, false, false, 0).await {
        LoginDecision::RequireOnlineMode { known_account, .. } => {
            assert_eq!(known_account.unwrap().premium_uuid, Some(dinnerbone_uuid));
        }
        other => panic!("expected RequireOnlineMode for FastLogin-only Dinnerbone, got {other:?}"),
    }
    // Completing Dinnerbone's premium login auto-creates the missing `authme` row AND writes 32-char undashed hex!
    let db_acc = auth
        .complete_premium_login("Dinnerbone", dinnerbone_uuid, ip1, None)
        .await
        .unwrap();
    assert_eq!(db_acc.uuid, dinnerbone_uuid);
    let conn = Connection::open(&db_path).unwrap();
    let stored_uuid: String = conn
        .query_row("SELECT UUID FROM premium WHERE Name = 'Dinnerbone'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored_uuid, dinnerbone_uuid.simple().to_string());
    let authme_exists: i64 = conn
        .query_row("SELECT COUNT(*) FROM authme WHERE username = 'dinnerbone'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(authme_exists, 1);

    // 2. AuthMe `preventOtherCase`: wrong casing for CrackedHero rejected with exact hint!
    match auth.decide_login("cRaCkEdHeRo", ip1, false, false, 0).await {
        LoginDecision::Reject(msg) => assert!(msg.contains("CrackedHero"), "msg={msg}"),
        other => panic!("expected preventOtherCase Reject, got {other:?}"),
    }

    // 3. AuthMe `ForceSingleSession`: already online rejected with Spanish message!
    match auth.decide_login("CrackedHero", ip1, false, true, 0).await {
        LoginDecision::Reject(msg) => assert!(msg.contains("conexión anterior"), "msg={msg}"),
        other => panic!("expected ForceSingleSession Reject, got {other:?}"),
    }

    // 4. Existing cracked user logs in with AuthMe $SHA$ password -> writes isLogged=1, hasSession=1
    assert!(matches!(
        auth.decide_login("CrackedHero", ip1, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: true, has_totp: false, .. }
    ));
    assert!(matches!(
        auth.verify_password_login("CrackedHero", "WrongPw", ip1).await.unwrap(),
        PasswordLoginOutcome::InvalidPassword
    ));
    let logged = match auth.verify_password_login("CrackedHero", "CrackedPass99!", ip1).await.unwrap() {
        PasswordLoginOutcome::Authenticated(a) => a,
        other => panic!("expected Authenticated, got {other:?}"),
    };
    assert_eq!(logged.uuid, offline_uuid("CrackedHero"));

    // Disconnect marks isLogged=0 while keeping hasSession=1 -> same IP resumes via OfflineAutoLogin!
    auth.on_player_disconnect("CrackedHero", ip1).await;
    let (is_logged, has_sess): (i64, i64) = conn
        .query_row("SELECT isLogged, hasSession FROM authme WHERE username='crackedhero'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((is_logged, has_sess), (0, 1));
    assert!(matches!(
        auth.decide_login("CrackedHero", ip1, false, false, 0).await,
        LoginDecision::OfflineAutoLogin { .. }
    ));
    // Different IP still requires Auth Limbo!
    assert!(matches!(
        auth.decide_login("CrackedHero", ip2, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: true, .. }
    ));

    // /logout clears hasSession -> same IP now requires Auth Limbo again!
    auth.logout("CrackedHero").await.unwrap();
    assert!(matches!(
        auth.decide_login("CrackedHero", ip1, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: true, .. }
    ));

    // 5. New cracked registration writes AuthMe-compatible `$SHA$` hash + enforces unsafePasswords & maxRegPerIp!
    assert!(auth.register_cracked("NewPlayer1", "123456", ip2, false).await.is_err());
    assert!(auth.register_cracked("NewPlayer1", "NewPlayer1", ip2, false).await.is_err());
    let new1 = auth.register_cracked("NewPlayer1", "StrongPass!1", ip2, false).await.unwrap();
    assert!(new1.hash.starts_with("$SHA$"), "AuthMe write_hash should preserve $SHA$ compatibility");
    auth.register_cracked("NewPlayer2", "StrongPass!2", ip2, false).await.unwrap();
    // 3rd registration from same IP rejected (`max_reg_per_ip = 2`), while admin bypass succeeds!
    assert!(auth.register_cracked("NewPlayer3", "StrongPass!3", ip2, false).await.is_err());
    assert!(auth.register_cracked("NewPlayer3", "StrongPass!3", ip2, true).await.is_ok());

    // 6. TOTP 2FA on existing `SecurePlayer` row + live `/2fa setup -> confirm -> remove` on `NewPlayer1`!
    let totp_acc = match auth.verify_password_login("SecurePlayer", "TwoFactorPass!", ip2).await.unwrap() {
        PasswordLoginOutcome::NeedsTotp(a) => a,
        other => panic!("expected NeedsTotp, got {other:?}"),
    };
    let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let valid_code = totp::totp_at("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", now_secs).unwrap();
    assert!(auth.verify_totp_login(totp_acc.clone(), "000000", ip2).await.unwrap().is_none());
    assert!(auth.verify_totp_login(totp_acc, &valid_code, ip2).await.unwrap().is_some());

    let setup_lines = auth.handle_totp_command("NewPlayer1", &["setup"]).await.unwrap();
    let secret = setup_lines[0]
        .rsplit("» &e")
        .next()
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(secret.len(), 32);
    // Confirm using previous 30s step (valid within ±1 skew) so current step is strictly newer
    let prev_code = totp::totp_at(&secret, now_secs.saturating_sub(30)).unwrap();
    let cur_code = totp::totp_at(&secret, now_secs).unwrap();
    let confirm_lines = auth.handle_totp_command("NewPlayer1", &["confirm", &prev_code]).await.unwrap();
    assert!(confirm_lines[0].contains("activada"));
    assert!(auth.store().get_by_name("NewPlayer1").await.unwrap().unwrap().has_totp());
    // Replaying the exact same code OR omitting password on cracked account MUST fail ([BP-M6])!
    let no_pw = auth.handle_totp_command("NewPlayer1", &["remove", &cur_code]).await.unwrap();
    assert!(no_pw[0].contains("contraseña actual"), "no_pw={no_pw:?}");
    let replay = auth.handle_totp_command("NewPlayer1", &["remove", &prev_code, "StrongPass!1"]).await.unwrap();
    assert!(replay[0].contains("ya utilizado") || replay[0].contains("incorrecto"), "replay={replay:?}");
    assert!(auth.store().get_by_name("NewPlayer1").await.unwrap().unwrap().has_totp());
    // Removing with newer step + correct current password succeeds!
    let rem_lines = auth.handle_totp_command("NewPlayer1", &["remove", &cur_code, "StrongPass!1"]).await.unwrap();
    assert!(rem_lines[0].contains("desactivado"), "rem_lines={rem_lines:?}");
    assert!(!auth.store().get_by_name("NewPlayer1").await.unwrap().unwrap().has_totp());
}

#[tokio::test]
async fn limboauth_prod_schema_with_nulls_and_bcrypt_rehash() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("limboauth.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE AUTH (
            NICKNAME TEXT NOT NULL,
            LOWERCASENICKNAME TEXT PRIMARY KEY,
            HASH TEXT NOT NULL,
            IP TEXT DEFAULT NULL,
            TOTPTOKEN TEXT DEFAULT NULL,
            REGDATE INTEGER DEFAULT NULL,
            UUID TEXT DEFAULT NULL,
            PREMIUMUUID TEXT DEFAULT NULL,
            LOGINIP TEXT DEFAULT NULL,
            LOGINDATE INTEGER DEFAULT NULL,
            ISSUEDTIME INTEGER DEFAULT NULL
        );",
    )
    .unwrap();

    let prem_uuid = Uuid::parse_str("8667ba71-b85a-4004-af54-457a9734eed7").unwrap();
    // Row 1: LimboAuth premium row (`HASH = ''`, all nullable session fields NULL!)
    conn.execute(
        "INSERT INTO AUTH (NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE, ISSUEDTIME)
         VALUES ('StevePrem', 'steveprem', '', NULL, NULL, NULL, ?1, ?1, NULL, NULL, NULL)",
        [prem_uuid.hyphenated().to_string()],
    )
    .unwrap();

    // Row 2: Migrated AuthMe `$SHA$` cracked row with NULL TOTP/LOGINIP/LOGINDATE
    let authme_h = format_authme_sha256("MigratedPw123!", "0123456789abcdef");
    conn.execute(
        "INSERT INTO AUTH (NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE, ISSUEDTIME)
         VALUES ('MigratedGuy', 'migratedguy', ?1, '192.0.2.55', NULL, 1700000000000, ?2, NULL, NULL, NULL, NULL)",
        [&authme_h, &offline_uuid("MigratedGuy").hyphenated().to_string()],
    )
    .unwrap();

    let cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", db_path.display()),
        schema: AuthSchema::Auto,
        auto_create_tables: Some(false),
        rehash_on_login: true, // LimboAuth `migration-hash: AUTHME` -> BCrypt auto-rehash!
        bcrypt_cost: 4,
        auto_detect_mojang_premium: false,
        name_change_check: false,
        ..Default::default()
    };
    let auth = BeichenAuth::new(cfg, test_http()).unwrap();
    assert_eq!(auth.initialize().await.unwrap(), AuthSchema::Limboauth);

    let ip: IpAddr = "192.0.2.55".parse().unwrap();
    // NULL-safe premium read
    assert!(matches!(
        auth.decide_login("StevePrem", ip, false, false, 0).await,
        LoginDecision::RequireOnlineMode { .. }
    ));

    // Migrated AuthMe login succeeds AND transparently upgrades `$SHA$` -> BCrypt `$2a$`!
    let authed = match auth.verify_password_login("MigratedGuy", "MigratedPw123!", ip).await.unwrap() {
        PasswordLoginOutcome::Authenticated(a) => a,
        other => panic!("expected Authenticated, got {other:?}"),
    };
    assert!(authed.hash.starts_with("$2a$"), "expected BCrypt rehash, got {}", authed.hash);

    // Subsequent login verifies the upgraded BCrypt hash seamlessly!
    assert!(matches!(
        auth.verify_password_login("MigratedGuy", "MigratedPw123!", ip).await.unwrap(),
        PasswordLoginOutcome::Authenticated(_)
    ));

    // Admin `/beichenauth accounts` lists MigratedGuy on that IP
    let res = auth.handle_admin_command(&["accounts", "192.0.2.55"], ip).await.unwrap();
    let AuthCmdResult::Reply(lines) = res else { panic!("expected Reply") };
    assert!(lines[0].contains("MigratedGuy"), "lines={lines:?}");
}

#[tokio::test]
async fn nlogin_schema_autodetect_and_verification() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("nlogin.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE nlogin (
            last_name TEXT NOT NULL,
            unique_id TEXT PRIMARY KEY,
            mojang_id TEXT DEFAULT NULL,
            bedrock_id TEXT DEFAULT NULL,
            password TEXT DEFAULT NULL,
            last_ip TEXT DEFAULT NULL,
            last_seen INTEGER DEFAULT NULL,
            creation_date INTEGER DEFAULT NULL,
            email TEXT DEFAULT NULL
        );",
    )
    .unwrap();

    let prem_uuid = Uuid::parse_str("069a79f4-44e9-4726-a5be-fca90e38aaf5").unwrap();
    let bc = bcrypt::hash("NLoginPass77", 4).unwrap();
    conn.execute(
        "INSERT INTO nlogin (last_name, unique_id, mojang_id, password, last_ip, creation_date)
         VALUES ('NLoginUser', ?1, NULL, ?2, '198.51.100.7', 1700000000000)",
        [offline_uuid("NLoginUser").simple().to_string(), bc],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO nlogin (last_name, unique_id, mojang_id, password, last_ip, creation_date)
         VALUES ('NLoginPrem', ?1, ?1, NULL, '198.51.100.8', 1700000000000)",
        [prem_uuid.simple().to_string()],
    )
    .unwrap();

    let cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", db_path.display()),
        schema: AuthSchema::Auto,
        auto_create_tables: Some(false),
        auto_detect_mojang_premium: false,
        name_change_check: false,
        ..Default::default()
    };
    let auth = BeichenAuth::new(cfg, test_http()).unwrap();
    assert_eq!(auth.initialize().await.unwrap(), AuthSchema::Nlogin);

    let ip: IpAddr = "198.51.100.7".parse().unwrap();
    assert!(matches!(
        auth.decide_login("NLoginPrem", ip, false, false, 0).await,
        LoginDecision::RequireOnlineMode { .. }
    ));
    assert!(matches!(
        auth.verify_password_login("NLoginUser", "NLoginPass77", ip).await.unwrap(),
        PasswordLoginOutcome::Authenticated(_)
    ));
}

#[tokio::test]
async fn fastlogin_name_change_fail_closed_second_attempt_and_floodgate() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("fl_live.db");
    let (notch_uuid, _) = seed_prod_authme_fastlogin_db(&db_path);

    // Local mock Mojang Profile API server:
    // - `/profiles/NotchRenamed` -> 200 with Notch's UUID (simulates Mojang username change!)
    // - `/profiles/RateLimitedGuy` -> 429 Too Many Requests (tests fail-closed!)
    // - `/profiles/AutoPremUser` -> 200 with fresh UUID (tests autoRegister + secondAttemptCracked!)
    // - anything else -> 404 (cracked)
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = listener.local_addr().unwrap();
    let notch_simple = notch_uuid.simple().to_string();
    let auto_prem_uuid = Uuid::new_v4();
    let auto_simple = auto_prem_uuid.simple().to_string();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let n_id = notch_simple.clone();
            let a_id = auto_simple.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let resp = if path.ends_with("/NotchRenamed") {
                    let body = format!(r#"{{"id":"{n_id}","name":"NotchRenamed"}}"#);
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
                } else if path.ends_with("/AutoPremUser") {
                    let body = format!(r#"{{"id":"{a_id}","name":"AutoPremUser"}}"#);
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
                } else if path.ends_with("/RateLimitedGuy") {
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", db_path.display()),
        schema: AuthSchema::Auto,
        auto_create_tables: Some(false),
        auto_detect_mojang_premium: true,
        name_change_check: true,
        second_attempt_cracked: true,
        fail_closed_on_mojang_error: true,
        mojang_profile_url: format!("http://{http_addr}/profiles"),
        mojang_fallback_profile_url: None,
        floodgate_policy: FloodgatePolicy::AutoLogin,
        floodgate_prefix: "B_".to_owned(),
        ..Default::default()
    };
    let auth = BeichenAuth::new(cfg, test_http()).unwrap();
    auth.initialize().await.unwrap();

    let ip: IpAddr = "203.0.113.42".parse().unwrap();

    // 1. Mojang nameChangeCheck: Notch renamed to NotchRenamed!
    match auth.decide_login("NotchRenamed", ip, false, false, 0).await {
        LoginDecision::RequireOnlineMode { pending_rename_from, .. } => {
            assert_eq!(pending_rename_from.as_deref(), Some("notch"));
            auth.complete_premium_login("NotchRenamed", notch_uuid, ip, pending_rename_from.as_deref())
                .await
                .unwrap();
        }
        other => panic!("expected nameChangeCheck RequireOnlineMode, got {other:?}"),
    }
    // Verify rename persisted in DB while preserving Mojang UUID!
    let renamed = auth.store().get_by_name("NotchRenamed").await.unwrap().unwrap();
    assert_eq!(renamed.premium_uuid, Some(notch_uuid));
    assert!(auth.store().get_by_name("Notch").await.unwrap().is_none());

    // 2. Mojang 429 -> FAIL-CLOSED Reject (never leaks unknown premium player to cracked!)
    assert!(matches!(
        auth.decide_login("RateLimitedGuy", ip, false, false, 0).await,
        LoginDecision::Reject(_)
    ));

    // 3. Auto-detected premium + `secondAttemptCracked`: 1st join requires online mode; after failure, 2nd join falls back to Limbo!
    assert!(matches!(
        auth.decide_login("AutoPremUser", ip, false, false, 0).await,
        LoginDecision::RequireOnlineMode { .. }
    ));
    auth.note_failed_online_attempt("AutoPremUser", ip);
    assert!(matches!(
        auth.decide_login("AutoPremUser", ip, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: false, .. }
    ));

    // 4. Floodgate Bedrock player `B_Alex` skips Auth Limbo automatically!
    assert!(matches!(
        auth.decide_login("B_Alex", ip, false, false, 0).await,
        LoginDecision::OfflineAutoLogin { floodgate: true, .. }
    ));
}

#[tokio::test]
async fn zero_loss_migration_authme_fastlogin_to_limboauth() {
    let dir = tempfile::tempdir().unwrap();
    let src_path = dir.path().join("src_authme.db");
    let dst_path = dir.path().join("dst_limbo.db");
    let (notch_uuid, _) = seed_prod_authme_fastlogin_db(&src_path);

    let src_cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", src_path.display()),
        schema: AuthSchema::Auto,
        auto_create_tables: Some(false),
        ..Default::default()
    };
    let dst_cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", dst_path.display()),
        schema: AuthSchema::Limboauth,
        auto_create_tables: Some(true),
        ..Default::default()
    };

    // Dry run writes 0 rows (captures Notch + FastLogin-only Dinnerbone + CrackedHero + SecurePlayer!)
    let dry = migrate_database(&src_cfg, &dst_cfg, true).await.unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.migrated_premium, 2);
    assert_eq!(dry.migrated_cracked, 2);

    // Real migration
    let live = migrate_database(&src_cfg, &dst_cfg, false).await.unwrap();
    assert_eq!(live.migrated_premium, 2);
    assert_eq!(live.migrated_cracked, 2);

    // Idempotent second run skips all 4!
    let again = migrate_database(&src_cfg, &dst_cfg, false).await.unwrap();
    assert_eq!(again.migrated_premium, 0);
    assert_eq!(again.migrated_cracked, 0);
    assert_eq!(again.skipped_existing, 4);

    // Verify migrated LimboAuth DB works natively with original AuthMe passwords, premium UUID, AND TOTP!
    let dst_auth = BeichenAuth::new(dst_cfg, test_http()).unwrap();
    dst_auth.initialize().await.unwrap();
    let ip: IpAddr = "127.0.0.1".parse().unwrap();

    let notch = dst_auth.store().get_by_name("Notch").await.unwrap().unwrap();
    assert!(notch.is_premium);
    assert!(notch.hash.is_empty());
    assert_eq!(notch.premium_uuid, Some(notch_uuid));

    assert!(matches!(
        dst_auth.verify_password_login("CrackedHero", "CrackedPass99!", ip).await.unwrap(),
        PasswordLoginOutcome::Authenticated(_)
    ));
    assert!(matches!(
        dst_auth.verify_password_login("SecurePlayer", "TwoFactorPass!", ip).await.unwrap(),
        PasswordLoginOutcome::NeedsTotp(_)
    ));
}

#[tokio::test]
async fn bruteforce_restricted_ip_registration_gate_and_alt_accounts() {
    let mut cfg = AuthConfig {
        mode: AuthMode::Offline,
        database: "memory".into(),
        bruteforce_max_attempts: 3,
        bruteforce_window_secs: 600,
        bruteforce_tempban_secs: 120,
        allow_restricted_users: true,
        display_other_accounts: true,
        display_other_accounts_threshold: 2,
        registration_enabled: false,
        kick_non_registered: true,
        ..Default::default()
    };
    cfg.restricted_users
        .insert("AllowedUser".into(), vec!["10.0.0.0/24".into()]);
    cfg.unrestricted_names.push("AllowedUser".into());

    let auth = BeichenAuth::new(cfg.clone(), test_http()).unwrap();
    auth.initialize().await.unwrap();

    let good_ip: IpAddr = "10.0.0.42".parse().unwrap();
    let bad_ip: IpAddr = "192.168.1.9".parse().unwrap();

    // 1. Restricted Staff IP Lock blocks unauthorized IP even if listed in UnrestrictedName!
    assert!(matches!(
        auth.decide_login("alloweduser", bad_ip, false, false, 0).await,
        LoginDecision::Reject(msg) if msg.contains("restringido")
    ));
    assert!(matches!(
        auth.decide_login("AllowedUser", good_ip, false, false, 0).await,
        LoginDecision::OfflineAutoLogin { .. }
    ));

    // 2. Registration lock / kick_non_registered rejects unknown users & blocks register_cracked
    assert!(matches!(
        auth.decide_login("BrandNewUser", bad_ip, false, false, 0).await,
        LoginDecision::Reject(msg) if msg.contains("cerrado")
    ));
    assert!(auth
        .register_cracked("BrandNewUser", "StrongPass1", bad_ip, false)
        .await
        .is_err());

    // Admin register bypasses registration_enabled, and existing user CAN still log in!
    auth.register_cracked("ExistingUser", "StrongPass1", bad_ip, true)
        .await
        .unwrap();
    auth.logout("ExistingUser").await.unwrap();
    assert!(matches!(
        auth.decide_login("ExistingUser", bad_ip, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: true, .. }
    ));

    // Hot-reload lifts registration lock live!
    cfg.registration_enabled = true;
    cfg.kick_non_registered = false;
    auth.reload_config(cfg);
    assert!(matches!(
        auth.decide_login("BrandNewUser", bad_ip, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: false, .. }
    ));

    // 3. Alt-account detection (`displayOtherAccounts`)
    assert_eq!(auth.check_alt_accounts(bad_ip).await, None); // only 1 account so far
    auth.register_cracked("AltAccount2", "StrongPass2", bad_ip, false)
        .await
        .unwrap();
    let alts = auth.check_alt_accounts(bad_ip).await.expect("must detect >=2 alts");
    assert_eq!(alts, vec!["AltAccount2", "ExistingUser"]);

    // 4. Brute-force IP tempban triggers on 3rd failure, blocks decide_login, and clears via admin unblock!
    let attacker_ip: IpAddr = "203.0.113.55".parse().unwrap();
    assert!(auth.record_auth_failure(attacker_ip).is_none());
    assert!(auth.record_auth_failure(attacker_ip).is_none());
    let ban_dur = auth
        .record_auth_failure(attacker_ip)
        .expect("3rd failure must trigger brute-force tempban");
    assert_eq!(ban_dur.as_secs(), 120);
    assert!(matches!(
        auth.decide_login("ExistingUser", attacker_ip, false, false, 0).await,
        LoginDecision::Reject(msg) if msg.contains("bloqueada temporalmente")
    ));

    let unblock_res = auth
        .handle_admin_command(&["unblock", "203.0.113.55"], good_ip)
        .await
        .unwrap();
    assert!(matches!(unblock_res, AuthCmdResult::Reply(lines) if lines[0].contains("eliminado")));
    assert!(auth.check_bruteforce_blocked(attacker_ip).is_none());
}


#[tokio::test]
async fn security_regressions_floodgate_default_totp_replay_and_hybrid_authme() {
    let ip: IpAddr = "203.0.113.50".parse().unwrap();
    let mapped_ip: IpAddr = "::ffff:203.0.113.50".parse().unwrap();

    // [BP-C2] Default FloodgatePolicy MUST be RequireAuth — `B_Victim` MUST NOT auto-login or bypass locks!
    let mut cfg = AuthConfig {
        mode: AuthMode::Offline,
        database: "memory".into(),
        registration_enabled: false,
        kick_non_registered: true,
        ..Default::default()
    };
    let auth = BeichenAuth::new(cfg.clone(), test_http()).unwrap();
    auth.initialize().await.unwrap();
    assert!(matches!(
        auth.decide_login("B_Victim", ip, false, false, 0).await,
        LoginDecision::Reject(_)
    ));

    // Even when registration is enabled, `B_Victim` requires Auth Limbo under default RequireAuth!
    cfg.registration_enabled = true;
    cfg.kick_non_registered = false;
    auth.reload_config(cfg.clone());
    assert!(matches!(
        auth.decide_login("B_Victim", ip, false, false, 0).await,
        LoginDecision::RequireAuthLimbo { registered: false, .. }
    ));

    // Path/query injection via `B_../x?a=1` MUST be rejected before Mojang lookup even under NoConflict!
    cfg.floodgate_policy = FloodgatePolicy::NoConflict;
    auth.reload_config(cfg.clone());
    assert!(matches!(
        auth.decide_login("B_../x?a=1", ip, false, false, 0).await,
        LoginDecision::Reject(_)
    ));

    // [BP-H6] IPv4-mapped IPv6 MUST be canonicalized for brute-force & restricted-users locks!
    cfg.floodgate_policy = FloodgatePolicy::RequireAuth;
    cfg.bruteforce_max_attempts = 2;
    cfg.allow_restricted_users = true;
    cfg.restricted_users
        .insert("StaffGuy".into(), vec!["10.0.0.0/24".into()]);
    auth.reload_config(cfg);
    assert!(matches!(
        auth.decide_login("StaffGuy", "::ffff:198.51.100.5".parse().unwrap(), false, false, 0).await,
        LoginDecision::Reject(_)
    ));
    assert!(!matches!(
        auth.decide_login("StaffGuy", "::ffff:10.0.0.9".parse().unwrap(), false, false, 0).await,
        LoginDecision::Reject(_)
    ));
    assert!(auth.record_auth_failure(ip).is_none());
    assert!(auth.record_auth_failure(mapped_ip).is_some());
    assert!(auth.check_bruteforce_blocked(ip).is_some());
    assert!(auth.check_bruteforce_blocked(mapped_ip).is_some());

    // [BP-M6] TOTP login replay within the same 30s step MUST fail AND /2fa confirm rate-limits brute force!
    auth.unblock_bruteforce_ip(ip);
    auth.register_cracked("TotpUser", "ValidPass!99", ip, false).await.unwrap();
    let setup = auth.handle_totp_command("TotpUser", &["setup"]).await.unwrap();
    let secret = setup[0].rsplit("» &e").next().unwrap().trim().to_owned();
    for _ in 0..5 {
        let r = auth.handle_totp_command("TotpUser", &["confirm", "000000"]).await.unwrap();
        assert!(r[0].contains("inválido"));
    }
    let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let good_code = totp::totp_at(&secret, now_secs).unwrap();
    let blocked = auth.handle_totp_command("TotpUser", &["confirm", &good_code]).await.unwrap();
    assert!(blocked[0].contains("Demasiados intentos"), "blocked={blocked:?}");

    // Fresh user: test TOTP login replay rejection
    auth.register_cracked("ReplayUser", "ValidPass!99", ip, false).await.unwrap();
    let s2 = auth.handle_totp_command("ReplayUser", &["setup"]).await.unwrap();
    let sec2 = s2[0].rsplit("» &e").next().unwrap().trim().to_owned();
    let prev = totp::totp_at(&sec2, now_secs.saturating_sub(30)).unwrap();
    let cur = totp::totp_at(&sec2, now_secs).unwrap();
    let c2 = auth.handle_totp_command("ReplayUser", &["confirm", &prev]).await.unwrap();
    assert!(c2[0].contains("activada"));
    let acc = auth.store().get_by_name("ReplayUser").await.unwrap().unwrap();
    assert!(auth.verify_totp_login(acc.clone(), &cur, ip).await.unwrap().is_some());
    assert!(auth.verify_totp_login(acc, &cur, ip).await.unwrap().is_none());

    // [BP-M13] Standalone AuthSchema::Authme MUST fail startup in AuthMode::Hybrid!
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("standalone_authme.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE authme (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            username TEXT NOT NULL UNIQUE,
            realname TEXT NOT NULL,
            password TEXT NOT NULL,
            ip TEXT,
            lastlogin INTEGER,
            regdate INTEGER NOT NULL DEFAULT 0,
            regip TEXT,
            email TEXT,
            isLogged INTEGER NOT NULL DEFAULT 0,
            hasSession INTEGER NOT NULL DEFAULT 0,
            totp TEXT
        );",
    )
    .unwrap();
    let bad_cfg = AuthConfig {
        mode: AuthMode::Hybrid,
        database: format!("sqlite:{}", db_path.display()),
        schema: AuthSchema::Auto,
        auto_create_tables: Some(false),
        ..Default::default()
    };
    let bad_auth = BeichenAuth::new(bad_cfg, test_http()).unwrap();
    assert!(bad_auth.initialize().await.is_err());
    assert!(!bad_auth.is_ready());
}
