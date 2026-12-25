#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

typedef uint32_t (*xb_hot_abi_fn)(void);
typedef int32_t (*xb_hot_on_event_fn)(uint64_t ctx_handle);

#define XB_PACK_HTTP_HANDLE_TAG   (1ULL << 62)
#define XB_PACK_HTTP_MAX_SLOTS    16
#define XB_PACK_ZIP_MAX_BYTES     (64u * 1024u * 1024u)
#define XB_PACK_MANIFEST_MAX      (4u * 1024u * 1024u)
#define XB_PACK_REQ_MAX_BYTES     4096u
#define XB_PACK_SHA1_BUF_LEN      65u

static _Thread_local char g_xb_hot_last_error[512];
static _Thread_local sigjmp_buf g_xb_trap_jmp;
static _Thread_local volatile sig_atomic_t g_xb_in_plugin_call = 0;
static _Thread_local volatile sig_atomic_t g_xb_caught_sig = 0;

static const int g_xb_trap_sigs[] = {
    SIGSEGV,
    SIGBUS,
    SIGFPE,
    SIGILL,
    SIGABRT,
    SIGTRAP,
};
#define XB_TRAP_SIG_COUNT (sizeof(g_xb_trap_sigs) / sizeof(g_xb_trap_sigs[0]))

static void xb_hot_set_error(const char *msg) {
    snprintf(g_xb_hot_last_error, sizeof(g_xb_hot_last_error), "%s",
             (msg && msg[0] != '\0') ? msg : "unknown dynamic loader error");
}

static void xb_hot_clear_error(void) {
    g_xb_hot_last_error[0] = '\0';
}

static const char *xb_signal_name(int sig) {
    switch (sig) {
        case SIGSEGV: return "SIGSEGV";
        case SIGBUS:  return "SIGBUS";
        case SIGFPE:  return "SIGFPE";
        case SIGILL:  return "SIGILL";
        case SIGABRT: return "SIGABRT";
        case SIGTRAP: return "SIGTRAP";
        default:      return "UNKNOWN";
    }
}

static void xb_hot_trap_handler(int sig) {
    if (g_xb_in_plugin_call) {
        g_xb_in_plugin_call = 0;
        g_xb_caught_sig = sig;
        siglongjmp(g_xb_trap_jmp, sig != 0 ? sig : 1);
    }
    signal(sig, SIG_DFL);
    raise(sig);
}

static int32_t xb_hot_call_guarded(xb_hot_on_event_fn fn, uint64_t ctx_handle) {
    struct sigaction sa;
    struct sigaction prev[XB_TRAP_SIG_COUNT];
    int installed[XB_TRAP_SIG_COUNT];
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = xb_hot_trap_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;

    for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
        installed[i] = (sigaction(g_xb_trap_sigs[i], &sa, &prev[i]) == 0);
    }

    g_xb_caught_sig = 0;
    int jmp_val = sigsetjmp(g_xb_trap_jmp, 1);
    int32_t result;
    if (jmp_val == 0) {
        g_xb_in_plugin_call = 1;
        result = fn(ctx_handle);
        g_xb_in_plugin_call = 0;
    } else {
        g_xb_in_plugin_call = 0;
        int sig = (int)g_xb_caught_sig;
        if (sig <= 0) {
            sig = jmp_val;
        }
        char buf[160];
        snprintf(buf, sizeof(buf), "plugin trapped with signal %s (sig=%d)",
                 xb_signal_name(sig), sig);
        xb_hot_set_error(buf);
        result = -100 - sig;
    }

    for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
        if (installed[i]) {
            sigaction(g_xb_trap_sigs[i], &prev[i], NULL);
        }
    }
    return result;
}

