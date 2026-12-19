//! `egress.http-deliver`'s transport: one worker thread per plugin
//! (`plugin-http-<plugin>`) that runs a batch of HTTP requests in order
//! with a bounded retry policy, off the tick thread.
//!
//! The shape copies the integrations' `Worker` (`plugins/lib/minigame/src/
//! net.rs:139-215`): a bounded `sync_channel` in both directions — a full
//! job queue bounces the call back to the submitter (the guest's
//! `"delivery queue is full"`), a full results queue drops the outcome —
//! so a dead endpoint can never grow memory or stall the tick loop. The
//! tick thread only touches channels and plain data.
//!
//! `minreq` carries no TLS unless the crate's `tls` feature is on (the
//! Linux/production builds enable it; Windows dev builds leave it off,
//! since aws-lc-sys fails to link on windows-gnu). Without it an
//! `https://` URL degrades to a request error, never a crash.
//!
//! Egress policy (audit §3.4, S13): a guest is untrusted, so `send`
//! refuses requests whose destination is loopback, RFC1918, CGNAT
//! (`100.64.0.0/10`), link-local (incl. `169.254.169.254`), unspecified,
//! multicast, or IPv6 loopback/ULA/link-local — unless the plugin's
//! manifest lists the destination under `[egress] allow-hosts` (an IP,
//! CIDR or hostname suffix). Redirects are not followed, so the
//! pre-resolved destination is the only one the worker talks to, and the
//! reply body streams in with a hard cap (`send_lazy` + `MAX_BODY`), never
//! buffered whole before [`cap_body`].

use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::time::Duration;

/// Bound on queued deliveries and unclaimed outcomes (both directions of
/// the `egress.http-deliver` contract, `queue cap 64`).
const QUEUE_CAP: usize = 64;

/// The outcome's `body` cap (`egress.http-outcome`) — also the hard read
/// limit on the response stream. Matches [`MAX_REQUEST_BODY`] so snapshot
/// endpoints (> 64 KiB JSON) fit without truncation.
const MAX_BODY: usize = 512 * 1024;

/// Upper bounds a `http-deliver` call is clamped or refused against
/// (S13): a guest cannot park the worker for hours or queue a giant
/// batch.
const MAX_REQUESTS: usize = 32;
const MAX_ATTEMPTS: u32 = 8;
const MAX_TIMEOUT_SECS: u32 = 60;
const MAX_BACKOFF_MS: u32 = 30_000;
const MAX_WAIT_MS: u32 = 30_000;
const MAX_URL_LEN: usize = 4096;
const MAX_HEADERS_PER_REQUEST: usize = 32;
const MAX_REQUEST_BODY: usize = 512 * 1024;

/// `egress.http-post`'s whole-exchange timeout (the old curl worker's
/// `--max-time 15`).
pub const HTTP_POST_TIMEOUT_SECS: u32 = 15;

/// One outbound HTTP call of an `http-deliver` batch (the worker's own
/// spelling of `egress.http-request`, kept WIT-free so this module compiles
/// without `wasm-plugins`).
#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// Forwarded to the transport verbatim (e.g. `"GET"`, `"POST"`).
    pub method: String,
    /// Absolute `http`/`https` URL — `http_deliver` refuses anything else.
    pub url: String,
    /// Insertion order kept.
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// Whole-exchange timeout (connect included), seconds.
    pub timeout_secs: u32,
}

/// The retry policy `http-deliver` applies to every request of the batch
/// (`egress.http-retry`).
#[derive(Clone, Debug)]
pub struct HttpRetry {
    /// Attempts per request, `1..=max_attempts` (0 still runs one).
    pub max_attempts: u32,
    /// Whether a 429 retry waits `Retry-After` inside the bounds below.
    pub on_rate_limit: bool,
    /// Whether a transport error or a status ≥ 500 retries at all.
    pub on_server_error: bool,
    /// Sleep before a transport-error / ≥500 retry, milliseconds.
    pub backoff_ms: u32,
    /// Cap on one 429 wait, milliseconds.
    pub max_retry_wait_ms: u32,
    /// Total 429 wait one request tolerates before it stops rate-limited,
    /// milliseconds.
    pub max_total_wait_ms: u32,
}

