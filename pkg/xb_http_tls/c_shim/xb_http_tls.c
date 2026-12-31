/* SPDX-License-Identifier: MIT
 *
 * xb_http_tls.c — clean AWS-LC TLS 1.2/1.3 HTTPS client shim for XBeichen.
 *
 * Capabilities:
 *   - GET: exact lowercase `https://piston-meta.mojang.com[:443]/...` and
 *     `https://piston-data.mojang.com[:443]/...` only (manifest + 64,187,408-byte
 *     server jar).  Synchronous off-tick call returning an opaque handle so the
 *     Blood wrapper allocates the exact body size once.
 *   - POST: exact lowercase `https://discord.com[:443]/...` and
 *     `https://discordapp.com[:443]/...` only, executed on a single lazy
 *     process-local bounded FIFO pthread.  `submit` copies bounded inputs and
 *     never blocks on network, DNS, or queue capacity.  An explicit
 *     `loopback_port > 0` redirects ONLY already-validated Discord TCP
 *     connections to `127.0.0.1:loopback_port` while keeping the original SNI,
 *     certificate hostname verification, HTTP `Host`, and path intact.
 *
 * Security invariants:
 *   - TLS 1.2 minimum, TLS 1.3 maximum, SSL_VERIFY_PEER, no compression.
 *   - System CA trust via SSL_CTX_set_default_verify_paths, or strict
 *     SSL_CERT_FILE-only loading when SSL_CERT_FILE is set and non-empty
 *     (fail-closed, zero fallback trust), or strict SSL_CERT_DIR-only loading
 *     when SSL_CERT_DIR is set and non-empty (fail-closed, zero fallback).
 *   - Strict SNI, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS |
 *     X509_CHECK_FLAG_NEVER_CHECK_SUBJECT, SSL_set1_host,
 *     SSL_get_verify_result == X509_V_OK, and non-NULL peer certificate.
 *   - Bounded DNS (detached capped helper pool, never SIGALRM), bounded TCP
 *     connect, bounded handshake, idle and overall monotonic deadlines.
 *   - Strict HTTP/1.1 CRLF framing, RFC 9112 smuggling checks, chunked decoding,
 *     and TLS close_notify check on close-delimited bodies.
 *   - Per-thread SIGPIPE masking + pending cleanup (never mutates process
 *     signal handlers).
 *   - Never logs URLs, paths (which may hold webhook tokens), headers, bodies,
 *     or credentials.  Sensitive buffers are cleansed with OPENSSL_cleanse.
 */

#if !defined(_WIN32)
#define _POSIX_C_SOURCE 200809L
#endif

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <wincrypt.h>
/* Clear WinCrypt macros that collide with AWS-LC type names. */
#undef X509_NAME
#undef X509_EXTENSIONS
#undef PKCS7_SIGNER_INFO
#undef OCSP_REQUEST
#undef OCSP_RESPONSE
#include <process.h>
#endif

#include <openssl/base.h>
#ifndef OPENSSL_IS_AWSLC
#error "xb_http_tls.c requires AWS-LC headers"
#endif
#ifndef BORINGSSL_PREFIX
#error "xb_http_tls.c requires symbol-prefixed AWS-LC headers"
#endif
#if !defined(AWSLC_API_VERSION) || AWSLC_API_VERSION < 38
#error "xb_http_tls.c requires AWS-LC API version >= 38"
#endif
#ifdef OPENSSL_NO_THREADS
#error "xb_http_tls.c requires threaded AWS-LC"
#endif

#include <openssl/bio.h>
#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/mem.h>
#include <openssl/ssl.h>
#include <openssl/tls1.h>
#include <openssl/x509.h>
#include <openssl/x509_vfy.h>
#include <openssl/x509v3.h>

#ifdef _WIN32
#include <errno.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define strcasecmp _stricmp
#define strncasecmp _strnicmp

typedef SOCKET xb_sock_t;
#define XB_INVALID_SOCK INVALID_SOCKET
#define xb_sock_valid(s) ((s) != INVALID_SOCKET)
#define xb_sock_close(s) closesocket(s)

typedef SRWLOCK xb_mutex_t;
#define XB_MUTEX_INITIALIZER SRWLOCK_INIT
typedef CONDITION_VARIABLE xb_cond_t;
typedef HANDLE xb_thread_t;

static void xb_mutex_lock(xb_mutex_t *mu) {
    AcquireSRWLockExclusive(mu);
}

static void xb_mutex_unlock(xb_mutex_t *mu) {
    ReleaseSRWLockExclusive(mu);
}

static void xb_cond_signal(xb_cond_t *cond) {
    WakeConditionVariable(cond);
}

static void xb_cond_broadcast(xb_cond_t *cond) {
    WakeAllConditionVariable(cond);
}

static void xb_cond_wait(xb_cond_t *cond, xb_mutex_t *mu) {
    (void)SleepConditionVariableSRW(cond, mu, INFINITE, 0);
}

static void xb_cond_destroy(xb_cond_t *cond) {
    (void)cond;
}

static int xb_thread_join(xb_thread_t th) {
    if (!th) {
        return -1;
    }
    DWORD w = WaitForSingleObject(th, INFINITE);
    (void)CloseHandle(th);
    return (w == WAIT_OBJECT_0) ? 0 : -1;
}

static INIT_ONCE g_wsa_once = INIT_ONCE_STATIC_INIT;
static int g_wsa_ok = 0;

static BOOL CALLBACK xb_wsa_init_cb(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    WSADATA wsa;
    if (WSAStartup(MAKEWORD(2, 2), &wsa) == 0) {
        g_wsa_ok = 1;
    }
    return TRUE;
}

static int xb_wsa_ensure(void) {
    (void)InitOnceExecuteOnce(&g_wsa_once, xb_wsa_init_cb, NULL, NULL);
    return g_wsa_ok;
}

#else

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

typedef int xb_sock_t;
#define XB_INVALID_SOCK (-1)
#define xb_sock_valid(s) ((s) >= 0)
#define xb_sock_close(s) close(s)

typedef pthread_mutex_t xb_mutex_t;
#define XB_MUTEX_INITIALIZER PTHREAD_MUTEX_INITIALIZER
typedef pthread_cond_t xb_cond_t;
typedef pthread_t xb_thread_t;

static void xb_mutex_lock(xb_mutex_t *mu) {
    pthread_mutex_lock(mu);
}

static void xb_mutex_unlock(xb_mutex_t *mu) {
    pthread_mutex_unlock(mu);
}

static void xb_cond_signal(xb_cond_t *cond) {
    (void)pthread_cond_signal(cond);
}

static void xb_cond_broadcast(xb_cond_t *cond) {
    (void)pthread_cond_broadcast(cond);
}

static void xb_cond_wait(xb_cond_t *cond, xb_mutex_t *mu) {
    (void)pthread_cond_wait(cond, mu);
}

static void xb_cond_destroy(xb_cond_t *cond) {
    (void)pthread_cond_destroy(cond);
}

static int xb_thread_join(xb_thread_t th) {
    return pthread_join(th, NULL);
}

static int xb_wsa_ensure(void) {
    return 1;
}

#endif

#define XB_MODE_GET  0
#define XB_MODE_POST 1

#define XB_MAX_URL                 2048u
#define XB_MAX_PATH                2048u
#define XB_MAX_DNS_HOST            253u
#define XB_MAX_SERVICE_HEADER_NAME 128u
#define XB_MAX_POST_BODY           262144u
#define XB_MAX_REPLAY_UPLOAD_BODY  134217728u /* 128 MiB */
#define XB_MAX_CA_PATH             4096u
#define XB_REPLAY_MIN_TIMEOUT_MS   1000u
#define XB_REPLAY_MAX_TIMEOUT_MS   120000u
#define XB_MAX_AUTH_HEADER    2048u
#define XB_MAX_GET_LIMIT      134217728u /* 128 MiB (fits 64,187,408-byte jar) */
#define XB_GET_INIT_CAP       65536u
#define XB_MAX_HTTP_HEADER    32768u
#define XB_MAX_HTTP_HEADERS   128u
#define XB_MAX_CHUNK_LINE     1024u
#define XB_MAX_TRAILERS       8192u
#define XB_MAX_TRAILER_LINES  64u
#define XB_MAX_POST_RESP_BODY 1048576u
#define XB_MAX_INTERIM_RESP   4

#define XB_MAX_GET_HANDLES    32u
#define XB_MAX_DNS_THREADS    4u
#define XB_MAX_DNS_ADDRS      8u
#define XB_QUEUE_CAP          32u
#define XB_STATUS_CAP         128u

#define XB_DNS_TIMEOUT_MS       5000u
#define XB_CONNECT_TIMEOUT_MS   5000u
#define XB_HANDSHAKE_TIMEOUT_MS 10000u
#define XB_IO_IDLE_TIMEOUT_MS   15000u
#define XB_GET_DEADLINE_MS         120000u
#define XB_POST_DEADLINE_MS        10000u
#define XB_EXCHANGE_MIN_TIMEOUT_MS 1u
#define XB_EXCHANGE_MAX_TIMEOUT_MS 15000u
#define XB_SHUTDOWN_GRACE_MS       1000u
#define XB_SHUTDOWN_WAIT_MS        5000u

/* Negative failure codes emitted by poll_status (0 = empty, 100..599 = HTTP). */
#define XB_ERR_INVALID   (-1)
#define XB_ERR_DNS       (-2)
#define XB_ERR_CONNECT   (-3)
#define XB_ERR_TLS       (-4)
#define XB_ERR_IO        (-5)
#define XB_ERR_HTTP      (-6)
#define XB_ERR_SHUTDOWN  (-7)
#define XB_ERR_TRUST     (-8)

/* ------------------------------------------------------------------------- */
/* Time helpers (monotonic clock, overflow-safe)                             */
/* ------------------------------------------------------------------------- */

static uint64_t xb_min_u64(uint64_t a, uint64_t b) {
    return a < b ? a : b;
}

static int xb_now_ms(uint64_t *out) {
#ifdef _WIN32
    LARGE_INTEGER freq;
    LARGE_INTEGER counter;
    if (!QueryPerformanceFrequency(&freq) || freq.QuadPart <= 0) {
        return 0;
    }
    if (!QueryPerformanceCounter(&counter) || counter.QuadPart < 0) {
        return 0;
    }
    uint64_t f = (uint64_t)freq.QuadPart;
    uint64_t c = (uint64_t)counter.QuadPart;
    uint64_t sec = c / f;
    uint64_t rem = c % f;
    if (sec > (UINT64_MAX - 1000u) / 1000u) {
        return 0;
    }
    *out = sec * 1000u + (rem * 1000u) / f;
    return 1;
#else
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    if (ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= 1000000000L) {
        return 0;
    }
    uint64_t sec = (uint64_t)ts.tv_sec;
    if (sec > (UINT64_MAX - 1000u) / 1000u) {
        return 0;
    }
    *out = sec * 1000u + (uint64_t)ts.tv_nsec / 1000000u;
    return 1;
#endif
}

static uint64_t xb_deadline_after(uint64_t now_ms, uint64_t delta_ms) {
    if (delta_ms > UINT64_MAX - now_ms) {
        return UINT64_MAX;
    }
    return now_ms + delta_ms;
}

static int xb_refresh_idle_deadline_ms(uint64_t overall_deadline_ms,
                                       uint64_t idle_timeout_ms,
                                       uint64_t *out) {
    uint64_t now = 0;
    if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
        return 0;
    }
    *out = xb_min_u64(overall_deadline_ms, xb_deadline_after(now, idle_timeout_ms));
    return 1;
}

#if !defined(_WIN32) && defined(__linux__)
static void xb_timespec_from_ms(uint64_t ms, struct timespec *ts) {
    ts->tv_sec = (time_t)(ms / 1000u);
    ts->tv_nsec = (long)((ms % 1000u) * 1000000u);
}
#endif

static int xb_cond_init_monotonic(xb_cond_t *cond) {
#ifdef _WIN32
    InitializeConditionVariable(cond);
    return 1;
#elif defined(__linux__)
    pthread_condattr_t attr;
    if (pthread_condattr_init(&attr) != 0) {
        return 0;
    }
    int ok = (pthread_condattr_setclock(&attr, CLOCK_MONOTONIC) == 0 &&
              pthread_cond_init(cond, &attr) == 0);
    (void)pthread_condattr_destroy(&attr);
    return ok;
#else
    return pthread_cond_init(cond, NULL) == 0;
#endif
}

static int xb_cond_timedwait_deadline(xb_cond_t *cond, xb_mutex_t *mu,
                                      uint64_t mono_deadline_ms) {
    uint64_t now = 0;
    if (!xb_now_ms(&now) || now >= mono_deadline_ms) {
        return ETIMEDOUT;
    }
#ifdef _WIN32
    uint64_t rem_ms = mono_deadline_ms - now;
    DWORD wait_ms = (rem_ms > (uint64_t)(INFINITE - 1u)) ? (DWORD)(INFINITE - 1u) : (DWORD)rem_ms;
    if (SleepConditionVariableSRW(cond, mu, wait_ms, 0)) {
        return 0;
    }
    DWORD err = GetLastError();
    return (err == ERROR_TIMEOUT) ? ETIMEDOUT : EINVAL;
#elif defined(__linux__)
    struct timespec ts;
    xb_timespec_from_ms(mono_deadline_ms, &ts);
    return pthread_cond_timedwait(cond, mu, &ts);
#else
    uint64_t rem_ms = mono_deadline_ms - now;
    struct timespec rt;
    if (clock_gettime(CLOCK_REALTIME, &rt) != 0) {
        return EINVAL;
    }
    uint64_t rt_sec = (uint64_t)rt.tv_sec;
    uint64_t rt_nsec = (uint64_t)rt.tv_nsec;
    uint64_t add_sec = rem_ms / 1000u;
    uint64_t add_nsec = (rem_ms % 1000u) * 1000000u;
    rt_nsec += add_nsec;
    if (rt_nsec >= 1000000000u) {
        rt_nsec -= 1000000000u;
        add_sec += 1u;
    }
    if (add_sec > UINT64_MAX - rt_sec) {
        return EINVAL;
    }
    struct timespec ts;
    ts.tv_sec = (time_t)(rt_sec + add_sec);
    ts.tv_nsec = (long)rt_nsec;
    return pthread_cond_timedwait(cond, mu, &ts);
#endif
}

/* ------------------------------------------------------------------------- */
/* Per-thread SIGPIPE guard (never alters process-wide signal handlers)      */
/* ------------------------------------------------------------------------- */

typedef struct XbSigpipeGuard {
#ifdef _WIN32
    int active;
#else
    sigset_t old_mask;
    int active;
    int was_pending;
#endif
} XbSigpipeGuard;

static void xb_sigpipe_enter(XbSigpipeGuard *g) {
#ifdef _WIN32
    g->active = 0;
#else
    g->active = 0;
    g->was_pending = 0;
    sigset_t block;
    sigset_t pending;
    sigemptyset(&block);
    sigaddset(&block, SIGPIPE);
    if (pthread_sigmask(SIG_BLOCK, &block, &g->old_mask) != 0) {
        return;
    }
    g->active = 1;
    if (sigpending(&pending) == 0 && sigismember(&pending, SIGPIPE) == 1) {
        g->was_pending = 1;
    }
#endif
}