static int xb_hot_call_abi_guarded(xb_hot_abi_fn fn, uint32_t *out_ver) {
    struct sigaction sa;
    struct sigaction prev[XB_TRAP_SIG_COUNT];
    int installed[XB_TRAP_SIG_COUNT];
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = xb_hot_trap_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;

    for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
        installed[i] = (sigaction(g_xb_trap_sigs[i], &sa, &prev[i]) == 0);
    }

    g_xb_caught_sig = 0;
    int jmp_val = sigsetjmp(g_xb_trap_jmp, 1);
    int trapped = 0;
    if (jmp_val == 0) {
        g_xb_in_plugin_call = 1;
        *out_ver = fn();
        g_xb_in_plugin_call = 0;
    } else {
        g_xb_in_plugin_call = 0;
        int sig = (int)g_xb_caught_sig;
        if (sig <= 0) {
            sig = jmp_val;
        }
        char buf[160];
        snprintf(buf, sizeof(buf), "plugin trapped with signal %s (sig=%d)",
                 xb_signal_name(sig), sig);
        xb_hot_set_error(buf);
        *out_ver = 0;
        trapped = 1;
    }

    for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
        if (installed[i]) {
            sigaction(g_xb_trap_sigs[i], &prev[i], NULL);
        }
    }
    return trapped;
}

uint64_t xb_hot_open(const char *path) {
    xb_hot_clear_error();
    if (!path || path[0] == '\0') {
        xb_hot_set_error("empty plugin path");
        return 0;
    }
    dlerror();
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        xb_hot_set_error(dlerror());
        return 0;
    }
    return (uint64_t)(uintptr_t)h;
}

uint32_t xb_hot_abi_version(uint64_t lib_handle) {
    xb_hot_clear_error();
    if (!lib_handle) {
        xb_hot_set_error("null library handle");
        return 0;
    }
    dlerror();
    void *sym = dlsym((void *)(uintptr_t)lib_handle, "xb_plugin_abi_version");
    const char *err = dlerror();
    if (sym && err == NULL) {
        xb_hot_abi_fn fn = (xb_hot_abi_fn)(uintptr_t)sym;
        uint32_t ver = 0;
        if (xb_hot_call_abi_guarded(fn, &ver) != 0) {
            return 0;
        }
        if (ver == 0) {
            xb_hot_set_error("xb_plugin_abi_version returned 0");
        }
        return ver;
    }
    /* Blood --emit dylib roots a single @export entry: probe via ctx_handle == 0
       which must return HOT_ABI_VERSION (0x58420002) or HOT_ABI_VERSION_SCHEMA (0x58420102). */
    dlerror();
    void *ev_sym = dlsym((void *)(uintptr_t)lib_handle, "xb_plugin_on_event");
    const char *ev_err = dlerror();
    if (!ev_sym || ev_err != NULL) {
        xb_hot_set_error(ev_err ? ev_err : "missing symbol xb_plugin_on_event");
        return 0;
    }
    xb_hot_on_event_fn ev_fn = (xb_hot_on_event_fn)(uintptr_t)ev_sym;
    int32_t probed = xb_hot_call_guarded(ev_fn, 0);
    if (probed <= -100) {
        /* Trap error already recorded by xb_hot_call_guarded. */
        return 0;
    }
    if (probed <= 0) {
        xb_hot_set_error("plugin ABI probe returned non-positive version");
        return 0;
    }
    return (uint32_t)probed;
}

uint64_t xb_hot_resolve_on_event(uint64_t lib_handle) {
    xb_hot_clear_error();
    if (!lib_handle) {
        xb_hot_set_error("null library handle");
        return 0;
    }
    dlerror();
    void *sym = dlsym((void *)(uintptr_t)lib_handle, "xb_plugin_on_event");
    const char *err = dlerror();
    if (!sym || err != NULL) {
        xb_hot_set_error(err ? err : "missing symbol xb_plugin_on_event");
        return 0;
    }
    return (uint64_t)(uintptr_t)sym;
}

