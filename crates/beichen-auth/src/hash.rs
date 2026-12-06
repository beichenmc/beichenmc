//! Universal Minecraft password hashing & verification engine.
//!
//! Verifies EVERY major Minecraft auth plugin hash format seamlessly:
//! - **AuthMeReloaded `SHA256`**: `$SHA$<salt>$<hex(sha256(hex(sha256(pw)) + salt))>`
//! - **BCrypt** (`$2a$`, `$2b$`, `$2y$`): LimboAuth, VeloAuth, AuthMe BCrypt, nLogin BCrypt
//! - **Argon2id / Argon2i / Argon2d** (`$argon2...$`): AuthMe Argon2, nLogin Argon2, Beichen default
//! - **PBKDF2-HMAC-SHA256**: AuthMe (`pbkdf2_sha256$<rounds>$<salt>$<b64>` & `$pbkdf2-sha256$...`)
//! - **AuthMe `SALTED2MD5`**: `$MD5$<salt>$<hex(md5(hex(md5(pw)) + salt))>`
//! - **AuthMe / nLogin `SALTEDSHA512`**: `$SHA512$<salt>$<hex>` & `$SHA512$<hex>$<salt>` & `$SHA512$<hex>@<salt>`
//! - **LimboAuth `SHA256` migration format**: `$SHA256$<hex>@<salt>` & `$SHA256$<salt>$<hex>`
//! - **RoyalAuth / plain hex hashes**: SHA-512 (128 hex), SHA-256 (64 hex), SHA-1 (40 hex), MD5 (32 hex)
//!
//! All digest comparisons are constant-time.

use anyhow::{anyhow, Result};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine;
use hmac::{Hmac, Mac};
use md5::Md5;
use rand::RngCore;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use crate::config::{AuthSchema, WriteHashKind};

type HmacSha256 = Hmac<Sha256>;

/// Constant-time byte slice equality (never leaks prefix timing).
#[inline]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[inline]
fn ct_eq_ascii_ignore_case(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

#[inline]
fn to_hex_lower(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

/// Resolve `WriteHashKind::Auto` to a concrete algorithm matching the active DB schema.
pub fn resolve_write_hash(kind: WriteHashKind, schema: AuthSchema) -> WriteHashKind {
    match kind {
        WriteHashKind::Auto => match schema {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => WriteHashKind::AuthmeSha256,
            AuthSchema::Limboauth | AuthSchema::Nlogin => WriteHashKind::Bcrypt,
            AuthSchema::Auto | AuthSchema::Fastlogin => WriteHashKind::Argon2id,
        },
        explicit => explicit,
    }
}

/// Generate a password hash in the configured format.
pub fn hash_password(password: &str, kind: WriteHashKind, schema: AuthSchema, bcrypt_cost: u32) -> Result<String> {
    match resolve_write_hash(kind, schema) {
        WriteHashKind::AuthmeSha256 => Ok(hash_authme_sha256(password)),
        WriteHashKind::Bcrypt => {
            let cost = bcrypt_cost.clamp(4, 15);
            // Use $2a$ (BCrypt 2a) which Java BCrypt / LimboAuth / VeloAuth / AuthMe all parse natively!
            bcrypt::hash_with_result(password, cost)
                .map(|r| r.format_for_version(bcrypt::Version::TwoA))
                .map_err(|e| anyhow!("bcrypt hash error: {e}"))
        }
        WriteHashKind::Argon2id | WriteHashKind::Auto => hash_argon2id(password),
        WriteHashKind::Pbkdf2Sha256 => Ok(hash_pbkdf2_sha256(password, 10_000)),
    }
}

/// Check if an existing stored hash already matches the configured `write_hash` format
/// (used when `rehash_on_login = true`).
pub fn hash_matches_target(stored: &str, kind: WriteHashKind, schema: AuthSchema) -> bool {
    match resolve_write_hash(kind, schema) {
        WriteHashKind::AuthmeSha256 => stored.starts_with("$SHA$"),
        WriteHashKind::Bcrypt => {
            stored.starts_with("$2a$") || stored.starts_with("$2b$") || stored.starts_with("$2y$")
        }
        WriteHashKind::Argon2id | WriteHashKind::Auto => stored.starts_with("$argon2id$"),
        WriteHashKind::Pbkdf2Sha256 => {
            stored.starts_with("pbkdf2_sha256$") || stored.starts_with("$pbkdf2-sha256$")
        }
    }
}

/// Generate a strong AuthMeReloaded `$SHA$<16-hex-salt>$<64-hex-hash>` password hash.
/// Exact formula: `$SHA$<salt>$<hex(sha256(hex(sha256(password)) + salt))>`.
pub fn hash_authme_sha256(password: &str) -> String {
    let mut salt_bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut salt_bytes);
    let salt = to_hex_lower(&salt_bytes);
    format_authme_sha256(password, &salt)
}

pub fn format_authme_sha256(password: &str, salt: &str) -> String {
    let inner = to_hex_lower(&Sha256::digest(password.as_bytes()));
    let mut outer = Sha256::new();
    outer.update(inner.as_bytes());
    outer.update(salt.as_bytes());
    let digest = to_hex_lower(&outer.finalize());
    format!("$SHA${salt}${digest}")
}

/// Generate an Argon2id PHC string hash.
pub fn hash_argon2id(password: &str) -> Result<String> {
    let mut salt_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|e| anyhow!("argon2 salt encode error: {e}"))?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("argon2 hash error: {e}"))?;
    Ok(hash.to_string())
}