static void xb_sigpipe_leave(XbSigpipeGuard *g) {
#ifdef _WIN32
    (void)g;
#else
    if (!g->active) {
        return;
    }
    if (!g->was_pending) {
        sigset_t block;
        sigemptyset(&block);
        sigaddset(&block, SIGPIPE);
        struct timespec zero = {0, 0};
        for (;;) {
            int r = sigtimedwait(&block, NULL, &zero);
            if (r >= 0) {
                continue;
            }
            if (errno == EINTR) {
                continue;
            }
            break;
        }
    }
    (void)pthread_sigmask(SIG_SETMASK, &g->old_mask, NULL);
    g->active = 0;
#endif
}

static void xb_write_err(uint8_t *err_out, size_t err_cap, const char *msg) {
    if (!err_out || err_cap == 0u) {
        return;
    }
    size_t n = msg ? strlen(msg) : 0u;
    if (n >= err_cap) {
        n = err_cap - 1u;
    }
    if (n > 0u) {
        memcpy(err_out, msg, n);
    }
    err_out[n] = '\0';
}

/* ------------------------------------------------------------------------- */
/* Strict URL and header validation (defense in depth with Blood wrappers)   */
/* ------------------------------------------------------------------------- */

static int xb_exact_eq(const uint8_t *p, size_t len, const char *lit) {
    size_t llen = strlen(lit);
    if (len != llen) {
        return 0;
    }
    return memcmp(p, lit, llen) == 0;
}

static void xb_write_i32_le(uint8_t *out, size_t cap, int32_t v) {
    if (!out || cap < 4u) {
        return;
    }
    uint32_t u = (uint32_t)v;
    out[0] = (uint8_t)(u & 0xffu);
    out[1] = (uint8_t)((u >> 8) & 0xffu);
    out[2] = (uint8_t)((u >> 16) & 0xffu);
    out[3] = (uint8_t)((u >> 24) & 0xffu);
}

static int xb_is_allowed_host_slice(const uint8_t *host, size_t host_len,
                                    int allow_get, int allow_post) {
    if (!host || host_len == 0u || host_len >= 64u) {
        return 0;
    }
    if (allow_get &&
        (xb_exact_eq(host, host_len, "piston-meta.mojang.com") ||
         xb_exact_eq(host, host_len, "piston-data.mojang.com"))) {
        return 1;
    }
    if (allow_post &&
        (xb_exact_eq(host, host_len, "discord.com") ||
         xb_exact_eq(host, host_len, "discordapp.com"))) {
        return 1;
    }
    return 0;
}

static int xb_is_discord_host(const char *host) {
    if (!host) {
        return 0;
    }
    size_t host_len = strnlen(host, 64u);
    return xb_is_allowed_host_slice((const uint8_t *)host, host_len, 0, 1);
}

static int xb_validate_dns_host_slice(const uint8_t *host, size_t host_len) {
    if (!host || host_len == 0u || host_len > XB_MAX_DNS_HOST) {
        return 0;
    }
    if (host[0] == '.' || host[host_len - 1u] == '.') {
        return 0;
    }
    size_t label_start = 0u;
    size_t label_count = 0u;
    for (size_t i = 0u; i < host_len; i++) {
        uint8_t c = host[i];
        if (c == '.') {
            size_t llen = i - label_start;
            if (llen == 0u || llen > 63u) {
                return 0;
            }
            if (host[label_start] == '-' || host[i - 1u] == '-') {
                return 0;
            }
            label_count++;
            label_start = i + 1u;
        } else if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-')) {
            return 0;
        }
    }
    size_t last_len = host_len - label_start;
    if (last_len == 0u || last_len > 63u) {
        return 0;
    }
    if (host[label_start] == '-' || host[host_len - 1u] == '-') {
        return 0;
    }
    label_count++;
    if (label_count < 2u) {
        return 0;
    }
    if (host[label_start] < 'a' || host[label_start] > 'z') {
        return 0;
    }
    if (host_len >= 10u && memcmp(host + (host_len - 10u), ".localhost", 10u) == 0) {
        return 0;
    }
    if (host_len >= 5u && memcmp(host + (host_len - 5u), ".arpa", 5u) == 0) {
        return 0;
    }
    return 1;
}

static int xb_validate_dns_host_cstr(const char *host) {
    if (!host) {
        return 0;
    }
    size_t host_len = strnlen(host, XB_MAX_DNS_HOST + 1u);
    return xb_validate_dns_host_slice((const uint8_t *)host, host_len);
}

static int xb_parse_url(const uint8_t *url, size_t url_len, int mode,
                        char host_out[64], char path_out[XB_MAX_PATH + 1u],
                        size_t *path_len_out) {
    if (!url || url_len < 10u || url_len > XB_MAX_URL) {
        return 0;
    }
    if (memcmp(url, "https://", 8u) != 0) {
        return 0;
    }
    for (size_t i = 0u; i < url_len; i++) {
        uint8_t c = url[i];
        /* Printable ASCII excluding whitespace, CTLs, '\\', and '#' */
        if (c < 0x21u || c > 0x7eu || c == '\\' || c == '#') {
            return 0;
        }
    }
    size_t slash = url_len;
    for (size_t i = 8u; i < url_len; i++) {
        if (url[i] == '/') {
            slash = i;
            break;
        }
    }
    if (slash == url_len || slash == 8u) {
        return 0;
    }
    size_t colon = slash;
    for (size_t i = 8u; i < slash; i++) {
        uint8_t c = url[i];
        if (c == '@' || c == '?') {
            return 0;
        }
        if (c == ':') {
            if (colon != slash) {
                return 0;
            }
            colon = i;
        }
    }
    size_t host_end = slash;
    if (colon != slash) {
        if (!xb_exact_eq(url + colon + 1u, slash - (colon + 1u), "443")) {
            return 0;
        }
        host_end = colon;
    }
    const uint8_t *host = url + 8u;
    size_t host_len = host_end - 8u;
    int allowed = xb_is_allowed_host_slice(host, host_len,
                                           mode == XB_MODE_GET,
                                           mode == XB_MODE_POST);
    if (!allowed || host_len == 0u || host_len >= 64u) {
        return 0;
    }
    size_t path_len = url_len - slash;
    if (path_len == 0u || path_len > XB_MAX_PATH || url[slash] != '/') {
        return 0;
    }
    if (path_len > 1u && url[slash + 1u] == '/') {
        return 0;
    }
    memcpy(host_out, host, host_len);
    host_out[host_len] = '\0';
    memcpy(path_out, url + slash, path_len);
    path_out[path_len] = '\0';
    *path_len_out = path_len;
    return 1;
}

static int xb_validate_auth(const uint8_t *auth, size_t auth_len) {
    if (auth_len == 0u) {
        return 1;
    }
    if (!auth || auth_len > XB_MAX_AUTH_HEADER) {
        return 0;
    }
    if (auth[0] == ' ' || auth[auth_len - 1u] == ' ') {
        return 0;
    }
    for (size_t i = 0u; i < auth_len; i++) {
        uint8_t c = auth[i];
        if (c < 0x20u || c > 0x7eu) {
            return 0;
        }
    }
    return 1;
}

/* ------------------------------------------------------------------------- */
/* Generation-stamped handle table for GET response buffers                  */
/* ------------------------------------------------------------------------- */

typedef struct XbGetBuf {
    uint8_t *data;
    size_t len;
} XbGetBuf;

typedef struct XbGetSlot {
    XbGetBuf *buf;
    uint32_t gen;
    uint8_t used;
} XbGetSlot;

static xb_mutex_t g_handle_mu = XB_MUTEX_INITIALIZER;
static XbGetSlot g_get_slots[XB_MAX_GET_HANDLES];
static uint32_t g_get_gen = 1u;

static uint64_t xb_get_handle_add(XbGetBuf *buf) {
    if (!buf) {
        return 0u;
    }
    uint64_t out = 0u;
    xb_mutex_lock(&g_handle_mu);
    for (size_t i = 0u; i < XB_MAX_GET_HANDLES; i++) {
        if (!g_get_slots[i].used) {
            uint32_t g = g_get_gen + 1u;
            if (g == 0u) {
                g = 1u;
            }
            g_get_gen = g;
            g_get_slots[i].buf = buf;
            g_get_slots[i].gen = g;
            g_get_slots[i].used = 1u;
            out = ((uint64_t)g << 16) | (uint64_t)(i + 1u);
            break;
        }
    }
    xb_mutex_unlock(&g_handle_mu);
    return out;
}

static XbGetSlot *xb_get_slot_locked(uint64_t handle) {
    if (handle == 0u) {
        return NULL;
    }
    uint64_t low = handle & 0xffffu;
    uint32_t g = (uint32_t)(handle >> 16);
    if (low == 0u || g == 0u) {
        return NULL;
    }
    size_t idx = (size_t)(low - 1u);
    if (idx >= XB_MAX_GET_HANDLES) {
        return NULL;
    }
    if (!g_get_slots[idx].used || g_get_slots[idx].gen != g || !g_get_slots[idx].buf) {
        return NULL;
    }
    return &g_get_slots[idx];
}

int64_t xb_http_tls_get_len(uint64_t handle) {
    int64_t len = -1;
    xb_mutex_lock(&g_handle_mu);
    XbGetSlot *slot = xb_get_slot_locked(handle);
    if (slot && slot->buf->len <= (size_t)INT64_MAX) {
        len = (int64_t)slot->buf->len;
    }
    xb_mutex_unlock(&g_handle_mu);
    return len;
}

int64_t xb_http_tls_get_copy(uint64_t handle, uint8_t *out, size_t cap) {
    int64_t ret = -1;
    xb_mutex_lock(&g_handle_mu);
    XbGetSlot *slot = xb_get_slot_locked(handle);
    if (slot) {
        XbGetBuf *buf = slot->buf;
        if (buf->len <= cap && (buf->len == 0u || (out != NULL && buf->data != NULL))) {
            if (buf->len > 0u) {
                memcpy(out, buf->data, buf->len);
            }
            ret = (int64_t)buf->len;
        }
    }
    xb_mutex_unlock(&g_handle_mu);
    return ret;
}

int32_t xb_http_tls_get_free(uint64_t handle) {
    XbGetBuf *buf = NULL;
    xb_mutex_lock(&g_handle_mu);
    XbGetSlot *slot = xb_get_slot_locked(handle);
    if (slot) {
        buf = slot->buf;
        slot->buf = NULL;
        slot->used = 0u;
    }
    xb_mutex_unlock(&g_handle_mu);
    if (buf) {
        free(buf->data);
        buf->data = NULL;
        buf->len = 0u;
        free(buf);
    }
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Global shutdown stop flag (leaf atomic read without locking g_mu)         */
/* ------------------------------------------------------------------------- */

static atomic_int g_stop_atomic = 0;

/* ------------------------------------------------------------------------- */
/* Bounded DNS helper (capped detached threads, refcounted job, no SIGALRM)  */
/* ------------------------------------------------------------------------- */

typedef struct XbResolvedAddrs {
    struct sockaddr_storage addrs[XB_MAX_DNS_ADDRS];
    socklen_t lens[XB_MAX_DNS_ADDRS];
    size_t count;
} XbResolvedAddrs;

typedef struct XbDnsJob {
    char host[XB_MAX_DNS_HOST + 1u];
    char port[16];
    XbResolvedAddrs result;
    int done;
    int ok;
    int refs;
} XbDnsJob;

static xb_mutex_t g_dns_mu = XB_MUTEX_INITIALIZER;
static xb_cond_t g_dns_cond;
static int g_dns_cond_init = 0;
static size_t g_dns_active = 0u;

static void *xb_dns_thread_main(void *arg) {
    XbDnsJob *job = (XbDnsJob *)arg;
    XbResolvedAddrs local;
    memset(&local, 0, sizeof(local));

    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_TCP;

    struct addrinfo *res = NULL;
    if (getaddrinfo(job->host, job->port, &hints, &res) == 0 && res != NULL) {
        for (struct addrinfo *ai = res; ai != NULL && local.count < XB_MAX_DNS_ADDRS; ai = ai->ai_next) {
            if (!ai->ai_addr || ai->ai_addrlen == 0 ||
                (size_t)ai->ai_addrlen > sizeof(local.addrs[0])) {
                continue;
            }
            memcpy(&local.addrs[local.count], ai->ai_addr, (size_t)ai->ai_addrlen);
            local.lens[local.count] = (socklen_t)ai->ai_addrlen;
            local.count++;
        }
        freeaddrinfo(res);
    }

    xb_mutex_lock(&g_dns_mu);
    job->result = local;
    job->ok = local.count > 0u ? 1 : 0;
    job->done = 1;
    if (g_dns_active > 0u) {
        g_dns_active--;
    }
    job->refs--;
    int do_free = (job->refs == 0);
    xb_cond_broadcast(&g_dns_cond);
    xb_mutex_unlock(&g_dns_mu);

    if (do_free) {
        free(job);
    }
    return NULL;
}

#ifdef _WIN32
static unsigned __stdcall xb_dns_thread_proc(void *arg) {
    (void)xb_dns_thread_main(arg);
    return 0;
}
#endif

static void xb_dns_broadcast_stop(void) {
    xb_mutex_lock(&g_dns_mu);
    if (g_dns_cond_init) {
        xb_cond_broadcast(&g_dns_cond);
    }
    xb_mutex_unlock(&g_dns_mu);
}

/* Returns 0 on success, XB_ERR_DNS on failure/timeout/saturation,
 * XB_ERR_SHUTDOWN if wake_on_stop triggers. */
static int xb_resolve_bounded(const char *host, uint16_t port,
                              uint64_t dns_deadline_ms, int wake_on_stop,
                              XbResolvedAddrs *out) {
    memset(out, 0, sizeof(*out));
    if (!xb_wsa_ensure()) {
        return XB_ERR_DNS;
    }
    XbDnsJob *job = (XbDnsJob *)calloc(1u, sizeof(*job));
    if (!job) {
        return XB_ERR_INVALID;
    }
    size_t hlen = strnlen(host, sizeof(job->host));
    if (hlen == 0u || hlen >= sizeof(job->host)) {
        free(job);
        return XB_ERR_INVALID;
    }
    memcpy(job->host, host, hlen + 1u);
    int pn = snprintf(job->port, sizeof(job->port), "%u", (unsigned)port);
    if (pn <= 0 || (size_t)pn >= sizeof(job->port)) {
        free(job);
        return XB_ERR_INVALID;
    }
    job->refs = 2;

    xb_mutex_lock(&g_dns_mu);
    if (!g_dns_cond_init) {
        if (!xb_cond_init_monotonic(&g_dns_cond)) {
            xb_mutex_unlock(&g_dns_mu);
            free(job);
            return XB_ERR_INVALID;
        }
        g_dns_cond_init = 1;
    }
    if (wake_on_stop && atomic_load(&g_stop_atomic)) {
        xb_mutex_unlock(&g_dns_mu);
        free(job);
        return XB_ERR_SHUTDOWN;
    }
    if (g_dns_active >= XB_MAX_DNS_THREADS) {
        xb_mutex_unlock(&g_dns_mu);
        free(job);
        return XB_ERR_DNS;
    }

#ifdef _WIN32
    uintptr_t th = _beginthreadex(NULL, 0, xb_dns_thread_proc, job, 0, NULL);
    if (th == 0) {
        xb_mutex_unlock(&g_dns_mu);
        free(job);
        return XB_ERR_DNS;
    }
    (void)CloseHandle((HANDLE)th);
#else
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) != 0) {
        xb_mutex_unlock(&g_dns_mu);
        free(job);
        return XB_ERR_DNS;
    }
    if (pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED) != 0) {
        (void)pthread_attr_destroy(&attr);
        xb_mutex_unlock(&g_dns_mu);
        free(job);
        return XB_ERR_DNS;
    }
    pthread_t th;
    int cr = pthread_create(&th, &attr, xb_dns_thread_main, job);
    (void)pthread_attr_destroy(&attr);
    if (cr != 0) {
        xb_mutex_unlock(&g_dns_mu);
        free(job);
        return XB_ERR_DNS;
    }
