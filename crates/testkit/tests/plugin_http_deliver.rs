//! `egress.http-deliver` / `egress.take-http-outcomes` against the REAL server
//! (not the host fake), driven through the `probe` guest's
//! `http deliver <policy> <url…>` / `http take` arms.
//!
//! Every case reaches the transport: a `TcpListener` on `127.0.0.1` plays the
//! endpoint, so the policy arithmetic (`attempts`, the 429 wait and the status
//! the outcome carries) is the host worker's own. No real host is ever
//! contacted.
//!
//! `<policy>` is the six-field `http-retry` record as
//! `max-attempts,on-rate-limit,on-server-error,backoff-ms,max-retry-wait-ms,
//! max-total-wait-ms`; the probe fixes the request timeout at the compiled
//! integrations' 15 s.
//!
//! The guest is built by `xtask gate`'s `plugins` step. A bare `cargo test`
//! does not build it, so these tests skip there, and
//! `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the skip into a failure.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use beichen_testkit::TestServer;

/// Whether the `probe` guest was built (see `plugin_api_uhc.rs`).
fn probe_wasm() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join("probe.wasm"))
        .find(|p| p.is_file())
}

/// Boot the `probe` profile and load the staged guest. `None` when the guest
/// is not built.
fn boot() -> Option<TestServer> {
    if probe_wasm().is_none() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p probe)"
        );
        eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
        return None;
    }
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    beichen_server::plugins::install(&mut srv.server);
    Some(srv)
}

/// One request the sink took.
struct Captured {
    method: String,
    path: String,
    body: String,
}

/// What one request of the sink answered. `status` may differ per attempt so a
/// 429-then-204 sequence can be served from one listener.
#[derive(Clone)]
struct Reply {
    status: u16,
    /// Extra response headers, `name:value` lines (`Retry-After` for the 429).
    headers: Vec<String>,
}

/// Answer every request from `replies` (cycled once the list ends, so a retry
/// beyond the scripted replies repeats the last one) and hand each request to
/// `tx`.
fn serve(listener: TcpListener, tx: Sender<Captured>, replies: Vec<Reply>) {
    std::thread::spawn(move || {
        let mut served = 0usize;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let tx = tx.clone();
            let reply = replies[served % replies.len()].clone();
            served += 1;
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let mut reader = BufReader::new(stream.try_clone().expect("clone the sink stream"));
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    return;
                }
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let t = line.trim();
                            if t.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = t.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_length = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
                let mut it = request_line.split_whitespace();
                let _ = tx.send(Captured {
                    method: it.next().unwrap_or("").to_string(),
                    path: it.next().unwrap_or("").to_string(),
                    body: String::from_utf8_lossy(&body).to_string(),
                });
                let reason = match reply.status {
                    204 => "No Content",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    _ => "ERR",
                };
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: 0\r\n",
                    reply.status, reason
                );
                for h in &reply.headers {
                    head.push_str(h);
                    head.push_str("\r\n");
                }
                head.push_str("Connection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes());
            });
        }
    });
}

impl Reply {
    fn new(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
        }
    }

    fn with_header(status: u16, name: &str, value: &str) -> Self {
        Self {
            status,
            headers: vec![format!("{name}: {value}")],
        }
    }
}

/// Start a sink; returns its base URL and the receiver every request lands on.
fn sink(replies: Vec<Reply>) -> (String, Receiver<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the sink");
    let addr = listener.local_addr().expect("the sink address");
    let (tx, rx) = channel();
    serve(listener, tx, replies);
    (format!("http://{addr}"), rx)
}

/// `probe http take`, parsed into `(count, rows)`; a row is
/// `tag:completed:attempts:status:rate:error:body`.
fn take(srv: &mut TestServer) -> (usize, Vec<String>) {
    let out = srv.cmd("probe http take");
    let count = out
        .split(" n=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("take answered its line: {out}"));
    let rows = out
        .split("outs=")
        .nth(1)
        .unwrap_or("")
        .split(";;")
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .collect();
    (count, rows)
}

/// Run `probe http take` until an outcome lands. The delivery runs on the
/// plugin's worker thread, not on the tick thread, so each round ticks once and
/// yields the CPU to that thread — no sleep; the deadline bounds a transport
/// that never answers plus the longest scripted 429 wait.
fn take_until_outcome(srv: &mut TestServer, timeout: Duration) -> (usize, Vec<String>) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let (count, rows) = take(srv);
        if count > 0 {
            return (count, rows);
        }
        srv.tick();
        std::thread::yield_now();
    }
    panic!("no http outcome arrived within {timeout:?}");
}