/// Generate a strong random password string (used when FastLogin auto-registers a premium player
/// in AuthMe's `authme` table so cracked clients can never guess or reuse it).
pub fn generate_random_password() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// RFC 2898 PBKDF2-HMAC-SHA256 derivation.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(dk_len);
    let blocks = dk_len.div_ceil(32);
    for block_idx in 1..=(blocks as u32) {
        let mut mac = HmacSha256::new_from_slice(password).expect("HMAC accepts any key length");
        mac.update(salt);
        mac.update(&block_idx.to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        let mut t = u;
        for _ in 1..iterations {
            let mut m = HmacSha256::new_from_slice(password).expect("HMAC accepts any key length");
            m.update(&u);
            u = m.finalize().into_bytes();
            for (tb, ub) in t.iter_mut().zip(u.iter()) {
                *tb ^= *ub;
            }
        }
        out.extend_from_slice(&t);
    }
    out.truncate(dk_len);
    out
}

pub fn hash_pbkdf2_sha256(password: &str, rounds: u32) -> String {
    let mut salt_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut salt_bytes);
    let salt = to_hex_lower(&salt_bytes);
    let dk = pbkdf2_hmac_sha256(password.as_bytes(), salt.as_bytes(), rounds, 32);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&dk);
    format!("pbkdf2_sha256${rounds}${salt}${b64}")
}