#endif
    g_dns_active++;

    int rc = XB_ERR_DNS;
    for (;;) {
        if (job->done) {
            if (job->ok && job->result.count > 0u) {
                *out = job->result;
                rc = 0;
            } else {
                rc = XB_ERR_DNS;
            }
            break;
        }
        if (wake_on_stop && atomic_load(&g_stop_atomic)) {
            rc = XB_ERR_SHUTDOWN;
            break;
        }
        int wr = xb_cond_timedwait_deadline(&g_dns_cond, &g_dns_mu, dns_deadline_ms);
        if (wr == ETIMEDOUT) {
            if (!job->done) {
                rc = XB_ERR_DNS;
                break;
            }
        } else if (wr != 0 && wr != EINTR) {
            rc = XB_ERR_DNS;
            break;
        }
    }
    job->refs--;
    int do_free = (job->refs == 0);
    xb_mutex_unlock(&g_dns_mu);
    if (do_free) {
        free(job);
    }
    return rc;
}

/* ------------------------------------------------------------------------- */
/* Non-blocking socket polling, TCP connect, and TLS 1.2/1.3 setup           */
/* ------------------------------------------------------------------------- */

/* Returns 1 ready, 0 timeout, -1 socket error, XB_ERR_SHUTDOWN on wake stop. */
static int xb_poll_fd(xb_sock_t fd, short events, xb_sock_t wake_fd, uint64_t deadline_ms) {
    for (;;) {
        if (xb_sock_valid(wake_fd) && atomic_load(&g_stop_atomic)) {
            return XB_ERR_SHUTDOWN;
        }
        uint64_t now = 0;
        if (!xb_now_ms(&now) || now >= deadline_ms) {
            return 0;
        }
        uint64_t rem = deadline_ms - now;
        int timeout = rem > 1000u ? 1000 : (int)rem;
#ifdef _WIN32
        WSAPOLLFD pfds[2];
        ULONG nfds = 1u;
        pfds[0].fd = fd;
        pfds[0].events = events;
        pfds[0].revents = 0;
        if (xb_sock_valid(wake_fd)) {
            pfds[1].fd = wake_fd;
            pfds[1].events = POLLIN;
            pfds[1].revents = 0;
            nfds = 2u;
        }
        int r = WSAPoll(pfds, nfds, timeout);
        if (r > 0) {
            if (xb_sock_valid(wake_fd) && (pfds[1].revents != 0 || atomic_load(&g_stop_atomic))) {
                return XB_ERR_SHUTDOWN;
            }
            if (pfds[0].revents & POLLNVAL) {
                return -1;
            }
            if (pfds[0].revents & (POLLERR | POLLHUP | events)) {
                return 1;
            }
            continue;
        }
        if (r == 0) {
            continue;
        }
        if (WSAGetLastError() == WSAEINTR) {
            continue;
        }
        return -1;
#else
        struct pollfd pfds[2];
        nfds_t nfds = 1u;
        pfds[0].fd = fd;
        pfds[0].events = events;
        pfds[0].revents = 0;
        if (xb_sock_valid(wake_fd)) {
            pfds[1].fd = wake_fd;
            pfds[1].events = POLLIN;
            pfds[1].revents = 0;
            nfds = 2u;
        }
        int r = poll(pfds, nfds, timeout);
        if (r > 0) {
            if (xb_sock_valid(wake_fd) && (pfds[1].revents != 0 || atomic_load(&g_stop_atomic))) {
                return XB_ERR_SHUTDOWN;
            }
            if (pfds[0].revents & POLLNVAL) {
                return -1;
            }
            if (pfds[0].revents & (POLLERR | POLLHUP | events)) {
                return 1;
            }
            continue;
        }
        if (r == 0) {
            continue;
        }
        if (errno == EINTR) {
            continue;
        }
        return -1;
#endif
    }
}

static int xb_set_nonblocking(xb_sock_t fd) {
#ifdef _WIN32
    u_long mode = 1;
    return ioctlsocket(fd, FIONBIO, &mode) == 0 ? 0 : -1;
#else
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0) {
        return -1;
    }
    return fcntl(fd, F_SETFL, flags | O_NONBLOCK);
#endif
}

static int xb_tcp_connect_addrs(const XbResolvedAddrs *addrs, xb_sock_t wake_fd,
                                uint64_t connect_deadline_ms, xb_sock_t *out_fd) {
    *out_fd = XB_INVALID_SOCK;
    for (size_t i = 0u; i < addrs->count; i++) {
        if (xb_sock_valid(wake_fd) && atomic_load(&g_stop_atomic)) {
            return XB_ERR_SHUTDOWN;
        }
        uint64_t now = 0;
        if (!xb_now_ms(&now) || now >= connect_deadline_ms) {
            return XB_ERR_CONNECT;
        }
        const struct sockaddr *sa = (const struct sockaddr *)&addrs->addrs[i];
#ifdef _WIN32
        xb_sock_t s = socket(sa->sa_family, SOCK_STREAM, IPPROTO_TCP);
        if (!xb_sock_valid(s)) {
            continue;
        }
        (void)SetHandleInformation((HANDLE)s, HANDLE_FLAG_INHERIT, 0);
#else
        xb_sock_t s = socket(sa->sa_family, SOCK_STREAM | SOCK_CLOEXEC, IPPROTO_TCP);
        if (!xb_sock_valid(s)) {
            continue;
        }
#endif
        if (xb_set_nonblocking(s) != 0) {
            xb_sock_close(s);
            continue;
        }
        int r = connect(s, sa, addrs->lens[i]);
        if (r == 0) {
            *out_fd = s;
            return 0;
        }
#ifdef _WIN32
        int werr = WSAGetLastError();
        if (werr == WSAEWOULDBLOCK || werr == WSAEINPROGRESS) {
#else
        if (errno == EINPROGRESS) {
#endif
            int w = xb_poll_fd(s, POLLOUT, wake_fd, connect_deadline_ms);
            if (w == XB_ERR_SHUTDOWN) {
                xb_sock_close(s);
                return XB_ERR_SHUTDOWN;
            }
            if (w > 0) {
                int soerr = 0;
                socklen_t slen = (socklen_t)sizeof(soerr);
#ifdef _WIN32
                if (getsockopt(s, SOL_SOCKET, SO_ERROR, (char *)&soerr, &slen) == 0 && soerr == 0) {
#else
                if (getsockopt(s, SOL_SOCKET, SO_ERROR, &soerr, &slen) == 0 && soerr == 0) {
#endif
                    *out_fd = s;
                    return 0;
                }
            }
        }
        xb_sock_close(s);
    }
    return XB_ERR_CONNECT;
}

static int xb_store_has_cert(X509_STORE *store) {
    if (!store) {
        return 0;
    }
    STACK_OF(X509_OBJECT) *objs = X509_STORE_get0_objects(store);
    if (!objs) {
        return 0;
    }
    size_t n = sk_X509_OBJECT_num(objs);
    for (size_t i = 0u; i < n; i++) {
        const X509_OBJECT *obj = sk_X509_OBJECT_value(objs, i);
        if (obj && X509_OBJECT_get_type(obj) == X509_LU_X509) {
            return 1;
        }
    }
    return 0;
}

static int xb_configure_explicit_trust_file(SSL_CTX *ctx, const char *ca_file) {
    if (!ctx || !ca_file || ca_file[0] == '\0') {
        return 0;
    }
    if (SSL_CTX_load_verify_locations(ctx, ca_file, NULL) != 1) {
        ERR_clear_error();
        return 0;
    }
    if (!xb_store_has_cert(SSL_CTX_get_cert_store(ctx))) {
        ERR_clear_error();
        return 0;
    }
    return 1;
}

static int xb_configure_explicit_trust_dir(SSL_CTX *ctx, const char *ca_dir) {
    if (!ctx || !ca_dir || ca_dir[0] == '\0') {
        return 0;
    }
#ifdef _WIN32
    const char sep = ';';
#else
    const char sep = ':';
#endif
    size_t valid_dirs = 0u;
    const char *p = ca_dir;
    for (;;) {
        const char *end = strchr(p, sep);
        size_t len = end ? (size_t)(end - p) : strlen(p);
        if (len > 0u) {
            if (len > XB_MAX_CA_PATH) {
                return 0;
            }
            char *entry = (char *)malloc(len + 1u);
            if (!entry) {
                return 0;
            }
            memcpy(entry, p, len);
            entry[len] = '\0';
#ifdef _WIN32
            DWORD attrs = GetFileAttributesA(entry);
            int is_dir = (attrs != INVALID_FILE_ATTRIBUTES &&
                          (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0);
#else
            struct stat st;
            int is_dir = (stat(entry, &st) == 0 && S_ISDIR(st.st_mode));
#endif
            free(entry);
            if (!is_dir) {
                return 0;
            }
            valid_dirs++;
        }
        if (!end) {
            break;
        }
        p = end + 1;
    }
    if (valid_dirs == 0u) {
        return 0;
    }
    if (SSL_CTX_load_verify_locations(ctx, NULL, ca_dir) != 1) {
        ERR_clear_error();
        return 0;
    }
    return 1;
}

static int xb_configure_trust_store(SSL_CTX *ctx) {
    const char *cert_file = getenv("SSL_CERT_FILE");
    if (cert_file != NULL && cert_file[0] != '\0') {
        /* Explicit SSL_CERT_FILE: strict load, fail closed, zero fallback. */
        return xb_configure_explicit_trust_file(ctx, cert_file);
    }
    const char *cert_dir = getenv("SSL_CERT_DIR");
    if (cert_dir != NULL && cert_dir[0] != '\0') {
        /* Explicit SSL_CERT_DIR: strict dir check, fail closed, zero fallback. */
        return xb_configure_explicit_trust_dir(ctx, cert_dir);
    }
#ifdef _WIN32
    HCERTSTORE hstore = CertOpenSystemStoreW(0, L"ROOT");
    if (!hstore) {
        return 0;
    }
    X509_STORE *store = SSL_CTX_get_cert_store(ctx);
    if (!store) {
        (void)CertCloseStore(hstore, 0);
        return 0;
    }
    int cert_count = 0;
    PCCERT_CONTEXT pctx = NULL;
    while ((pctx = CertEnumCertificatesInStore(hstore, pctx)) != NULL) {
        if (!pctx->pbCertEncoded || pctx->cbCertEncoded == 0) {
            continue;
        }
        const unsigned char *der = (const unsigned char *)pctx->pbCertEncoded;
        X509 *cert = d2i_X509(NULL, &der, (long)pctx->cbCertEncoded);
        if (!cert) {
            ERR_clear_error();
            continue;
        }
        if (X509_STORE_add_cert(store, cert) == 1) {
            cert_count++;
        } else {
            ERR_clear_error();
        }
        X509_free(cert);
    }
    (void)CertCloseStore(hstore, 0);
    if (cert_count == 0) {
        ERR_clear_error();
        return 0;
    }
    return 1;
#else
    if (SSL_CTX_set_default_verify_paths(ctx) != 1) {
        ERR_clear_error();
        return 0;
    }
    return 1;
#endif
}

static int xb_ssl_connect_wait(SSL *ssl, xb_sock_t fd, xb_sock_t wake_fd, uint64_t hs_deadline_ms) {
    for (;;) {
        if (xb_sock_valid(wake_fd) && atomic_load(&g_stop_atomic)) {
            return XB_ERR_SHUTDOWN;
        }
        int r = SSL_connect(ssl);
        if (r == 1) {
            return 0;
        }
        int e = SSL_get_error(ssl, r);
        short ev;
        if (e == SSL_ERROR_WANT_READ) {
            ev = POLLIN;
        } else if (e == SSL_ERROR_WANT_WRITE) {
            ev = POLLOUT;
        } else {
            ERR_clear_error();
            return XB_ERR_TLS;
        }
        int w = xb_poll_fd(fd, ev, wake_fd, hs_deadline_ms);
        if (w == XB_ERR_SHUTDOWN) {
            return XB_ERR_SHUTDOWN;
        }
        if (w <= 0) {
            return XB_ERR_TLS;
        }
    }
}

static int xb_connect_tls(const char *logical_host, uint16_t loopback_port,
                          xb_sock_t wake_fd, uint64_t overall_deadline_ms,
                          SSL_CTX **out_ctx, SSL **out_ssl, xb_sock_t *out_fd,
                          const char **err_msg) {
    *out_ctx = NULL;
    *out_ssl = NULL;
    *out_fd = XB_INVALID_SOCK;
    if (!xb_wsa_ensure()) {
        *err_msg = "winsock init failed";
        return XB_ERR_CONNECT;
    }
    if (loopback_port > 0u) {
        if (!xb_is_discord_host(logical_host)) {
            *err_msg = "loopback override rejected for host";
            return XB_ERR_INVALID;
        }
    } else if (!xb_validate_dns_host_cstr(logical_host)) {
        *err_msg = "invalid dns host";
        return XB_ERR_INVALID;
    }

    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    if (!ctx) {
        *err_msg = "tls context init failed";
        return XB_ERR_TLS;
    }
    if (SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION) != 1 ||
        SSL_CTX_set_max_proto_version(ctx, TLS1_3_VERSION) != 1) {
        ERR_clear_error();
        SSL_CTX_free(ctx);
        *err_msg = "tls version config failed";
        return XB_ERR_TLS;
    }
    (void)SSL_CTX_set_options(ctx, SSL_OP_NO_COMPRESSION);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    if (!xb_configure_trust_store(ctx)) {
        SSL_CTX_free(ctx);
        *err_msg = "trust store load failed";
        return XB_ERR_TRUST;
    }

    XbResolvedAddrs addrs;
    memset(&addrs, 0, sizeof(addrs));
    if (loopback_port > 0u) {
        /* Validated Discord-only loopback override: never invokes DNS. */
        struct sockaddr_in sin;
        memset(&sin, 0, sizeof(sin));
        sin.sin_family = AF_INET;
        sin.sin_port = htons(loopback_port);
        if (inet_pton(AF_INET, "127.0.0.1", &sin.sin_addr) != 1) {
            SSL_CTX_free(ctx);
            *err_msg = "loopback address error";
            return XB_ERR_CONNECT;
        }
        memcpy(&addrs.addrs[0], &sin, sizeof(sin));
        addrs.lens[0] = (socklen_t)sizeof(sin);
        addrs.count = 1u;
    } else {
        uint64_t now = 0;
        if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
            SSL_CTX_free(ctx);
            *err_msg = "request deadline exceeded";
            return XB_ERR_DNS;
        }
        uint64_t dns_deadline = xb_min_u64(overall_deadline_ms,
                                           xb_deadline_after(now, XB_DNS_TIMEOUT_MS));
        int wake_on_stop = xb_sock_valid(wake_fd);
        int drc = xb_resolve_bounded(logical_host, 443u, dns_deadline, wake_on_stop, &addrs);
        if (drc != 0) {
            SSL_CTX_free(ctx);
            *err_msg = (drc == XB_ERR_SHUTDOWN) ? "request aborted" : "dns resolution failed";
            return drc;
        }
    }

    uint64_t now = 0;
    if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
        SSL_CTX_free(ctx);
        *err_msg = "request deadline exceeded";
        return XB_ERR_CONNECT;
    }
    uint64_t connect_deadline = xb_min_u64(overall_deadline_ms,
                                           xb_deadline_after(now, XB_CONNECT_TIMEOUT_MS));
    xb_sock_t fd = XB_INVALID_SOCK;
    int crc = xb_tcp_connect_addrs(&addrs, wake_fd, connect_deadline, &fd);
    if (crc != 0 || !xb_sock_valid(fd)) {
        SSL_CTX_free(ctx);
        *err_msg = (crc == XB_ERR_SHUTDOWN) ? "request aborted" : "tcp connect failed";
        return (crc == XB_ERR_SHUTDOWN) ? XB_ERR_SHUTDOWN : XB_ERR_CONNECT;
    }
#ifdef _WIN32
    if ((uint64_t)fd > (uint64_t)INT_MAX) {
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "tls fd range error";
        return XB_ERR_TLS;
    }
#endif

    SSL *ssl = SSL_new(ctx);
    if (!ssl) {
        ERR_clear_error();
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "tls session init failed";
        return XB_ERR_TLS;
    }
    if (SSL_set_fd(ssl, (int)fd) != 1) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "tls fd attach failed";
        return XB_ERR_TLS;
    }
    SSL_set_hostflags(ssl, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS | X509_CHECK_FLAG_NEVER_CHECK_SUBJECT);
    if (SSL_set_tlsext_host_name(ssl, logical_host) != 1 ||
        SSL_set1_host(ssl, logical_host) != 1) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "tls host verification setup failed";
        return XB_ERR_TLS;
    }

    if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "tls handshake deadline exceeded";
        return XB_ERR_TLS;
    }
    uint64_t hs_deadline = xb_min_u64(overall_deadline_ms,
                                      xb_deadline_after(now, XB_HANDSHAKE_TIMEOUT_MS));
    int hrc = xb_ssl_connect_wait(ssl, fd, wake_fd, hs_deadline);
    if (hrc != 0) {
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = (hrc == XB_ERR_SHUTDOWN) ? "request aborted" : "tls handshake or verify failed";
        return hrc;
    }
    if (SSL_get_verify_result(ssl) != X509_V_OK) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "tls certificate verification failed";
        return XB_ERR_TLS;
    }
    X509 *peer = SSL_get1_peer_certificate(ssl);
    if (!peer) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        *err_msg = "missing peer certificate";
        return XB_ERR_TLS;
    }
    X509_free(peer);

    *out_ctx = ctx;
    *out_ssl = ssl;
    *out_fd = fd;
    return 0;
}

