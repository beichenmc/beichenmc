#![no_main]

use libfuzzer_sys::fuzz_target;

use bytes::BytesMut;
use mc_protocol::FrameDecoder;

// The input is a raw TCP byte stream: VarInt length-prefixed frames, both
// before compression is negotiated (threshold None) and after (`set_threshold`
// with the 256-byte default compression threshold).
// Decoding runs on a thread with the server's decode stack size
// (`mc_nbt::DECODE_THREAD_STACK`), matching production depth limits.
fuzz_target!(|data: &[u8]| {
    mc_nbt::run_on_decode_stack_scoped(|| {
        // Uncompressed stream.
        let mut dec = FrameDecoder::new();
        let mut buf = BytesMut::from(&data[..]);
        let _ = dec.decode(&mut buf);

        // Compressed stream: feed the same bytes with a threshold set so the
        // `VarInt uncompressedLen | data` transform path is exercised.
        let mut dec_c = FrameDecoder::new();
        dec_c.set_threshold(256);
        let mut buf_c = BytesMut::from(&data[..]);
        let _ = dec_c.decode(&mut buf_c);

        // Chunked delivery: a frame split across reads must not panic either.
        if data.len() > 1 {
            let mut dec_p = FrameDecoder::new();
            dec_p.set_threshold(64);
            let mid = data.len() / 2;
            let mut head = BytesMut::from(&data[..mid]);
            let _ = dec_p.decode(&mut head);
            head.extend_from_slice(&data[mid..]);
            let _ = dec_p.decode(&mut head);
        }
    });
});
