//! RFC 6238 TOTP (2FA) compatible with AuthMe (`authme.totp`), LimboAuth (`AUTH.TOTPTOKEN`),
//! Google Authenticator, Authy, and Ente.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use rand::RngCore;
use sha1::Sha1;

type HmacSha1 = Hmac<Sha1>;

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Generate a fresh 160-bit (32-character Base32) TOTP secret, matching AuthMe & LimboAuth (`varchar(32)`).
pub fn generate_secret() -> String {
    let mut raw = [0u8; 20];
    rand::rng().fill_bytes(&mut raw);
    base32_encode(&raw)
}

/// RFC 4648 Base32 encode without padding (32 chars for 20 bytes — fits `authme.totp varchar(32)`!).
pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in data {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32_ALPHABET[((acc >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((acc << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

/// RFC 4648 Base32 decode (case-insensitive, ignores spaces, hyphens, and `=` padding).
pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a',
            b'2'..=b'7' => ch - b'2' + 26,
            b'=' | b' ' | b'-' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = (acc << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

/// Compute a 6-digit HOTP value for a given counter (RFC 4226).
pub fn hotp_code(secret_bytes: &[u8], counter: u64) -> u32 {
    let mut mac = HmacSha1::new_from_slice(secret_bytes).expect("HMAC-SHA1 accepts any key");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let bin = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    bin % 1_000_000
}

/// Compute a 6-digit TOTP code at `unix_secs` (30-second step).
pub fn totp_at(secret_b32: &str, unix_secs: u64) -> Option<String> {
    let bytes = base32_decode(secret_b32)?;
    Some(format!("{:06}", hotp_code(&bytes, unix_secs / 30)))
}

/// Verify a user-supplied 6-digit TOTP code against `secret_b32` at `unix_secs`,
/// returning the matched 30-second time step (`Some(step)`) for replay prevention.
pub fn verify_totp_at_step(
    secret_b32: &str,
    code: &str,
    unix_secs: u64,
    skew_steps: u64,
) -> Option<u64> {
    let digits: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() != 6 {
        return None;
    }
    let input_num = digits.parse::<u32>().ok()?;
    let secret_bytes = base32_decode(secret_b32)?;
    let step = unix_secs / 30;
    let lo = step.saturating_sub(skew_steps);
    let hi = step.saturating_add(skew_steps);
    let mut matched_step: Option<u64> = None;
    for ctr in lo..=hi {
        if hotp_code(&secret_bytes, ctr) == input_num {
            matched_step = Some(ctr);
        }
    }
    matched_step
}

/// Verify a user-supplied 6-digit TOTP code against `secret_b32` at `unix_secs`,
/// allowing `skew_steps` (typically `1`, i.e. ±30 seconds) of clock drift.
pub fn verify_totp_at(secret_b32: &str, code: &str, unix_secs: u64, skew_steps: u64) -> bool {
    verify_totp_at_step(secret_b32, code, unix_secs, skew_steps).is_some()
}

/// Verify a 6-digit TOTP code against the current system wall clock (±30s tolerance),
/// returning the matched 30-second step for single-use replay prevention.
pub fn verify_totp_now_step(secret_b32: &str, code: &str) -> Option<u64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    verify_totp_at_step(secret_b32, code, now, 1)
}

/// Verify a 6-digit TOTP code against the current system wall clock (±30s tolerance).
pub fn verify_totp_now(secret_b32: &str, code: &str) -> bool {
    verify_totp_now_step(secret_b32, code).is_some()
}

/// Build a standard `otpauth://totp/...` URI for authenticator apps.
pub fn otpauth_uri(issuer: &str, username: &str, secret_b32: &str) -> String {
    format!("otpauth://totp/{issuer}:{username}?secret={secret_b32}&issuer={issuer}&digits=6&period=30")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_test_vector_and_roundtrip() {
        // RFC 6238 Appendix B test vector: ASCII "12345678901234567890" -> Base32 GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ
        let secret = base32_encode(b"12345678901234567890");
        assert_eq!(secret, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        // At t = 59s -> 8-digit 94287082 -> last 6 digits = 287082
        assert_eq!(totp_at(&secret, 59).as_deref(), Some("287082"));
        assert!(verify_totp_at(&secret, "287082", 59, 1));
        assert!(verify_totp_at(&secret, "287 082", 89, 1)); // +30s drift tolerated
        assert!(!verify_totp_at(&secret, "000000", 59, 1));

        let generated = generate_secret();
        assert_eq!(generated.len(), 32); // fits authme.totp varchar(32) exactly!
        assert!(verify_totp_now(
            &generated,
            &totp_at(
                &generated,
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
            )
            .unwrap()
        ));
    }
}