/// One row split into its fields: `(tag, completed, attempts, status, rate,
/// error, body)`.
fn row(row: &str) -> (String, String, String, String, String, String, String) {
    let f: Vec<&str> = row.splitn(7, ':').collect();
    assert_eq!(
        f.len(),
        7,
        "row tag:completed:attempts:status:rate:error:body: {row}"
    );
    (
        f[0].to_string(),
        f[1].to_string(),
        f[2].to_string(),
        f[3].to_string(),
        f[4].to_string(),
        f[5].to_string(),
        f[6].to_string(),
    )
}

/// A 204 answer: `completed = 1` (the request count on success), one attempt,
/// one POST at the sink, and the outcome is reported exactly once.
#[test]
fn a_successful_delivery_reports_completed_one() {
    let Some(mut srv) = boot() else { return };
    let (base, rx) = sink(vec![Reply::new(204)]);

    let out = srv.cmd(&format!("probe http deliver 1,0,0,0,0,0 {base}/hook"));
    assert!(
        out.contains("http=deliver tag="),
        "the delivery was queued: {out}"
    );

    let (count, rows) = take_until_outcome(&mut srv, Duration::from_secs(20));
    assert_eq!(count, 1, "exactly one outcome: {rows:?}");
    let (tag, completed, attempts, status, rate, error, body) = row(&rows[0]);
    assert_eq!(tag, "1", "the first delivery takes tag 1");
    assert_eq!(
        completed, "1",
        "`completed` is the request count on success"
    );
    assert_eq!(attempts, "1", "a 2xx uses one attempt");
    assert_eq!(status, "204", "the status is the reply's");
    assert_eq!(rate, "false", "a 2xx is not rate-limited");
    assert_eq!(error, "", "a reply has no transport error");
    assert_eq!(body, "", "the sink's empty body");

    let (count, rows) = take(&mut srv);
    assert_eq!(count, 0, "each outcome is reported exactly once: {rows:?}");

    let req = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the sink received the POST");
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/hook");
    assert_eq!(req.body, "", "the probe posts an empty body");
    assert!(rx.try_recv().is_err(), "one request is one POST");
}

/// A 500 with `on-server-error = false`: the policy's non-retrying arm stops
/// after one attempt and the outcome carries the status.
#[test]
fn a_server_error_without_the_policy_stops_after_one_attempt() {
    let Some(mut srv) = boot() else { return };
    let (base, rx) = sink(vec![Reply::new(500)]);

    let out = srv.cmd(&format!("probe http deliver 3,0,0,0,0,0 {base}/hook"));
    assert!(
        out.contains("http=deliver tag="),
        "the delivery was queued: {out}"
    );

    let (count, rows) = take_until_outcome(&mut srv, Duration::from_secs(20));
    assert_eq!(count, 1, "exactly one outcome: {rows:?}");
    let (_, completed, attempts, status, rate, _, _) = row(&rows[0]);
    assert_eq!(attempts, "1", "`on-server-error = false` retries nothing");
    assert_eq!(completed, "0", "the batch stopped at request index 0");
    assert_eq!(status, "500", "the outcome carries the failing status");
    assert_eq!(rate, "false", "a 500 is not a rate limit");

    // Nothing was retried: the sink saw the one request the policy allows.
    rx.recv_timeout(Duration::from_secs(10))
        .expect("the sink saw the POST");
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "no second attempt"
    );
}

