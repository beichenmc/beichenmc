#![no_main]

use std::net::SocketAddr;

use hmac::{Hmac, Mac};
use libfuzzer_sys::fuzz_target;
use sha2::Sha256;

const FUZZ_SECRET: &[u8] = b"beichen-fuzz-velocity-forwarding-secret";

// Fuzzes `beichen_net::velocity::verify_and_parse` on both:
// 1. Raw arbitrary bytes (exercises length bounds and HMAC rejection), and
// 2. Validly HMAC-signed arbitrary payloads (exercises the forwarding parser
//    past the signature check: version, address, UUID, username, properties).
fuzz_target!(|data: &[u8]| {
    let peer: SocketAddr = "127.0.0.1:25565".parse().unwrap();

    // Path 1: raw untrusted bytes.
    let _ = beichen_net::velocity::verify_and_parse(FUZZ_SECRET, data, peer);

    // Path 2: sign `data` with the test secret so the binary payload parser is
    // continuously exercised.
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(FUZZ_SECRET).unwrap();
    mac.update(data);
    let mut signed = Vec::with_capacity(32 + data.len());
    signed.extend_from_slice(&mac.finalize().into_bytes());
    signed.extend_from_slice(data);
    let _ = beichen_net::velocity::verify_and_parse(FUZZ_SECRET, &signed, peer);
});
