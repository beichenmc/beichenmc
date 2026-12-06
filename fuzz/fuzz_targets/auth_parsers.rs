#![no_main]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use beichen_auth::config::{ip_matches_pattern, render_welcome_lines, WelcomeContext};
use beichen_auth::hash::{ct_eq, hash_matches_target, verify_password};
use beichen_auth::store::{offline_uuid, parse_mc_uuid};
use beichen_auth::totp::{base32_decode, base32_encode, otpauth_uri, totp_at, verify_totp_at};
use beichen_auth::{AuthSchema, WriteHashKind};
use libfuzzer_sys::fuzz_target;

fn is_expensive_kdf(stored: &str) -> bool {
    let s = stored.trim();
    // Skip high-cost Argon2/BCrypt/PBKDF2 parameters in the fuzzer so valid
    // slow KDF hashes do not stall throughput while parser edge cases still run.
    if s.starts_with("$argon2") {
        return true;
    }
    if s.starts_with("$2a$") || s.starts_with("$2b$") || s.starts_with("$2y$") || s.starts_with("$2x$") {
        if let Some(cost_str) = s.get(4..6)
            && let Ok(cost) = cost_str.parse::<u32>()
            && cost > 6
        {
            return true;
        }
    }
    if let Some(rest) = s
        .strip_prefix("pbkdf2_sha256$")
        .or_else(|| s.strip_prefix("$pbkdf2-sha256$"))
    {
        if let Some(rounds_str) = rest.split('$').next()
            && let Ok(rounds) = rounds_str.parse::<u32>()
            && rounds > 256
        {
            return true;
        }
    }
    false
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 8192 {
        return;
    }
    let mid = data.len() / 2;
    let _ = ct_eq(&data[..mid], &data[mid..]);
    let enc = base32_encode(data);
    let _ = base32_decode(&enc);

    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (a, b) = text.split_once('\0').unwrap_or((text, text));

    // 1. Password hash verification & target-format classifier.
    if !is_expensive_kdf(b) {
        let _ = verify_password(a, b);
    }
    let _ = hash_matches_target(b, WriteHashKind::Argon2id, AuthSchema::Authme);
    let _ = hash_matches_target(b, WriteHashKind::Bcrypt, AuthSchema::Limboauth);
    let _ = hash_matches_target(b, WriteHashKind::AuthmeSha256, AuthSchema::Nlogin);

    // 2. TOTP base32 + RFC 6238 code generation/verification + otpauth URI.
    let _ = base32_decode(a);
    let _ = totp_at(a, 1_700_000_000);
    let _ = verify_totp_at(a, b, 1_700_000_000, 1);
    let _ = otpauth_uri(a, b, a);

    // 3. IP/CIDR pattern matching, UUID parsing, offline UUID, welcome templates.
    let _ = ip_matches_pattern(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)), a);
    let _ = ip_matches_pattern(IpAddr::V6(Ipv6Addr::LOCALHOST), a);
    let _ = parse_mc_uuid(a);
    let _ = offline_uuid(a);

    let templates = [a.to_owned(), b.to_owned()];
    let ctx = WelcomeContext {
        player: a,
        ip: b,
        server: "lobby",
        online: 42,
        max_players: 100,
        version: "26.3",
    };
    let _ = render_welcome_lines(&templates, &ctx);
});