static int xb_ssl_write_all(SSL *ssl, xb_sock_t fd, xb_sock_t wake_fd,
                            uint64_t overall_deadline_ms,
                            uint64_t idle_timeout_ms,
                            const uint8_t *buf, size_t len) {
    size_t off = 0u;
    uint64_t idle_deadline = 0u;
    if (!xb_refresh_idle_deadline_ms(overall_deadline_ms, idle_timeout_ms, &idle_deadline)) {
        return XB_ERR_IO;
    }
    while (off < len) {
        if (xb_sock_valid(wake_fd) && atomic_load(&g_stop_atomic)) {
            return XB_ERR_SHUTDOWN;
        }
        size_t chunk = len - off;
        if (chunk > 16384u) {
            chunk = 16384u;
        }
        int r = SSL_write(ssl, buf + off, (int)chunk);
        if (r > 0) {
            off += (size_t)r;
            if (off < len &&
                !xb_refresh_idle_deadline_ms(overall_deadline_ms, idle_timeout_ms, &idle_deadline)) {
                return XB_ERR_IO;
            }
            continue;
        }
        int e = SSL_get_error(ssl, r);
        short ev;
        if (e == SSL_ERROR_WANT_READ) {
            ev = POLLIN;
        } else if (e == SSL_ERROR_WANT_WRITE) {
            ev = POLLOUT;
        } else {
            ERR_clear_error();
            return XB_ERR_IO;
        }
        int w = xb_poll_fd(fd, ev, wake_fd, idle_deadline);
        if (w == XB_ERR_SHUTDOWN) {
            return XB_ERR_SHUTDOWN;
        }
        if (w <= 0) {
            return XB_ERR_IO;
        }
    }
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Buffered TLS reader and strict HTTP/1.1 parser                            */
/* ------------------------------------------------------------------------- */

typedef struct XbReader {
    SSL *ssl;
    xb_sock_t fd;
    xb_sock_t wake_fd;
    uint64_t overall_deadline_ms;
    uint64_t idle_timeout_ms;
    const uint8_t *init;
    size_t init_len;
    size_t init_pos;
    uint8_t buf[16384];
    size_t pos;
    size_t len;
} XbReader;

/* Returns 1 with bytes available, 0 on clean TLS close_notify EOF,
 * or negative XB_ERR_* code on error/timeout/shutdown. */
static int xb_reader_fill(XbReader *r) {
    uint64_t idle_deadline = 0u;
    uint64_t idle_ms = (r->idle_timeout_ms > 0u) ? r->idle_timeout_ms : XB_IO_IDLE_TIMEOUT_MS;
    if (!xb_refresh_idle_deadline_ms(r->overall_deadline_ms, idle_ms, &idle_deadline)) {
        return XB_ERR_IO;
    }
    for (;;) {
        if (xb_sock_valid(r->wake_fd) && atomic_load(&g_stop_atomic)) {
            return XB_ERR_SHUTDOWN;
        }
        int n = SSL_read(r->ssl, r->buf, (int)sizeof(r->buf));
        if (n > 0) {
            r->pos = 0u;
            r->len = (size_t)n;
            return 1;
        }
        int e = SSL_get_error(r->ssl, n);
        if (e == SSL_ERROR_ZERO_RETURN) {
            return 0;
        }
        short ev;
        if (e == SSL_ERROR_WANT_READ) {
            ev = POLLIN;
        } else if (e == SSL_ERROR_WANT_WRITE) {
            ev = POLLOUT;
        } else {
            ERR_clear_error();
            return XB_ERR_IO;
        }
        int w = xb_poll_fd(r->fd, ev, r->wake_fd, idle_deadline);
        if (w == XB_ERR_SHUTDOWN) {
            return XB_ERR_SHUTDOWN;
        }
        if (w <= 0) {
            return XB_ERR_IO;
        }
    }
}

/* Reads up to max_n bytes (>= 1).  Returns >0 bytes read, 0 clean EOF,
 * or negative XB_ERR_*. */
static int64_t xb_reader_read_some(XbReader *r, uint8_t *dst, size_t max_n) {
    if (max_n == 0u) {
        return 0;
    }
    if (r->init_pos < r->init_len) {
        size_t take = r->init_len - r->init_pos;
        if (take > max_n) {
            take = max_n;
        }
        memcpy(dst, r->init + r->init_pos, take);
        r->init_pos += take;
        return (int64_t)take;
    }
    if (r->pos < r->len) {
        size_t take = r->len - r->pos;
        if (take > max_n) {
            take = max_n;
        }
        memcpy(dst, r->buf + r->pos, take);
        r->pos += take;
        return (int64_t)take;
    }
    int f = xb_reader_fill(r);
    if (f <= 0) {
        return (int64_t)f;
    }
    size_t take = r->len - r->pos;
    if (take > max_n) {
        take = max_n;
    }
    memcpy(dst, r->buf + r->pos, take);
    r->pos += take;
    return (int64_t)take;
}

/* Reads exact n bytes.  Returns 1 ok, 0 EOF before n bytes, or negative XB_ERR_*. */
static int xb_reader_read_exact(XbReader *r, uint8_t *dst, size_t n) {
    size_t done = 0u;
    while (done < n) {
        int64_t got = xb_reader_read_some(r, dst + done, n - done);
        if (got <= 0) {
            return (int)got;
        }
        done += (size_t)got;
    }
    return 1;
}

/* Reads exact n bytes and discards them using a stack buffer. */
static int xb_reader_discard_exact(XbReader *r, size_t n) {
    uint8_t scratch[4096];
    size_t done = 0u;
    while (done < n) {
        size_t want = n - done;
        if (want > sizeof(scratch)) {
            want = sizeof(scratch);
        }
        int64_t got = xb_reader_read_some(r, scratch, want);
        if (got <= 0) {
            return (int)got;
        }
        done += (size_t)got;
    }
    return 1;
}

/* Reads one strict CRLF-terminated ASCII/HTAB line (without CRLF).
 * Returns line length (>= 0) or negative XB_ERR_*. */
static int64_t xb_reader_line_crlf(XbReader *r, char *dst, size_t cap) {
    if (cap == 0u) {
        return XB_ERR_HTTP;
    }
    size_t n = 0u;
    for (;;) {
        uint8_t c = 0u;
        int got = xb_reader_read_exact(r, &c, 1u);
        if (got == 0) {
            return XB_ERR_HTTP;
        }
        if (got < 0) {
            return got;
        }
        if (c == '\r') {
            uint8_t lf = 0u;
            int got2 = xb_reader_read_exact(r, &lf, 1u);
            if (got2 == 0) {
                return XB_ERR_HTTP;
            }
            if (got2 < 0) {
                return got2;
            }
            if (lf != '\n') {
                return XB_ERR_HTTP;
            }
            dst[n] = '\0';
            return (int64_t)n;
        }
        if (c == '\n') {
            return XB_ERR_HTTP;
        }
        if ((c < 0x20u && c != '\t') || c > 0x7eu || n + 1u >= cap) {
            return XB_ERR_HTTP;
        }
        dst[n++] = (char)c;
    }
}

static int xb_is_tchar(uint8_t c) {
    if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')) {
        return 1;
    }
    switch (c) {
    case '!': case '#': case '$': case '%': case '&': case '\'':
    case '*': case '+': case '-': case '.': case '^': case '_':
    case '`': case '|': case '~':
        return 1;
    default:
        return 0;
    }
}

static int xb_parse_decimal_u64_slice(const uint8_t *s, size_t len, uint64_t *out) {
    if (!s || len == 0u) {
        return 0;
    }
    uint64_t v = 0u;
    for (size_t i = 0u; i < len; i++) {
        uint8_t c = s[i];
        if (c < '0' || c > '9') {
            return 0;
        }
        uint64_t d = (uint64_t)(c - '0');
        if (v > (UINT64_MAX - d) / 10u) {
            return 0;
        }
        v = v * 10u + d;
    }
    *out = v;
    return 1;
}

static int xb_parse_hex_u64_slice(const char *s, size_t len, uint64_t *out) {
    if (!s || len == 0u || len > 16u) {
        return 0;
    }
    uint64_t v = 0u;
    for (size_t i = 0u; i < len; i++) {
        char c = s[i];
        uint64_t d;
        if (c >= '0' && c <= '9') {
            d = (uint64_t)(c - '0');
        } else if (c >= 'a' && c <= 'f') {
            d = (uint64_t)(c - 'a' + 10);
        } else if (c >= 'A' && c <= 'F') {
            d = (uint64_t)(c - 'A' + 10);
        } else {
            return 0;
        }
        if (v > (UINT64_MAX - d) / 16u) {
            return 0;
        }
        v = v * 16u + d;
    }
    *out = v;
    return 1;
}

typedef struct XbHttpHead {
    int status;
    int chunked;
    int have_cl;
    uint64_t content_len;
    size_t hdr_len;
    size_t header_end;
} XbHttpHead;

