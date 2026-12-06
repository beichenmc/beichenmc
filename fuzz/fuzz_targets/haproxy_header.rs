#![no_main]

use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use beichen_proxy::haproxy::read_proxy_protocol;
use bytes::BytesMut;
use libfuzzer_sys::fuzz_target;
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};

struct EofTcpFixture {
    rt: Runtime,
    stream: TcpStream,
}

impl EofTcpFixture {
    fn new() -> Self {
        let rt = Builder::new_current_thread()
            .enable_io()
            .build()
            .expect("tokio current_thread runtime");
        // Keep one loopback TcpStream whose remote peer already sent FIN, so
        // complete headers parse purely from `buf` in memory while truncated
        // headers immediately hit EOF without blocking or socket churn.
        let stream = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("local_addr");
            let client = TcpStream::connect(addr).await.expect("connect");
            let (server, _) = listener.accept().await.expect("accept");
            drop(client);
            let _ = server.readable().await;
            server
        });
        Self { rt, stream }
    }
}

thread_local! {
    static FIXTURE: RefCell<EofTcpFixture> = RefCell::new(EofTcpFixture::new());
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 8192 {
        return;
    }
    let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 40000);
    FIXTURE.with(|cell| {
        let mut fx = cell.borrow_mut();
        let EofTcpFixture { rt, stream } = &mut *fx;
        let mut buf = BytesMut::from(data);
        let _ = rt.block_on(read_proxy_protocol(stream, peer, &mut buf));
    });
});
