//! Lightweight zero-dependency Prometheus `/metrics` HTTP endpoint with bounded concurrency and timeouts.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::state::ProxyState;

const MAX_CONCURRENT_METRICS_CONNS: usize = 32;
const MAX_HTTP_HEADER_BYTES: usize = 4096;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

pub async fn serve_metrics(bind: String, state: Arc<ProxyState>) {
    let listener = match TcpListener::bind(&bind).await {
        Ok(l) => {
            tracing::info!(bind = %bind, "Prometheus /metrics server listening");
            l
        }
        Err(e) => {
            tracing::error!(bind = %bind, err = %e, "failed to bind /metrics listener");
            return;
        }
    };

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_METRICS_CONNS));

    loop {
        let Ok((mut sock, _)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = sem.clone().try_acquire_owned() else {
            let _ = tokio::time::timeout(
                Duration::from_millis(200),
                sock.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ),
            )
            .await;
            continue;
        };
        let st = state.clone();
        tokio::spawn(async move {
            let _permit = permit;
            handle_metrics_conn(&mut sock, &st).await;
        });
    }
}

async fn handle_metrics_conn(sock: &mut tokio::net::TcpStream, st: &ProxyState) {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut req = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        match tokio::time::timeout(rem, sock.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                if req.len() + n > MAX_HTTP_HEADER_BYTES {
                    let _ = tokio::time::timeout(
                        IO_TIMEOUT,
                        sock.write_all(
                            b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        ),
                    )
                    .await;
                    return;
                }
                req.extend_from_slice(&chunk[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n")
                    || req.windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => return,
        }
    }
    if req.is_empty() {
        return;
    }

    let req_str = String::from_utf8_lossy(&req);
    let first_line = req_str.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/");

    if method != "GET" {
        let _ = tokio::time::timeout(
            IO_TIMEOUT,
            sock.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        )
        .await;
        return;
    }
    if path != "/metrics" && path != "/" {
        let _ = tokio::time::timeout(
            IO_TIMEOUT,
            sock.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        )
        .await;
        return;
    }

    let body = st.metrics.render_prometheus(
        st.player_count(),
        st.firewall.active_connections(),
        st.firewall.rejected_total(),
    );
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = tokio::time::timeout(IO_TIMEOUT, sock.write_all(resp.as_bytes())).await;
}