/// A 429 with `Retry-After: 1` then a 204: two attempts, the wait inside
/// `max-total-wait-ms`, and the success outcome.
#[test]
fn a_rate_limited_request_waits_and_retries() {
    let Some(mut srv) = boot() else { return };
    let (base, rx) = sink(vec![
        Reply::with_header(429, "Retry-After", "1"),
        Reply::new(204),
    ]);

    let out = srv.cmd(&format!(
        "probe http deliver 3,1,0,0,10000,15000 {base}/hook"
    ));
    assert!(
        out.contains("http=deliver tag="),
        "the delivery was queued: {out}"
    );

    let (count, rows) = take_until_outcome(&mut srv, Duration::from_secs(20));
    assert_eq!(count, 1, "exactly one outcome: {rows:?}");
    let (_, completed, attempts, status, rate, _, _) = row(&rows[0]);
    assert_eq!(
        attempts, "2",
        "the 429 cost one attempt, the 204 the second"
    );
    assert_eq!(completed, "1", "both requests ran");
    assert_eq!(status, "204", "the final reply wins");
    assert_eq!(rate, "false", "the retry succeeded, so not rate-limited");

    let first = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the first attempt reached the sink");
    let second = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the retried attempt reached the sink");
    assert_eq!(first.path, "/hook");
    assert_eq!(second.path, "/hook");
    assert!(rx.try_recv().is_err(), "two attempts are two POSTs");
}

/// A non-http URL is refused before anything is queued — the guest-visible
/// `"url must be http or https"` contract text.
#[test]
fn a_non_http_url_is_refused() {
    let Some(mut srv) = boot() else { return };

    let out = srv.cmd("probe http deliver 1,0,0,0,0,0 ftp://example.invalid/hook");
    assert!(
        out.contains("http=deliver err:url must be http or https"),
        "the refusal text: {out}"
    );
    let (count, rows) = take(&mut srv);
    assert_eq!(count, 0, "nothing was queued: {rows:?}");
}

/// No URLs at all: the other pre-queue refusal, `"no requests"`.
#[test]
fn an_empty_batch_is_refused() {
    let Some(mut srv) = boot() else { return };

    let out = srv.cmd("probe http deliver 1,0,0,0,0,0");
    assert!(
        out.contains("http=deliver err:no requests"),
        "the refusal text: {out}"
    );
    let (count, rows) = take(&mut srv);
    assert_eq!(count, 0, "nothing was queued: {rows:?}");
}

/// Two requests run in order: both reach the sink and the success outcome
/// carries `completed = 2`.
#[test]
fn requests_run_in_order() {
    let Some(mut srv) = boot() else { return };
    let (base, rx) = sink(vec![Reply::new(204)]);

    let out = srv.cmd(&format!(
        "probe http deliver 1,0,0,0,0,0 {base}/one {base}/two"
    ));
    assert!(
        out.contains("http=deliver tag="),
        "the delivery was queued: {out}"
    );

    let (count, rows) = take_until_outcome(&mut srv, Duration::from_secs(20));
    assert_eq!(count, 1, "exactly one outcome: {rows:?}");
    let (_, completed, attempts, status, _, _, _) = row(&rows[0]);
    assert_eq!(completed, "2", "both requests completed");
    assert_eq!(attempts, "1", "each request used one attempt");
    assert_eq!(status, "204", "the last reply's status");

    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10))
            .expect("first")
            .path,
        "/one"
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10))
            .expect("second")
            .path,
        "/two"
    );
}

/// The allow-list: `PROBE_LISTED_ENV` (in the probe manifest's `[env] allow`)
/// answers whatever the process has, and an unlisted name answers `none`.
#[test]
fn env_var_answers_only_the_manifest_allow_list() {
    let Some(mut srv) = boot() else { return };
    // A developer's shell could carry either name; pin them so the two arms
    // are deterministic. `set_var` is `unsafe` from edition 2024 on.
    // SAFETY: this test is single-threaded at this point (the sink tests spawn
    // their own threads, but this one has none), so no other thread observes
    // the variable mid-write.
    unsafe {
        std::env::set_var("PROBE_LISTED_ENV", "probe-value");
        std::env::set_var("PROBE_UNLISTED_ENV", "secret-value");
    }

    let out = srv.cmd("probe http env PROBE_LISTED_ENV");
    assert!(
        out.contains("env=PROBE_LISTED_ENV=probe-value"),
        "a listed name answers its value: {out}"
    );
    let out = srv.cmd("probe http env PROBE_UNLISTED_ENV");
    assert!(
        out.contains("env=PROBE_UNLISTED_ENV=none"),
        "an unlisted name is none: {out}"
    );
}