/// The outcome of one `http-deliver`, reported once
/// (`egress.http-outcome`). `attempts`, `status`, `headers` and `body`
/// describe the last request's last reply; `status` is 0 on a transport
/// error, whose text sits in `transport_error`.
#[derive(Clone, Debug)]
pub struct HttpOutcome {
    /// The tag `deliver` returned.
    pub tag: u64,
    /// Index of the request the delivery stopped at; the request count on
    /// success.
    pub completed: u32,
    /// Attempts the last request consumed.
    pub attempts: u32,
    /// HTTP status of the last reply; 0 on transport error.
    pub status: u16,
    /// The delivery stopped on a 429 it could not retry.
    pub rate_limited: bool,
    /// Empty on a reply; the transport's error text otherwise.
    pub transport_error: String,
    /// The last reply's headers, lower-cased.
    pub headers: Vec<(String, String)>,
    /// The last reply's body, capped at [`MAX_BODY`].
    pub body: String,
}

/// One queued job: an `http-deliver` batch (`report: true`, the outcome
/// goes to the results queue) or a fire-and-forget `http-post` single
/// request (`report: false`, errors only warn on the worker).
struct HttpJob {
    tag: u64,
    requests: Vec<HttpRequest>,
    retry: HttpRetry,
    report: bool,
}

/// The last reply of one attempt.
enum Attempt {
    /// Transport error (`minreq` refused, DNS/egress policy refused;
    /// `status` stays 0).
    Error(String),
    /// A real reply arrived.
    Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
}

// ---------------------------------------------------------------------------
// Egress policy (S13): scheme allowlist, private-destination blocklist,
// manifest allow-hosts.
// ---------------------------------------------------------------------------

/// One `[egress] allow-hosts` entry: a hostname (suffix match on the URL
/// host) or an IP/CIDR (matches a resolved address).
#[derive(Clone, Debug)]
pub enum AllowEntry {
    /// Lowercase hostname or suffix: `example.com` allows `example.com`
    /// and `api.example.com`.
    Host(String),
    /// `addr/prefix`.
    Net { addr: IpAddr, prefix: u8 },
}

/// The destination a guest URL resolves to, parsed the way `minreq`'s
/// `HttpUrl::parse` reads it (host = chars until `:`/`/`/`?`, so a
/// bracketed `[::1]` is host `[` — which resolves nothing and dies as a
/// transport error, never an accidental bypass).
#[derive(Clone, Debug)]
pub struct UrlEndpoint {
    /// `true` for `https://` (scheme already filtered to http/https).
    pub https: bool,
    /// Lowercased host token (IPv6 literals keep their `[…]` brackets).
    pub host: String,
    /// Effective port (explicit, else the scheme default; an unparseable
    /// port keeps `minreq`'s implicit default).
    pub port: u16,
}

/// Parse `url`'s authority cleanly, rejecting control characters, whitespace,
/// userinfo (`@`), and fragment (`#`) delimiters inside the authority.
fn parse_endpoint(url: &str) -> Option<UrlEndpoint> {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace()) {
        return None;
    }
    let (rest, https, default_port) = if let Some(rest) = url.strip_prefix("http://") {
        (rest, false, 80u16)
    } else if let Some(rest) = url.strip_prefix("https://") {
        (rest, true, 443u16)
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    if authority.starts_with('[') {
        return Some(UrlEndpoint {
            https,
            host: authority.to_lowercase(),
            port: default_port,
        });
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => {
            let parsed_port = p.parse::<u16>().ok()?;
            if parsed_port == 0 {
                return None;
            }
            (h, parsed_port)
        }
        None => (authority, default_port),
    };
    if host.is_empty() {
        return None;
    }
    Some(UrlEndpoint {
        https,
        host: host.to_lowercase(),
        port,
    })
}

fn is_valid_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.'
                        | b'^' | b'_' | b'`' | b'|' | b'~'
                )
        })
}

fn is_valid_header_value(s: &str) -> bool {
    !s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

/// Parse one `allow-hosts` entry (`name`, `ip`, or `ip/prefix`); a bad
/// entry warns and drops so one manifest typo cannot open the door.
pub fn parse_allow_entry(entry: &str, plugin: &str) -> Option<AllowEntry> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    if let Some((addr, prefix)) = entry.split_once('/') {
        let ok = addr.parse::<IpAddr>().ok().and_then(|ip| {
            let bits = prefix.parse::<u8>().ok()?;
            let max = match ip {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            };
            (bits <= max).then_some(AllowEntry::Net { addr: ip, prefix: bits })
        });
        if let Some(entry) = ok {
            return Some(entry);
        }
    } else if let Ok(ip) = entry.parse::<IpAddr>() {
        return Some(AllowEntry::Net {
            addr: ip,
            prefix: match ip {
                IpAddr::V4(_) => 32,
                IpAddr::V6(_) => 128,
            },
        });
    } else {
        // Hostname: conservative charset so a garbage entry cannot
        // suffix-match against an unrelated name.
        if entry.len() <= 253
            && entry
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
        {
            return Some(AllowEntry::Host(entry.to_lowercase()));
        }
    }
    tracing::warn!("[{plugin}] [egress] allow-hosts entry {entry:?} ignored — not an IP, CIDR or hostname");
    None
}