int32_t xb_hot_invoke_on_event(uint64_t fn_ptr, uint64_t ctx_handle) {
    xb_hot_clear_error();
    if (!fn_ptr || !ctx_handle) {
        xb_hot_set_error(!fn_ptr ? "null plugin function pointer" : "null context handle");
        return -1;
    }
    xb_hot_on_event_fn fn = (xb_hot_on_event_fn)(uintptr_t)fn_ptr;
    return xb_hot_call_guarded(fn, ctx_handle);
}

/* Direct unguarded invocation for trusted in-process native trampolines
 * (e.g. embedded HotSpot JVM whose C2 JIT relies on implicit SIGSEGV
 * safepoint/null-check traps that must not be intercepted by siglongjmp). */
int32_t xb_hot_invoke_unguarded(uint64_t fn_ptr, uint64_t ctx_handle) {
    xb_hot_clear_error();
    if (!fn_ptr || !ctx_handle) {
        xb_hot_set_error(!fn_ptr ? "null native function pointer" : "null context handle");
        return -1;
    }
    xb_hot_on_event_fn fn = (xb_hot_on_event_fn)(uintptr_t)fn_ptr;
    return fn(ctx_handle);
}

int32_t xb_hot_close(uint64_t lib_handle) {
    xb_hot_clear_error();
    if (!lib_handle) {
        return 0;
    }
    dlerror();
    int rc = dlclose((void *)(uintptr_t)lib_handle);
    if (rc != 0) {
        xb_hot_set_error(dlerror());
    }
    return (int32_t)rc;
}

uint64_t xb_hot_last_error(uint8_t *out, size_t out_len) {
    if (!out || out_len == 0) {
        return 0;
    }
    size_t n = strlen(g_xb_hot_last_error);
    if (n > out_len) {
        n = out_len;
    }
    if (n > 0) {
        memcpy(out, g_xb_hot_last_error, n);
    }
    return (uint64_t)n;
}

/* ------------------------------------------------------------------------- */
/* Lightweight loopback Resource Pack HTTP/1.1 server                        */
/* ------------------------------------------------------------------------- */

typedef struct {
    int active;
    int stopping;
    int stop_flag;
    int listen_fd;
    uint16_t port;
    uint64_t handle;
    pthread_t thread;
    uint8_t *pack_bytes;
    size_t pack_len;
    uint8_t *manifest_bytes;
    size_t manifest_len;
    char sha1_hex[XB_PACK_SHA1_BUF_LEN];
    char sha1_path[XB_PACK_SHA1_BUF_LEN + 16];
} xb_pack_http_slot_t;

static pthread_mutex_t g_pack_http_mu = PTHREAD_MUTEX_INITIALIZER;
static xb_pack_http_slot_t g_pack_http_slots[XB_PACK_HTTP_MAX_SLOTS];

static int xb_is_hex_char(char c) {
    return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
}

static uint8_t *xb_read_file_capped(const char *path, size_t max_bytes, size_t *out_len, int *out_missing) {
    *out_len = 0;
    if (out_missing) {
        *out_missing = 0;
    }
    FILE *fp = fopen(path, "rb");
    if (!fp) {
        if (out_missing && errno == ENOENT) {
            *out_missing = 1;
        }
        return NULL;
    }
    if (fseek(fp, 0, SEEK_END) != 0) {
        fclose(fp);
        return NULL;
    }
    long sz = ftell(fp);
    if (sz < 0 || (size_t)sz > max_bytes) {
        fclose(fp);
        return NULL;
    }
    if (fseek(fp, 0, SEEK_SET) != 0) {
        fclose(fp);
        return NULL;
    }
    size_t alloc_sz = (sz == 0) ? 1u : (size_t)sz;
    uint8_t *buf = (uint8_t *)malloc(alloc_sz);
    if (!buf) {
        fclose(fp);
        return NULL;
    }
    if (sz > 0) {
        size_t nread = fread(buf, 1, (size_t)sz, fp);
        if (nread != (size_t)sz) {
            free(buf);
            fclose(fp);
            return NULL;
        }
    }
    fclose(fp);
    *out_len = (size_t)sz;
    return buf;
}

