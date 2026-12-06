#![no_main]

use bytes::BytesMut;
use libfuzzer_sys::fuzz_target;

// Fuzzes the Source RCON frame splitter (`beichen_net::rcon::take_frame`) on
// full and chunk-split byte streams.
fuzz_target!(|data: &[u8]| {
    let mut buf = BytesMut::from(data);
    while let Ok(Some(_)) = beichen_net::rcon::take_frame(&mut buf) {}

    if data.len() > 1 {
        let mid = data.len() / 2;
        let mut chunked = BytesMut::from(&data[..mid]);
        while let Ok(Some(_)) = beichen_net::rcon::take_frame(&mut chunked) {}
        chunked.extend_from_slice(&data[mid..]);
        while let Ok(Some(_)) = beichen_net::rcon::take_frame(&mut chunked) {}
    }
});