/// Does `entry` cover `endpoint`/`ip`? A `Host` entry answers only for the
/// URL's hostname (a literal IP in the URL never matches a hostname), a
/// `Net` entry only for resolved addresses.
fn allow_matches(entry: &AllowEntry, endpoint: &UrlEndpoint, ip: IpAddr) -> bool {
    match entry {
        AllowEntry::Host(host) => {
            endpoint.host == *host || endpoint.host.ends_with(&format!(".{host}"))
        }
        AllowEntry::Net { addr, prefix } => match (addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(t)) => {
                let mask = if *prefix == 0 {
                    0
                } else {
                    u32::MAX.checked_shl(32 - u32::from(*prefix)).unwrap_or(0)
                };
                (u32::from(*a) & mask) == (u32::from(t) & mask)
            }
            (IpAddr::V6(a), IpAddr::V6(t)) => {
                let mask = if *prefix == 0 {
                    0
                } else {
                    u128::MAX.checked_shl(128 - u32::from(*prefix)).unwrap_or(0)
                };
                (u128::from(*a) & mask) == (u128::from(t) & mask)
            }
            _ => false,
        },
    }
}

/// An address a guest's request may never reach unless the manifest
/// allows it: loopback, RFC1918, CGNAT/Tailnet `100.64.0.0/10`, link-local
/// (`169.254.0.0/16` incl. the cloud metadata `169.254.169.254`),
/// unspecified, multicast, and the IPv6 loopback/ULA/link-local/unspecified
/// space — plus the IPv4-mapped/compatible forms (`::ffff:a.b.c.d`,
/// `::a.b.c.d`).
pub(crate) fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_forbidden_v4(v4);
            }
            let s = v6.segments();
            v6.is_loopback() // ::1
                || v6.is_unspecified() // ::
                || v6.is_unique_local() // fc00::/7
                || v6.is_unicast_link_local() // fe80::/10
                || v6.is_multicast() // ff00::/8
                || s[0] & 0xffc0 == 0xfe80 // belt-and-braces link-local
                || (s[0] == 0x2001 && s[1] == 0x0db8) // 2001:db8::/32 docs
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0]) // NAT64 64:ff9b::/96
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001) // NAT64 local 64:ff9b:1::/48
                || s[0] == 0x2002 // 6to4 2002::/16
                || (s[0] == 0x2001 && s[1] == 0x0000) // Teredo 2001::/32
                || (s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000) // Benchmarking 2001:2::/48
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) // Discard 100::/64
                || s[0] & 0xff00 == 0xff00 // any multicast form
        }
    }
}

/// The IPv4 half of [`is_forbidden_ip`].
fn is_forbidden_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback() // 127.0.0.0/8
        || ip.is_private() // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local() // 169.254.0.0/16 (metadata)
        || ip.is_unspecified() // 0.0.0.0
        || ip.is_broadcast() // 255.255.255.255
        || ip.is_multicast() // 224.0.0.0/4
        || o[0] == 0 // 0.0.0.0/8 "this" network
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT/tailnet
        || (o[0] == 192 && o[1] == 0 && o[2] == 0 && o[3] < 24) // 192.0.0.0/29 IETF
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmark net
        || o[0] >= 240 // 240.0.0.0/4 reserved
}

/// The syntactic half of [`check_url`] — runs on the tick thread before a
/// job is queued: scheme, length, parse, and a literal-IP blocklist check.
/// DNS-dependent checks run in `send` on the worker.
pub fn check_url(url: &str, allow: &[AllowEntry]) -> Result<(), String> {
    if url.len() > MAX_URL_LEN {
        return Err("url too long".to_string());
    }
    let Some(endpoint) = parse_endpoint(url) else {
        return Err("url must be http or https".to_string());
    };
    // `minreq` cannot reach a bracketed IPv6 literal (its host split stops
    // at the first `:`), so such a URL is refused here instead of being left
    // to fail as a DNS error.
    if endpoint.host.starts_with('[') {
        return Err("ipv6 literal hosts are not supported".to_string());
    }
    let literal = endpoint.host.parse::<IpAddr>().ok();
    if let Some(ip) = literal {
        if is_forbidden_ip(ip)
            && !allow
                .iter()
                .any(|e| allow_matches(e, &endpoint, ip))
        {
            return Err(format!("destination {ip} is not an allowed egress target"));
        }
    }
    Ok(())
}