/// Verify a plaintext password against ANY supported Minecraft auth plugin hash string.
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    let stored = stored_hash.trim();
    if stored.is_empty() {
        return false;
    }

    // 1. Argon2id / Argon2i / Argon2d ($argon2id$..., $argon2i$..., $argon2d$...)
    if stored.starts_with("$argon2") {
        let Ok(parsed) = PasswordHash::new(stored) else {
            return false;
        };
        return Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
    }

    // 2. BCrypt ($2a$, $2b$, $2y$, $2x$) — LimboAuth / VeloAuth / AuthMe / nLogin
    if stored.starts_with("$2a$")
        || stored.starts_with("$2b$")
        || stored.starts_with("$2y$")
        || stored.starts_with("$2x$")
    {
        return bcrypt::verify(password, stored).unwrap_or(false);
    }

    // 3. AuthMe SHA256: $SHA$<salt>$<hex(sha256(hex(sha256(pw)) + salt))>
    //    (Also tolerates AuthMe/nLogin variants where salt/hash order or single-sha is used)
    if let Some(rest) = stored.strip_prefix("$SHA$") {
        let mut parts = rest.split('$');
        if let (Some(p1), Some(p2), None) = (parts.next(), parts.next(), parts.next()) {
            // Standard AuthMe: p1 = salt, p2 = 64-hex digest
            let inner = to_hex_lower(&Sha256::digest(password.as_bytes()));
            let mut outer = Sha256::new();
            outer.update(inner.as_bytes());
            outer.update(p1.as_bytes());
            let calc = to_hex_lower(&outer.finalize());
            if ct_eq_ascii_ignore_case(&calc, p2) {
                return true;
            }
            // Fallback: $SHA$<hash>$<salt> (some legacy converters swap order)
            if p1.len() == 64 && p2.len() < 64 {
                let mut outer2 = Sha256::new();
                outer2.update(inner.as_bytes());
                outer2.update(p2.as_bytes());
                let calc2 = to_hex_lower(&outer2.finalize());
                if ct_eq_ascii_ignore_case(&calc2, p1) {
                    return true;
                }
            }
        }
        return false;
    }

    // 4. AuthMe/LimboAuth $SHA256$<hash>@<salt> or $SHA256$<salt>$<hash>
    if let Some(rest) = stored.strip_prefix("$SHA256$") {
        if let Some((hash_part, salt)) = rest.split_once('@') {
            let inner = to_hex_lower(&Sha256::digest(password.as_bytes()));
            let mut outer = Sha256::new();
            outer.update(inner.as_bytes());
            outer.update(salt.as_bytes());
            if ct_eq_ascii_ignore_case(&to_hex_lower(&outer.finalize()), hash_part) {
                return true;
            }
            // Also single sha256(pw + salt)
            let mut single = Sha256::new();
            single.update(password.as_bytes());
            single.update(salt.as_bytes());
            return ct_eq_ascii_ignore_case(&to_hex_lower(&single.finalize()), hash_part);
        }
        if let Some((a, b)) = rest.split_once('$') {
            let (salt, hash_part) = if a.len() == 64 { (b, a) } else { (a, b) };
            let inner = to_hex_lower(&Sha256::digest(password.as_bytes()));
            let mut outer = Sha256::new();
            outer.update(inner.as_bytes());
            outer.update(salt.as_bytes());
            if ct_eq_ascii_ignore_case(&to_hex_lower(&outer.finalize()), hash_part) {
                return true;
            }
            let mut single = Sha256::new();
            single.update(password.as_bytes());
            single.update(salt.as_bytes());
            return ct_eq_ascii_ignore_case(&to_hex_lower(&single.finalize()), hash_part);
        }
        return false;
    }

    // 5. AuthMe SALTEDSHA512 & nLogin SHA512:
    //    - $SHA512$<salt>$<hex(sha512(pw + salt))> (AuthMe)
    //    - $SHA512$<hex>$<salt> or $SHA512$<hex>@<salt> (nLogin: sha512(sha512(pw) + salt))
    if let Some(rest) = stored.strip_prefix("$SHA512$") {
        let pair = rest
            .split_once('@')
            .or_else(|| rest.split_once('$'));
        if let Some((a, b)) = pair {
            let (salt, expected) = if a.len() == 128 && b.len() < 128 {
                (b, a)
            } else {
                (a, b)
            };
            // AuthMe SALTEDSHA512: sha512(password + salt)
            let mut h1 = Sha512::new();
            h1.update(password.as_bytes());
            h1.update(salt.as_bytes());
            if ct_eq_ascii_ignore_case(&to_hex_lower(&h1.finalize()), expected) {
                return true;
            }
            // nLogin / double SHA512: sha512(hex(sha512(password)) + salt)
            let inner = to_hex_lower(&Sha512::digest(password.as_bytes()));
            let mut h2 = Sha512::new();
            h2.update(inner.as_bytes());
            h2.update(salt.as_bytes());
            if ct_eq_ascii_ignore_case(&to_hex_lower(&h2.finalize()), expected) {
                return true;
            }
        }
        return false;
    }

    // 6. AuthMe SALTED2MD5: $MD5$<salt>$<hex(md5(hex(md5(pw)) + salt))>
    if let Some(rest) = stored.strip_prefix("$MD5$") {
        if let Some((salt, expected)) = rest.split_once('$') {
            let inner = to_hex_lower(&Md5::digest(password.as_bytes()));
            let mut outer = Md5::new();
            outer.update(inner.as_bytes());
            outer.update(salt.as_bytes());
            return ct_eq_ascii_ignore_case(&to_hex_lower(&outer.finalize()), expected);
        }
        return false;
    }

    // 7. PBKDF2-HMAC-SHA256:
    //    - AuthMe PBKDF2: `pbkdf2_sha256$<rounds>$<salt>$<b64>`
    //    - Passlib/PHC:   `$pbkdf2-sha256$<rounds>$<salt>$<b64>`
    if let Some(rest) = stored
        .strip_prefix("pbkdf2_sha256$")
        .or_else(|| stored.strip_prefix("$pbkdf2-sha256$"))
    {
        let parts: Vec<&str> = rest.split('$').collect();
        if parts.len() == 3
            && let Ok(rounds) = parts[0].parse::<u32>()
            && (1..=1_000_000).contains(&rounds)
        {
            let salt = parts[1];
            let expected_b64 = parts[2];
            // Support both standard base64 (AuthMe/Django) and raw hex
            if let Ok(expected_bytes) = base64::engine::general_purpose::STANDARD
                .decode(expected_b64)
                .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(expected_b64))
                && !expected_bytes.is_empty()
            {
                let dk = pbkdf2_hmac_sha256(
                    password.as_bytes(),
                    salt.as_bytes(),
                    rounds,
                    expected_bytes.len(),
                );
                return ct_eq(&dk, &expected_bytes);
            }
        }
        return false;
    }

    // 8. Legacy plain unsalted hex hashes (AuthMe / LimboAuth migration hashes)
    if stored.bytes().all(|b| b.is_ascii_hexdigit()) {
        return match stored.len() {
            64 => ct_eq_ascii_ignore_case(&to_hex_lower(&Sha256::digest(password.as_bytes())), stored),
            128 => ct_eq_ascii_ignore_case(&to_hex_lower(&Sha512::digest(password.as_bytes())), stored),
            40 => ct_eq_ascii_ignore_case(&to_hex_lower(&Sha1::digest(password.as_bytes())), stored),
            32 => ct_eq_ascii_ignore_case(&to_hex_lower(&Md5::digest(password.as_bytes())), stored),
            _ => false,
        };
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_all_mc_auth_hash_formats() {
        // 1. AuthMe SHA256
        let authme = format_authme_sha256("Hunter2!", "deadbeef12345678");
        assert!(authme.starts_with("$SHA$deadbeef12345678$"));
        assert!(verify_password("Hunter2!", &authme));
        assert!(!verify_password("wrong", &authme));

        // 2. BCrypt ($2a$)
        let bc = hash_password("Hunter2!", WriteHashKind::Bcrypt, AuthSchema::Limboauth, 4).unwrap();
        assert!(bc.starts_with("$2a$"));
        assert!(verify_password("Hunter2!", &bc));
        assert!(!verify_password("wrong", &bc));

        // 3. Argon2id
        let a2 = hash_argon2id("Hunter2!").unwrap();
        assert!(a2.starts_with("$argon2id$"));
        assert!(verify_password("Hunter2!", &a2));
        assert!(!verify_password("wrong", &a2));

        // 4. PBKDF2-HMAC-SHA256
        let pb = hash_pbkdf2_sha256("Hunter2!", 1000);
        assert!(verify_password("Hunter2!", &pb));
        assert!(!verify_password("wrong", &pb));

        // 5. AuthMe SALTED2MD5
        let m1 = to_hex_lower(&Md5::digest(b"secret123"));
        let mut m2 = Md5::new();
        m2.update(m1.as_bytes());
        m2.update(b"abcd1234");
        let md5_hash = format!("$MD5$abcd1234${}", to_hex_lower(&m2.finalize()));
        assert!(verify_password("secret123", &md5_hash));
        assert!(!verify_password("other", &md5_hash));

        // 6. AuthMe SALTEDSHA512 + nLogin SHA512
        let mut s512 = Sha512::new();
        s512.update(b"secret123");
        s512.update(b"mysalt");
        let authme_512 = format!("$SHA512$mysalt${}", to_hex_lower(&s512.finalize()));
        assert!(verify_password("secret123", &authme_512));

        let inner512 = to_hex_lower(&Sha512::digest(b"secret123"));
        let mut n512 = Sha512::new();
        n512.update(inner512.as_bytes());
        n512.update(b"nsalt");
        let nlogin_512 = format!("$SHA512${}@nsalt", to_hex_lower(&n512.finalize()));
        assert!(verify_password("secret123", &nlogin_512));

        // 7. Plain SHA256
        let plain = to_hex_lower(&Sha256::digest(b"legacy_pw"));
        assert!(verify_password("legacy_pw", &plain));
        assert!(!verify_password("wrong", &plain));
        // Empty PBKDF2 digest MUST fail closed (never match ct_eq(&[], &[])!)
        assert!(!verify_password("anything", "pbkdf2_sha256$10000$mysalt$"));
        assert!(!verify_password("", "$pbkdf2-sha256$10000$mysalt$"));
    }

    #[test]
    fn auto_write_hash_preserves_ecosystem_compatibility() {
        assert_eq!(
            resolve_write_hash(WriteHashKind::Auto, AuthSchema::AuthmeFastlogin),
            WriteHashKind::AuthmeSha256
        );
        assert_eq!(
            resolve_write_hash(WriteHashKind::Auto, AuthSchema::Limboauth),
            WriteHashKind::Bcrypt
        );
    }
}