static int xb_send_all(int fd, const void *data, size_t len) {
    const uint8_t *p = (const uint8_t *)data;
    size_t off = 0;
    while (off < len) {
        ssize_t n = send(fd, p + off, len - off, MSG_NOSIGNAL);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (n == 0) {
            return -1;
        }
        off += (size_t)n;
    }
    return 0;
}

static void xb_send_text_resp(int fd, const char *status, const char *ctype, const char *body) {
    size_t blen = strlen(body);
    char hdr[384];
    int hlen = snprintf(
        hdr, sizeof(hdr),
        "HTTP/1.1 %s\r\nContent-Type: %s\r\nContent-Length: %zu\r\nConnection: close\r\n\r\n",
        status, ctype, blen);
    if (hlen > 0 && (size_t)hlen < sizeof(hdr)) {
        if (xb_send_all(fd, hdr, (size_t)hlen) == 0 && blen > 0) {
            (void)xb_send_all(fd, body, blen);
        }
    }
}

static void xb_send_bytes_resp(
    int fd,
    const char *ctype,
    const char *etag_opt,
    const uint8_t *body,
    size_t blen
) {
    char hdr[512];
    int hlen;
    if (etag_opt && etag_opt[0] != '\0') {
        hlen = snprintf(
            hdr, sizeof(hdr),
            "HTTP/1.1 200 OK\r\nContent-Type: %s\r\nETag: \"%s\"\r\nContent-Length: %zu\r\nConnection: close\r\n\r\n",
            ctype, etag_opt, blen);
    } else {
        hlen = snprintf(
            hdr, sizeof(hdr),
            "HTTP/1.1 200 OK\r\nContent-Type: %s\r\nContent-Length: %zu\r\nConnection: close\r\n\r\n",
            ctype, blen);
    }
    if (hlen > 0 && (size_t)hlen < sizeof(hdr)) {
        if (xb_send_all(fd, hdr, (size_t)hlen) == 0 && blen > 0) {
            (void)xb_send_all(fd, body, blen);
        }
    }
}

static void xb_pack_http_handle_client(xb_pack_http_slot_t *slot, int cfd) {
    struct timeval tv;
    tv.tv_sec = 2;
    tv.tv_usec = 0;
    (void)setsockopt(cfd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    (void)setsockopt(cfd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));

    char req[XB_PACK_REQ_MAX_BYTES + 1];
    size_t got = 0;
    while (got < XB_PACK_REQ_MAX_BYTES) {
        ssize_t n = recv(cfd, req + got, XB_PACK_REQ_MAX_BYTES - got, 0);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return;
        }
        if (n == 0) {
            break;
        }
        got += (size_t)n;
        req[got] = '\0';
        if (strstr(req, "\r\n\r\n") != NULL || strstr(req, "\n\n") != NULL) {
            break;
        }
    }
    if (got == 0) {
        return;
    }
    req[got] = '\0';

    char method[16];
    char target[512];
    method[0] = '\0';
    target[0] = '\0';
    if (sscanf(req, "%15s %511s", method, target) != 2) {
        xb_send_text_resp(cfd, "400 Bad Request", "text/plain", "bad request\n");
        return;
    }
    char *q = strchr(target, '?');
    if (q) {
        *q = '\0';
    }
    if (strcmp(method, "GET") != 0) {
        xb_send_text_resp(cfd, "405 Method Not Allowed", "text/plain", "method not allowed\n");
        return;
    }
    if (strcmp(target, "/pack.zip") == 0 ||
        (slot->sha1_path[0] != '\0' && strcmp(target, slot->sha1_path) == 0)) {
        xb_send_bytes_resp(cfd, "application/zip", slot->sha1_hex, slot->pack_bytes, slot->pack_len);
    } else if (strcmp(target, "/bedrock-manifest.json") == 0) {
        if (slot->manifest_bytes && slot->manifest_len > 0) {
            xb_send_bytes_resp(cfd, "application/json", NULL, slot->manifest_bytes, slot->manifest_len);
        } else {
            xb_send_text_resp(cfd, "404 Not Found", "text/plain", "not found\n");
        }
    } else if (strcmp(target, "/healthz") == 0) {
        xb_send_text_resp(cfd, "200 OK", "text/plain", "ok\n");
    } else {
        xb_send_text_resp(cfd, "404 Not Found", "text/plain", "not found\n");
    }
}