/// Full destination check on the worker: [`check_url`] plus DNS. Every
/// resolved address must pass (or be allowed) — approving one address and
/// letting `minreq` connect to another would leave the SSRF door open.
/// Returns the parsed endpoint and first validated IPv4 `SocketAddr` (if any)
/// for plain-HTTP IP pinning against DNS rebinding.
fn check_url_resolved(
    url: &str,
    allow: &[AllowEntry],
) -> Result<(UrlEndpoint, Option<std::net::SocketAddr>), String> {
    check_url(url, allow)?;
    let Some(endpoint) = parse_endpoint(url) else {
        return Err("url must be http or https".to_string());
    };
    let addrs = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|e| format!("dns: {e}"))?;
    let mut any = false;
    let mut pinned_v4 = None;
    for sock in addrs {
        any = true;
        let ip = sock.ip();
        if is_forbidden_ip(ip) && !allow.iter().any(|e| allow_matches(e, &endpoint, ip)) {
            return Err(format!(
                "destination {ip} ({}) is not an allowed egress target",
                endpoint.host
            ));
        }
        if pinned_v4.is_none() && sock.is_ipv4() {
            pinned_v4 = Some(sock);
        }
    }
    if any {
        Ok((endpoint, pinned_v4))
    } else {
        Err("dns: no addresses".to_string())
    }
}

/// Rewrite an `http://host[:port]/...` URL to connect directly to the pinned
/// validated IPv4 address while preserving the path/query.
fn pin_http_url_to_v4(url: &str, pinned: std::net::SocketAddr) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    let cut = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let suffix = &rest[cut..];
    Some(format!("http://{pinned}{suffix}"))
}

/// Bound one `http-deliver` call (S13): the batch and each request body,
/// headers and URL are refused when over cap; numeric fields are clamped
/// rather than refused so a loose guest policy still delivers.
pub fn bound_batch(requests: &mut Vec<HttpRequest>, retry: &mut HttpRetry) -> Result<(), String> {
    if requests.is_empty() {
        return Err("no requests".to_string());
    }
    if requests.len() > MAX_REQUESTS {
        return Err(format!("too many requests (max {MAX_REQUESTS})"));
    }
    for req in requests.iter_mut() {
        if !is_valid_http_token(&req.method) {
            return Err("invalid http method".to_string());
        }
        if req.headers.len() > MAX_HEADERS_PER_REQUEST {
            req.headers.truncate(MAX_HEADERS_PER_REQUEST);
        }
        for (k, v) in &req.headers {
            if !is_valid_http_token(k) || !is_valid_header_value(v) {
                return Err("invalid http header".to_string());
            }
        }
        if let Some(body) = &req.body
            && body.len() > MAX_REQUEST_BODY
        {
            return Err("request body too large".to_string());
        }
        req.timeout_secs = req.timeout_secs.clamp(1, MAX_TIMEOUT_SECS);
    }
    retry.max_attempts = retry.max_attempts.clamp(1, MAX_ATTEMPTS);
    retry.backoff_ms = retry.backoff_ms.min(MAX_BACKOFF_MS);
    retry.max_retry_wait_ms = retry.max_retry_wait_ms.min(MAX_WAIT_MS);
    retry.max_total_wait_ms = retry.max_total_wait_ms.min(MAX_WAIT_MS);
    Ok(())
}

// ---------------------------------------------------------------------------
// The exchange
// ---------------------------------------------------------------------------