static int xb_http_read_headers(SSL *ssl, xb_sock_t fd, xb_sock_t wake_fd,
                                uint64_t overall_deadline_ms,
                                uint64_t idle_timeout_ms,
                                uint8_t *hdr, XbHttpHead *out) {
    memset(out, 0, sizeof(*out));
    size_t hdr_len = 0u;
    uint64_t idle_deadline = 0u;
    if (!xb_refresh_idle_deadline_ms(overall_deadline_ms, idle_timeout_ms, &idle_deadline)) {
        return XB_ERR_IO;
    }

    for (int interim = 0; interim <= XB_MAX_INTERIM_RESP; interim++) {
        size_t header_end = 0u;
        int have_end = 0;
        size_t scan_from = 0u;
        while (!have_end) {
            for (size_t i = scan_from; i + 3u < hdr_len; i++) {
                if (hdr[i] == '\r' && hdr[i + 1u] == '\n' &&
                    hdr[i + 2u] == '\r' && hdr[i + 3u] == '\n') {
                    header_end = i + 4u;
                    have_end = 1;
                    break;
                }
            }
            if (have_end) {
                break;
            }
            if (hdr_len >= 3u) {
                scan_from = hdr_len - 3u;
            }
            if (hdr_len >= XB_MAX_HTTP_HEADER) {
                return XB_ERR_HTTP;
            }
            if (xb_sock_valid(wake_fd) && atomic_load(&g_stop_atomic)) {
                return XB_ERR_SHUTDOWN;
            }
            size_t want = XB_MAX_HTTP_HEADER - hdr_len;
            if (want > 4096u) {
                want = 4096u;
            }
            int n = SSL_read(ssl, hdr + hdr_len, (int)want);
            if (n > 0) {
                hdr_len += (size_t)n;
                if (!xb_refresh_idle_deadline_ms(overall_deadline_ms, idle_timeout_ms, &idle_deadline)) {
                    return XB_ERR_IO;
                }
                continue;
            }
            int e = SSL_get_error(ssl, n);
            if (e == SSL_ERROR_ZERO_RETURN) {
                return XB_ERR_HTTP;
            }
            short ev;
            if (e == SSL_ERROR_WANT_READ) {
                ev = POLLIN;
            } else if (e == SSL_ERROR_WANT_WRITE) {
                ev = POLLOUT;
            } else {
                ERR_clear_error();
                return XB_ERR_IO;
            }
            int w = xb_poll_fd(fd, ev, wake_fd, idle_deadline);
            if (w == XB_ERR_SHUTDOWN) {
                return XB_ERR_SHUTDOWN;
            }
            if (w <= 0) {
                return XB_ERR_IO;
            }
        }

        if (header_end < 16u) {
            return XB_ERR_HTTP;
        }
        /* Find status line CRLF */
        size_t line_end = 0u;
        int found_crlf = 0;
        for (size_t i = 0u; i + 1u < header_end; i++) {
            if (hdr[i] == '\r' && hdr[i + 1u] == '\n') {
                line_end = i;
                found_crlf = 1;
                break;
            }
            if (hdr[i] == '\r' || hdr[i] == '\n') {
                return XB_ERR_HTTP;
            }
        }
        if (!found_crlf || line_end < 12u) {
            return XB_ERR_HTTP;
        }
        if (memcmp(hdr, "HTTP/1.", 7u) != 0 ||
            (hdr[7] != '0' && hdr[7] != '1') ||
            hdr[8] != ' ') {
            return XB_ERR_HTTP;
        }
        if (hdr[9] < '0' || hdr[9] > '9' ||
            hdr[10] < '0' || hdr[10] > '9' ||
            hdr[11] < '0' || hdr[11] > '9') {
            return XB_ERR_HTTP;
        }
        int status = (hdr[9] - '0') * 100 + (hdr[10] - '0') * 10 + (hdr[11] - '0');
        if (status < 100 || status > 599) {
            return XB_ERR_HTTP;
        }
        if (line_end > 12u) {
            if (hdr[12] != ' ') {
                return XB_ERR_HTTP;
            }
            for (size_t i = 13u; i < line_end; i++) {
                uint8_t c = hdr[i];
                if ((c < 0x20u && c != '\t') || c > 0x7eu) {
                    return XB_ERR_HTTP;
                }
            }
        }

        int have_te = 0;
        int have_cl = 0;
        uint64_t content_len = 0u;
        size_t pos = line_end + 2u;
        size_t headers_end = header_end - 2u;
        size_t header_count = 0u;

        while (pos < headers_end) {
            size_t eol = pos;
            while (eol + 1u < header_end && !(hdr[eol] == '\r' && hdr[eol + 1u] == '\n')) {
                if (hdr[eol] == '\r' || hdr[eol] == '\n') {
                    return XB_ERR_HTTP;
                }
                eol++;
            }
            if (eol + 1u >= header_end) {
                return XB_ERR_HTTP;
            }
            size_t llen = eol - pos;
            if (llen == 0u || ++header_count > XB_MAX_HTTP_HEADERS) {
                return XB_ERR_HTTP;
            }
            const uint8_t *line = hdr + pos;
            size_t colon = llen;
            for (size_t i = 0u; i < llen; i++) {
                if (line[i] == ':') {
                    colon = i;
                    break;
                }
            }
            if (colon == 0u || colon == llen) {
                return XB_ERR_HTTP;
            }
            for (size_t i = 0u; i < colon; i++) {
                if (!xb_is_tchar(line[i])) {
                    return XB_ERR_HTTP;
                }
            }
            size_t vs = colon + 1u;
            while (vs < llen && (line[vs] == ' ' || line[vs] == '\t')) {
                vs++;
            }
            size_t ve = llen;
            while (ve > vs && (line[ve - 1u] == ' ' || line[ve - 1u] == '\t')) {
                ve--;
            }
            for (size_t i = vs; i < ve; i++) {
                uint8_t c = line[i];
                if ((c < 0x20u && c != '\t') || c > 0x7eu) {
                    return XB_ERR_HTTP;
                }
            }
            size_t vlen = ve - vs;
            if (colon == 14u && strncasecmp((const char *)line, "content-length", 14u) == 0) {
                uint64_t v = 0u;
                if (!xb_parse_decimal_u64_slice(line + vs, vlen, &v)) {
                    return XB_ERR_HTTP;
                }
                if (have_cl && v != content_len) {
                    return XB_ERR_HTTP;
                }
                have_cl = 1;
                content_len = v;
            } else if (colon == 17u && strncasecmp((const char *)line, "transfer-encoding", 17u) == 0) {
                /* Strict RFC 9112: reject duplicate or stacked transfer codings. */
                if (have_te) {
                    return XB_ERR_HTTP;
                }
                if (vlen != 7u || strncasecmp((const char *)(line + vs), "chunked", 7u) != 0) {
                    return XB_ERR_HTTP;
                }
                have_te = 1;
            }
            pos = eol + 2u;
        }
        if (pos != headers_end) {
            return XB_ERR_HTTP;
        }
        if (have_te && have_cl) {
            return XB_ERR_HTTP;
        }

        if (status >= 100 && status < 200) {
            if (status == 101 || have_te || have_cl || interim == XB_MAX_INTERIM_RESP) {
                return XB_ERR_HTTP;
            }
            size_t rem = hdr_len - header_end;
            if (rem > 0u) {
                memmove(hdr, hdr + header_end, rem);
            }
            hdr_len = rem;
            continue;
        }

        out->status = status;
        out->chunked = have_te;
        out->have_cl = have_cl;
        out->content_len = content_len;
        out->hdr_len = hdr_len;
        out->header_end = header_end;
        return 0;
    }
    return XB_ERR_HTTP;
}

static int xb_buf_reserve(uint8_t **buf, size_t *cap, size_t need, size_t limit) {
    if (need > limit) {
        return XB_ERR_HTTP;
    }
    if (need <= *cap) {
        return 0;
    }
    size_t new_cap = (*cap == 0u) ? XB_GET_INIT_CAP : *cap;
    if (new_cap > limit) {
        new_cap = limit;
    }
    while (new_cap < need) {
        if (new_cap >= limit || new_cap > SIZE_MAX / 2u) {
            new_cap = limit;
            break;
        }
        new_cap *= 2u;
    }
    if (new_cap > limit) {
        new_cap = limit;
    }
    if (new_cap < need) {
        return XB_ERR_HTTP;
    }
    uint8_t *next = (*buf == NULL)
        ? (uint8_t *)malloc(new_cap)
        : (uint8_t *)realloc(*buf, new_cap);
    if (!next) {
        return XB_ERR_INVALID;
    }
    *buf = next;
    *cap = new_cap;
    return 0;
}

/* Reads HTTP response body (accumulate into *out_buf when accumulate != 0,
 * otherwise drain and discard with zero heap allocation). */
static int xb_http_read_body(XbReader *r, const XbHttpHead *head,
                             size_t limit, int accumulate,
                             uint8_t **out_buf, size_t *out_len) {
    *out_len = 0u;
    if (out_buf) {
        *out_buf = NULL;
    }
    if (head->status == 204 || head->status == 304) {
        return 0;
    }

    uint8_t *buf = NULL;
    size_t cap = 0u;
    size_t total = 0u;
    int rc = 0;

    if (head->chunked) {
        for (;;) {
            char line[XB_MAX_CHUNK_LINE];
            int64_t ll = xb_reader_line_crlf(r, line, sizeof(line));
            if (ll < 0) {
                rc = (int)ll;
                goto fail;
            }
            const char *p = line;
            const char *end = line + (size_t)ll;
            const char *semi = (const char *)memchr(p, ';', (size_t)(end - p));
            const char *hex_end = semi ? semi : end;
            while (hex_end > p && (hex_end[-1] == ' ' || hex_end[-1] == '\t')) {
                hex_end--;
            }
            uint64_t chunk = 0u;
            if (!xb_parse_hex_u64_slice(p, (size_t)(hex_end - p), &chunk)) {
                rc = XB_ERR_HTTP;
                goto fail;
            }
            if (chunk == 0u) {
                size_t trailer_total = 0u;
                size_t trailer_lines = 0u;
                for (;;) {
                    char tline[XB_MAX_CHUNK_LINE];
                    int64_t tl = xb_reader_line_crlf(r, tline, sizeof(tline));
                    if (tl < 0) {
                        rc = (int)tl;
                        goto fail;
                    }
                    if (tl == 0) {
                        break;
                    }
                    trailer_total += (size_t)tl;
                    if (++trailer_lines > XB_MAX_TRAILER_LINES || trailer_total > XB_MAX_TRAILERS) {
                        rc = XB_ERR_HTTP;
                        goto fail;
                    }
                }
                break;
            }
            if (chunk > (uint64_t)(limit - total)) {
                rc = XB_ERR_HTTP;
                goto fail;
            }
            if (accumulate) {
                rc = xb_buf_reserve(&buf, &cap, total + (size_t)chunk, limit);
                if (rc != 0) {
                    goto fail;
                }
                int rr = xb_reader_read_exact(r, buf + total, (size_t)chunk);
                if (rr <= 0) {
                    rc = (rr == 0) ? XB_ERR_HTTP : rr;
                    goto fail;
                }
            } else {
                int rr = xb_reader_discard_exact(r, (size_t)chunk);
                if (rr <= 0) {
                    rc = (rr == 0) ? XB_ERR_HTTP : rr;
                    goto fail;
                }
            }
            total += (size_t)chunk;
            uint8_t crlf[2];
            int cr = xb_reader_read_exact(r, crlf, 2u);
            if (cr <= 0 || crlf[0] != '\r' || crlf[1] != '\n') {
                rc = (cr < 0) ? cr : XB_ERR_HTTP;
                goto fail;
            }
        }
    } else if (head->have_cl) {
        if (head->content_len > (uint64_t)limit) {
            rc = XB_ERR_HTTP;
            goto fail;
        }
        size_t need = (size_t)head->content_len;
        if (need > 0u) {
            if (accumulate) {
                buf = (uint8_t *)malloc(need);
                if (!buf) {
                    rc = XB_ERR_INVALID;
                    goto fail;
                }
                cap = need;
                int rr = xb_reader_read_exact(r, buf, need);
                if (rr <= 0) {
                    rc = (rr == 0) ? XB_ERR_HTTP : rr;
                    goto fail;
                }
            } else {
                int rr = xb_reader_discard_exact(r, need);
                if (rr <= 0) {
                    rc = (rr == 0) ? XB_ERR_HTTP : rr;
                    goto fail;
                }
            }
            total = need;
        }
    } else {
        /* Close-delimited body: require clean TLS close_notify EOF. */
        uint8_t scratch[4096];
        for (;;) {
            if (total == limit) {
                uint8_t extra = 0u;
                int64_t got = xb_reader_read_some(r, &extra, 1u);
                if (got == 0) {
                    break;
                }
                rc = (got < 0) ? (int)got : XB_ERR_HTTP;
                goto fail;
            }
            size_t avail = limit - total;
            if (accumulate) {
                size_t want = avail;
                if (want > 16384u) {
                    want = 16384u;
                }
                rc = xb_buf_reserve(&buf, &cap, total + want, limit);
                if (rc != 0) {
                    goto fail;
                }
                int64_t got = xb_reader_read_some(r, buf + total, want);
                if (got == 0) {
                    break;
                }
                if (got < 0) {
                    rc = (int)got;
                    goto fail;
                }
                total += (size_t)got;
            } else {
                size_t want = avail;
                if (want > sizeof(scratch)) {
                    want = sizeof(scratch);
                }
                int64_t got = xb_reader_read_some(r, scratch, want);
                if (got == 0) {
                    break;
                }
                if (got < 0) {
                    rc = (int)got;
                    goto fail;
                }
                total += (size_t)got;
            }
        }
    }

    if (accumulate && out_buf) {
        *out_buf = buf;
    } else {
        free(buf);
    }
    *out_len = total;
    return 0;

fail:
    free(buf);
    return rc;
}

/* ------------------------------------------------------------------------- */
/* Synchronous HTTPS GET (allowlisted Mojang endpoints only)                 */
/* ------------------------------------------------------------------------- */

uint64_t xb_http_tls_get_begin(const uint8_t *url, size_t url_len,
                               uint64_t limit,
                               uint8_t *err_out, size_t err_cap) {
    char host[64];
    char path[XB_MAX_PATH + 1u];
    size_t path_len = 0u;
    if (!xb_parse_url(url, url_len, XB_MODE_GET, host, path, &path_len)) {
        xb_write_err(err_out, err_cap, "url rejected by get allowlist");
        return 0u;
    }
    if (limit == 0u || limit > XB_MAX_GET_LIMIT) {
        xb_write_err(err_out, err_cap, "invalid response limit");
        return 0u;
    }

    uint64_t now = 0u;
    if (!xb_now_ms(&now)) {
        xb_write_err(err_out, err_cap, "monotonic clock unavailable");
        return 0u;
    }
    uint64_t overall_deadline = xb_deadline_after(now, XB_GET_DEADLINE_MS);

    XbSigpipeGuard sg;
    xb_sigpipe_enter(&sg);

    SSL_CTX *ctx = NULL;
    SSL *ssl = NULL;
    xb_sock_t fd = XB_INVALID_SOCK;
    uint8_t *hdr = NULL;
    char *req = NULL;
    uint8_t *body = NULL;
    size_t body_len = 0u;
    uint64_t handle = 0u;
    int clean_done = 0;

    const char *conn_err = "tls connect failed";
    if (xb_connect_tls(host, 0u, XB_INVALID_SOCK, overall_deadline, &ctx, &ssl, &fd, &conn_err) != 0) {
        xb_write_err(err_out, err_cap, conn_err);
        goto done;
    }

    size_t host_len = strlen(host);
    size_t req_cap = path_len + host_len + 160u;
    req = (char *)malloc(req_cap);
    if (!req) {
        xb_write_err(err_out, err_cap, "out of memory");
        goto done;
    }
    int rn = snprintf(req, req_cap,
                      "GET %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen\r\n"
                      "Accept: */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "Connection: close\r\n\r\n",
                      path, host);
    if (rn <= 0 || (size_t)rn >= req_cap) {
        xb_write_err(err_out, err_cap, "request formatting failed");
        goto done;
    }
    if (xb_ssl_write_all(ssl, fd, XB_INVALID_SOCK, overall_deadline, XB_IO_IDLE_TIMEOUT_MS,
                         (const uint8_t *)req, (size_t)rn) != 0) {
        xb_write_err(err_out, err_cap, "https request write failed");
        goto done;
    }

    hdr = (uint8_t *)malloc(XB_MAX_HTTP_HEADER + 1u);
    if (!hdr) {
        xb_write_err(err_out, err_cap, "out of memory");
        goto done;
    }
    XbHttpHead head;
    int hrc = xb_http_read_headers(ssl, fd, XB_INVALID_SOCK, overall_deadline, XB_IO_IDLE_TIMEOUT_MS, hdr, &head);
    if (hrc != 0) {
        xb_write_err(err_out, err_cap,
                     (hrc == XB_ERR_IO) ? "https header read timeout or error"
                                        : "malformed https response headers");
        goto done;
    }
    if (head.status != 200) {
        char sbuf[48];
        (void)snprintf(sbuf, sizeof(sbuf), "http status %d", head.status);
        xb_write_err(err_out, err_cap, sbuf);
        goto done;
    }

    XbReader reader;
    memset(&reader, 0, sizeof(reader));
    reader.ssl = ssl;
    reader.fd = fd;
    reader.wake_fd = XB_INVALID_SOCK;
    reader.overall_deadline_ms = overall_deadline;
    reader.init = hdr + head.header_end;
    reader.init_len = head.hdr_len - head.header_end;

    int brc = xb_http_read_body(&reader, &head, (size_t)limit, 1, &body, &body_len);
    if (brc != 0) {
        xb_write_err(err_out, err_cap,
                     (brc == XB_ERR_IO) ? "https body read timeout or error"
                                        : "https body framing or size error");
        goto done;
    }
    clean_done = 1;

    XbGetBuf *gb = (XbGetBuf *)calloc(1u, sizeof(*gb));
    if (!gb) {
        xb_write_err(err_out, err_cap, "out of memory");
        goto done;
    }
    gb->data = body;
    gb->len = body_len;
    body = NULL;
    handle = xb_get_handle_add(gb);
    if (handle == 0u) {
        free(gb->data);
        free(gb);
        xb_write_err(err_out, err_cap, "too many active get handles");
        goto done;
    }

done:
    if (ssl) {
        if (clean_done && !SSL_in_init(ssl)) {
            (void)SSL_shutdown(ssl);
        }
        SSL_free(ssl);
    }
    if (ctx) {
        SSL_CTX_free(ctx);
    }
    if (xb_sock_valid(fd)) {
        xb_sock_close(fd);
    }
    free(hdr);
    free(req);
    free(body);
    xb_sigpipe_leave(&sg);
    return handle;
}