static void *xb_pack_http_thread(void *arg) {
    xb_pack_http_slot_t *slot = (xb_pack_http_slot_t *)arg;
    struct pollfd pfd;
    pfd.fd = slot->listen_fd;
    pfd.events = POLLIN;

    while (!__atomic_load_n(&slot->stop_flag, __ATOMIC_ACQUIRE)) {
        pfd.revents = 0;
        int prc = poll(&pfd, 1, 50);
        if (prc < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (prc == 0) {
            continue;
        }
        if (pfd.revents & POLLIN) {
            struct sockaddr_in caddr;
            socklen_t clen = sizeof(caddr);
            int cfd = accept(slot->listen_fd, (struct sockaddr *)&caddr, &clen);
            if (cfd >= 0) {
                xb_pack_http_handle_client(slot, cfd);
                close(cfd);
            }
        }
    }
    return NULL;
}

uint64_t xb_hot_pack_http_start(const char *pack_dir, const char *sha1_hex, uint16_t port) {
    xb_hot_clear_error();
    if (!pack_dir || pack_dir[0] == '\0') {
        xb_hot_set_error("pack_http_start: empty pack_dir");
        return 0;
    }

    char clean_sha1[XB_PACK_SHA1_BUF_LEN];
    clean_sha1[0] = '\0';
    if (sha1_hex && sha1_hex[0] != '\0') {
        size_t slen = strlen(sha1_hex);
        if (slen >= XB_PACK_SHA1_BUF_LEN) {
            xb_hot_set_error("pack_http_start: sha1_hex too long");
            return 0;
        }
        for (size_t i = 0; i < slen; i++) {
            if (!xb_is_hex_char(sha1_hex[i])) {
                xb_hot_set_error("pack_http_start: invalid sha1_hex character");
                return 0;
            }
            clean_sha1[i] = sha1_hex[i];
        }
        clean_sha1[slen] = '\0';
    }

    size_t dlen = strlen(pack_dir);
    if (dlen > 3900u) {
        xb_hot_set_error("pack_http_start: pack_dir too long");
        return 0;
    }
    char zip_path[4096];
    char manifest_path[4096];
    int zn = snprintf(zip_path, sizeof(zip_path), "%s/pack.zip", pack_dir);
    int mn = snprintf(manifest_path, sizeof(manifest_path), "%s/bedrock-manifest.json", pack_dir);
    if (zn <= 0 || (size_t)zn >= sizeof(zip_path) || mn <= 0 || (size_t)mn >= sizeof(manifest_path)) {
        xb_hot_set_error("pack_http_start: path buffer overflow");
        return 0;
    }

    size_t pack_len = 0;
    uint8_t *pack_bytes = xb_read_file_capped(zip_path, XB_PACK_ZIP_MAX_BYTES, &pack_len, NULL);
    if (!pack_bytes) {
        xb_hot_set_error("pack_http_start: failed to read pack.zip (missing or >64 MiB)");
        return 0;
    }

    size_t manifest_len = 0;
    int manifest_missing = 0;
    uint8_t *manifest_bytes = xb_read_file_capped(
        manifest_path, XB_PACK_MANIFEST_MAX, &manifest_len, &manifest_missing);
    if (!manifest_bytes && !manifest_missing) {
        free(pack_bytes);
        xb_hot_set_error("pack_http_start: failed to read bedrock-manifest.json");
        return 0;
    }

    int lfd = socket(AF_INET, SOCK_STREAM, 0);
    if (lfd < 0) {
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: socket() failed");
        return 0;
    }

    int reuse = 1;
    (void)setsockopt(lfd, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(port);

    if (bind(lfd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        close(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: bind() failed");
        return 0;
    }
    if (listen(lfd, 16) != 0) {
        close(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: listen() failed");
        return 0;
    }

    socklen_t alen = sizeof(addr);
    if (getsockname(lfd, (struct sockaddr *)&addr, &alen) != 0) {
        close(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: getsockname() failed");
        return 0;
    }
    uint16_t actual_port = ntohs(addr.sin_port);

    pthread_mutex_lock(&g_pack_http_mu);
    int found = -1;
    for (int i = 0; i < XB_PACK_HTTP_MAX_SLOTS; i++) {
        if (!g_pack_http_slots[i].active) {
            found = i;
            break;
        }
    }
    if (found < 0) {
        pthread_mutex_unlock(&g_pack_http_mu);
        close(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: no free server slots");
        return 0;
    }

    xb_pack_http_slot_t *slot = &g_pack_http_slots[found];
    memset(slot, 0, sizeof(*slot));
    slot->active = 1;
    slot->stopping = 0;
    slot->stop_flag = 0;
    slot->listen_fd = lfd;
    slot->port = actual_port;
    slot->pack_bytes = pack_bytes;
    slot->pack_len = pack_len;
    slot->manifest_bytes = manifest_bytes;
    slot->manifest_len = manifest_len;
    memcpy(slot->sha1_hex, clean_sha1, sizeof(clean_sha1));
    if (clean_sha1[0] != '\0') {
        snprintf(slot->sha1_path, sizeof(slot->sha1_path), "/pack/%s.zip", clean_sha1);
    }
    uint32_t slot_id = (uint32_t)(found + 1);
    uint64_t handle = XB_PACK_HTTP_HANDLE_TAG | ((uint64_t)actual_port << 32) | (uint64_t)slot_id;
    slot->handle = handle;

    int rc = pthread_create(&slot->thread, NULL, xb_pack_http_thread, slot);
    if (rc != 0) {
        close(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        memset(slot, 0, sizeof(*slot));
        pthread_mutex_unlock(&g_pack_http_mu);
        xb_hot_set_error("pack_http_start: pthread_create() failed");
        return 0;
    }
    pthread_mutex_unlock(&g_pack_http_mu);
    return handle;
}

int32_t xb_hot_pack_http_stop(uint64_t handle) {
    xb_hot_clear_error();
    if ((handle & XB_PACK_HTTP_HANDLE_TAG) == 0) {
        xb_hot_set_error("pack_http_stop: invalid handle tag");
        return -1;
    }
    uint32_t slot_id = (uint32_t)(handle & 0xFFFFFFFFULL);
    if (slot_id == 0 || slot_id > XB_PACK_HTTP_MAX_SLOTS) {
        xb_hot_set_error("pack_http_stop: invalid slot id");
        return -1;
    }
    int idx = (int)(slot_id - 1);

    pthread_mutex_lock(&g_pack_http_mu);
    xb_pack_http_slot_t *slot = &g_pack_http_slots[idx];
    if (!slot->active || slot->stopping || slot->handle != handle) {
        pthread_mutex_unlock(&g_pack_http_mu);
        xb_hot_set_error("pack_http_stop: handle not active");
        return -1;
    }
    slot->stopping = 1;
    __atomic_store_n(&slot->stop_flag, 1, __ATOMIC_RELEASE);
    pthread_t tid = slot->thread;
    pthread_mutex_unlock(&g_pack_http_mu);

    (void)pthread_join(tid, NULL);

    pthread_mutex_lock(&g_pack_http_mu);
    if (slot->listen_fd >= 0) {
        close(slot->listen_fd);
    }
    free(slot->pack_bytes);
    free(slot->manifest_bytes);
    memset(slot, 0, sizeof(*slot));
    pthread_mutex_unlock(&g_pack_http_mu);
    return 0;
}