/// One blocking HTTP exchange — runs on the worker thread only. The URL's
/// destination is validated first (private addresses refused unless
/// allow-listed), redirects are off so the validated hop is the only hop,
/// and the body streams in under [`MAX_BODY`].
fn send(req: &HttpRequest, allow: &[AllowEntry]) -> Attempt {
    if !is_valid_http_token(&req.method) {
        return Attempt::Error("invalid http method".to_string());
    }
    for (k, v) in &req.headers {
        if !is_valid_http_token(k) || !is_valid_header_value(v) {
            return Attempt::Error("invalid http header".to_string());
        }
    }
    let (endpoint, pinned_v4) = match check_url_resolved(&req.url, allow) {
        Ok(res) => res,
        Err(e) => return Attempt::Error(e),
    };
    let method = match req.method.as_str() {
        "GET" => minreq::Method::Get,
        "HEAD" => minreq::Method::Head,
        "POST" => minreq::Method::Post,
        "PUT" => minreq::Method::Put,
        "DELETE" => minreq::Method::Delete,
        "CONNECT" => minreq::Method::Connect,
        "OPTIONS" => minreq::Method::Options,
        "TRACE" => minreq::Method::Trace,
        "PATCH" => minreq::Method::Patch,
        other => minreq::Method::Custom(other.to_string()),
    };
    let (connect_url, pinned_host_header) = if !endpoint.https {
        if let Some(sock) = pinned_v4 {
            let rewritten = pin_http_url_to_v4(&req.url, sock).unwrap_or_else(|| req.url.clone());
            let host_hdr = if endpoint.port == 80 {
                endpoint.host.clone()
            } else {
                format!("{}:{}", endpoint.host, endpoint.port)
            };
            (rewritten, Some(host_hdr))
        } else {
            (req.url.clone(), None)
        }
    } else {
        (req.url.clone(), None)
    };
    if endpoint.https {
        beichen_net::install_default_crypto_provider();
    }
    let mut r = minreq::Request::new(method, connect_url)
        .with_timeout(u64::from(req.timeout_secs).max(1))
        // Never follow: the pre-validated hop is the only permitted one.
        .with_follow_redirects(false);
    let has_host_header = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if let Some(host_hdr) = pinned_host_header
        && !has_host_header
    {
        r = r.with_header("Host", host_hdr);
    }
    for (k, v) in &req.headers {
        r = r.with_header(k, v);
    }
    if let Some(body) = &req.body {
        r = r.with_body(body.clone());
    }
    let mut resp = match r.send_lazy() {
        Ok(resp) => resp,
        Err(e) => return Attempt::Error(e.to_string()),
    };
    let status = resp.status_code;
    let headers: Vec<(String, String)> = resp
        .headers
        .iter()
        .map(|(k, v)| (k.to_lowercase(), v.clone()))
        .collect();
    // Skip body reading for responses that must not carry a body (RFC 9110
    // §6.3 / §6.4 / §15.3.5 / §15.4.5, matching `minreq::Response::create`):
    // `send_lazy()` otherwise loops in `EndOnClose` until socket timeout on
    // keep-alive `204 No Content` replies (e.g. Discord webhooks).
    let no_body = status == 204
        || status == 304
        || (100..200).contains(&status)
        || req.method.eq_ignore_ascii_case("HEAD");
    let mut body = Vec::new();
    if !no_body {
        // Stream the body with a hard cap instead of buffering the whole
        // response: a hostile endpoint cannot grow this beyond MAX_BODY + a
        // one-byte probe.
        body.reserve(4096);
        let mut buf = [0u8; 8192];
        loop {
            use std::io::Read as _;
            match resp.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    body.extend_from_slice(&buf[..n]);
                    if body.len() > MAX_BODY {
                        body.truncate(MAX_BODY);
                        break;
                    }
                }
                Err(e) => return Attempt::Error(e.to_string()),
            }
        }
    }
    Attempt::Reply {
        status,
        headers,
        body: cap_body(&String::from_utf8_lossy(&body)),
    }
}

/// `body` capped at [`MAX_BODY`] on a char boundary.
fn cap_body(body: &str) -> String {
    if body.len() <= MAX_BODY {
        return body.to_string();
    }
    let mut end = MAX_BODY;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body[..end].to_string()
}

/// `Retry-After` seconds → the wait for this 429 (`min(value or 1 s,
/// max_retry_wait_ms)`). Malformed or absent means 1 s; a fractional
/// header value rounds to the next millisecond.
fn rate_limit_wait_ms(headers: &[(String, String)], retry: &HttpRetry) -> u64 {
    let seconds = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, v)| v.trim().parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(1.0);
    ((seconds * 1000.0).ceil() as u64).min(u64::from(retry.max_retry_wait_ms))
}

/// Run one request of the batch under `retry`. Returns
/// `(attempts_used, last_reply)`; the caller decides whether the run
/// stopped the batch.
fn run_request(req: &HttpRequest, retry: &HttpRetry, allow: &[AllowEntry]) -> (u32, Attempt) {
    let max_attempts = retry.max_attempts.max(1);
    let mut waited_ms = 0u64;
    let mut attempt = 1u32;
    loop {
        match send(req, allow) {
            // 2xx → the request is done, the batch moves on.
            done @ Attempt::Reply { status, .. } if (200..300).contains(&status) => {
                return (attempt, done);
            }
            // Transport error or ≥500 with `on-server-error` and attempts
            // left → sleep `backoff-ms`, retry.
            Attempt::Error(e) => {
                if retry.on_server_error && attempt < max_attempts {
                    std::thread::sleep(Duration::from_millis(u64::from(retry.backoff_ms)));
                    attempt += 1;
                    continue;
                }
                return (attempt, Attempt::Error(e));
            }
            Attempt::Reply { status, .. }
                if status >= 500 && retry.on_server_error && attempt < max_attempts =>
            {
                std::thread::sleep(Duration::from_millis(u64::from(retry.backoff_ms)));
                attempt += 1;
                continue;
            }
            Attempt::Reply {
                status,
                headers,
                body,
            } if status == 429 && retry.on_rate_limit => {
                let wait = rate_limit_wait_ms(&headers, retry);
                if attempt < max_attempts && waited_ms + wait <= u64::from(retry.max_total_wait_ms)
                {
                    waited_ms += wait;
                    std::thread::sleep(Duration::from_millis(wait));
                    attempt += 1;
                    continue;
                }
                return (
                    attempt,
                    Attempt::Reply {
                        status,
                        headers,
                        body,
                    },
                );
            }
            // Anything else (non-2xx without a retrying arm) stops.
            done @ Attempt::Reply { .. } => return (attempt, done),
        }
    }
}