/* ------------------------------------------------------------------------- */
/* Short synchronous TLS HTTP/1.1 service exchange (operator-pinned host)    */
/* ------------------------------------------------------------------------- */

static int xb_hex_nibble(uint8_t c) {
    if (c >= '0' && c <= '9') {
        return (int)(c - '0');
    }
    if (c >= 'A' && c <= 'F') {
        return (int)(c - 'A' + 10);
    }
    if (c >= 'a' && c <= 'f') {
        return (int)(c - 'a' + 10);
    }
    return -1;
}

static int xb_is_bad_dot_segment(const uint8_t *path, size_t start, size_t end) {
    size_t seg_len = end - start;
    if (seg_len == 1u && path[start] == '.') {
        return 1;
    }
    if (seg_len == 2u && path[start] == '.' && path[start + 1u] == '.') {
        return 1;
    }
    if (seg_len >= 2u && path[start] == '.' && path[start + 1u] == ';') {
        return 1;
    }
    if (seg_len >= 3u && path[start] == '.' && path[start + 1u] == '.' && path[start + 2u] == ';') {
        return 1;
    }
    return 0;
}

static int xb_validate_service_path(const uint8_t *path, size_t path_len) {
    if (!path || path_len == 0u || path_len > XB_MAX_PATH || path[0] != '/') {
        return 0;
    }
    int in_query = 0;
    size_t seg_start = 1u;
    size_t i = 1u;
    while (i < path_len) {
        uint8_t c = path[i];
        if (c < 0x21u || c > 0x7eu || c == '\\' || c == '#') {
            return 0;
        }
        if (!in_query) {
            if (c == '?') {
                if (xb_is_bad_dot_segment(path, seg_start, i)) {
                    return 0;
                }
                in_query = 1;
                i++;
            } else if (c == '/') {
                if (i == seg_start || xb_is_bad_dot_segment(path, seg_start, i)) {
                    return 0;
                }
                seg_start = i + 1u;
                i++;
            } else if (c == '%') {
                if (i + 2u >= path_len) {
                    return 0;
                }
                int hi = xb_hex_nibble(path[i + 1u]);
                int lo = xb_hex_nibble(path[i + 2u]);
                if (hi < 0 || lo < 0) {
                    return 0;
                }
                uint8_t dec = (uint8_t)((hi << 4) | lo);
                if (dec <= 0x20u || dec >= 0x7fu || dec == '#' || dec == '%' ||
                    dec == '.' || dec == '/' || dec == '?' || dec == '\\') {
                    return 0;
                }
                i += 3u;
            } else {
                i++;
            }
        } else {
            if (c == '%') {
                if (i + 2u >= path_len) {
                    return 0;
                }
                int hi = xb_hex_nibble(path[i + 1u]);
                int lo = xb_hex_nibble(path[i + 2u]);
                if (hi < 0 || lo < 0) {
                    return 0;
                }
                uint8_t dec = (uint8_t)((hi << 4) | lo);
                if (dec == 0u || dec == '\n' || dec == '\r') {
                    return 0;
                }
                i += 3u;
            } else {
                i++;
            }
        }
    }
    if (!in_query && xb_is_bad_dot_segment(path, seg_start, path_len)) {
        return 0;
    }
    return 1;
}

static int xb_validate_service_header_name(const uint8_t *name, size_t name_len) {
    if (!name || name_len < 3u || name_len > XB_MAX_SERVICE_HEADER_NAME) {
        return 0;
    }
    if ((name[0] != 'X' && name[0] != 'x') || name[1] != '-') {
        return 0;
    }
    for (size_t i = 2u; i < name_len; i++) {
        if (!xb_is_tchar(name[i])) {
            return 0;
        }
    }
    return 1;
}

static int xb_validate_service_header_value(const uint8_t *val, size_t val_len) {
    if (!val || val_len == 0u || val_len > XB_MAX_AUTH_HEADER) {
        return 0;
    }
    for (size_t i = 0u; i < val_len; i++) {
        uint8_t c = val[i];
        /* Safe visible ASCII only: no whitespace, controls, non-ASCII, or markup. */
        if (c < 0x21u || c > 0x7eu || c == '<' || c == '>') {
            return 0;
        }
    }
    return 1;
}

/* Performs one short verified TLS 1.2/1.3 HTTP/1.1 GET or POST exchange to an
 * operator-pinned bare DNS hostname on port 443 (no loopback/test override, no
 * redirect following).  `timeout_ms` must be in 1..15000 and bounds both the
 * overall monotonic deadline and per-step I/O progress timeout.  Writes the
 * four little-endian bytes of the actual HTTP status (100..599) into `code_out`
 * and returns a non-zero GET handle (including for empty 204 responses) to be
 * read via `get_len`/`get_copy` and freed via `get_free`.  On failure writes a
 * negative XB_ERR_* code (when `code_out` has >= 4 bytes) and returns 0. */
uint64_t xb_http_tls_service_exchange(const uint8_t *host, size_t host_len,
                                      const uint8_t *method, size_t method_len,
                                      const uint8_t *path, size_t path_len,
                                      const uint8_t *header_name, size_t header_name_len,
                                      const uint8_t *header_value, size_t header_value_len,
                                      const uint8_t *body, size_t body_len,
                                      uint32_t timeout_ms,
                                      uint8_t *code_out, size_t code_cap) {
    if (!code_out || code_cap < 4u) {
        return 0u;
    }
    xb_write_i32_le(code_out, code_cap, XB_ERR_INVALID);

    if (timeout_ms < XB_EXCHANGE_MIN_TIMEOUT_MS || timeout_ms > XB_EXCHANGE_MAX_TIMEOUT_MS) {
        return 0u;
    }
    if (!xb_validate_dns_host_slice(host, host_len)) {
        return 0u;
    }
    int is_post = 0;
    if (xb_exact_eq(method, method_len, "GET")) {
        is_post = 0;
    } else if (xb_exact_eq(method, method_len, "POST")) {
        is_post = 1;
    } else {
        return 0u;
    }
    if (!xb_validate_service_path(path, path_len)) {
        return 0u;
    }
    if (!xb_validate_service_header_name(header_name, header_name_len) ||
        !xb_validate_service_header_value(header_value, header_value_len)) {
        return 0u;
    }
    if ((!is_post && body_len > 0u) || body_len > XB_MAX_POST_BODY || (body_len > 0u && !body)) {
        return 0u;
    }

    char host_s[XB_MAX_DNS_HOST + 1u];
    char path_s[XB_MAX_PATH + 1u];
    char hdr_name_s[XB_MAX_SERVICE_HEADER_NAME + 1u];
    char hdr_val_s[XB_MAX_AUTH_HEADER + 1u];
    memcpy(host_s, host, host_len);
    host_s[host_len] = '\0';
    memcpy(path_s, path, path_len);
    path_s[path_len] = '\0';
    memcpy(hdr_name_s, header_name, header_name_len);
    hdr_name_s[header_name_len] = '\0';
    memcpy(hdr_val_s, header_value, header_value_len);
    hdr_val_s[header_value_len] = '\0';

    uint64_t now = 0u;
    if (!xb_now_ms(&now)) {
        OPENSSL_cleanse(path_s, path_len);
        OPENSSL_cleanse(hdr_name_s, header_name_len);
        OPENSSL_cleanse(hdr_val_s, header_value_len);
        return 0u;
    }
    uint64_t progress_ms = (uint64_t)timeout_ms;
    uint64_t overall_deadline = xb_deadline_after(now, progress_ms);

    XbSigpipeGuard sg;
    xb_sigpipe_enter(&sg);

    SSL_CTX *ctx = NULL;
    SSL *ssl = NULL;
    xb_sock_t fd = XB_INVALID_SOCK;
    char *req_hdr = NULL;
    size_t req_hdr_cap = 0u;
    uint8_t *resp_hdr = NULL;
    uint8_t *resp_body = NULL;
    size_t resp_body_len = 0u;
    uint64_t handle = 0u;
    int32_t err_code = XB_ERR_INVALID;
    int clean_done = 0;

    const char *conn_err = NULL;
    int crc = xb_connect_tls(host_s, 0u, XB_INVALID_SOCK, overall_deadline, &ctx, &ssl, &fd, &conn_err);
    if (crc != 0) {
        err_code = crc;
        goto done;
    }

    char cl_line[48];
    cl_line[0] = '\0';
    if (is_post) {
        int cn = snprintf(cl_line, sizeof(cl_line), "Content-Length: %zu\r\n", body_len);
        if (cn <= 0 || (size_t)cn >= sizeof(cl_line)) {
            goto done;
        }
    }

    req_hdr_cap = method_len + path_len + host_len + header_name_len + header_value_len + 256u;
    req_hdr = (char *)malloc(req_hdr_cap);
    if (!req_hdr) {
        goto done;
    }
    int hn = snprintf(req_hdr, req_hdr_cap,
                      "%s %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen\r\n"
                      "Accept: application/json, */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "%s%s"
                      "%s: %s\r\n"
                      "Connection: close\r\n\r\n",
                      is_post ? "POST" : "GET", path_s, host_s,
                      is_post ? "Content-Type: application/json\r\n" : "",
                      cl_line,
                      hdr_name_s, hdr_val_s);
    if (hn <= 0 || (size_t)hn >= req_hdr_cap) {
        goto done;
    }

    int wrc = xb_ssl_write_all(ssl, fd, XB_INVALID_SOCK, overall_deadline, progress_ms,
                               (const uint8_t *)req_hdr, (size_t)hn);
    if (wrc != 0) {
        err_code = wrc;
        goto done;
    }
    if (is_post && body_len > 0u && body != NULL) {
        wrc = xb_ssl_write_all(ssl, fd, XB_INVALID_SOCK, overall_deadline, progress_ms, body, body_len);
        if (wrc != 0) {
            err_code = wrc;
            goto done;
        }
    }

    resp_hdr = (uint8_t *)malloc(XB_MAX_HTTP_HEADER + 1u);
    if (!resp_hdr) {
        goto done;
    }
    XbHttpHead head;
    int hrc = xb_http_read_headers(ssl, fd, XB_INVALID_SOCK, overall_deadline, progress_ms, resp_hdr, &head);
    if (hrc != 0) {
        err_code = hrc;
        goto done;
    }
    if (head.status < 100 || head.status > 599) {
        err_code = XB_ERR_HTTP;
        goto done;
    }

    XbReader reader;
    memset(&reader, 0, sizeof(reader));
    reader.ssl = ssl;
    reader.fd = fd;
    reader.wake_fd = XB_INVALID_SOCK;
    reader.overall_deadline_ms = overall_deadline;
    reader.idle_timeout_ms = progress_ms;
    reader.init = resp_hdr + head.header_end;
    reader.init_len = head.hdr_len - head.header_end;

    int brc = xb_http_read_body(&reader, &head, XB_MAX_POST_BODY, 1, &resp_body, &resp_body_len);
    if (brc != 0) {
        err_code = brc;
        goto done;
    }
    clean_done = 1;

    XbGetBuf *gb = (XbGetBuf *)calloc(1u, sizeof(*gb));
    if (!gb) {
        goto done;
    }
    gb->data = resp_body;
    gb->len = resp_body_len;
    resp_body = NULL;
    handle = xb_get_handle_add(gb);
    if (handle == 0u) {
        if (gb->data) {
            OPENSSL_cleanse(gb->data, gb->len);
            free(gb->data);
        }
        free(gb);
        goto done;
    }
    xb_write_i32_le(code_out, code_cap, (int32_t)head.status);

done:
    if (handle == 0u) {
        xb_write_i32_le(code_out, code_cap, err_code);
    }
    if (ssl) {
        if (clean_done && !SSL_in_init(ssl)) {
            (void)SSL_shutdown(ssl);
        }
        SSL_free(ssl);
    }
    if (ctx) {
        SSL_CTX_free(ctx);
    }
    if (xb_sock_valid(fd)) {
        xb_sock_close(fd);
    }
    if (req_hdr) {
        OPENSSL_cleanse(req_hdr, req_hdr_cap);
        free(req_hdr);
    }
    OPENSSL_cleanse(path_s, path_len);
    OPENSSL_cleanse(hdr_name_s, header_name_len);
    OPENSSL_cleanse(hdr_val_s, header_value_len);
    free(resp_hdr);
    if (resp_body) {
        if (resp_body_len > 0u) {
            OPENSSL_cleanse(resp_body, resp_body_len);
        }
        free(resp_body);
    }
    xb_sigpipe_leave(&sg);
    return handle;
}

static int xb_connect_tls_replay(const char *host, uint16_t port,
                                 const char *ca_file,
                                 uint64_t overall_deadline_ms,
                                 SSL_CTX **out_ctx, SSL **out_ssl,
                                 xb_sock_t *out_fd) {
    *out_ctx = NULL;
    *out_ssl = NULL;
    *out_fd = XB_INVALID_SOCK;
    if (!xb_wsa_ensure() || port == 0u || !host || host[0] == '\0') {
        return XB_ERR_INVALID;
    }
    int has_ca = (ca_file != NULL && ca_file[0] != '\0');
    int is_loopback_ip = (strcmp(host, "127.0.0.1") == 0);
    int is_localhost = (strcmp(host, "localhost") == 0);
    if (is_loopback_ip || is_localhost) {
        if (!has_ca) {
            return XB_ERR_INVALID;
        }
    } else if (!xb_validate_dns_host_cstr(host)) {
        return XB_ERR_INVALID;
    }

    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    if (!ctx) {
        return XB_ERR_TLS;
    }
    if (SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION) != 1 ||
        SSL_CTX_set_max_proto_version(ctx, TLS1_3_VERSION) != 1) {
        ERR_clear_error();
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
    (void)SSL_CTX_set_options(ctx, SSL_OP_NO_COMPRESSION);
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    int trust_ok = has_ca ? xb_configure_explicit_trust_file(ctx, ca_file)
                          : xb_configure_trust_store(ctx);
    if (!trust_ok) {
        SSL_CTX_free(ctx);
        return XB_ERR_TRUST;
    }

    XbResolvedAddrs addrs;
    memset(&addrs, 0, sizeof(addrs));
    if (is_loopback_ip || is_localhost) {
        struct sockaddr_in sin;
        memset(&sin, 0, sizeof(sin));
        sin.sin_family = AF_INET;
        sin.sin_port = htons(port);
        if (inet_pton(AF_INET, "127.0.0.1", &sin.sin_addr) != 1) {
            SSL_CTX_free(ctx);
            return XB_ERR_CONNECT;
        }
        memcpy(&addrs.addrs[0], &sin, sizeof(sin));
        addrs.lens[0] = (socklen_t)sizeof(sin);
        addrs.count = 1u;
    } else {
        uint64_t now = 0u;
        if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
            SSL_CTX_free(ctx);
            return XB_ERR_DNS;
        }
        uint64_t dns_deadline = xb_min_u64(overall_deadline_ms,
                                           xb_deadline_after(now, XB_DNS_TIMEOUT_MS));
        int drc = xb_resolve_bounded(host, port, dns_deadline, 0, &addrs);
        if (drc != 0) {
            SSL_CTX_free(ctx);
            return drc;
        }
    }

    uint64_t now = 0u;
    if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
        SSL_CTX_free(ctx);
        return XB_ERR_CONNECT;
    }
    uint64_t connect_deadline = xb_min_u64(overall_deadline_ms,
                                           xb_deadline_after(now, XB_CONNECT_TIMEOUT_MS));
    xb_sock_t fd = XB_INVALID_SOCK;
    int crc = xb_tcp_connect_addrs(&addrs, XB_INVALID_SOCK, connect_deadline, &fd);
    if (crc != 0 || !xb_sock_valid(fd)) {
        SSL_CTX_free(ctx);
        return XB_ERR_CONNECT;
    }