/// Run the batch in order; exactly one outcome per job.
fn deliver(job: HttpJob, allow: &[AllowEntry]) -> HttpOutcome {
    let HttpJob {
        tag,
        requests,
        retry,
        report: _,
    } = job;
    let count = requests.len() as u32;
    let mut outcome = HttpOutcome {
        tag,
        completed: 0,
        attempts: 0,
        status: 0,
        rate_limited: false,
        transport_error: String::new(),
        headers: Vec::new(),
        body: String::new(),
    };
    for (index, req) in requests.iter().enumerate() {
        outcome.completed = index as u32;
        let (attempts, last) = run_request(req, &retry, allow);
        outcome.attempts = attempts;
        match last {
            Attempt::Error(e) => {
                outcome.status = 0;
                outcome.headers = Vec::new();
                outcome.body = String::new();
                outcome.transport_error = e;
                return outcome;
            }
            Attempt::Reply {
                status,
                headers,
                body,
            } => {
                outcome.status = status;
                outcome.rate_limited = status == 429;
                outcome.transport_error = String::new();
                outcome.headers = headers;
                outcome.body = body;
                if !(200..300).contains(&status) {
                    return outcome;
                }
            }
        }
    }
    outcome.completed = count;
    outcome.rate_limited = false;
    outcome
}

/// One plugin's `http-deliver` worker (egress contract): the thread starts
/// on the first delivery so a plugin that never delivers owns no thread;
/// dropping it ends the worker thread.
pub struct HttpEgress {
    name: String,
    tx: SyncSender<HttpJob>,
    rx: Receiver<HttpOutcome>,
    next_tag: AtomicU64,
    /// Dropped-outcome counter (results queue full) — surfaced for the
    /// warn log.
    dropped: Arc<AtomicU64>,
}

impl HttpEgress {
    /// Spawn the `plugin-http-<plugin>` worker thread, carrying the
    /// manifest's `[egress] allow-hosts` (already parsed).
    pub fn start(plugin: &str, allow: Vec<AllowEntry>) -> Self {
        let name = format!("plugin-http-{plugin}");
        let (job_tx, job_rx) = sync_channel::<HttpJob>(QUEUE_CAP);
        let (out_tx, out_rx) = sync_channel::<HttpOutcome>(QUEUE_CAP);
        let dropped = Arc::new(AtomicU64::new(0));
        let dropped_thread = Arc::clone(&dropped);
        let log_name = name.clone();
        if let Err(e) = std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                // A full results queue means the owner stopped draining —
                // drop rather than block the worker.
                while let Ok(job) = job_rx.recv() {
                    let report = job.report;
                    let outcome = deliver(job, &allow);
                    if report {
                        if out_tx.try_send(outcome).is_err() {
                            dropped_thread.fetch_add(1, Ordering::Relaxed);
                        }
                    } else if !outcome.transport_error.is_empty() {
                        // Fire-and-forget `http-post`: no outcome channel,
                        // so a failure's only trace is this WARN (the old
                        // curl worker's `tracing::warn!` shape).
                        tracing::warn!("{log_name}: http-post failed: {}", outcome.transport_error);
                    }
                }
            })
        {
            tracing::error!("failed to spawn plugin http egress worker {name}: {e}");
        }
        Self {
            name,
            tx: job_tx,
            rx: out_rx,
            next_tag: AtomicU64::new(1),
            dropped,
        }
    }

    /// Queue the batch; `Err("delivery queue is full")` when the bounded
    /// queue is full or the worker is gone.
    pub fn deliver(&self, requests: Vec<HttpRequest>, retry: HttpRetry) -> Result<u64, String> {
        let tag = self.next_tag.fetch_add(1, Ordering::Relaxed);
        match self.tx.try_send(HttpJob {
            tag,
            requests,
            retry,
            report: true,
        }) {
            Ok(()) => Ok(tag),
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    "{}: http queue full — delivery dropped (bounded queue)",
                    self.name
                );
                Err("delivery queue is full".to_string())
            }
            Err(TrySendError::Disconnected(_)) => Err("delivery queue is full".to_string()),
        }
    }

    /// Queue one fire-and-forget POST (`egress.http-post`): no tag, no
    /// outcome — a transport failure only warns on the worker. Returns
    /// whether the bounded queue accepted it.
    pub fn post(&self, req: HttpRequest) -> bool {
        self.tx
            .try_send(HttpJob {
                tag: 0,
                requests: vec![req],
                retry: HttpRetry {
                    max_attempts: 1,
                    on_rate_limit: false,
                    on_server_error: false,
                    backoff_ms: 0,
                    max_retry_wait_ms: 0,
                    max_total_wait_ms: 0,
                },
                report: false,
            })
            .is_ok()
    }

    /// Drain every finished outcome (`take-http-outcomes`), O(completed)
    /// and zero syscalls when empty.
    pub fn drain(&self) -> Vec<HttpOutcome> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(o) => out.push(o),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(url: &str) -> HttpRequest {
        HttpRequest {
            method: "POST".to_string(),
            url: url.to_string(),
            headers: Vec::new(),
            body: None,
            timeout_secs: 5,
        }
    }

    fn retry() -> HttpRetry {
        HttpRetry {
            max_attempts: 1,
            on_rate_limit: false,
            on_server_error: false,
            backoff_ms: 0,
            max_retry_wait_ms: 0,
            max_total_wait_ms: 0,
        }
    }

    /// S13 — a guest URL naming a private/loopback address is refused at
    /// the door, for every IPv4 family the blocklist covers.
    #[test]
    fn check_url_refuses_private_literal_ips() {
        for url in [
            "http://127.0.0.1/hook",
            "http://127.0.0.1:25575/hook",
            "http://10.0.0.4/x",
            "http://172.16.5.5/x",
            "http://192.168.1.1/x",
            "http://169.254.169.254/latest/meta-data", // cloud metadata
            "http://100.64.1.2/x",                     // CGNAT / tailnet
            "http://0.0.0.0/x",
            "http://224.0.0.1/x",
            "http://[::1]/x",
            "http://[fd00::1]/x",  // ULA
            "http://[fe80::1]/x",  // link-local
            "http://[::ffff:10.0.0.4]/x", // v4-mapped
            "http://[::ffff:169.254.169.254]/x",
        ] {
            let Err(e) = check_url(url, &[]) else {
                panic!("{url} should be refused");
            };
            assert!(e.contains("egress") || e.contains("ipv6"), "{url}: {e}");
        }
    }

    /// S13 — public-looking literals and schemes survive the door check;
    /// non-http(s) schemes and empty hosts are refused.
    #[test]
    fn check_url_passes_public_and_refuses_other_schemes() {
        assert!(check_url("http://8.8.8.8/x", &[]).is_ok());
        assert!(check_url("https://discord.com/api/webhooks/1", &[]).is_ok());
        assert!(check_url("http://example.com/x", &[]).is_ok());
        for url in [
            "file:///etc/passwd",
            "gopher://x/",
            "ftp://x/y",
            "http://",
            "http:///x",
            "not-a-url",
        ] {
            assert!(check_url(url, &[]).is_err(), "{url} should be refused");
        }
    }

    /// S13 — an allow-hosts entry re-admits exactly what it names: a CIDR
    /// covers the literal, a hostname only the hostname form.
    #[test]
    fn allow_hosts_re_admit_named_destinations() {
        let allow = vec![
            AllowEntry::Net {
                addr: IpAddr::V4(Ipv4Addr::new(100, 64, 10, 20)),
                prefix: 32,
            },
            AllowEntry::Net {
                addr: IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0)),
                prefix: 8,
            },
            AllowEntry::Host("internal.example".to_string()),
        ];
        assert!(check_url("http://127.0.0.1:9999/hook", &allow).is_ok());
        assert!(check_url("http://100.64.10.20/p", &allow).is_ok());
        // The hostname entry does not cover an IP literal, the CIDRs do
        // not cover other private space.
        assert!(check_url("http://10.0.0.4/x", &allow).is_err());
        assert!(check_url("http://172.16.0.9/x", &allow).is_err());
    }
    /// A hostname entry matches the host and its subdomains, case-folded —
    /// `evilinternal.lan` is not inside `.internal.lan`.
    #[test]
    fn allow_host_suffix_matching() {
        let entry = AllowEntry::Host("internal.lan".to_string());
        assert!(allow_matches(
            &entry,
            &parse_endpoint("http://internal.lan/x").unwrap(),
            "8.8.8.8".parse().unwrap()
        ));
        assert!(allow_matches(
            &entry,
            &parse_endpoint("http://sub.internal.lan/x").unwrap(),
            "8.8.8.8".parse().unwrap()
        ));
        assert!(!allow_matches(
            &entry,
            &parse_endpoint("http://evilinternal.lan/x").unwrap(),
            "8.8.8.8".parse().unwrap()
        ));
    }

    /// S13 — batch bounds: oversized batches, URLs and bodies are refused;
    /// numeric fields clamp instead of failing the delivery.
    #[test]
    fn bound_batch_refuses_and_clamps() {
        // 33 requests → refusal.
        let mut many: Vec<HttpRequest> =
            (0..MAX_REQUESTS + 1).map(|_| req("http://8.8.8.8/x")).collect();
        let mut r = retry();
        assert!(bound_batch(&mut many, &mut r).is_err());
        // Empty → the contract refusal.
        let mut none = Vec::new();
        assert_eq!(bound_batch(&mut none, &mut r), Err("no requests".to_string()));
        // Oversized body → refusal.
        let mut one = vec![req("http://8.8.8.8/x")];
        one[0].body = Some("x".repeat(MAX_REQUEST_BODY + 1));
        assert!(bound_batch(&mut one, &mut r).is_err());
        // Numeric clamping: huge retry values become the caps.
        let mut ok = vec![req("http://8.8.8.8/x")];
        ok[0].timeout_secs = 3600;
        let mut loose = HttpRetry {
            max_attempts: u32::MAX,
            on_rate_limit: true,
            on_server_error: true,
            backoff_ms: u32::MAX,
            max_retry_wait_ms: u32::MAX,
            max_total_wait_ms: u32::MAX,
        };
        bound_batch(&mut ok, &mut loose).unwrap();
        assert_eq!(ok[0].timeout_secs, MAX_TIMEOUT_SECS);
        assert_eq!(loose.max_attempts, MAX_ATTEMPTS);
        assert_eq!(loose.backoff_ms, MAX_BACKOFF_MS);
        assert_eq!(loose.max_retry_wait_ms, MAX_WAIT_MS);
        assert_eq!(loose.max_total_wait_ms, MAX_WAIT_MS);
    }

    #[test]
    fn cap_body_allows_large_snapshots_and_truncates_on_char_boundary() {
        let snapshot = "a".repeat(100 * 1024);
        assert_eq!(cap_body(&snapshot).len(), 100 * 1024);

        let mut multibyte = "a".repeat(MAX_BODY - 1);
        multibyte.push('é'); // 2 bytes, straddles MAX_BODY
        let capped = cap_body(&multibyte);
        assert_eq!(capped.len(), MAX_BODY - 1);
        assert!(!capped.ends_with('é'));
    }

    /// The resolved check refuses a literal private IP at `send` time too
    /// (defence in depth: `send` never trusts an earlier check).
    #[test]
    fn send_refuses_private_before_connecting() {
        match send(&req("http://169.254.169.254/latest/meta-data"), &[]) {
            Attempt::Error(e) => assert!(e.contains("egress"), "{e}"),
            Attempt::Reply { status, .. } => panic!("reply {status} to a refused URL"),
        }
        match send(&req("http://10.1.2.3/x"), &[]) {
            Attempt::Error(e) => assert!(e.contains("egress"), "{e}"),
            Attempt::Reply { status, .. } => panic!("reply {status} to a refused URL"),
        }
    }

    #[test]
    fn send_returns_immediately_on_keep_alive_204_no_content() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::time::Instant;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut req_buf = Vec::new();
            let mut chunk = [0u8; 256];
            loop {
                let n = stream.read(&mut chunk).expect("read request");
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&chunk[..n]);
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: keep-alive\r\n\r\n")
                .expect("write 204");
            stream.flush().expect("flush 204");
            // Keep the socket open until the client returns (or 3 s passes) to
            // catch any accidental `EndOnClose` body read loop.
            let _ = done_rx.recv_timeout(Duration::from_secs(3));
        });

        let allow = vec![AllowEntry::Net {
            addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            prefix: 32,
        }];
        let mut r = req(&format!("http://{addr}/webhook"));
        r.timeout_secs = 3;
        let start = Instant::now();
        let reply = send(&r, &allow);
        let elapsed = start.elapsed();
        let _ = done_tx.send(());
        server.join().expect("server thread");

        assert!(
            elapsed < Duration::from_secs(1),
            "204 keep-alive took {elapsed:?}, expected < 1s"
        );
        match reply {
            Attempt::Reply { status, body, .. } => {
                assert_eq!(status, 204);
                assert_eq!(body, "");
            }
            Attempt::Error(e) => panic!("expected 204 reply, got error: {e}"),
        }
    }
}