#ifdef _WIN32
    if ((uint64_t)fd > (uint64_t)INT_MAX) {
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
#endif

    SSL *ssl = SSL_new(ctx);
    if (!ssl) {
        ERR_clear_error();
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
    if (SSL_set_fd(ssl, (int)fd) != 1) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
    SSL_set_hostflags(ssl, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS | X509_CHECK_FLAG_NEVER_CHECK_SUBJECT);
    if (is_loopback_ip) {
        X509_VERIFY_PARAM *vparam = SSL_get0_param(ssl);
        if (!vparam || X509_VERIFY_PARAM_set1_ip_asc(vparam, "127.0.0.1") != 1) {
            ERR_clear_error();
            SSL_free(ssl);
            xb_sock_close(fd);
            SSL_CTX_free(ctx);
            return XB_ERR_TLS;
        }
    } else {
        if (SSL_set_tlsext_host_name(ssl, host) != 1 ||
            SSL_set1_host(ssl, host) != 1) {
            ERR_clear_error();
            SSL_free(ssl);
            xb_sock_close(fd);
            SSL_CTX_free(ctx);
            return XB_ERR_TLS;
        }
    }

    if (!xb_now_ms(&now) || now >= overall_deadline_ms) {
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
    uint64_t hs_deadline = xb_min_u64(overall_deadline_ms,
                                      xb_deadline_after(now, XB_HANDSHAKE_TIMEOUT_MS));
    int hrc = xb_ssl_connect_wait(ssl, fd, XB_INVALID_SOCK, hs_deadline);
    if (hrc != 0) {
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return hrc;
    }
    if (SSL_get_verify_result(ssl) != X509_V_OK) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
    X509 *peer = SSL_get1_peer_certificate(ssl);
    if (!peer) {
        ERR_clear_error();
        SSL_free(ssl);
        xb_sock_close(fd);
        SSL_CTX_free(ctx);
        return XB_ERR_TLS;
    }
    X509_free(peer);

    *out_ctx = ctx;
    *out_ssl = ssl;
    *out_fd = fd;
    return 0;
}

/* Performs one verified TLS 1.2/1.3 HTTP/1.1 HEAD or binary POST for replay/arena
 * publication up to 128 MiB.  TLS certificate and hostname/IP verification are
 * always strictly enforced (never bypassed).  Secrets and paths are cleansed
 * before release and never logged.  Returns HTTP status (100..599) or negative
 * XB_ERR_* failure code. */
int32_t xb_http_tls_replay_exchange(const uint8_t *host, size_t host_len,
                                    uint32_t port,
                                    const uint8_t *method, size_t method_len,
                                    const uint8_t *path, size_t path_len,
                                    const uint8_t *header_name, size_t header_name_len,
                                    const uint8_t *header_value, size_t header_value_len,
                                    const uint8_t *ca_bundle, size_t ca_bundle_len,
                                    const uint8_t *body, size_t body_len,
                                    uint32_t timeout_ms) {
    if (port == 0u || port > 65535u) {
        return XB_ERR_INVALID;
    }
    if (timeout_ms < XB_REPLAY_MIN_TIMEOUT_MS || timeout_ms > XB_REPLAY_MAX_TIMEOUT_MS) {
        return XB_ERR_INVALID;
    }
    if (!host || host_len == 0u || host_len > XB_MAX_DNS_HOST) {
        return XB_ERR_INVALID;
    }
    int is_post = 0;
    if (xb_exact_eq(method, method_len, "HEAD")) {
        is_post = 0;
    } else if (xb_exact_eq(method, method_len, "POST")) {
        is_post = 1;
    } else {
        return XB_ERR_INVALID;
    }
    if (!xb_validate_service_path(path, path_len)) {
        return XB_ERR_INVALID;
    }
    if (is_post) {
        if (!xb_validate_service_header_name(header_name, header_name_len) ||
            !xb_validate_service_header_value(header_value, header_value_len)) {
            return XB_ERR_INVALID;
        }
        if (body_len > XB_MAX_REPLAY_UPLOAD_BODY || (body_len > 0u && !body)) {
            return XB_ERR_INVALID;
        }
    } else {
        if (body_len != 0u) {
            return XB_ERR_INVALID;
        }
        if (header_name_len > 0u || header_value_len > 0u) {
            if (!xb_validate_service_header_name(header_name, header_name_len) ||
                !xb_validate_service_header_value(header_value, header_value_len)) {
                return XB_ERR_INVALID;
            }
        }
    }
    if (ca_bundle_len > XB_MAX_CA_PATH || (ca_bundle_len > 0u && !ca_bundle)) {
        return XB_ERR_INVALID;
    }
    for (size_t i = 0u; i < ca_bundle_len; i++) {
        uint8_t c = ca_bundle[i];
        if (c < 0x20u || c == 0x7fu) {
            return XB_ERR_INVALID;
        }
    }

    char host_s[XB_MAX_DNS_HOST + 1u];
    char path_s[XB_MAX_PATH + 1u];
    char hdr_name_s[XB_MAX_SERVICE_HEADER_NAME + 1u];
    char hdr_val_s[XB_MAX_AUTH_HEADER + 1u];
    char *ca_s = NULL;

    memcpy(host_s, host, host_len);
    host_s[host_len] = '\0';
    memcpy(path_s, path, path_len);
    path_s[path_len] = '\0';
    if (header_name_len > 0u) {
        memcpy(hdr_name_s, header_name, header_name_len);
    }
    hdr_name_s[header_name_len] = '\0';
    if (header_value_len > 0u) {
        memcpy(hdr_val_s, header_value, header_value_len);
    }
    hdr_val_s[header_value_len] = '\0';

    if (ca_bundle_len > 0u) {
        ca_s = (char *)malloc(ca_bundle_len + 1u);
        if (!ca_s) {
            OPENSSL_cleanse(path_s, path_len);
            OPENSSL_cleanse(hdr_name_s, header_name_len);
            OPENSSL_cleanse(hdr_val_s, header_value_len);
            return XB_ERR_INVALID;
        }
        memcpy(ca_s, ca_bundle, ca_bundle_len);
        ca_s[ca_bundle_len] = '\0';
    }

    uint64_t now = 0u;
    if (!xb_now_ms(&now)) {
        free(ca_s);
        OPENSSL_cleanse(path_s, path_len);
        OPENSSL_cleanse(hdr_name_s, header_name_len);
        OPENSSL_cleanse(hdr_val_s, header_value_len);
        return XB_ERR_IO;
    }
    uint64_t overall_deadline = xb_deadline_after(now, (uint64_t)timeout_ms);
    uint64_t progress_ms = xb_min_u64((uint64_t)timeout_ms, 30000u);

    XbSigpipeGuard sg;
    xb_sigpipe_enter(&sg);

    SSL_CTX *ctx = NULL;
    SSL *ssl = NULL;
    xb_sock_t fd = XB_INVALID_SOCK;
    char *req_hdr = NULL;
    size_t req_hdr_cap = 0u;
    uint8_t *resp_hdr = NULL;
    int32_t result_code = XB_ERR_INVALID;
    int clean_done = 0;

    int crc = xb_connect_tls_replay(host_s, (uint16_t)port, ca_s, overall_deadline, &ctx, &ssl, &fd);
    if (crc != 0) {
        result_code = crc;
        goto done;
    }

    char host_hdr[XB_MAX_DNS_HOST + 16u];
    if (port == 443u) {
        int hhn = snprintf(host_hdr, sizeof(host_hdr), "%s", host_s);
        if (hhn <= 0 || (size_t)hhn >= sizeof(host_hdr)) {
            goto done;
        }
    } else {
        int hhn = snprintf(host_hdr, sizeof(host_hdr), "%s:%u", host_s, (unsigned)port);
        if (hhn <= 0 || (size_t)hhn >= sizeof(host_hdr)) {
            goto done;
        }
    }

    char cl_line[48];
    cl_line[0] = '\0';
    if (is_post) {
        int cn = snprintf(cl_line, sizeof(cl_line), "Content-Length: %zu\r\n", body_len);
        if (cn <= 0 || (size_t)cn >= sizeof(cl_line)) {
            goto done;
        }
    }

    req_hdr_cap = method_len + path_len + strlen(host_hdr) + header_name_len + header_value_len + 320u;
    req_hdr = (char *)malloc(req_hdr_cap);
    if (!req_hdr) {
        goto done;
    }
    int hn = 0;
    if (header_name_len > 0u) {
        hn = snprintf(req_hdr, req_hdr_cap,
                      "%s %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen\r\n"
                      "Accept: application/json, */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "%s%s"
                      "%s: %s\r\n"
                      "Connection: close\r\n\r\n",
                      is_post ? "POST" : "HEAD", path_s, host_hdr,
                      is_post ? "Content-Type: application/octet-stream\r\n" : "",
                      cl_line,
                      hdr_name_s, hdr_val_s);
    } else {
        hn = snprintf(req_hdr, req_hdr_cap,
                      "%s %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen\r\n"
                      "Accept: application/json, */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "%s%s"
                      "Connection: close\r\n\r\n",
                      is_post ? "POST" : "HEAD", path_s, host_hdr,
                      is_post ? "Content-Type: application/octet-stream\r\n" : "",
                      cl_line);
    }
    if (hn <= 0 || (size_t)hn >= req_hdr_cap) {
        goto done;
    }

    int wrc = xb_ssl_write_all(ssl, fd, XB_INVALID_SOCK, overall_deadline, progress_ms,
                               (const uint8_t *)req_hdr, (size_t)hn);
    if (wrc != 0) {
        result_code = wrc;
        goto done;
    }
    if (is_post && body_len > 0u && body != NULL) {
        wrc = xb_ssl_write_all(ssl, fd, XB_INVALID_SOCK, overall_deadline, progress_ms, body, body_len);
        if (wrc != 0) {
            result_code = wrc;
            goto done;
        }
    }

    resp_hdr = (uint8_t *)malloc(XB_MAX_HTTP_HEADER + 1u);
    if (!resp_hdr) {
        goto done;
    }
    XbHttpHead head;
    int hrc = xb_http_read_headers(ssl, fd, XB_INVALID_SOCK, overall_deadline, progress_ms, resp_hdr, &head);
    if (hrc != 0) {
        result_code = hrc;
        goto done;
    }
    if (head.status < 100 || head.status > 599) {
        result_code = XB_ERR_HTTP;
        goto done;
    }

    if (is_post) {
        XbReader reader;
        memset(&reader, 0, sizeof(reader));
        reader.ssl = ssl;
        reader.fd = fd;
        reader.wake_fd = XB_INVALID_SOCK;
        reader.overall_deadline_ms = overall_deadline;
        reader.idle_timeout_ms = progress_ms;
        reader.init = resp_hdr + head.header_end;
        reader.init_len = head.hdr_len - head.header_end;
        size_t drained = 0u;
        int brc = xb_http_read_body(&reader, &head, XB_MAX_POST_RESP_BODY, 0, NULL, &drained);
        if (brc != 0) {
            result_code = brc;
            goto done;
        }
    }

    clean_done = 1;
    result_code = (int32_t)head.status;

done:
    if (ssl) {
        if (clean_done && !SSL_in_init(ssl)) {
            (void)SSL_shutdown(ssl);
        }
        SSL_free(ssl);
    }
    if (ctx) {
        SSL_CTX_free(ctx);
    }
    if (xb_sock_valid(fd)) {
        xb_sock_close(fd);
    }
    if (req_hdr) {
        OPENSSL_cleanse(req_hdr, req_hdr_cap);
        free(req_hdr);
    }
    free(ca_s);
    OPENSSL_cleanse(path_s, path_len);
    OPENSSL_cleanse(hdr_name_s, header_name_len);
    OPENSSL_cleanse(hdr_val_s, header_value_len);
    free(resp_hdr);
    xb_sigpipe_leave(&sg);
    return result_code;
}

/* ------------------------------------------------------------------------- */
/* Lazy bounded FIFO pthread worker for Discord HTTPS POST                   */
/* ------------------------------------------------------------------------- */

typedef struct XbPostJob {
    char host[32];
    char *path;
    size_t path_len;
    char *body;
    size_t body_len;
    char *auth;
    size_t auth_len;
    uint16_t loopback_port;
} XbPostJob;

static xb_mutex_t g_mu = XB_MUTEX_INITIALIZER;
static xb_cond_t g_cond;
static xb_cond_t g_drain_cond;
static int g_cond_init = 0;

static xb_thread_t g_worker;
static int g_started = 0;
static int g_shutting_down = 0;
static int g_stop = 0;
static int g_in_flight = 0;
static xb_sock_t g_wake_r = XB_INVALID_SOCK;
static xb_sock_t g_wake_w = XB_INVALID_SOCK;

static XbPostJob g_jobs[XB_QUEUE_CAP];
static size_t g_job_head = 0u;
static size_t g_job_tail = 0u;
static size_t g_job_count = 0u;

static int32_t g_statuses[XB_STATUS_CAP];
static size_t g_st_head = 0u;
static size_t g_st_tail = 0u;
static size_t g_st_count = 0u;

static void xb_job_free(XbPostJob *job) {
    if (!job) {
        return;
    }
    if (job->auth) {
        OPENSSL_cleanse(job->auth, job->auth_len);
        free(job->auth);
    }
    if (job->body) {
        OPENSSL_cleanse(job->body, job->body_len);
        free(job->body);
    }
    if (job->path) {
        /* Webhook paths can contain secret tokens. */
        OPENSSL_cleanse(job->path, job->path_len);
        free(job->path);
    }
    OPENSSL_cleanse(job, sizeof(*job));
}

static void xb_status_push_locked(int32_t status) {
    if (g_st_count >= XB_STATUS_CAP) {
        g_st_head = (g_st_head + 1u) % XB_STATUS_CAP;
        g_st_count--;
    }
    g_statuses[g_st_tail] = status;
    g_st_tail = (g_st_tail + 1u) % XB_STATUS_CAP;
    g_st_count++;
}

static int xb_make_wake_pipe(xb_sock_t fds[2]) {
    fds[0] = XB_INVALID_SOCK;
    fds[1] = XB_INVALID_SOCK;
#ifdef _WIN32
    if (!xb_wsa_ensure()) {
        return 0;
    }
    xb_sock_t listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (!xb_sock_valid(listener)) {
        return 0;
    }
    (void)SetHandleInformation((HANDLE)listener, HANDLE_FLAG_INHERIT, 0);
    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = 0;
    if (bind(listener, (const struct sockaddr *)&addr, (int)sizeof(addr)) != 0 ||
        listen(listener, 1) != 0) {
        xb_sock_close(listener);
        return 0;
    }
    int addrlen = (int)sizeof(addr);
    if (getsockname(listener, (struct sockaddr *)&addr, &addrlen) != 0) {
        xb_sock_close(listener);
        return 0;
    }
    xb_sock_t client = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (!xb_sock_valid(client)) {
        xb_sock_close(listener);
        return 0;
    }
    (void)SetHandleInformation((HANDLE)client, HANDLE_FLAG_INHERIT, 0);
    if (connect(client, (const struct sockaddr *)&addr, (int)sizeof(addr)) != 0) {
        xb_sock_close(client);
        xb_sock_close(listener);
        return 0;
    }
    xb_sock_t server = accept(listener, NULL, NULL);
    xb_sock_close(listener);
    if (!xb_sock_valid(server)) {
        xb_sock_close(client);
        return 0;
    }
    (void)SetHandleInformation((HANDLE)server, HANDLE_FLAG_INHERIT, 0);
    if (xb_set_nonblocking(server) != 0 || xb_set_nonblocking(client) != 0) {
        xb_sock_close(server);
        xb_sock_close(client);
        return 0;
    }
    fds[0] = server;
    fds[1] = client;
    return 1;
#else
    if (pipe(fds) != 0) {
        fds[0] = XB_INVALID_SOCK;
        fds[1] = XB_INVALID_SOCK;
        return 0;
    }
    for (int i = 0; i < 2; i++) {
        int fl = fcntl(fds[i], F_GETFL, 0);
        int fdfl = fcntl(fds[i], F_GETFD, 0);
        if (fl < 0 || fcntl(fds[i], F_SETFL, fl | O_NONBLOCK) != 0 ||
            fdfl < 0 || fcntl(fds[i], F_SETFD, fdfl | FD_CLOEXEC) != 0) {
            close(fds[0]);
            close(fds[1]);
            fds[0] = XB_INVALID_SOCK;
            fds[1] = XB_INVALID_SOCK;
            return 0;
        }
    }
    return 1;
#endif
}

static void xb_write_wake_byte(xb_sock_t fd) {
    if (!xb_sock_valid(fd)) {
        return;
    }
#ifdef _WIN32
    char b = 1;
    (void)send(fd, &b, 1, 0);
#else
    XbSigpipeGuard sg;
    xb_sigpipe_enter(&sg);
    uint8_t b = 1u;
    ssize_t r;
    do {
        r = write(fd, &b, 1u);
    } while (r < 0 && errno == EINTR);
    (void)r;
    xb_sigpipe_leave(&sg);
#endif
}

static int32_t xb_execute_post(const XbPostJob *job, xb_sock_t wake_r) {
    uint64_t now = 0u;
    if (!xb_now_ms(&now)) {
        return XB_ERR_INVALID;
    }
    uint64_t overall_deadline = xb_deadline_after(now, XB_POST_DEADLINE_MS);

    SSL_CTX *ctx = NULL;
    SSL *ssl = NULL;
    xb_sock_t fd = XB_INVALID_SOCK;
    char *req_hdr = NULL;
    size_t req_hdr_cap = 0u;
    uint8_t *resp_hdr = NULL;
    int32_t status_out = XB_ERR_INVALID;
    int clean_done = 0;

    const char *conn_err = NULL;
    int crc = xb_connect_tls(job->host, job->loopback_port, wake_r,
                             overall_deadline, &ctx, &ssl, &fd, &conn_err);
    if (crc != 0) {
        status_out = crc;
        goto done;
    }

    size_t host_len = strlen(job->host);
    req_hdr_cap = job->path_len + host_len + job->auth_len + 256u;
    req_hdr = (char *)malloc(req_hdr_cap);
    if (!req_hdr) {
        status_out = XB_ERR_INVALID;
        goto done;
    }
    int hn = 0;
    if (job->auth_len > 0u && job->auth != NULL) {
        hn = snprintf(req_hdr, req_hdr_cap,
                      "POST %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen\r\n"
                      "Accept: application/json, */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "Content-Type: application/json\r\n"
                      "Content-Length: %zu\r\n"
                      "Authorization: %s\r\n"
                      "Connection: close\r\n\r\n",
                      job->path, job->host, job->body_len, job->auth);
    } else {
        hn = snprintf(req_hdr, req_hdr_cap,
                      "POST %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen\r\n"
                      "Accept: application/json, */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "Content-Type: application/json\r\n"
                      "Content-Length: %zu\r\n"
                      "Connection: close\r\n\r\n",
                      job->path, job->host, job->body_len);
    }
    if (hn <= 0 || (size_t)hn >= req_hdr_cap) {
        status_out = XB_ERR_INVALID;
        goto done;
    }

    int wrc = xb_ssl_write_all(ssl, fd, wake_r, overall_deadline, XB_IO_IDLE_TIMEOUT_MS,
                               (const uint8_t *)req_hdr, (size_t)hn);
    if (wrc != 0) {
        status_out = wrc;
        goto done;
    }
    if (job->body_len > 0u && job->body != NULL) {
        wrc = xb_ssl_write_all(ssl, fd, wake_r, overall_deadline, XB_IO_IDLE_TIMEOUT_MS,
                               (const uint8_t *)job->body, job->body_len);
        if (wrc != 0) {
            status_out = wrc;
            goto done;
        }
    }

    resp_hdr = (uint8_t *)malloc(XB_MAX_HTTP_HEADER + 1u);
    if (!resp_hdr) {
        status_out = XB_ERR_INVALID;
        goto done;
    }
    XbHttpHead head;
    int hrc = xb_http_read_headers(ssl, fd, wake_r, overall_deadline, XB_IO_IDLE_TIMEOUT_MS, resp_hdr, &head);
    if (hrc != 0) {
        status_out = hrc;
        goto done;
    }

    XbReader reader;
    memset(&reader, 0, sizeof(reader));
    reader.ssl = ssl;
    reader.fd = fd;
    reader.wake_fd = wake_r;
    reader.overall_deadline_ms = overall_deadline;
    reader.init = resp_hdr + head.header_end;
    reader.init_len = head.hdr_len - head.header_end;

    size_t discarded = 0u;
    int brc = xb_http_read_body(&reader, &head, XB_MAX_POST_RESP_BODY, 0, NULL, &discarded);
    if (brc != 0) {
        status_out = brc;
        goto done;
    }
    clean_done = 1;
    status_out = (int32_t)head.status;

done:
    if (ssl) {
        if (clean_done && !atomic_load(&g_stop_atomic) && !SSL_in_init(ssl)) {
            (void)SSL_shutdown(ssl);
        }
        SSL_free(ssl);
    }
    if (ctx) {
        SSL_CTX_free(ctx);
    }
    if (xb_sock_valid(fd)) {
        xb_sock_close(fd);
    }
    if (req_hdr) {
        OPENSSL_cleanse(req_hdr, req_hdr_cap);
        free(req_hdr);
    }
    free(resp_hdr);
    return status_out;
}

static void *xb_worker_main(void *arg) {
    (void)arg;
    XbSigpipeGuard sg;
    xb_sigpipe_enter(&sg);

    for (;;) {
        xb_mutex_lock(&g_mu);
        while (g_job_count == 0u && !g_stop) {
            xb_cond_wait(&g_cond, &g_mu);
        }
        if (g_stop) {
            xb_mutex_unlock(&g_mu);
            break;
        }
        XbPostJob job = g_jobs[g_job_head];
        memset(&g_jobs[g_job_head], 0, sizeof(g_jobs[g_job_head]));
        g_job_head = (g_job_head + 1u) % XB_QUEUE_CAP;
        g_job_count--;
        g_in_flight = 1;
        xb_sock_t wake_r = g_wake_r;
        xb_mutex_unlock(&g_mu);

        int32_t st = xb_execute_post(&job, wake_r);
        xb_job_free(&job);

        xb_mutex_lock(&g_mu);
        xb_status_push_locked(st);
        g_in_flight = 0;
        if (g_shutting_down && g_job_count == 0u) {
            xb_cond_broadcast(&g_drain_cond);
        }
        xb_mutex_unlock(&g_mu);
    }

    xb_sigpipe_leave(&sg);
    return NULL;
}

#ifdef _WIN32
static unsigned __stdcall xb_worker_thread_proc(void *arg) {
    (void)xb_worker_main(arg);
    return 0;
}
#endif

int32_t xb_http_tls_submit(const uint8_t *url, size_t url_len,
                           const uint8_t *json_body, size_t body_len,
                           const uint8_t *auth_header, size_t auth_len,
                           uint32_t loopback_port) {
    if (loopback_port > 65535u) {
        return 0;
    }
    if (body_len > XB_MAX_POST_BODY || (body_len > 0u && !json_body)) {
        return 0;
    }
    if (!xb_validate_auth(auth_header, auth_len)) {
        return 0;
    }

    char host[64];
    char path[XB_MAX_PATH + 1u];
    size_t path_len = 0u;
    if (!xb_parse_url(url, url_len, XB_MODE_POST, host, path, &path_len)) {
        return 0;
    }

    XbPostJob job;
    memset(&job, 0, sizeof(job));
    size_t host_len = strlen(host);
    if (host_len == 0u || host_len >= sizeof(job.host)) {
        return 0;
    }
    memcpy(job.host, host, host_len + 1u);
    job.path = (char *)malloc(path_len + 1u);
    if (!job.path) {
        return 0;
    }
    memcpy(job.path, path, path_len + 1u);
    job.path_len = path_len;

    if (body_len > 0u) {
        job.body = (char *)malloc(body_len);
        if (!job.body) {
            xb_job_free(&job);
            return 0;
        }
        memcpy(job.body, json_body, body_len);
        job.body_len = body_len;
    }
    if (auth_len > 0u) {
        job.auth = (char *)malloc(auth_len + 1u);
        if (!job.auth) {
            xb_job_free(&job);
            return 0;
        }
        memcpy(job.auth, auth_header, auth_len);
        job.auth[auth_len] = '\0';
        job.auth_len = auth_len;
    }
    job.loopback_port = (uint16_t)loopback_port;

    xb_mutex_lock(&g_mu);
    if (g_shutting_down || g_job_count >= XB_QUEUE_CAP) {
        xb_mutex_unlock(&g_mu);
        xb_job_free(&job);
        return 0;
    }
    if (!g_started) {
        if (!g_cond_init) {
            if (!xb_cond_init_monotonic(&g_cond)) {
                xb_mutex_unlock(&g_mu);
                xb_job_free(&job);
                return 0;
            }
            if (!xb_cond_init_monotonic(&g_drain_cond)) {
                xb_cond_destroy(&g_cond);
                xb_mutex_unlock(&g_mu);
                xb_job_free(&job);
                return 0;
            }
            g_cond_init = 1;
        }
        xb_sock_t pfds[2] = {XB_INVALID_SOCK, XB_INVALID_SOCK};
        if (!xb_make_wake_pipe(pfds)) {
            xb_mutex_unlock(&g_mu);
            xb_job_free(&job);
            return 0;
        }
        g_wake_r = pfds[0];
        g_wake_w = pfds[1];
        g_stop = 0;
        atomic_store(&g_stop_atomic, 0);
#ifdef _WIN32
        uintptr_t th = _beginthreadex(NULL, 0, xb_worker_thread_proc, NULL, 0, NULL);
        if (th == 0) {
            xb_sock_close(g_wake_r);
            xb_sock_close(g_wake_w);
            g_wake_r = XB_INVALID_SOCK;
            g_wake_w = XB_INVALID_SOCK;
            xb_mutex_unlock(&g_mu);
            xb_job_free(&job);
            return 0;
        }
        g_worker = (HANDLE)th;
#else
        if (pthread_create(&g_worker, NULL, xb_worker_main, NULL) != 0) {
            xb_sock_close(g_wake_r);
            xb_sock_close(g_wake_w);
            g_wake_r = XB_INVALID_SOCK;
            g_wake_w = XB_INVALID_SOCK;
            xb_mutex_unlock(&g_mu);
            xb_job_free(&job);
            return 0;
        }
#endif
        g_started = 1;
    }

    g_jobs[g_job_tail] = job;
    g_job_tail = (g_job_tail + 1u) % XB_QUEUE_CAP;
    g_job_count++;
    xb_cond_signal(&g_cond);
    xb_mutex_unlock(&g_mu);
    return 1;
}

int32_t xb_http_tls_poll_status(void) {
    int32_t st = 0;
    xb_mutex_lock(&g_mu);
    if (g_st_count > 0u) {
        st = g_statuses[g_st_head];
        g_st_head = (g_st_head + 1u) % XB_STATUS_CAP;
        g_st_count--;
    }
    xb_mutex_unlock(&g_mu);
    return st;
}

int32_t xb_http_tls_shutdown(void) {
    xb_mutex_lock(&g_mu);
    if (g_shutting_down) {
        uint64_t now = 0u;
        if (g_cond_init && xb_now_ms(&now)) {
            uint64_t wait_dl = xb_deadline_after(now, XB_SHUTDOWN_WAIT_MS);
            while (g_shutting_down) {
                int wr = xb_cond_timedwait_deadline(&g_drain_cond, &g_mu, wait_dl);
                if (wr != 0 && wr != EINTR) {
                    break;
                }
            }
        }
        xb_mutex_unlock(&g_mu);
        return 0;
    }
    if (!g_started) {
        xb_mutex_unlock(&g_mu);
        return 0;
    }

    g_shutting_down = 1;

    /* Phase 1: short bounded grace period so fast in-flight jobs complete. */
    uint64_t now = 0u;
    if (xb_now_ms(&now)) {
        uint64_t grace_dl = xb_deadline_after(now, XB_SHUTDOWN_GRACE_MS);
        while ((g_job_count > 0u || g_in_flight) && !g_stop) {
            int wr = xb_cond_timedwait_deadline(&g_drain_cond, &g_mu, grace_dl);
            if (wr == ETIMEDOUT || (wr != 0 && wr != EINTR)) {
                break;
            }
        }
    }

    /* Phase 2: signal stop across condvar, wake pipe, and DNS condvar, then join. */
    g_stop = 1;
    atomic_store(&g_stop_atomic, 1);
    xb_write_wake_byte(g_wake_w);
    xb_cond_broadcast(&g_cond);
    xb_thread_t th = g_worker;
    xb_mutex_unlock(&g_mu);

    xb_dns_broadcast_stop();
    (void)xb_thread_join(th);

    xb_mutex_lock(&g_mu);
    while (g_job_count > 0u) {
        XbPostJob leftover = g_jobs[g_job_head];
        memset(&g_jobs[g_job_head], 0, sizeof(g_jobs[g_job_head]));
        g_job_head = (g_job_head + 1u) % XB_QUEUE_CAP;
        g_job_count--;
        xb_job_free(&leftover);
    }
    g_job_head = 0u;
    g_job_tail = 0u;
    if (xb_sock_valid(g_wake_r)) {
        xb_sock_close(g_wake_r);
        g_wake_r = XB_INVALID_SOCK;
    }
    if (xb_sock_valid(g_wake_w)) {
        xb_sock_close(g_wake_w);
        g_wake_w = XB_INVALID_SOCK;
    }
    g_started = 0;
    g_in_flight = 0;
    g_stop = 0;
    atomic_store(&g_stop_atomic, 0);
    g_shutting_down = 0;
    xb_cond_broadcast(&g_drain_cond);
    xb_mutex_unlock(&g_mu);
    return 0;
}
